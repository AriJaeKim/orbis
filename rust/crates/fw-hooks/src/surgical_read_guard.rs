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
    if input["limit"].as_u64().is_some_and(|n| n > 0) {
        return true;
    }
    let supplied = |key: &str| input.get(key).filter(|v| !v.is_null());
    let start = supplied("StartLine").or_else(|| supplied("start_line"));
    let end = supplied("EndLine").or_else(|| supplied("end_line"));
    match (start, end.and_then(Value::as_u64)) {
        (None, Some(end)) => end > 0,
        (Some(start), Some(end)) => start.as_u64().is_some_and(|n| n > 0 && n <= end),
        _ => false,
    }
}

fn whole_file(input: &Value) -> bool {
    ["offset", "limit", "StartLine", "start_line", "EndLine", "end_line"]
        .iter()
        .all(|key| input[*key].is_null())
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
            if completed.contains(id) && whole_file(input) {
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
    fn requires_effective_upper_bound() {
        use serde_json::json;
        for input in [
            json!({"offset":5}), json!({"StartLine":2}), json!({"start_line":1}),
            json!({"limit":0}), json!({"EndLine":0}), json!({"StartLine":0,"EndLine":2}),
            json!({"start_line":8,"end_line":7}), json!({"StartLine":9,"EndLine":2}),
        ] {
            assert!(!bounded(&input), "{input}");
        }
        for input in [
            json!({"offset":0,"limit":1}), json!({"limit":2}), json!({"EndLine":1}),
            json!({"StartLine":3,"EndLine":3}), json!({"start_line":2,"end_line":4}),
        ] {
            assert!(bounded(&input), "{input}");
        }
    }

    #[test]
    fn null_line_fields_are_absent() {
        use serde_json::json;
        assert!(bounded(&json!({"StartLine": null, "EndLine": 50})));
        assert!(bounded(&json!({"EndLine": null, "end_line": 50})));
        assert!(!bounded(&json!({"StartLine": null, "start_line": 51, "EndLine": 50})));
    }

    #[test]
    fn open_ended_history_is_not_a_whole_file_read() {
        use serde_json::json;
        assert!(whole_file(&json!({"file_path": "file.rs", "offset": null})));
        assert!(!whole_file(&json!({"offset": 1500})));
        assert!(!whole_file(&json!({"StartLine": 2})));
        assert!(!whole_file(&json!({"start_line": 2})));
        assert!(!whole_file(&json!({"limit": 50})));
    }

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
