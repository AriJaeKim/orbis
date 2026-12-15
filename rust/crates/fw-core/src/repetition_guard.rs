//! Bounded detection and restart cleanup of degenerate model output.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `agent/repetition_guard.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use serde_json::Value;
use sha2::{Digest, Sha256};

pub const TEXT_WINDOW_BYTES: usize = 8 * 1024;
pub const MIN_BLOCK_CONTENT_BYTES: usize = 12;
pub const REPEATED_BLOCK_COUNT: usize = 4;
pub const SHORT_UNIT_RUN_BYTES: usize = 512;
pub const IDENTICAL_TOOL_CALL_LIMIT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repetition {
    LineBlock,
    TailPhrase,
    ToolCall,
}

#[derive(Default)]
pub struct RepetitionGuard {
    tail: String,
    starts_mid_line: bool,
    last_call: Option<ToolSignature>,
    identical_calls: usize,
}

#[derive(PartialEq, Eq)]
struct ToolSignature {
    name: String,
    canonical_args_hash: [u8; 32],
}

impl RepetitionGuard {
    /// Inspects the current tail after appending a UTF-8 streaming chunk.
    pub fn push_text(&mut self, chunk: &str) -> Option<Repetition> {
        if self.tail.capacity() == 0 && !chunk.is_empty() {
            self.tail.reserve_exact(TEXT_WINDOW_BYTES);
        }
        if chunk.len() >= TEXT_WINDOW_BYTES {
            let start = chunk.ceil_char_boundary(chunk.len() - TEXT_WINDOW_BYTES);
            self.starts_mid_line = if start == 0 {
                self.tail
                    .as_bytes()
                    .last()
                    .map_or(self.starts_mid_line, |byte| *byte != b'\n')
            } else {
                chunk.as_bytes()[start - 1] != b'\n'
            };
            self.tail.clear();
            self.tail.push_str(&chunk[start..]);
        } else {
            let excess = (self.tail.len() + chunk.len()).saturating_sub(TEXT_WINDOW_BYTES);
            if excess != 0 {
                let cut = self.tail.ceil_char_boundary(excess);
                self.starts_mid_line = self.tail.as_bytes()[cut - 1] != b'\n';
                self.tail.drain(..cut);
            }
            self.tail.push_str(chunk);
        }
        detect_tail(&self.tail, self.starts_mid_line).map(|found| found.kind)
    }

    /// Counts consecutive calls with the same name and JSON arguments. Object
    /// key order is ignored, including in objects nested inside arrays.
    pub fn observe_tool_call(&mut self, name: &str, args: &Value) -> Option<Repetition> {
        let mut canonical = args.clone();
        canonical.sort_all_objects();
        let call = ToolSignature {
            name: name.to_owned(),
            canonical_args_hash: Sha256::digest(canonical.to_string().as_bytes()).into(),
        };
        if self.last_call.as_ref() == Some(&call) {
            self.identical_calls = (self.identical_calls + 1).min(IDENTICAL_TOOL_CALL_LIMIT);
        } else {
            self.last_call = Some(call);
            self.identical_calls = 1;
        }
        (self.identical_calls >= IDENTICAL_TOOL_CALL_LIMIT).then_some(Repetition::ToolCall)
    }
}

struct TextLoop<'a> {
    kind: Repetition,
    tail_start: usize,
    block: &'a str,
}

/// Drops the entire detected run, including copies preceding the detection
/// window. Bytes before the repetition are preserved for restart continuation.
pub fn strip_trailing_repetition(text: &str) -> String {
    let offset = text.ceil_char_boundary(text.len().saturating_sub(TEXT_WINDOW_BYTES));
    let starts_mid_line = offset != 0 && text.as_bytes()[offset - 1] != b'\n';
    let Some(found) = detect_tail(&text[offset..], starts_mid_line) else {
        return text.to_owned();
    };
    let mut start = offset + found.tail_start;
    match found.kind {
        Repetition::LineBlock => {
            let template = found.block.split_inclusive('\n').rev();
            let mut before = text[..start].split_inclusive('\n').rev();
            while let Some(bytes) = matching_lines(template.clone(), &mut before) {
                start -= bytes;
            }
        }
        Repetition::TailPhrase => {
            while text[..start].ends_with(found.block) {
                start -= found.block.len();
            }
            // A streaming chunk can finish partway through its last copy.
            // Recover the first partial block only when it starts at a text
            // boundary so unrelated prose is not shortened by a matching suffix.
            let prefix = &text[..start];
            let matching_bytes = prefix
                .bytes()
                .rev()
                .zip(found.block.bytes().rev())
                .take_while(|(a, b)| a == b)
                .count();
            let partial_start = prefix.ceil_char_boundary(start - matching_bytes);
            if partial_start == 0
                || prefix[..partial_start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
            {
                start = partial_start;
            }
        }
        Repetition::ToolCall => unreachable!("text detection only returns text loops"),
    }
    text[..start].to_owned()
}

fn detect_tail(text: &str, starts_mid_line: bool) -> Option<TextLoop<'_>> {
    let text_without_trailing_space = text.trim_end();
    if text_without_trailing_space.len() < MIN_BLOCK_CONTENT_BYTES * REPEATED_BLOCK_COUNT
        || !text_without_trailing_space
            .chars()
            .any(char::is_alphanumeric)
    {
        return None;
    }
    let first_line = if starts_mid_line {
        text_without_trailing_space
            .find('\n')
            .map_or(text.len(), |i| i + 1)
    } else {
        0
    };
    if let Some(lines) = text_without_trailing_space.get(first_line..)
        && let Some(mut found) = repeated_lines(lines)
    {
        found.tail_start += first_line;
        return Some(found);
    }
    let found = repeated_phrase(text);
    if found.is_some() || text_without_trailing_space.len() == text.len() {
        return found;
    }
    repeated_phrase(text_without_trailing_space)
}

fn non_whitespace_bytes(text: &str) -> usize {
    text.split_whitespace().map(str::len).sum()
}

fn has_block_content(block: &str) -> bool {
    if non_whitespace_bytes(block) < MIN_BLOCK_CONTENT_BYTES
        || !block.chars().any(char::is_alphanumeric)
    {
        return false;
    }
    let bytes = block.as_bytes();
    let len = bytes.len();
    for period in 1..len {
        if len.is_multiple_of(period)
            && block.is_char_boundary(period)
            && bytes[..len - period] == bytes[period..]
        {
            return non_whitespace_bytes(&block[..period]) >= MIN_BLOCK_CONTENT_BYTES;
        }
    }
    true
}

/// Consumes one block from the reversed lines, allowing whitespace changes.
/// Returns the original byte extent including line endings for exact slicing.
fn matching_lines<'a>(
    template: impl Iterator<Item = &'a str>,
    previous: &mut impl Iterator<Item = &'a str>,
) -> Option<usize> {
    let mut content_bytes = 0;
    for expected in template {
        let actual = previous.next()?;
        if !expected.split_whitespace().eq(actual.split_whitespace()) {
            return None;
        }
        content_bytes += actual.len();
    }
    Some(content_bytes)
}

fn repeated_lines(text: &str) -> Option<TextLoop<'_>> {
    // Clone iterator cursors, never a line table per streaming chunk.
    let lines = text.split_inclusive('\n').rev();
    let max_lines = lines.clone().count() / REPEATED_BLOCK_COUNT;
    let mut block_bytes = 0;
    let mut template = lines.clone();
    for block_lines in 1..=max_lines {
        block_bytes += template.next()?.len();
        let mut previous = template.clone();
        let mut bytes = block_bytes;
        let mut matching = 1;
        while let Some(len) = matching_lines(lines.clone().take(block_lines), &mut previous) {
            matching += 1;
            bytes += len;
        }
        let block = &text[text.len() - block_bytes..];
        if matching >= REPEATED_BLOCK_COUNT && has_block_content(block) {
            return Some(TextLoop {
                kind: Repetition::LineBlock,
                tail_start: text.len() - bytes,
                block,
            });
        }
    }
    None
}

fn repeated_phrase(text: &str) -> Option<TextLoop<'_>> {
    let end = text.len();
    let max_short_size = (MIN_BLOCK_CONTENT_BYTES - 1).min(end / REPEATED_BLOCK_COUNT);
    for size in 1..=max_short_size {
        let start = end - size;
        let Some(block) = text.get(start..) else {
            continue;
        };
        if !block.chars().any(char::is_alphanumeric) {
            continue;
        }
        let mut rest = &text[..start];
        let mut copies = 1;
        while rest.ends_with(block) {
            rest = &rest[..rest.len() - size];
            copies += 1;
        }
        if copies * size >= SHORT_UNIT_RUN_BYTES {
            return Some(TextLoop {
                kind: Repetition::TailPhrase,
                tail_start: rest.len(),
                block,
            });
        }
    }
    for size in MIN_BLOCK_CONTENT_BYTES..=end / REPEATED_BLOCK_COUNT {
        let start = end - size;
        let Some(block) = text.get(start..) else {
            continue;
        };
        let mut rest = &text[..start];
        let mut copies = 1;
        while rest.ends_with(block) {
            rest = &rest[..rest.len() - size];
            copies += 1;
        }
        if copies >= REPEATED_BLOCK_COUNT && has_block_content(block) {
            return Some(TextLoop {
                kind: Repetition::TailPhrase,
                tail_start: rest.len(),
                block,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ignores_non_repeating_single_line() {
        let text = "The first step loads the settings and the next one checks the output.";
        assert!(detect_tail(text, false).is_none());
    }

    #[test]
    fn preserves_phrase_bytes_before_and_after_whitespace_fallback() {
        let prefix = "開始: ";
        let phrase = "try the same route again";
        for (block, suffix) in [
            (phrase, ""),
            (phrase, " \t"),
            (phrase, "\u{2003}"),
            ("try the same route again ", ""),
        ] {
            let text = format!("{prefix}{}{suffix}", block.repeat(REPEATED_BLOCK_COUNT));
            let found = detect_tail(&text, false).unwrap();
            assert_eq!(found.kind, Repetition::TailPhrase);
            assert_eq!(found.tail_start, prefix.len());
            assert_eq!(found.block, block);
        }
    }

    #[test]
    fn leaves_normal_code_and_prose_intact() {
        let code = "fn main() {\n    let x = 3;\n    for n in 0..x {\n        println!(\"{n}\");\n    }\n}\n";
        let prose =
            "We tried the first route. We tried the second route. We tried again. It worked.";
        let braces = "}\n".repeat(TEXT_WINDOW_BYTES);
        let zero_hash = format!("bytes32 constant ZERO = 0x{}", "0".repeat(64));
        let base64_pad = format!("data:image/png;base64,{}", "A".repeat(60));
        let alternating_hex = format!("0x{}", "01".repeat(32));
        for input in [
            code,
            prose,
            &braces,
            &zero_hash,
            &base64_pad,
            &alternating_hex,
            "\n    \n",
        ] {
            assert_eq!(RepetitionGuard::default().push_text(input), None);
            assert_eq!(strip_trailing_repetition(input), input);
        }
    }

    #[test]
    fn catches_short_unit_floods_without_flagging_hashes_or_base64() {
        let the_flood = format!("prefix: {}", "the ".repeat(300));
        assert_eq!(
            RepetitionGuard::default().push_text(&the_flood),
            Some(Repetition::TailPhrase)
        );
        assert_eq!(strip_trailing_repetition(&the_flood), "prefix: ");

        let ha_flood = format!("laugh: {}", "ha ".repeat(200));
        assert_eq!(
            RepetitionGuard::default().push_text(&ha_flood),
            Some(Repetition::TailPhrase)
        );
        assert_eq!(strip_trailing_repetition(&ha_flood), "laugh: ");

        let zero_flood = format!("val={}", "0".repeat(2000));
        assert_eq!(
            RepetitionGuard::default().push_text(&zero_flood),
            Some(Repetition::TailPhrase)
        );
        assert_eq!(strip_trailing_repetition(&zero_flood), "val=");
    }

    #[test]
    fn detects_a_phrase_across_streaming_chunks_at_the_threshold() {
        let phrase = "try the same route again ";
        let mut guard = RepetitionGuard::default();
        for _ in 1..REPEATED_BLOCK_COUNT {
            assert_eq!(guard.push_text(phrase), None);
        }
        let (start, end) = phrase.split_at(phrase.len() / 2);
        // Finish the threshold number of complete copies across two chunks.
        assert_eq!(guard.push_text(start), None);
        assert_eq!(guard.push_text(end), Some(Repetition::TailPhrase));
    }

    #[test]
    fn handles_line_blocks_with_whitespace_variation_and_crlf() {
        let prefix = "Collected evidence:\r\n";
        let tail = concat!(
            "  retry  the route\r\nreport the status\r\n",
            "retry the route\r\n report the status\r\n",
            "\tretry the route\r\nreport\t the status\r\n",
            "retry\t the route\r\nreport the status  \r\n\r\n",
        );
        let text = format!("{prefix}{tail}");
        let mut guard = RepetitionGuard::default();
        assert_eq!(guard.push_text(&text), Some(Repetition::LineBlock));
        assert_eq!(strip_trailing_repetition(&text), prefix);
        let exact = "retry the same route\nreport the status\n".repeat(REPEATED_BLOCK_COUNT);
        assert_eq!(
            RepetitionGuard::default().push_text(&exact),
            Some(Repetition::LineBlock)
        );
    }

    #[test]
    fn line_loop_stripping_continues_before_the_detection_window() {
        let line = "retry the same route\r\n";
        let prefix = "Valid result.\r\n";
        let tail = line.repeat(TEXT_WINDOW_BYTES / line.len() + REPEATED_BLOCK_COUNT);
        assert_eq!(
            strip_trailing_repetition(&format!("{prefix}{tail}")),
            prefix
        );
    }

    #[test]
    fn strips_utf8_phrase_with_a_partial_final_copy_and_preserves_prefix() {
        let prefix = "準備完了。\n";
        let phrase = "🔁 同じ経路を再試行 ";
        let tail = phrase.repeat(TEXT_WINDOW_BYTES / phrase.len() + REPEATED_BLOCK_COUNT);
        let response = format!("{prefix}{tail}🔁 同");
        let mut guard = RepetitionGuard::default();
        assert_eq!(guard.push_text(&response), Some(Repetition::TailPhrase));
        assert!(guard.tail.len() <= TEXT_WINDOW_BYTES);
        assert_eq!(strip_trailing_repetition(&response), prefix);
        assert_eq!(
            strip_trailing_repetition(&format!("{prefix}{phrase}")),
            format!("{prefix}{phrase}")
        );
    }

    #[test]
    fn slides_past_multibyte_characters_without_retaining_the_entire_input() {
        let mut guard = RepetitionGuard::default();
        let prefix = "🚲".repeat(TEXT_WINDOW_BYTES / "🚲".len());
        guard.push_text(&prefix);
        guard.push_text("a");
        assert!(guard.tail.len() <= TEXT_WINDOW_BYTES);
        assert_eq!(guard.tail, format!("{}a", &prefix["🚲".len()..]));
        assert_eq!(
            guard.push_text(&format!(
                "\n{}",
                "retry the same route\n".repeat(REPEATED_BLOCK_COUNT)
            )),
            Some(Repetition::LineBlock)
        );
    }

    #[test]
    fn tool_call_signatures_normalize_nested_object_keys_and_reset_on_changes() {
        let a: Value = serde_json::from_str(r#"{"target":"map","args":[{"y":2,"x":1}]}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"args":[{"x":1,"y":2}],"target":"map"}"#).unwrap();
        let mut guard = RepetitionGuard::default();
        for i in 0..IDENTICAL_TOOL_CALL_LIMIT - 1 {
            assert_eq!(
                guard.observe_tool_call("find", if i % 2 == 0 { &a } else { &b }),
                None
            );
        }
        assert_eq!(
            guard.observe_tool_call("find", &b),
            Some(Repetition::ToolCall)
        );
        assert_eq!(
            guard.observe_tool_call("find", &a),
            Some(Repetition::ToolCall)
        );
        assert_eq!(guard.observe_tool_call("other", &a), None);
        assert_eq!(guard.observe_tool_call("find", &a), None);
        let changed = json!({"target": "map", "args": [{"x": 1, "y": 3}]});
        assert_eq!(guard.observe_tool_call("find", &changed), None);
        assert_eq!(guard.observe_tool_call("find", &a), None);
    }

    #[test]
    fn array_order_is_significant_in_tool_calls() {
        let mut guard = RepetitionGuard::default();
        let first = json!([1, 2]);
        let second = json!([2, 1]);
        for _ in 1..IDENTICAL_TOOL_CALL_LIMIT {
            assert_eq!(guard.observe_tool_call("find", &first), None);
        }
        assert_eq!(guard.observe_tool_call("find", &second), None);
    }
}
