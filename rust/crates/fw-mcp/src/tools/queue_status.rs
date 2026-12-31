//! `queue_status` MCP tool: read-only bounded Markdown work-queue reader and filter.

use crate::pacing::round_ties_even;
use crate::sources::{read_bytes, SourceState, MAX_SOURCE_BYTES};
use crate::strict_json::casefold;
use crate::tools::{
    compact_rows, parse_fields, project_payload, read_only_annotations, BadArguments, ToolOutput,
};
use jiff::civil::Date;
use jiff::tz::Offset;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::{Arc, OnceLock};

const QUEUE_LIMIT: usize = 20;
const QUEUE_MAX_LIMIT: usize = 100;
const QUEUE_TEXT_CAP: usize = 300;
const QUEUE_FILTER_CAP: usize = 200;
const QUEUE_MAX_SECTIONS: usize = 50;
const STALE_MIN_MAX: i64 = 10_000_000;
const BRIEF_FIELDS: [&str; 4] = ["counts", "matched", "limited", "malformed"];

pub fn descriptor() -> Value {
    json!({
        "name": "queue_status",
        "description": "Configured work queue section counts, malformed row count, and matching items. Unavailable if the queue is unconfigured or unreadable.",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "section": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": QUEUE_FILTER_CAP,
                    "description": "Only this section, e.g. \"In Progress\" (case-insensitive exact match)."
                },
                "area": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": QUEUE_FILTER_CAP,
                    "description": "Only this area, e.g. \"FW\" (case-insensitive exact match)."
                },
                "owner": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": QUEUE_FILTER_CAP,
                    "description": "Owner contains this text (case-insensitive)."
                },
                "stale_min": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": STALE_MIN_MAX,
                    "description": "Only items whose updated time is at least this many minutes old."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": QUEUE_MAX_LIMIT,
                    "default": QUEUE_LIMIT
                },
                "include_done": {
                    "type": "boolean",
                    "default": false,
                    "description": "Include the Done section (implied when section is \"Done\")."
                },
                "fields": {
                    "type": "string",
                    "maxLength": 1024,
                    "description": "Top-level keys; available and reason are included."
                },
                "brief": {
                    "type": "boolean",
                    "description": "Use brief keys; excludes fields."
                },
                "format": {
                    "type": "string",
                    "enum": ["full", "compact"],
                    "default": "compact"
                }
            }
        }
    })
}

/// Remove C0/C1 controls, zero-width spaces, and Unicode bidi-override characters, then trim.
fn clean_text(value: &str) -> String {
    value
        .chars()
        .filter(|&c| {
            let cp = c as u32;
            !((cp <= 0x1F)
                || (0x7F..=0x9F).contains(&cp)
                || (0x200B..=0x200F).contains(&cp)
                || (0x202A..=0x202E).contains(&cp)
                || (0x2060..=0x2069).contains(&cp)
                || cp == 0xFEFF)
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn truncate_chars(s: &str, cap: usize) -> (String, bool) {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(cap).collect();
    if chars.next().is_some() {
        (taken, true)
    } else {
        (taken, false)
    }
}

#[derive(Debug, Clone)]
struct SectionHeading {
    capped: Arc<str>,
    was_cut: bool,
    matches: bool,
}

#[derive(Debug, Clone)]
struct AreaHeading {
    capped: Arc<str>,
    was_cut: bool,
    matches: bool,
}

#[derive(Debug, Default)]
struct ParsedFields {
    owner: Option<String>,
    reviewer: Option<String>,
    state: Option<String>,
    next: Option<String>,
    blocker: Option<String>,
    updated: Option<String>,
}

impl ParsedFields {
    fn is_empty(&self) -> bool {
        self.owner.is_none()
            && self.reviewer.is_none()
            && self.state.is_none()
            && self.next.is_none()
            && self.blocker.is_none()
            && self.updated.is_none()
    }
}

#[derive(Debug, Clone)]
struct QueueItem {
    section: Arc<str>,
    area: Option<Arc<str>>,
    title: String,
    owner: Option<String>,
    reviewer: Option<String>,
    state: Option<String>,
    next: Option<String>,
    blocker: Option<String>,
    updated: Option<String>,
    line: usize,
    detail_lines: usize,
    truncated: bool,
}

struct QueueFilters<'a> {
    section: Option<&'a str>,
    area: Option<&'a str>,
    owner: Option<&'a str>,
    stale_min: Option<i64>,
    include_done: bool,
    done_named: bool,
}

struct QueueScanResult {
    counts: Map<String, Value>,
    counts_truncated: bool,
    malformed: usize,
    matched: usize,
    stale_unknown: usize,
    items: Vec<QueueItem>,
}

fn parse_fields_rest(rest: &str) -> ParsedFields {
    static SEP_RE: OnceLock<Regex> = OnceLock::new();
    let sep = SEP_RE.get_or_init(|| Regex::new(r" [\u{00b7}|] ").unwrap());
    let mut out = ParsedFields::default();
    for part in sep.split(rest) {
        if let Some((raw_key, raw_val)) = part.split_once(':') {
            let key = clean_text(raw_key).to_ascii_lowercase();
            let slot = match key.as_str() {
                "owner" => &mut out.owner,
                "reviewer" => &mut out.reviewer,
                "state" => &mut out.state,
                "next" => &mut out.next,
                "blocker" => &mut out.blocker,
                "updated" => &mut out.updated,
                _ => continue,
            };
            if slot.is_none() {
                *slot = Some(clean_text(raw_val));
            }
        }
    }
    out
}

fn parse_item_parts(line: &str) -> Option<(String, ParsedFields)> {
    static ITEM_RE: OnceLock<Regex> = OnceLock::new();
    let re = ITEM_RE.get_or_init(|| Regex::new(r"^- \*\*(?P<title>\*|.*?)\*\*(?P<rest>.*)$").unwrap());
    let caps = re.captures(line)?;
    let title = clean_text(caps.name("title")?.as_str());
    let fields = parse_fields_rest(caps.name("rest")?.as_str());
    Some((title, fields))
}

fn cap_opt(opt: Option<String>, cut: &mut bool) -> Option<String> {
    opt.map(|s| {
        let (v, truncated) = truncate_chars(&s, QUEUE_TEXT_CAP);
        *cut |= truncated;
        v
    })
}

/// Stream-parse a queue file with `Arc<str>` interned headings and strict `limit` materialization
/// so large headings or many rows cannot amplify memory before the result cap is applied.
fn parse_queue_bounded(
    text: &str,
    filters: &QueueFilters<'_>,
    limit: usize,
    now: f64,
) -> QueueScanResult {
    let mut kept: Vec<QueueItem> = Vec::with_capacity(limit.min(QUEUE_MAX_LIMIT));
    let mut counts = Map::new();
    let mut labels_cut = false;
    let mut counts_cut = false;
    let mut malformed: usize = 0;
    let mut matched: usize = 0;
    let mut stale_unknown: usize = 0;
    let mut section: Option<SectionHeading> = None;
    let mut area: Option<AreaHeading> = None;
    let mut last_kept_idx: Option<usize> = None;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let number = idx + 1;
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("# ") {
            let cleaned = clean_text(rest);
            let (capped, was_cut) = truncate_chars(&cleaned, QUEUE_TEXT_CAP);
            let folded = casefold(&cleaned);
            let mut matches = match filters.section {
                Some(want) => folded == want,
                None => true,
            };
            if folded == "done" && !(filters.include_done || filters.done_named) {
                matches = false;
            }
            section = Some(SectionHeading {
                capped: Arc::from(capped),
                was_cut,
                matches,
            });
            area = None;
            last_kept_idx = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            let cleaned = clean_text(rest);
            let (capped, was_cut) = truncate_chars(&cleaned, QUEUE_TEXT_CAP);
            let matches = match filters.area {
                Some(want) => casefold(&cleaned) == want,
                None => true,
            };
            area = Some(AreaHeading {
                capped: Arc::from(capped),
                was_cut,
                matches,
            });
            last_kept_idx = None;
            continue;
        }
        if (line.starts_with(' ') || line.starts_with('\t')) && !line.trim().is_empty() {
            if let Some(kept_idx) = last_kept_idx {
                kept[kept_idx].detail_lines += 1;
            }
            continue;
        }
        let Some(ref sec) = section else {
            if !line.trim().is_empty() {
                last_kept_idx = None;
            }
            continue;
        };
        if !line.starts_with("- **") {
            if !line.trim().is_empty() {
                last_kept_idx = None;
            }
            continue;
        }
        match parse_item_parts(line) {
            Some((title, fields)) if !title.is_empty() && !fields.is_empty() => {
                labels_cut |= sec.was_cut;
                if let Some(existing) = counts.get_mut(sec.capped.as_ref()) {
                    let next_val = existing.as_u64().unwrap_or(0) + 1;
                    *existing = json!(next_val);
                } else if counts.len() < QUEUE_MAX_SECTIONS {
                    counts.insert(sec.capped.to_string(), json!(1u64));
                } else {
                    counts_cut = true;
                }

                let area_matches = match &area {
                    Some(a) => a.matches,
                    None => filters.area.is_none(),
                };
                if !sec.matches || !area_matches {
                    last_kept_idx = None;
                    continue;
                }
                if let Some(want_owner) = filters.owner {
                    let item_owner = fields.owner.as_deref().map(casefold).unwrap_or_default();
                    if !item_owner.contains(want_owner) {
                        last_kept_idx = None;
                        continue;
                    }
                }
                if let Some(min_age) = filters.stale_min {
                    match parse_updated_at(fields.updated.as_deref()) {
                        Some(stamp) if stamp <= now => {
                            if now - stamp < (min_age as f64) * 60.0 {
                                last_kept_idx = None;
                                continue;
                            }
                        }
                        _ => {
                            stale_unknown += 1;
                            last_kept_idx = None;
                            continue;
                        }
                    }
                }

                matched += 1;
                if kept.len() < limit {
                    let mut cut = sec.was_cut;
                    let item_area = area.as_ref().map(|a| {
                        cut |= a.was_cut;
                        Arc::clone(&a.capped)
                    });
                    let (capped_title, title_cut) = truncate_chars(&title, QUEUE_TEXT_CAP);
                    cut |= title_cut;
                    kept.push(QueueItem {
                        section: Arc::clone(&sec.capped),
                        area: item_area,
                        title: capped_title,
                        owner: cap_opt(fields.owner, &mut cut),
                        reviewer: cap_opt(fields.reviewer, &mut cut),
                        state: cap_opt(fields.state, &mut cut),
                        next: cap_opt(fields.next, &mut cut),
                        blocker: cap_opt(fields.blocker, &mut cut),
                        updated: cap_opt(fields.updated, &mut cut),
                        line: number,
                        detail_lines: 0,
                        truncated: cut,
                    });
                    last_kept_idx = Some(kept.len() - 1);
                } else {
                    last_kept_idx = None;
                }
            }
            _ => {
                malformed += 1;
                last_kept_idx = None;
            }
        }
    }

    QueueScanResult {
        counts,
        counts_truncated: labels_cut || counts_cut,
        malformed,
        matched,
        stale_unknown,
        items: kept,
    }
}

/// Parse an `updated` timestamp like `2026-11-14 08:05 UTC` into Unix epoch seconds (UTC).
fn parse_updated_at(value: Option<&str>) -> Option<f64> {
    static UPDATED_RE: OnceLock<Regex> = OnceLock::new();
    let re = UPDATED_RE.get_or_init(|| {
        Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[ T]([0-9]{2}):([0-9]{2})(?: ?UTC| ?Z)?$")
            .unwrap()
    });
    let caps = re.captures(value?)?;
    let year: i16 = caps.get(1)?.as_str().parse().ok()?;
    let month: i8 = caps.get(2)?.as_str().parse().ok()?;
    let day: i8 = caps.get(3)?.as_str().parse().ok()?;
    let hour: i8 = caps.get(4)?.as_str().parse().ok()?;
    let minute: i8 = caps.get(5)?.as_str().parse().ok()?;
    if !(1970..=9999).contains(&year) || hour > 23 || minute > 59 {
        return None;
    }
    let date = Date::new(year, month, day).ok()?;
    let dt = date.at(hour, minute, 0, 0);
    let ts = Offset::UTC.to_timestamp(dt).ok()?;
    Some(ts.as_second() as f64)
}

fn read_queue_text(path: &Path) -> (Option<String>, &'static str, Option<f64>) {
    let read = read_bytes(path, None, MAX_SOURCE_BYTES);
    let Some(raw) = read.bytes else {
        let state = match read.state {
            SourceState::Missing => "missing",
            SourceState::TooLarge => "too_large",
            _ => "unreadable",
        };
        return (None, state, read.mtime);
    };
    let Ok(text_ref) = std::str::from_utf8(&raw) else {
        return (None, "unreadable", None);
    };
    let text = text_ref.strip_prefix('\u{feff}').unwrap_or(text_ref);
    let (prefix, tail_raw) = match text.rsplit_once('\n') {
        Some((p, t)) => (p, t),
        None => ("", text),
    };
    let tail = tail_raw.trim_end_matches('\r');
    let unfinished = if matches!(tail, "-" | "- " | "- *") {
        true
    } else if tail.starts_with("- **") {
        match parse_item_parts(tail) {
            Some((title, fields)) => title.is_empty() || fields.is_empty(),
            None => true,
        }
    } else {
        false
    };
    if unfinished && prefix.split('\n').any(|l| l.starts_with("# ")) {
        return (None, "unreadable", None);
    }
    (Some(text.to_owned()), "ok", read.mtime)
}

fn opt_str_val(opt: Option<&str>) -> Value {
    match opt {
        Some(s) => Value::String(s.to_owned()),
        None => Value::Null,
    }
}

fn render_queue_item(item: &QueueItem) -> Value {
    let mut row = Map::new();
    row.insert("section".to_owned(), Value::String(item.section.to_string()));
    row.insert("area".to_owned(), opt_str_val(item.area.as_deref()));
    row.insert("title".to_owned(), Value::String(item.title.clone()));
    row.insert("owner".to_owned(), opt_str_val(item.owner.as_deref()));
    row.insert("reviewer".to_owned(), opt_str_val(item.reviewer.as_deref()));
    row.insert("state".to_owned(), opt_str_val(item.state.as_deref()));
    row.insert("next".to_owned(), opt_str_val(item.next.as_deref()));
    row.insert("blocker".to_owned(), opt_str_val(item.blocker.as_deref()));
    row.insert("updated".to_owned(), opt_str_val(item.updated.as_deref()));
    row.insert("line".to_owned(), json!(item.line));
    row.insert("detail_lines".to_owned(), json!(item.detail_lines));
    row.insert("truncated".to_owned(), Value::Bool(item.truncated));
    Value::Object(row)
}

pub fn handle_call(
    queue_file: Option<&Path>,
    args: &Map<String, Value>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let allowed = [
        "section",
        "area",
        "owner",
        "stale_min",
        "limit",
        "include_done",
        "fields",
        "brief",
        "format",
    ];
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(BadArguments("queue_status: unknown argument".to_owned()));
        }
    }

    let row_format = match args.get("format") {
        None => "full",
        Some(Value::String(s)) if s == "full" || s == "compact" => s.as_str(),
        Some(_) => {
            return Err(BadArguments(
                "queue_status: format must be \"full\" or \"compact\"".to_owned(),
            ))
        }
    };

    let brief = match args.get("brief") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(BadArguments(
                "brief must be a boolean and brief=true cannot be used with fields".to_owned(),
            ))
        }
    };
    if brief && args.contains_key("fields") {
        return Err(BadArguments(
            "brief must be a boolean and brief=true cannot be used with fields".to_owned(),
        ));
    }
    let projected_fields: Option<Vec<String>> = if let Some(v) = args.get("fields") {
        Some(parse_fields(v)?)
    } else if brief {
        Some(BRIEF_FIELDS.iter().map(|s| (*s).to_owned()).collect())
    } else {
        None
    };

    let parse_filter_str = |key: &str| -> Result<Option<String>, BadArguments> {
        match args.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => {
                let len = s.chars().count();
                if len == 0 || len > QUEUE_FILTER_CAP {
                    Err(BadArguments(format!(
                        "queue_status: {key} must be 1-{QUEUE_FILTER_CAP} characters"
                    )))
                } else {
                    Ok(Some(casefold(s)))
                }
            }
            Some(_) => Err(BadArguments(format!("queue_status: {key} must be a string"))),
        }
    };

    let section_filter = parse_filter_str("section")?;
    let area_filter = parse_filter_str("area")?;
    let owner_filter = parse_filter_str("owner")?;

    let stale_min: Option<i64> = match args.get("stale_min") {
        None => None,
        Some(v) => {
            let Some(n) = v.as_i64() else {
                return Err(BadArguments(
                    "queue_status: stale_min must be an integer".to_owned(),
                ));
            };
            if !(0..=STALE_MIN_MAX).contains(&n) {
                return Err(BadArguments(format!(
                    "queue_status: stale_min must be 0-{STALE_MIN_MAX}"
                )));
            }
            Some(n)
        }
    };

    let limit: usize = match args.get("limit") {
        None => QUEUE_LIMIT,
        Some(v) => {
            let Some(n) = v.as_i64() else {
                return Err(BadArguments(
                    "queue_status: limit must be an integer".to_owned(),
                ));
            };
            if !(1..=(QUEUE_MAX_LIMIT as i64)).contains(&n) {
                return Err(BadArguments(format!(
                    "queue_status: limit must be 1-{QUEUE_MAX_LIMIT}"
                )));
            }
            n as usize
        }
    };

    let include_done = match args.get("include_done") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(BadArguments(
                "queue_status: include_done must be a boolean".to_owned(),
            ))
        }
    };

    let mut payload = match queue_file {
        None => json!({
            "available": false,
            "reason": "queue_not_configured"
        }),
        Some(path) => {
            let (text_opt, state, mtime) = read_queue_text(path);
            match text_opt {
                None => json!({
                    "available": false,
                    "reason": format!("queue_{state}")
                }),
                Some(text) => {
                    let done_named = section_filter.as_deref() == Some("done");
                    let filters = QueueFilters {
                        section: section_filter.as_deref(),
                        area: area_filter.as_deref(),
                        owner: owner_filter.as_deref(),
                        stale_min,
                        include_done,
                        done_named,
                    };
                    let scan = parse_queue_bounded(&text, &filters, limit, now);
                    let age = mtime
                        .filter(|m| *m <= now)
                        .map(|m| round_ties_even(now - m, 3));
                    let rendered_items: Vec<Value> = scan
                        .items
                        .iter()
                        .map(render_queue_item)
                        .collect();

                    let items_val = if row_format == "compact" {
                        let stripped: Vec<Value> = rendered_items
                            .into_iter()
                            .map(|item| match item {
                                Value::Object(map) => {
                                    let compact_map: Map<String, Value> = map
                                        .into_iter()
                                        .filter(|(k, v)| {
                                            !v.is_null() && (k != "truncated" || v.as_bool() == Some(true))
                                        })
                                        .collect();
                                    Value::Object(compact_map)
                                }
                                other => other,
                            })
                            .collect();
                        compact_rows(&stripped)
                    } else {
                        Value::Array(rendered_items)
                    };

                    json!({
                        "available": true,
                        "reason": "current",
                        "counts": Value::Object(scan.counts),
                        "counts_truncated": scan.counts_truncated,
                        "malformed": scan.malformed,
                        "matched": scan.matched,
                        "limit": limit,
                        "limited": scan.matched > limit,
                        "stale_unknown": if stale_min.is_some() { json!(scan.stale_unknown) } else { Value::Null },
                        "items": items_val,
                        "source_mtime": mtime,
                        "source_age_s": age
                    })
                }
            }
        }
    };

    let available = payload
        .get("available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(fields) = projected_fields {
        payload = project_payload(payload, &fields);
    }

    Ok(ToolOutput {
        payload,
        is_error: !available,
    })
}
