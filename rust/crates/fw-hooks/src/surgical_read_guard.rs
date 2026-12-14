//! Advisory only. Never replace tool input or return file contents.
#![forbid(unsafe_code)]

use crate::guards::{advisory, tool_path, Checked, ALLOW};
use fw_core::storage::VerifiedDir;
use serde_json::Value;
use std::path::Path;

pub const MODULE_NAME: &str = "surgical_read_guard";
pub const SURGICAL_READ_LINE_THRESHOLD: usize = 400;
pub const SURGICAL_READ_BYTE_THRESHOLD: usize = 24_576;
const READ_HINT: &str = "Large full-file read. Inspect the outline or search for a symbol first, then read a range with StartLine/EndLine or offset/limit.";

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

fn large_file(path: &Path, cwd: Option<&str>) -> Option<bool> {
    let full = if path.is_absolute() {
        path.to_owned()
    } else {
        Path::new(cwd?).join(path)
    };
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

pub(crate) fn evaluate(tool: &str, input: &Value, cwd: Option<&str>) -> Checked<String> {
    if matches!(tool, "Read" | "read_file" | "view_file")
        && !bounded(input)
        && large_file(Path::new(tool_path(tool, input)?), cwd) == Some(true)
    {
        return Ok(advisory("PreToolUse", READ_HINT));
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
