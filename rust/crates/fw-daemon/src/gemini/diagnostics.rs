//! What a failed `agy` run looked like: stage, duration, binary build time and a
//! redacted stderr tail. Nothing here may carry a token, email address or home path.
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Instant, UNIX_EPOCH},
};

/// Raw stderr bytes kept in memory while the child runs.
const STDERR_TAIL_MAX_BYTES: usize = 4096;
/// Redacted characters published.
const STDERR_TAIL_MAX_CHARS: usize = 400;

/// The last bytes of a child's stderr, readable even when the run times out.
#[derive(Clone, Default)]
pub(super) struct StderrTail(Arc<Mutex<Tail>>);

#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    cut: bool,
}

impl StderrTail {
    pub(super) fn push(&self, chunk: &[u8]) {
        let Ok(mut tail) = self.0.lock() else {
            return;
        };
        tail.bytes.extend_from_slice(chunk);
        let extra = tail.bytes.len().saturating_sub(STDERR_TAIL_MAX_BYTES);
        if extra > 0 {
            tail.bytes.drain(..extra);
            tail.cut = true;
        }
    }

    /// Whole lines only: a token cut at its prefix would no longer look like one.
    pub(super) fn redacted(&self) -> String {
        let Ok(tail) = self.0.lock() else {
            return String::new();
        };
        let text = String::from_utf8_lossy(&tail.bytes);
        let whole = if tail.cut {
            text.split_once('\n').map_or("", |(_, rest)| rest)
        } else {
            &text
        };
        let home = std::env::home_dir().map(|home| home.to_string_lossy().into_owned());
        let known: Vec<&str> = home.as_deref().into_iter().collect();
        let safe = fw_core::redact::scrub_google_oauth_cow(whole);
        let safe = fw_core::redact::scrub_secrets_only_cow(&safe);
        // Each replaced character can grow into a whole marker. The cap cuts the end, which
        // is the part worth showing, so it must hold the longest possible result.
        let max_chars = safe
            .chars()
            .count()
            .saturating_mul(fw_core::feedback_scrub::REDACTED.len());
        let safe = fw_core::feedback_scrub::scrub_feedback_fail_closed(
            &safe,
            &known,
            max_chars,
        )
        .text;
        let lines: Vec<&str> = safe
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| {
                if fw_core::redact::secret(line, false) {
                    fw_core::feedback_scrub::REDACTED
                } else {
                    line
                }
            })
            .collect();
        let joined = lines.join(" | ");
        let skip = joined.chars().count().saturating_sub(STDERR_TAIL_MAX_CHARS);
        joined.chars().skip(skip).collect()
    }
}

/// The record for one failed run, also written to the daemon's stderr.
pub(super) fn failure(
    exe: &Path,
    stage: &'static str,
    error: &str,
    started: Instant,
    stderr: &StderrTail,
) -> Value {
    let binary_mtime = std::fs::metadata(exe)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map(|age| age.as_secs());
    let record = json!({
        "stage": stage,
        "error": error,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "binary_mtime_epoch": binary_mtime,
        "stderr_tail": stderr.redacted(),
    });
    eprintln!("fw-daemon: agy probe failed {record}");
    record
}
