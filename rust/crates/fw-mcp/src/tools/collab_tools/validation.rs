use crate::collab::{BINDING_PREFIX, RECEIPT_PREFIX, is_markdown_h3, py_rstrip, py_strip};
use regex::Regex;
use std::sync::OnceLock;

pub(super) const SEVERITIES: [&str; 4] = ["P0", "P1", "P2", "P3"];
pub(super) const OUTCOMES: [&str; 4] = ["fixed", "declined", "needs-user", "duplicate"];
const MAX_ID_RANGE_SPAN: u32 = 50;

fn has_single_line_bad_char(s: &str) -> Option<char> {
    s.chars().find(|&c| {
        ('\u{0000}'..='\u{001f}').contains(&c)
            || matches!(c, '\u{007f}' | '\u{0085}' | '\u{2028}' | '\u{2029}')
    })
}

pub(super) fn check_single_line_field(flag: &str, value: Option<&str>) -> Result<(), String> {
    let Some(v) = value else {
        return Ok(());
    };
    if let Some(c) = has_single_line_bad_char(v) {
        return Err(format!(
            "{flag} contains a line break or control character (U+{:04X}); it must be one line",
            u32::from(c)
        ));
    }
    Ok(())
}

fn finding_prefix(me: &str) -> String {
    if me.chars().any(|c| c.is_ascii_digit()) && !me.ends_with("-ORCH") {
        format!("{me}.")
    } else {
        me.to_owned()
    }
}

fn fid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            concat!(
                r"\A(?P<p>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z]{1,4}|[A-Za-z][A-Za-z0-9]{0,3}\.))",
                r"(?P<lo>\d{1,4})(?:[-–]",
                r"(?P<p2>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z]{1,4}|[A-Za-z][A-Za-z0-9]{0,3}\.))?",
                r"(?P<hi>\d{1,4}))?\z",
            ),
        )
        .expect("fid regex")
    })
}

fn qid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            concat!(
                r"(?i)\A(?:(?P<p>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3}))-)?",
                r"q(?P<lo>\d{1,4})(?:[-–](?:",
                r"(?P<p2>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3}))-)?",
                r"q?(?P<hi>\d{1,4}))?\z",
            ),
        )
        .expect("qid regex")
    })
}

fn other_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z0-9][A-Za-z0-9._–-]{0,19}\z").expect("other id regex"))
}

pub(super) fn board_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\A(?:claim|sign)\s+(?:row\s+)?#?\d{1,3}(?:\s+(?:lead|partner))?\z")
            .expect("board regex")
    })
}

pub(super) fn channel_handoff_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\Achannel to ((?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3}))\z")
            .expect("channel handoff regex")
    })
}

fn ansi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").expect("ansi regex"))
}

fn finding_ids(ident: &str) -> Option<Vec<String>> {
    let caps = fid_re().captures(ident)?;
    let p = caps.name("p")?.as_str().to_uppercase();
    if p.ends_with('.') && !p.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let p2 = caps.name("p2").map(|m| m.as_str().to_uppercase());
    if p2.as_ref().is_some_and(|other| other != &p) {
        return None;
    }
    let lo: u32 = caps.name("lo")?.as_str().parse().ok()?;
    let hi: u32 = match caps.name("hi") {
        Some(m) => m.as_str().parse().ok()?,
        None => lo,
    };
    if hi < lo || hi.saturating_sub(lo) > MAX_ID_RANGE_SPAN {
        return None;
    }
    Some((lo..=hi).map(|n| format!("{p}{n}")).collect())
}

fn question_ids(ident: &str) -> Option<(Option<String>, Vec<u32>)> {
    let caps = qid_re().captures(ident)?;
    let p = caps.name("p").map(|m| m.as_str().to_uppercase());
    let p2 = caps.name("p2").map(|m| m.as_str().to_uppercase());
    if p2.is_some() && p2 != p {
        return None;
    }
    let lo: u32 = caps.name("lo")?.as_str().parse().ok()?;
    let hi: u32 = match caps.name("hi") {
        Some(m) => m.as_str().parse().ok()?,
        None => lo,
    };
    if hi < lo || hi.saturating_sub(lo) > MAX_ID_RANGE_SPAN {
        return None;
    }
    Some((p, (lo..=hi).collect()))
}

pub(super) fn validate_post_id(
    t: &str,
    ident: Option<&str>,
    me: &str,
) -> Result<Option<String>, String> {
    let stem = finding_prefix(me);
    let Some(raw) = ident else {
        return match t {
            "FINDING" => Err(format!(
                "a FINDING needs --id {stem}<n> (your prefix plus a number) and --qualifier P0-P3"
            )),
            "RESPONSE" => Err(
                "a RESPONSE needs --id of the finding(s) it closes, e.g. S3 or S1-S3".to_owned(),
            ),
            "QUESTION" => Err(format!(
                "a QUESTION needs --id {me}-Q<n> (your prefix, -Q, a number)"
            )),
            "ANSWER" => Err("an ANSWER needs --id of the question, e.g. S-Q2".to_owned()),
            _ => Ok(None),
        };
    };
    let ident = py_strip(raw);
    match t {
        "FINDING" | "RESPONSE" => {
            let Some(ids) = finding_ids(ident) else {
                return Err(format!(
                    "--id {ident:?} isn't a finding ID like S3 or a range like S1-S3"
                ));
            };
            if t == "FINDING"
                && (ids.len() != 1
                    || !ids[0].starts_with(&stem)
                    || !ids[0][stem.len()..].chars().all(|c| c.is_ascii_digit()))
            {
                return Err(format!(
                    "a FINDING's --id is one ID with your own prefix, like {stem}1"
                ));
            }
        }
        "QUESTION" | "ANSWER" => {
            let Some((prefix, _)) = question_ids(ident) else {
                return Err(format!(
                    "--id {ident:?} isn't a question ID like {me}-Q1 (or a range like {me}-Q1-{me}-Q3)"
                ));
            };
            if t == "QUESTION" && prefix.as_deref() != Some(me) {
                return Err(format!(
                    "question IDs carry the asker's prefix: use {me}-Q<n>"
                ));
            }
        }
        _ => {
            if !other_id_re().is_match(ident) {
                return Err(format!(
                    "--id {ident:?} looks wrong; use a short token like S3"
                ));
            }
        }
    }
    Ok(Some(ident.to_owned()))
}

pub(super) fn normalize_post_body(raw: &str) -> Result<String, String> {
    let stripped_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let cleaned = ansi_re().replace_all(stripped_bom, "");
    let mut normalized = String::with_capacity(cleaned.len());
    let mut chars = cleaned.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push('\n');
            }
            '\u{000b}'
            | '\u{000c}'
            | '\u{001c}'..='\u{001e}'
            | '\u{0085}'
            | '\u{2028}'
            | '\u{2029}' => normalized.push('\n'),
            '\u{0000}'..='\u{0008}' | '\u{000e}'..='\u{001f}' | '\u{007f}' => {
                return Err(format!(
                    "body contains control character U+{:04X}",
                    u32::from(c)
                ));
            }
            _ => normalized.push(c),
        }
    }
    let lines: Vec<&str> = normalized.split('\n').map(py_rstrip).collect();
    let body = py_strip(&lines.join("\n")).to_owned();
    if body.is_empty() {
        return Err("empty body".to_owned());
    }
    for (idx, line) in body.split('\n').enumerate() {
        let line_no = idx + 1;
        if is_markdown_h3(line) {
            return Err(format!(
                "body line {line_no} starts with '###', which is reserved for entry headers, even inside a ``` fence. Indent a quoted header by four spaces, and use '####' for a sub-heading"
            ));
        }
        let lead = line.trim_start_matches(crate::collab::is_py_space);
        if lead.starts_with(RECEIPT_PREFIX) || lead.starts_with(BINDING_PREFIX) {
            return Err(format!(
                "body line {line_no} uses a reserved delivery receipt"
            ));
        }
    }
    Ok(body)
}
