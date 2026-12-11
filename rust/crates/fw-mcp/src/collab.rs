//! Read-only parser for one agent-collab Markdown channel.
//!
//! A faithful port of the reader side of `agent-collab/scripts/collab.py` (`decode_lines`,
//! `parse_lines`, `make_section`, `split_rest`, `Section.body_text` / `visible_text`) and of
//! `collab_store.entry_anchor`. It never writes: posting stays with the Python server.
//!
//! Rotated channels (a rotation marker in the preamble, a `<name>.rotation.json` journal or a
//! `<stem>.rotated` archive folder beside the channel) are not read: their absolute indexes
//! depend on verified archives, so this reader answers a rotation hold instead of guessing.

use crate::sources::{read_bytes, SourceState};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::OnceLock;

/// Bytes of channel this reader will load (collab_mcp.MAX_CHANNEL).
pub const MAX_CHANNEL_BYTES: usize = 64 << 20;
/// Channel marker line (`collab.CHANNEL_MARK`).
pub const CHANNEL_MARK: &str = "<!-- agent-collab channel";
/// Delivery-receipt footer prefixes (collab.RECEIPT_PREFIX / BINDING_PREFIX).
pub const RECEIPT_PREFIX: &str = "<!-- collab-delivery: ";
pub const BINDING_PREFIX: &str = "<!-- collab-delivery-entry: ";
/// The preamble marker `collab.py rotate` leaves in a rotated channel.
pub const ROTATION_MARK: &str = "<!-- agent-collab rotation:";
pub const ROTATION_JOURNAL_SUFFIX: &str = ".rotation.json";
pub const ROTATION_DIR_SUFFIX: &str = ".rotated";
/// Entry types (collab.TYPES).
pub const TYPES: [&str; 9] = [
    "STATUS", "READY", "QUESTION", "ANSWER", "FINDING", "RESPONSE", "HANDOFF", "SIGN-OFF", "NOTE",
];

const ROTATION_HOLD_MESSAGE: &str =
    "this channel has been rotated (marker, journal or archive folder \
found); fw-mcp does not read rotated history, use the collab server for it";

/// Python `str.isspace()` for one character (Unicode White_Space plus U+001C..U+001F).
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python `str.strip()`.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

/// Python `str.rstrip()`.
pub fn py_rstrip(s: &str) -> &str {
    s.trim_end_matches(is_py_space)
}

/// Number of Unicode scalar values (Python `len()` of a str).
pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Python `s[:n]` on a str, and whether anything was cut.
pub fn take_chars(s: &str, n: usize) -> (&str, bool) {
    match s.char_indices().nth(n) {
        Some((byte, _)) => (&s[..byte], true),
        None => (s, false),
    }
}

/// Python `str.splitlines()` separators.
fn is_py_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{0b}'
            | '\u{0c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Python `str.splitlines()` (a `\r\n` pair is one break; no trailing empty line).
pub fn py_splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut iter = text.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if is_py_line_break(c) {
            out.push(&text[start..i]);
            let mut next = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(j, '\n')) = iter.peek() {
                    iter.next();
                    next = j + 1;
                }
            }
            start = next;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\A### \[(?P<agent>[^\]\n]{1,60})\] (?P<when>[^·|\n]+?) (?:·|\|) (?P<rest>[^\n]+)\z",
        )
        .expect("header regex")
    })
}

fn log_heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\A##\s+Log\s*\z").expect("log heading regex"))
}

fn summary_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r" (?:—|--) ").expect("summary regex"))
}

fn chunk_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r" (?:·|\|) ").expect("chunk regex"))
}

/// True when `line` matches the canonical protocol entry header regex (`collab.HEADER_RE`).
pub fn is_header_line(line: &str) -> bool {
    header_re().is_match(line)
}

/// collab.HEADING_RE (` {0,3}###(?!#)`) at the start of `line`.
pub fn is_markdown_h3(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    trimmed.starts_with("###") && !trimmed[3..].starts_with('#')
}

/// One `###` section of the channel. Only protocol entries carry parsed fields.
#[derive(Debug, Clone)]
pub struct Section {
    /// 1-based line of the heading in the channel file.
    pub line_no: usize,
    pub heading: String,
    pub is_entry: bool,
    pub agent: String,
    pub when: String,
    pub type_: String,
    pub ident: String,
    pub qualifier: String,
    pub summary: String,
    pub body: Vec<String>,
}

impl Section {
    /// collab.Section.body_text: every body line right-stripped, joined, then stripped.
    pub fn body_text(&self) -> String {
        let joined = self
            .body
            .iter()
            .map(|l| py_rstrip(l))
            .collect::<Vec<_>>()
            .join("\n");
        py_strip(&joined).to_owned()
    }

    /// collab.Section.visible_text: body_text without delivery-receipt footer lines.
    pub fn visible_text(&self) -> String {
        let joined = self
            .body
            .iter()
            .filter(|l| !is_receipt_line(l))
            .map(|l| py_rstrip(l))
            .collect::<Vec<_>>()
            .join("\n");
        py_strip(&joined).to_owned()
    }

    /// collab_store.entry_anchor: SHA-256 hex of the right-stripped heading, a newline and body_text.
    pub fn anchor(&self) -> String {
        let text = format!("{}\n{}", py_rstrip(&self.heading), self.body_text());
        hex::encode(Sha256::digest(text.as_bytes()))
    }
}

/// True for a delivery-receipt footer line (`<!-- collab-delivery: ...` / `...-entry: ...`).
pub fn is_receipt_line(line: &str) -> bool {
    let lead = line.trim_start_matches(is_py_space);
    lead.starts_with(RECEIPT_PREFIX) || lead.starts_with(BINDING_PREFIX)
}

fn clean_id(token: &str) -> &str {
    token.trim_matches(|c| "[]():,;.".contains(c))
}

/// collab.split_rest -> (type, ident, qualifier, summary).
fn split_rest(rest: &str) -> (String, String, String, String) {
    let (head, summary) = match summary_split_re().find(rest) {
        Some(m) => (&rest[..m.start()], py_strip(&rest[m.end()..]).to_owned()),
        None => (rest, String::new()),
    };
    let chunks: Vec<&str> = chunk_split_re().split(head).collect();
    let mut words = chunks[0].split(is_py_space).filter(|w| !w.is_empty());
    let type_ = words.next().map(str::to_uppercase).unwrap_or_default();
    let ident = words
        .next()
        .map(|w| clean_id(w).to_owned())
        .unwrap_or_default();
    let qualifier = chunks[1..]
        .iter()
        .map(|c| py_strip(c))
        .collect::<Vec<_>>()
        .join(" · ");
    (type_, ident, qualifier, summary)
}

fn make_section(line_no: usize, line: &str) -> Section {
    let mut s = Section {
        line_no,
        heading: line.to_owned(),
        is_entry: false,
        agent: String::new(),
        when: String::new(),
        type_: String::new(),
        ident: String::new(),
        qualifier: String::new(),
        summary: String::new(),
        body: Vec::new(),
    };
    if let Some(m) = header_re().captures(line) {
        let (type_, ident, qualifier, summary) = split_rest(&m["rest"]);
        s.is_entry = true;
        s.agent = py_strip(&m["agent"]).to_owned();
        s.when = py_strip(&m["when"]).to_owned();
        s.type_ = type_;
        s.ident = ident;
        s.qualifier = qualifier;
        s.summary = summary;
    }
    s
}

/// cp1252 for 0x80..=0x9F (undefined bytes decode to U+FFFD, as Python's errors="replace").
const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0xFFFD, 0x017D, 0xFFFD, 0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0xFFFD, 0x017E, 0x0178,
];

fn decode_cp1252(raw: &[u8]) -> String {
    raw.iter()
        .map(|&b| match b {
            0x80..=0x9F => {
                char::from_u32(u32::from(CP1252_HIGH[usize::from(b - 0x80)])).unwrap_or('\u{FFFD}')
            }
            _ => char::from(b),
        })
        .collect()
}

fn decode_utf16(data: &[u8]) -> String {
    let little = data.starts_with(&[0xFF, 0xFE]);
    let body = &data[2..];
    let units = body.chunks(2).map(|pair| match pair {
        [a, b] if little => u16::from_le_bytes([*a, *b]),
        [a, b] => u16::from_be_bytes([*a, *b]),
        _ => 0xFFFD,
    });
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

/// collab.decode_lines: split on `\n` only, drop one trailing `\r` per line, decode each line as
/// UTF-8 with a cp1252 fallback (a UTF-16 BOM decodes the whole file as UTF-16).
pub fn decode_lines(data: &[u8]) -> Vec<String> {
    let strip_cr = |raw: &[u8]| -> Vec<u8> { raw.strip_suffix(b"\r").unwrap_or(raw).to_vec() };
    if data.starts_with(&[0xFF, 0xFE]) || data.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(data)
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
            .collect();
    }
    let data = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data);
    data.split(|&b| b == b'\n')
        .map(|raw| {
            let raw = strip_cr(raw);
            match String::from_utf8(raw) {
                Ok(s) => s,
                Err(e) => decode_cp1252(e.as_bytes()),
            }
        })
        .collect()
}

/// A parsed channel: every `###` section after the preamble, plus any rotation markers seen.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub sections: Vec<Section>,
    pub rotation_markers: usize,
}

impl Parsed {
    /// Protocol entries in order; their position is the absolute index (no rotation).
    pub fn entries(&self) -> Vec<&Section> {
        self.sections.iter().filter(|s| s.is_entry).collect()
    }

    /// Sections whose heading is not in the protocol format.
    pub fn unparsed_headings(&self) -> usize {
        self.sections.iter().filter(|s| !s.is_entry).count()
    }
}

/// collab.parse_lines.
pub fn parse_lines(lines: &[String]) -> Parsed {
    let mut start = 0;
    for (i, line) in lines.iter().enumerate() {
        if header_re().is_match(line) {
            break;
        }
        if log_heading_re().is_match(line) {
            start = i + 1;
            break;
        }
    }
    let mut parsed = Parsed {
        rotation_markers: lines[..start]
            .iter()
            .filter(|l| l.starts_with(ROTATION_MARK))
            .count(),
        ..Parsed::default()
    };
    for (i, line) in lines.iter().enumerate().skip(start) {
        if header_re().is_match(line) || is_markdown_h3(line) {
            parsed.sections.push(make_section(i + 1, line));
        } else if let Some(cur) = parsed.sections.last_mut() {
            cur.body.push(line.clone());
        } else if line.starts_with(ROTATION_MARK) {
            parsed.rotation_markers += 1;
        }
    }
    parsed
}

/// collab.parse_bytes.
pub fn parse_bytes(data: &[u8]) -> Parsed {
    parse_lines(&decode_lines(data))
}

/// Why a channel could not be answered from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelError {
    /// Missing, unsafe, oversized, unreadable or NUL-bearing channel (tool answers isError).
    Read(String),
    /// A rotated channel: its history is not readable here.
    RotationHold(String),
}

/// One loaded channel.
#[derive(Debug, Clone)]
pub struct Channel {
    pub size_bytes: usize,
    pub mtime: Option<f64>,
    pub utf16: bool,
    pub has_channel_mark: bool,
    /// Trailing newline count clamped to 0, 1, or 2 (used for blank-line separation on append).
    pub trailing_newlines: u8,
    pub parsed: Parsed,
}

fn sibling_exists(path: &Path, suffix_of: impl Fn(&str) -> String) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return false;
    };
    parent.join(suffix_of(name)).symlink_metadata().is_ok()
}

fn rotation_evidence(path: &Path) -> bool {
    sibling_exists(path, |name| format!("{name}{ROTATION_JOURNAL_SUFFIX}"))
        || sibling_exists(path, |name| {
            let stem = Path::new(name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(name);
            format!("{stem}{ROTATION_DIR_SUFFIX}")
        })
}

/// Read and parse the channel at `path` through the bounded, link-refusing reader.
pub fn load_channel(path: &Path) -> Result<Channel, ChannelError> {
    let shown = path.display();
    let read = read_bytes(path, None, MAX_CHANNEL_BYTES);
    let bytes = match (read.state, read.bytes) {
        (SourceState::Ok, Some(b)) => b,
        (SourceState::Missing, _) => {
            return Err(ChannelError::Read(format!("no channel at {shown}")))
        }
        (SourceState::TooLarge, _) => {
            return Err(ChannelError::Read(format!(
                "{shown} is more than this server reads ({MAX_CHANNEL_BYTES} bytes); archive it"
            )))
        }
        (SourceState::UnsafePath, _) => {
            return Err(ChannelError::Read(format!(
                "{shown} is not a plain file (links, junctions and devices are refused)"
            )))
        }
        _ => return Err(ChannelError::Read(format!("can't read {shown}"))),
    };
    let utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
    let trailing_newlines = if bytes.is_empty()
        || bytes.ends_with(b"\n\n")
        || bytes.ends_with(b"\r\n\r\n")
    {
        2
    } else if bytes.ends_with(b"\n") {
        1
    } else {
        0
    };
    let lines = decode_lines(&bytes);
    if lines.iter().any(|l| l.contains('\0')) {
        return Err(ChannelError::Read(format!(
            "{shown} contains a NUL character; refusing to read it"
        )));
    }
    let has_channel_mark = lines.iter().any(|l| l.contains(CHANNEL_MARK));
    let parsed = parse_lines(&lines);
    if parsed.rotation_markers > 0 || rotation_evidence(path) {
        return Err(ChannelError::RotationHold(ROTATION_HOLD_MESSAGE.to_owned()));
    }
    Ok(Channel {
        size_bytes: bytes.len(),
        mtime: read.mtime,
        utf16,
        has_channel_mark,
        trailing_newlines,
        parsed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_fields_parse_like_split_rest() {
        let p = parse_bytes(
            "# t\n\n## Log\n\n### [S] 2026-10-02 14:52 -0700 · FINDING S3 · P2 — a summary\nbody\n"
                .as_bytes(),
        );
        let e = p.entries();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].agent, "S");
        assert_eq!(e[0].when, "2026-10-02 14:52 -0700");
        assert_eq!(e[0].type_, "FINDING");
        assert_eq!(e[0].ident, "S3");
        assert_eq!(e[0].qualifier, "P2");
        assert_eq!(e[0].summary, "a summary");
        assert_eq!(e[0].line_no, 5);
    }

    #[test]
    fn ascii_stand_ins_parse() {
        let p = parse_bytes(b"### [AB] t | NOTE x1 | q1 | q2 -- sum\n");
        let e = &p.entries()[0];
        assert_eq!((e.type_.as_str(), e.ident.as_str()), ("NOTE", "x1"));
        assert_eq!(e.qualifier, "q1 · q2");
        assert_eq!(e.summary, "sum");
    }

    #[test]
    fn cp1252_middle_dot_line_still_parses() {
        let p = parse_bytes(b"### [C] 10:00 \xb7 NOTE\nhi\n");
        assert_eq!(p.entries().len(), 1);
    }

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(
            py_splitlines("a\r\nb\rc\u{2028}d\n"),
            vec!["a", "b", "c", "d"]
        );
        assert_eq!(py_splitlines(""), Vec::<&str>::new());
    }

    #[test]
    fn take_chars_counts_scalars() {
        assert_eq!(take_chars("héllo", 2), ("hé", true));
        assert_eq!(take_chars("hé", 2), ("hé", false));
    }
}
