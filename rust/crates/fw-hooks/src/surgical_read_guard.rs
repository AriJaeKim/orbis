//! Advisory only. Never replace tool input or return file contents.
#![forbid(unsafe_code)]

use crate::guards::{advisory, candidate, tool_path, Checked, ALLOW};
use crate::token_guard::History;
use fw_core::storage::VerifiedDir;
use serde_json::Value;
use std::{collections::HashSet, path::Path};

pub const MODULE_NAME: &str = "surgical_read_guard";
pub const SURGICAL_READ_LINE_THRESHOLD: usize = 400;
pub const SURGICAL_READ_BYTE_THRESHOLD: usize = 24_576;
const READ_HINT: &str = "Large full-file read. Inspect the outline or search for a symbol first, then read a range with StartLine/EndLine or offset/limit.";
const REPEAT_HINT: &str = "This large file was already read, but the result may be truncated. Reuse what you have or request the missing range with StartLine/EndLine or offset/limit.";

fn bounded(input: &Value) -> bool {
    [
        "StartLine",
        "EndLine",
        "start_line",
        "end_line",
        "offset",
        "limit",
    ]
    .iter()
    .any(|key| input[*key].as_u64().is_some_and(|n| n > 0))
}

fn large_file(full: &Path) -> Option<bool> {
    // Reject devices, links and parent traversal. Count a final unterminated line.
    let dir = VerifiedDir::strict(full.parent()?).ok()?;
    let (bytes, size) = dir
        .bounded_tail(full.file_name()?.to_str()?, SURGICAL_READ_BYTE_THRESHOLD)
        .ok()?;
    Some(large(&bytes, size))
}

fn large(bytes: &[u8], size: u64) -> bool {
    size > SURGICAL_READ_BYTE_THRESHOLD as u64
        || bytes.split_inclusive(|b| *b == b'\n').count() > SURGICAL_READ_LINE_THRESHOLD
}

fn is_read(tool: &str) -> bool {
    matches!(tool, "Read" | "read_file" | "view_file")
}

/// Match a completed read, not a pending or failed request. A newer edit
/// makes a fresh read reasonable even if an older result is still visible.
fn already_read(event: &Value, path: &Path) -> Option<bool> {
    let history = History::load(event)?;
    let target = candidate(path.to_str()?, None, cfg!(windows)).ok()??;
    let mut completed = HashSet::new();
    for row in history.rows() {
        let Some(blocks) = row["message"]["content"].as_array() else {
            continue;
        };
        for block in blocks.iter().rev() {
            if row["type"] == "user" && block["type"] == "tool_result" {
                if block.get("is_error").is_none_or(|flag| flag == false) {
                    if let Some(id) = block["tool_use_id"].as_str().filter(|id| !id.is_empty()) {
                        completed.insert(id.to_owned());
                    }
                }
                continue;
            }
            if row["type"] != "assistant" || block["type"] != "tool_use" {
                continue;
            }
            let (Some(tool), Some(id)) = (block["name"].as_str(), block["id"].as_str()) else {
                continue;
            };
            let input = &block["input"];
            let Ok(raw) = tool_path(tool, input) else {
                continue;
            };
            let previous = candidate(raw, row["cwd"].as_str(), cfg!(windows))
                .ok()
                .flatten();
            if previous.as_ref() != Some(&target) {
                continue;
            }
            if !is_read(tool) {
                return Some(false);
            }
            if !bounded(input) && completed.contains(id) {
                return Some(true);
            }
        }
    }
    Some(false)
}

pub(crate) fn evaluate(tool: &str, input: &Value, event: &Value) -> Checked<String> {
    if !is_read(tool) || bounded(input) {
        return Ok(ALLOW.to_owned());
    }
    let path = Path::new(tool_path(tool, input)?);
    let full = event["cwd"]
        .as_str()
        .map_or_else(|| path.to_owned(), |cwd| Path::new(cwd).join(path));
    if large_file(&full) == Some(true) {
        let hint = if already_read(event, &full) == Some(true) {
            REPEAT_HINT
        } else {
            READ_HINT
        };
        return Ok(advisory("PreToolUse", hint));
    }
    Ok(ALLOW.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_are_exclusive() {
        let lines = b"x\r\n".repeat(SURGICAL_READ_LINE_THRESHOLD);
        assert!(!large(&lines, lines.len() as u64));
        let extra = [lines.as_slice(), b"x"].concat();
        assert!(large(&extra, extra.len() as u64));
        let bytes = vec![b'x'; SURGICAL_READ_BYTE_THRESHOLD];
        assert!(!large(&bytes, bytes.len() as u64));
        assert!(large(&bytes, bytes.len() as u64 + 1));
    }
}
