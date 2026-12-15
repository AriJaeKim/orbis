//! Read-only history for the two context guards. Never persist or echo rows.

use crate::guards::parse;
use fw_core::compact_log::{SYNTHETIC_MODEL, TAIL_BYTES};
use fw_core::storage::VerifiedDir;
use serde_json::Value;
use std::path::Path;

const MAX_HISTORY_ROWS: usize = 128;

/// Visit the active Claude session newest first. A damaged record or a
/// compaction boundary ends the evidence window rather than joining two runs.
pub(crate) struct History<'a> {
    session: &'a str,
    bytes: Vec<u8>,
    start: usize,
}

impl<'a> History<'a> {
    pub(crate) fn load(event: &'a Value) -> Option<Self> {
        let session = event["session_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())?;
        let path = Path::new(event["transcript_path"].as_str()?);
        if path.extension()? != "jsonl" {
            return None;
        }
        let dir = VerifiedDir::strict(path.parent()?).ok()?;
        let (bytes, size) = dir
            .bounded_tail(path.file_name()?.to_str()?, TAIL_BYTES as usize)
            .ok()?;
        // If the tail begins mid-file, disregard its possibly partial first line.
        let start = if size > bytes.len() as u64 {
            bytes.iter().position(|b| *b == b'\n')? + 1
        } else {
            0
        };
        Some(Self {
            session,
            bytes,
            start,
        })
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = Value> + '_ {
        self.bytes[self.start..]
            .rsplit(|b| *b == b'\n')
            // The last segment is empty or a row still being flushed.
            .skip(1)
            .filter(|line| !line.is_empty())
            .take(MAX_HISTORY_ROWS)
            .map_while(|line| parse(line).ok())
            .filter(|row| row["sessionId"] == self.session && row["isSidechain"] != true)
            .take_while(|row| row["subtype"] != "compact_boundary")
            .filter(|row| row["message"]["model"] != SYNTHETIC_MODEL)
    }
}
