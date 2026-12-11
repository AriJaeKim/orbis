//! Newest-usage tail scanner for Claude Code JSONL transcripts: the Rust port of
//! `usage-ledger/scripts/usage_compact_log.py::last_usage` (LF-only rows, c70b575).
//!
//! The scan reads only the last [`TAIL_BYTES`] of the file, backward in chunks, and stops
//! at the newest row that decides the answer, so the common case (the newest reply sits
//! at EOF) reads one chunk. Rules, all matching Python:
//! - rows end at LF only; a CRLF row keeps its CR (JSON whitespace), and a literal
//!   U+2028/U+2029 inside a JSON string never splits a row. Chunk edges are byte offsets
//!   that never split a row, a UTF-8 sequence or a CRLF pair, because rows are reassembled
//!   from raw bytes before they are decoded.
//! - when the tail starts mid-file, the byte before it tells a whole first row (it is LF)
//!   from a cut one, which is dropped.
//! - corrupt, partial or non-object rows are skipped, as are sidechain rows, rows that are
//!   not assistant messages and Claude Code's own `<synthetic>` placeholders.
//! - the newest remaining reply decides: tokens is input + cache_creation + cache_read when
//!   all three are whole numbers in `0..=MAX_TOKENS` and the sum stays in range, otherwise
//!   unknown. An older reply's usage is never used instead.
//!
//! Python's `json.loads` accepts a few tokens serde_json rejects (NaN, Infinity, numbers
//! out of f64 range, lone surrogate escapes). A row that fails the strict parse is retried
//! once with those tokens neutralised; see [`lenient_row`]. Known divergence: serde_json
//! stops at 128 levels of nesting, Python near 1000, so a row nested deeper than 128 is
//! skipped here and parsed there.
#![forbid(unsafe_code)]

use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

/// Bytes of the transcript's end that are scanned (Python `TAIL`).
pub const TAIL_BYTES: u64 = 512 * 1024;
/// The largest whole number every JSON reader holds exactly; a larger count is unknown.
pub const MAX_TOKENS: u64 = (1 << 53) - 1;
/// Claude Code's model name on messages it writes itself (errors, interrupts).
pub const SYNTHETIC_MODEL: &str = "<synthetic>";
/// The usage fields summed into tokens, the statusline's formula.
pub const USAGE_FIELDS: [&str; 3] = [
    "input_tokens",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
];
/// Default backward read size.
pub const DEFAULT_CHUNK_BYTES: usize = 64 * 1024;
/// CPython's default `sys.int_max_str_digits`: `json.loads` rejects a longer integer.
const PY_INT_MAX_STR_DIGITS: usize = 4300;
/// Digits of `u64::MAX`; a longer integer token cannot be a valid count.
const U64_MAX_DIGITS: usize = 20;

/// `(tokens, model)` from Python: both `None` when no main-thread reply is in the tail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LastUsage {
    pub tokens: Option<u64>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanOptions {
    /// Bytes of the file's end that are scanned.
    pub tail_bytes: u64,
    /// Bytes read per backward step; 0 is treated as 1.
    pub chunk_bytes: usize,
}
impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            tail_bytes: TAIL_BYTES,
            chunk_bytes: DEFAULT_CHUNK_BYTES,
        }
    }
}

/// Python `last_usage(path)`: never fails; an unreadable file is "no reply".
pub fn last_usage(path: &Path) -> LastUsage {
    last_usage_with(path, ScanOptions::default())
}

pub fn last_usage_with(path: &Path, options: ScanOptions) -> LastUsage {
    File::open(path)
        .and_then(|mut file| scan(&mut file, options))
        .unwrap_or_default()
}

/// Scan any seekable byte source with the same rules.
pub fn scan<R: Read + Seek>(reader: &mut R, options: ScanOptions) -> io::Result<LastUsage> {
    let size = reader.seek(SeekFrom::End(0))?;
    let start = size.saturating_sub(options.tail_bytes);
    let chunk = options.chunk_bytes.max(1) as u64;
    let mut buf = Vec::new();
    // Bytes from the earliest LF seen so far back to the row's still-unknown start.
    let mut pending: Vec<u8> = Vec::new();
    let mut pos = size;
    while pos > start {
        let lo = pos.saturating_sub(chunk).max(start);
        buf.resize((pos - lo) as usize, 0);
        reader.seek(SeekFrom::Start(lo))?;
        reader.read_exact(&mut buf)?;
        pos = lo;
        let Some(first_lf) = memchr_lf(&buf) else {
            buf.extend_from_slice(&pending); // no row edge here: the row keeps growing left
            std::mem::swap(&mut pending, &mut buf);
            continue;
        };
        let last_lf = memrchr_lf(&buf).unwrap_or(first_lf);
        // The row that straddles this chunk's right edge.
        let mut spanning = buf[last_lf + 1..].to_vec();
        spanning.extend_from_slice(&pending);
        if let Some(found) = decide(&spanning) {
            return Ok(found);
        }
        // Whole rows inside the chunk, newest first.
        let mut end = last_lf;
        while end > first_lf {
            let lf = memrchr_lf(&buf[..end]).unwrap_or(first_lf);
            if let Some(found) = decide(&buf[lf + 1..end]) {
                return Ok(found);
            }
            end = lf;
        }
        pending.clear();
        pending.extend_from_slice(&buf[..first_lf]);
    }
    // `pending` is the tail's first row: whole at offset 0 or after an LF, else cut.
    let whole = size > 0 && (start == 0 || byte_at(reader, start - 1)? == b'\n');
    Ok(whole
        .then(|| decide(&pending))
        .flatten()
        .unwrap_or_default())
}

fn byte_at<R: Read + Seek>(reader: &mut R, offset: u64) -> io::Result<u8> {
    let mut b = [0u8; 1];
    reader.seek(SeekFrom::Start(offset))?;
    reader.read_exact(&mut b)?;
    Ok(b[0])
}

fn memchr_lf(bytes: &[u8]) -> Option<usize> {
    bytes.iter().position(|&b| b == b'\n')
}
fn memrchr_lf(bytes: &[u8]) -> Option<usize> {
    bytes.iter().rposition(|&b| b == b'\n')
}

/// One row's verdict: `Some` ends the scan, `None` moves to the next older row.
pub fn decide(row: &[u8]) -> Option<LastUsage> {
    if !may_name_assistant(row) {
        return None;
    }
    let value = parse_row(row)?;
    let obj = value.as_object()?;
    let msg = obj.get("message")?.as_object()?;
    if obj.get("isSidechain") == Some(&Value::Bool(true)) {
        return None;
    }
    let assistant = |v: Option<&Value>| v.and_then(Value::as_str) == Some("assistant");
    if !assistant(obj.get("type")) && !assistant(msg.get("role")) {
        return None;
    }
    let model = msg.get("model").and_then(Value::as_str);
    if model == Some(SYNTHETIC_MODEL) {
        return None; // a client-written placeholder; the real reply is older
    }
    let model = model.map(str::to_owned);
    let Some(usage) = msg.get("usage").and_then(Value::as_object) else {
        return Some(LastUsage {
            tokens: None,
            model,
        }); // the newest reply has no usage: unknown, never an older reply's
    };
    let mut total = 0u64;
    for key in USAGE_FIELDS {
        match usage.get(key).and_then(count) {
            Some(n) => total += n, // each <= 2^53 - 1, so three never overflow u64
            None => {
                return Some(LastUsage {
                    tokens: None,
                    model,
                });
            }
        }
    }
    Some(LastUsage {
        tokens: (total <= MAX_TOKENS).then_some(total),
        model,
    })
}

/// Only a row holding the string "assistant" can decide. In JSON only a `\uXXXX` escape
/// can spell an ASCII letter, so such a row holds either the literal bytes or `\u`;
/// a row with neither is skipped unparsed (exact, not a heuristic). Invalid UTF-8 never
/// swallows an ASCII byte when it is replaced, so the raw bytes answer for the decoded row.
fn may_name_assistant(row: &[u8]) -> bool {
    const WORD: &[u8] = b"assistant";
    row.iter().enumerate().any(|(i, &b)| match b {
        b'a' => row[i..].starts_with(WORD),
        b'\\' => row.get(i + 1) == Some(&b'u'),
        _ => false,
    })
}

/// A Python `int` (not bool, not float) in `0..=MAX_TOKENS`.
fn count(v: &Value) -> Option<u64> {
    let n = v.as_number()?;
    // serde_json keeps an integer token as u64/i64 and any `.`/`e` token as f64, which is
    // Python's int/float split; `-0` is the only negative integer that is in range.
    let n = n
        .as_u64()
        .or_else(|| (n.as_i64() == Some(0)).then_some(0))?;
    (n <= MAX_TOKENS).then_some(n)
}

/// Python `json.loads(line.decode('utf-8', 'replace'))`, or `None` where it raises.
fn parse_row(row: &[u8]) -> Option<Value> {
    let lossy;
    let text: &[u8] = match std::str::from_utf8(row) {
        Ok(_) => row,
        Err(_) => {
            lossy = String::from_utf8_lossy(row).into_owned();
            lossy.as_bytes()
        }
    };
    if !text.iter().any(|b| !b.is_ascii_whitespace()) {
        return None;
    }
    // With serde_json's `arbitrary_precision` (on in this workspace) an integer over
    // Python's digit limit parses, so such a row must take the token-aware path first.
    if longest_digit_run(text) > PY_INT_MAX_STR_DIGITS {
        return serde_json::from_slice(&lenient_row(text)?).ok();
    }
    match serde_json::from_slice(text) {
        Ok(v) => Some(v),
        Err(_) => serde_json::from_slice(&lenient_row(text)?).ok(),
    }
}

fn longest_digit_run(text: &[u8]) -> usize {
    text.split(|b| !b.is_ascii_digit())
        .map(<[u8]>::len)
        .max()
        .unwrap_or(0)
}

/// Rewrite the tokens Python accepts and serde_json rejects into ones serde_json accepts
/// without changing any verdict: `NaN`, `Infinity`, `-Infinity` and every float token
/// become `null` (a float, like null, is never an object, a string, `true` or a count),
/// an integer longer than `u64::MAX` becomes `null` (it could only be an invalid count),
/// and a lone surrogate escape becomes `�` (same length). Bytes that are not a
/// well-formed token stay as they are, so a row Python rejects still fails to parse.
/// `None` when Python itself raises: an integer over its 4300-digit limit.
fn lenient_row(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let b = text[i];
        if b == b'"' {
            i = copy_string(text, i, &mut out);
            continue;
        }
        let rest = &text[i..];
        let constant = [&b"-Infinity"[..], b"Infinity", b"NaN"]
            .into_iter()
            .find(|c| rest.starts_with(c));
        if let Some(c) = constant {
            out.extend_from_slice(b"null");
            i += c.len();
            continue;
        }
        if (b == b'-' || b.is_ascii_digit())
            && let Some((len, digits, float)) = number_token(rest)
        {
            if digits > PY_INT_MAX_STR_DIGITS && !float {
                return None;
            }
            if float || digits > U64_MAX_DIGITS {
                out.extend_from_slice(b"null");
            } else {
                out.extend_from_slice(&rest[..len]);
            }
            i += len;
            continue;
        }
        out.push(b);
        i += 1;
    }
    Some(out)
}

/// Copy a string token starting at the opening quote; returns the index after it.
fn copy_string(text: &[u8], open: usize, out: &mut Vec<u8>) -> usize {
    out.push(b'"');
    let mut i = open + 1;
    while i < text.len() {
        match text[i] {
            b'"' => {
                out.push(b'"');
                return i + 1;
            }
            b'\\' if text.get(i + 1) == Some(&b'u') => {
                let Some(unit) = hex4(text.get(i + 2..i + 6)) else {
                    out.extend_from_slice(&text[i..(i + 2).min(text.len())]);
                    i += 2;
                    continue;
                };
                let high = (0xD800..0xDC00).contains(&unit);
                let paired = high
                    && text.get(i + 6..i + 8) == Some(&b"\\u"[..])
                    && hex4(text.get(i + 8..i + 12)).is_some_and(|u| (0xDC00..0xE000).contains(&u));
                if paired {
                    out.extend_from_slice(&text[i..i + 12]);
                    i += 12;
                } else if (0xD800..0xE000).contains(&unit) {
                    out.extend_from_slice(b"\\ufffd");
                    i += 6;
                } else {
                    out.extend_from_slice(&text[i..i + 6]);
                    i += 6;
                }
            }
            b'\\' => {
                out.extend_from_slice(&text[i..(i + 2).min(text.len())]);
                i += 2;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    text.len()
}

fn hex4(bytes: Option<&[u8]>) -> Option<u32> {
    let s = std::str::from_utf8(bytes?).ok()?;
    if s.len() != 4 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

/// A JSON number at the start of `s` (Python's `-?(0|[1-9]\d*)(\.\d+)?([eE][-+]?\d+)?`):
/// `(token length, integer digits, has fraction or exponent)`.
fn number_token(s: &[u8]) -> Option<(usize, usize, bool)> {
    let digits_at = |from: usize| s[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut i = usize::from(s.first() == Some(&b'-'));
    let int_digits = match s.get(i) {
        Some(b'0') => 1,
        Some(b'1'..=b'9') => digits_at(i),
        _ => return None,
    };
    i += int_digits;
    let mut float = false;
    if s.get(i) == Some(&b'.') && digits_at(i + 1) > 0 {
        i += 1 + digits_at(i + 1);
        float = true;
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(s.get(i + 1), Some(b'+' | b'-')));
        let exp = digits_at(i + 1 + sign);
        if exp > 0 {
            i += 1 + sign + exp;
            float = true;
        }
    }
    Some((i, int_digits, float))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn reply(model: &str, usage: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","model":"{model}","usage":{usage}}}}}"#
        )
    }
    fn usage(a: u64, b: u64, c: u64) -> String {
        format!(
            r#"{{"input_tokens":{a},"cache_creation_input_tokens":{b},"cache_read_input_tokens":{c},"output_tokens":9}}"#
        )
    }
    fn found(tokens: Option<u64>, model: &str) -> LastUsage {
        LastUsage {
            tokens,
            model: Some(model.into()),
        }
    }
    fn scan_bytes(bytes: &[u8], tail: u64, chunk: usize) -> LastUsage {
        scan(
            &mut Cursor::new(bytes),
            ScanOptions {
                tail_bytes: tail,
                chunk_bytes: chunk,
            },
        )
        .unwrap()
    }
    /// Every chunk size from 1 byte to past the file, so chunk edges land on every byte,
    /// including inside UTF-8 sequences and between CR and LF.
    fn every_chunk(bytes: &[u8], tail: u64) -> LastUsage {
        let first = scan_bytes(bytes, tail, 1);
        for chunk in 2..=bytes.len() + 2 {
            assert_eq!(scan_bytes(bytes, tail, chunk), first, "chunk {chunk}");
        }
        first
    }

    #[test]
    fn empty_and_blank_inputs_find_nothing() {
        for bytes in [&b""[..], b"\n", b"\r\n\r\n", b"   ", b"\n\n\n"] {
            assert_eq!(every_chunk(bytes, TAIL_BYTES), LastUsage::default());
        }
    }

    #[test]
    fn newest_valid_reply_wins_across_lf_and_crlf() {
        let old = reply("m-old", &usage(1, 1, 1));
        let new = reply("m-new", &usage(100, 20, 3));
        for sep in ["\n", "\r\n"] {
            for trailer in ["", sep] {
                let file = format!("{old}{sep}{new}{trailer}");
                assert_eq!(
                    every_chunk(file.as_bytes(), TAIL_BYTES),
                    found(Some(123), "m-new")
                );
            }
        }
    }

    #[test]
    fn multibyte_utf8_and_line_separators_never_split_a_row() {
        // U+2028/U+2029/U+0085 are literal inside the JSON string: Python's old
        // splitlines() cut the row there and fell back to the older reply.
        let new = format!(
            r#"{{"type":"assistant","note":"Straße ✓ 🎵 {}{}{}","message":{{"model":"m-ü","usage":{}}}}}"#,
            '\u{2028}',
            '\u{2029}',
            '\u{85}',
            usage(5, 6, 7)
        );
        let file = format!("{}\r\n{new}\r\n", reply("m-old", &usage(1, 0, 0)));
        assert_eq!(
            every_chunk(file.as_bytes(), TAIL_BYTES),
            found(Some(18), "m-ü")
        );
    }

    #[test]
    fn newest_reply_missing_or_bad_usage_is_unknown_not_older() {
        let old = reply("m-old", &usage(1, 2, 3));
        let cases = [
            (
                r#"{"type":"assistant","message":{"model":"m"}}"#.to_string(),
                Some("m"),
            ),
            (
                r#"{"type":"assistant","message":{"model":7,"usage":null}}"#.into(),
                None,
            ),
            (
                reply("m", r#"{"input_tokens":1,"cache_read_input_tokens":2}"#),
                Some("m"),
            ),
            (
                reply("m", &usage(1, 2, 3).replace(":2,", ":null,")),
                Some("m"),
            ),
            (
                reply("m", &usage(1, 2, 3).replace(":2,", ":true,")),
                Some("m"),
            ),
            (
                reply("m", &usage(1, 2, 3).replace(":2,", ":2.0,")),
                Some("m"),
            ),
            (
                reply("m", &usage(1, 2, 3).replace(":2,", ":-1,")),
                Some("m"),
            ),
            (
                reply("m", &usage(1, 2, 3).replace(":2,", ":\"2\",")),
                Some("m"),
            ),
            (reply("m", &usage(1, MAX_TOKENS + 1, 0)), Some("m")),
            (reply("m", &usage(MAX_TOKENS, 1, 0)), Some("m")), // sum out of range
            (
                reply("m", &usage(1, 2, 3).replace(":2,", ":1e400,")),
                Some("m"),
            ),
            (
                reply("m", &usage(1, 2, 3).replace(":2,", ":NaN,")),
                Some("m"),
            ),
            (
                reply(
                    "m",
                    &usage(1, 2, 3).replace(":2,", &format!(":{},", "9".repeat(400))),
                ),
                Some("m"),
            ),
        ];
        for (new, model) in cases {
            let file = format!("{old}\n{new}\n");
            assert_eq!(
                every_chunk(file.as_bytes(), TAIL_BYTES),
                LastUsage {
                    tokens: None,
                    model: model.map(Into::into)
                },
                "{new}"
            );
        }
    }

    #[test]
    fn in_range_edges_count() {
        let zero = reply(
            "m",
            &usage(0, 0, 0).replace(r#""input_tokens":0"#, r#""input_tokens":-0"#),
        );
        assert_eq!(decide(zero.as_bytes()), Some(found(Some(0), "m")));
        let max = reply("m", &usage(MAX_TOKENS - 2, 1, 1));
        assert_eq!(decide(max.as_bytes()), Some(found(Some(MAX_TOKENS), "m")));
        // Python keeps the last of duplicate keys.
        let dup = reply(
            "m",
            r#"{"input_tokens":"x","input_tokens":4,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}"#,
        );
        assert_eq!(decide(dup.as_bytes()), Some(found(Some(4), "m")));
    }

    #[test]
    fn malformed_skipped_and_ineligible_rows_fall_through() {
        let good = reply("m-good", &usage(10, 0, 0));
        let rows = [
            good.as_str(),
            r#"{"type":"assistant","message":{"model":"m","usage":"#, // truncated
            "not json at all",
            "[1,2,3]",
            "\u{feff}{}",
            r#"{"type":"assistant","message":"text"}"#,
            r#"{"type":"user","message":{"role":"user","usage":{}}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"model":"side"}}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>","usage":{"input_tokens":0}}}"#,
            "{\"bad\":\"\u{1}\"}", // raw control char in a string
            r#"{"n":01}"#,
            r#"{"n":1.}"#,
            r#"{"s":"\x"}"#,
        ];
        let mut file = rows.join("\n");
        file.push_str("\n{\"type\":\"assistant\",\"message\":{\"model\":\"partial"); // being written
        assert_eq!(
            every_chunk(file.as_bytes(), TAIL_BYTES),
            found(Some(10), "m-good")
        );
    }

    #[test]
    fn role_alone_or_type_alone_marks_a_reply() {
        let by_role = r#"{"type":"x","message":{"role":"assistant","model":"r","usage":{"input_tokens":1,"cache_creation_input_tokens":1,"cache_read_input_tokens":1}}}"#;
        assert_eq!(decide(by_role.as_bytes()), Some(found(Some(3), "r")));
        let by_type = r#"{"type":"assistant","isSidechain":false,"message":{"model":"t"}}"#;
        assert_eq!(decide(by_type.as_bytes()), Some(found(None, "t")));
        // Escaped spellings still count; the unparsed fast skip must not miss them.
        let escaped = r#"{"type":"assistant","message":{"model":"e"}}"#;
        assert_eq!(decide(escaped.as_bytes()), Some(found(None, "e")));
        assert!(!may_name_assistant(
            br#"{"type":"user","c":"line\nassistan t \\ x"}"#
        ));
        assert!(may_name_assistant(br#"{"c":"\\u"}"#)); // false positive: just parsed
    }

    #[test]
    fn python_only_tokens_parse_leniently() {
        // NaN elsewhere in the row and a lone surrogate do not hide the reply.
        let row = format!(
            r#"{{"type":"assistant","score":NaN,"x":-Infinity,"y":1e999,"z":"\ud800 \udc00 🎵","message":{{"model":"m","usage":{}}}}}"#,
            usage(1, 1, 1)
        );
        assert_eq!(decide(row.as_bytes()), Some(found(Some(3), "m")));
        let lone = r#"{"type":"assistant","message":{"model":"a\udfffb"}}"#;
        assert_eq!(decide(lone.as_bytes()), Some(found(None, "a\u{fffd}b")));
        // Over CPython's 4300-digit int limit, json.loads raises: the row is skipped.
        let huge = format!(
            r#"{{"type":"assistant","n":{},"message":{{"model":"m"}}}}"#,
            "1".repeat(4301)
        );
        assert_eq!(decide(huge.as_bytes()), None);
        let ok = huge.replace(&"1".repeat(4301), &"1".repeat(4300));
        assert_eq!(decide(ok.as_bytes()), Some(found(None, "m")));
    }

    #[test]
    fn invalid_utf8_is_replaced_like_python() {
        let mut row = br#"{"type":"assistant","message":{"model":"a"#.to_vec();
        row.extend_from_slice(&[0xff, 0xc3]);
        row.extend_from_slice(br#"b","usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3}}}"#);
        assert_eq!(decide(&row), Some(found(Some(6), "a\u{fffd}\u{fffd}b")));
    }

    #[test]
    fn tail_window_cut_and_aligned_first_rows() {
        let old = reply("m-old", &usage(1, 0, 0));
        let user = r#"{"type":"user","message":{"role":"user","content":"hi"}}"#;
        // The tail starts exactly on a row boundary: the first row is whole and counts.
        let file = format!("{user}\n{old}\n{user}\n");
        let tail = (old.len() + 1 + user.len() + 1) as u64;
        assert_eq!(every_chunk(file.as_bytes(), tail), found(Some(1), "m-old"));
        // One byte shorter: the reply's row is cut, so it is dropped, never misparsed.
        assert_eq!(every_chunk(file.as_bytes(), tail - 1), LastUsage::default());
        // A cut whose suffix is still valid JSON is dropped too.
        let padded = format!("    {old}");
        let file = format!("{padded}\n{user}\n");
        let tail = (old.len() + 1 + user.len() + 1) as u64; // starts after the padding
        assert_eq!(every_chunk(file.as_bytes(), tail), LastUsage::default());
        // The whole file inside the tail: no byte-before check.
        let file = format!("{old}\n{user}");
        assert_eq!(
            every_chunk(file.as_bytes(), file.len() as u64),
            found(Some(1), "m-old")
        );
    }

    #[test]
    fn rows_longer_than_many_chunks() {
        let big = reply("m-big", &usage(7, 8, 9)).replace(
            r#""role""#,
            &format!(r#""pad":"{}","role""#, "é".repeat(5000)),
        );
        let file = format!("{big}\r\n{}\r\n", r#"{"type":"user","message":{}}"#);
        for chunk in [1, 3, 7, 64, 1000, 4096] {
            assert_eq!(
                scan_bytes(file.as_bytes(), TAIL_BYTES, chunk),
                found(Some(24), "m-big")
            );
        }
    }

    #[test]
    fn early_exit_reads_only_the_end() {
        struct Counting<'a>(Cursor<&'a [u8]>, u64);
        impl Read for Counting<'_> {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let n = self.0.read(b)?;
                self.1 += n as u64;
                Ok(n)
            }
        }
        impl Seek for Counting<'_> {
            fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
                self.0.seek(p)
            }
        }
        let user = r#"{"type":"user","message":{"role":"user","content":"padding padding"}}"#;
        let mut file = format!("{user}\n").repeat(20_000);
        file.push_str(&reply("m", &usage(1, 2, 3)));
        file.push('\n');
        let mut reader = Counting(Cursor::new(file.as_bytes()), 0);
        let opts = ScanOptions {
            tail_bytes: TAIL_BYTES,
            chunk_bytes: 4096,
        };
        assert_eq!(scan(&mut reader, opts).unwrap(), found(Some(6), "m"));
        assert_eq!(reader.1, 4096);
    }

    #[test]
    fn missing_file_is_no_reply() {
        assert_eq!(
            last_usage(Path::new("this/does/not/exist.jsonl")),
            LastUsage::default()
        );
    }

    #[test]
    fn number_token_matches_python_grammar() {
        assert_eq!(number_token(b"0"), Some((1, 1, false)));
        assert_eq!(number_token(b"-12.5e+3,"), Some((8, 2, true)));
        assert_eq!(number_token(b"01"), Some((1, 1, false))); // "1" is left to fail
        assert_eq!(number_token(b"1."), Some((1, 1, false)));
        assert_eq!(number_token(b"1e"), Some((1, 1, false)));
        assert_eq!(number_token(b"-"), None);
        assert_eq!(number_token(b"-x"), None);
    }
}
