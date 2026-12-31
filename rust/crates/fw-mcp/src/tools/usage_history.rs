//! `usage_history` MCP tool: bounded read-only CSV history reader with UTC paging & DST ambiguity detection.

use crate::pacing::round_ties_even;
use crate::sources::{read_bytes, resolve_skill_root, ByteRead, SourceState, MAX_SOURCE_BYTES};
use crate::strict_json::{parse_strict_bytes, MAX_FILE_JSON_DEPTH, MAX_REQUEST_JSON_DEPTH};
use crate::tools::{compact_rows, read_only_annotations, BadArguments, ToolOutput};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use jiff::Timestamp;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

const SCHEMA_VERSION: i64 = 1;
const DEFAULT_TZ: &str = "America/Los_Angeles";
const DEFAULT_DAYS: i64 = 7;
const MAX_DAYS: i64 = 90;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
const CURSOR_MAX: usize = 256;
const UNCERTAIN_CAP: usize = 20;
const US_PER_SEC: i64 = 1_000_000;
const DEFAULT_SPAN_US: i64 = DEFAULT_DAYS * 86_400 * US_PER_SEC;
const HIGHEST_US: i64 = 253_402_300_800 * US_PER_SEC - 1;
const MIN_US: i64 = -62_135_596_800 * US_PER_SEC;
const MAX_US: i64 = HIGHEST_US;

pub fn descriptor() -> Value {
    json!({
        "name": "usage_history",
        "description": "Saved usage readings and window ends in UTC. Page with next_cursor; missing, unreadable, or malformed files return errors.",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "start": {
                    "type": "string",
                    "format": "date-time",
                    "minLength": 20,
                    "maxLength": 32,
                    "description": "RFC3339 UTC time (Z or +00:00), inclusive; default 7 days before end, at earliest 1970."
                },
                "end": {
                    "type": "string",
                    "format": "date-time",
                    "minLength": 20,
                    "maxLength": 32,
                    "description": "RFC3339 UTC time (Z or +00:00), exclusive; default now. At most 90 days after start."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_LIMIT,
                    "default": DEFAULT_LIMIT
                },
                "cursor": {
                    "type": "string",
                    "minLength": 18,
                    "maxLength": CURSOR_MAX,
                    "pattern": "^[A-Za-z0-9_-]{1,239}\\.[0-9a-f]{16}$",
                    "description": "next_cursor from the previous page."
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

fn remedy_for(reason: &str, detail: Option<&str>) -> &'static str {
    if reason == "malformed_history" {
        if let Some(d) = detail {
            match d {
                "out_of_range" => {
                    return "A percent is not a number from 0 to 100: edit that line by hand to a valid value (or delete it), then call again. Rows are never skipped silently."
                }
                "unterminated_last_line" => {
                    return "The last line of the file has no line ending: add a newline at the end of the file, or call again shortly if a write was in progress."
                }
                _ => {}
            }
        }
    }
    match reason {
        "history_missing" => "No readings file in the skill folder yet: record a reading and call again.",
        "history_unreadable" => "The file could not be read (missing permission or a lock): call again shortly.",
        "history_unsafe_path" => "The file or folder is a link; the server reads only plain files in the skill folder.",
        "history_too_large" => "The file is over the 4 MiB read limit; the server will not load all of it.",
        "history_changed_during_read" => "The files changed while they were read: call again.",
        "malformed_history" => "Edit that line by hand to fix it or delete it, then call again. Rows are never skipped silently.",
        "timezone_invalid" => "Set \"timezone\" in config.json to an IANA name such as Europe/London.",
        "timezone_data_missing" => "Time zone database entry is unavailable for the configured zone.",
        "timezone_unknown" => "config.json could not be read, so the time zone of the saved times is unknown: call again, or fix the file.",
        "restart_scan" => "The history files changed since the cursor was issued: call again without a cursor.",
        _ => "History could not be read; call again.",
    }
}

fn history_error(reason: &str, extra: &[(&str, Value)], detail_for_remedy: Option<&str>) -> ToolOutput {
    let mut map = Map::new();
    map.insert("available".to_owned(), Value::Bool(false));
    map.insert("reason".to_owned(), Value::String(reason.to_owned()));
    map.insert(
        "remedy".to_owned(),
        Value::String(remedy_for(reason, detail_for_remedy).to_owned()),
    );
    for (k, v) in extra {
        map.insert((*k).to_owned(), v.clone());
    }
    ToolOutput {
        payload: Value::Object(map),
        is_error: true,
    }
}

fn parse_rfc3339_utc(text: &str, name: &str, allow_pre_epoch: bool) -> Result<i64, BadArguments> {
    static RFC3339_RE: OnceLock<Regex> = OnceLock::new();
    let re = RFC3339_RE.get_or_init(|| {
        Regex::new(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,6}))?(?:Z|\+00:00)$")
            .unwrap()
    });
    let err = || {
        BadArguments(format!(
            "usage_history: {name} must be an RFC3339 UTC time like 2026-11-14T00:00:00Z"
        ))
    };
    let caps = re.captures(text).ok_or_else(err)?;
    let year: i16 = caps.get(1).unwrap().as_str().parse().map_err(|_| err())?;
    let month: i8 = caps.get(2).unwrap().as_str().parse().map_err(|_| err())?;
    let day: i8 = caps.get(3).unwrap().as_str().parse().map_err(|_| err())?;
    let hour: i8 = caps.get(4).unwrap().as_str().parse().map_err(|_| err())?;
    let minute: i8 = caps.get(5).unwrap().as_str().parse().map_err(|_| err())?;
    let second: i8 = caps.get(6).unwrap().as_str().parse().map_err(|_| err())?;
    let frac_us: i32 = match caps.get(7) {
        None => 0,
        Some(m) => {
            let mut s = m.as_str().to_owned();
            while s.len() < 6 {
                s.push('0');
            }
            s.parse().map_err(|_| err())?
        }
    };
    let date = Date::new(year, month, day).map_err(|_| err())?;
    if hour > 23 || minute > 59 || second > 59 {
        return Err(err());
    }
    if year < 1970 && !allow_pre_epoch {
        return Err(BadArguments(format!(
            "usage_history: {name} must be 1970 or later"
        )));
    }
    let dt = date.at(hour, minute, second, frac_us * 1_000);
    let ts = Offset::UTC.to_timestamp(dt).map_err(|_| err())?;
    Ok(ts.as_microsecond())
}

fn format_iso_utc(us: i64) -> String {
    let ts = Timestamp::from_microsecond(us).unwrap_or(Timestamp::UNIX_EPOCH);
    let dt = Offset::UTC.to_datetime(ts);
    let subsec_us = dt.subsec_nanosecond() / 1_000;
    if subsec_us == 0 {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        )
    } else {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            subsec_us
        )
    }
}

fn seal_cursor(payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"fw-history-cursor\0");
    hasher.update(payload);
    hex::encode(hasher.finalize())[..16].to_owned()
}

fn encode_cursor(generation: &str, start: i64, end: i64, position: usize) -> String {
    let payload = serde_json::to_vec(&json!([SCHEMA_VERSION, generation, start, end, position]))
        .expect("cursor serialization cannot fail");
    let body = URL_SAFE_NO_PAD.encode(&payload);
    let seal = seal_cursor(&payload);
    format!("{body}.{seal}")
}

#[derive(Debug, Clone)]
struct CursorData {
    generation: String,
    start: i64,
    end: i64,
    position: usize,
}

fn decode_cursor(token: &str) -> Result<CursorData, BadArguments> {
    static CURSOR_RE: OnceLock<Regex> = OnceLock::new();
    static GEN_RE: OnceLock<Regex> = OnceLock::new();
    let cursor_re = CURSOR_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,239}\.[0-9a-f]{16}$").unwrap());
    let gen_re = GEN_RE.get_or_init(|| Regex::new(r"^[0-9a-f]{32}$").unwrap());
    let bad = || BadArguments("usage_history: cursor is not valid; call again without it".to_owned());

    if token.len() > CURSOR_MAX || !cursor_re.is_match(token) {
        return Err(bad());
    }
    let (body, seal) = token.split_once('.').ok_or_else(bad)?;
    let payload = URL_SAFE_NO_PAD.decode(body).map_err(|_| bad())?;
    if URL_SAFE_NO_PAD.encode(&payload) != body || seal_cursor(&payload) != seal {
        return Err(bad());
    }
    let val: Value = parse_strict_bytes(&payload, MAX_REQUEST_JSON_DEPTH).map_err(|_| bad())?;
    let arr = val.as_array().ok_or_else(bad)?;
    if arr.len() != 5 {
        return Err(bad());
    }
    let schema = arr[0].as_i64().ok_or_else(bad)?;
    let generation = arr[1].as_str().ok_or_else(bad)?;
    let start = arr[2].as_i64().ok_or_else(bad)?;
    let end = arr[3].as_i64().ok_or_else(bad)?;
    let position = arr[4].as_u64().ok_or_else(bad)?;
    if schema != SCHEMA_VERSION
        || !gen_re.is_match(generation)
        || position < 1
        || !(start < end && (0..=HIGHEST_US).contains(&end))
        || (start < 0 && start != end - DEFAULT_SPAN_US)
    {
        return Err(bad());
    }
    Ok(CursorData {
        generation: generation.to_owned(),
        start,
        end,
        position: position as usize,
    })
}

struct HistorySnapshot {
    config: ByteRead,
    readings: ByteRead,
    window_ends: ByteRead,
}

fn snapshot_history_files(skill_root: &Path) -> Option<HistorySnapshot> {
    let root = resolve_skill_root(skill_root)?;
    let read_one = |name: &str| read_bytes(&root.join(name), Some(&root), MAX_SOURCE_BYTES);

    for _attempt in 0..2 {
        let f_cfg = read_one("config.json");
        let f_rd = read_one("readings.csv");
        let f_we = read_one("window_ends.csv");

        let reread = |first: &ByteRead, name: &str| {
            if matches!(first.state, SourceState::Unreadable | SourceState::UnsafePath) {
                first.clone()
            } else {
                read_one(name)
            }
        };
        let s_cfg = reread(&f_cfg, "config.json");
        let s_rd = reread(&f_rd, "readings.csv");
        let s_we = reread(&f_we, "window_ends.csv");

        let stable = |a: &ByteRead, b: &ByteRead| {
            a.state == b.state && a.bytes == b.bytes && b.state != SourceState::ChangedDuringRead
        };
        if stable(&f_cfg, &s_cfg) && stable(&f_rd, &s_rd) && stable(&f_we, &s_we) {
            return Some(HistorySnapshot {
                config: s_cfg,
                readings: s_rd,
                window_ends: s_we,
            });
        }
        if _attempt == 1 {
            let finalize = |a: ByteRead, mut b: ByteRead| {
                if !(a.state == b.state && a.bytes == b.bytes) {
                    b.state = SourceState::ChangedDuringRead;
                    b.bytes = None;
                }
                b
            };
            return Some(HistorySnapshot {
                config: finalize(f_cfg, s_cfg),
                readings: finalize(f_rd, s_rd),
                window_ends: finalize(f_we, s_we),
            });
        }
    }
    None
}

enum ConfigZone {
    Resolved {
        name: String,
        source: &'static str,
        warning: Option<&'static str>,
    },
    Error {
        reason: &'static str,
        detail: String,
    },
}

fn config_zone(cfg: &ByteRead) -> ConfigZone {
    if cfg.state == SourceState::Missing {
        return ConfigZone::Resolved {
            name: DEFAULT_TZ.to_owned(),
            source: "ledger_default",
            warning: None,
        };
    }
    if cfg.state != SourceState::Ok {
        return ConfigZone::Error {
            reason: "timezone_unknown",
            detail: format!("config_{}", cfg.state.as_str()),
        };
    }
    let Some(raw) = cfg.bytes.as_deref() else {
        return ConfigZone::Error {
            reason: "timezone_unknown",
            detail: "config_unreadable".to_owned(),
        };
    };
    let Ok(Value::Object(map)) = parse_strict_bytes(raw, MAX_FILE_JSON_DEPTH) else {
        return ConfigZone::Resolved {
            name: DEFAULT_TZ.to_owned(),
            source: "ledger_default",
            warning: Some("config_ignored"),
        };
    };
    match map.get("timezone") {
        None | Some(Value::Null) => ConfigZone::Resolved {
            name: DEFAULT_TZ.to_owned(),
            source: "ledger_default",
            warning: None,
        },
        Some(Value::String(name)) => ConfigZone::Resolved {
            name: name.clone(),
            source: "config",
            warning: None,
        },
        Some(_) => ConfigZone::Resolved {
            name: String::new(), // triggers timezone_invalid
            source: "config",
            warning: None,
        },
    }
}

fn resolve_iana_zone(name: &str) -> Result<TimeZone, &'static str> {
    if name.is_empty() || name.len() > 64 || name.contains('\0') {
        return Err("timezone_invalid");
    }
    TimeZone::get(name).map_err(|_| "timezone_invalid")
}

struct MalformedRow {
    source: &'static str,
    line: usize,
    detail: &'static str,
}

#[derive(Debug, Clone)]
enum ParsedTimestamp {
    Exact(i64),
    Naive(DateTime),
}

fn parse_csv_time(text: &str, source: &'static str, line: usize) -> Result<ParsedTimestamp, MalformedRow> {
    if text.is_empty() || text.len() > 40 {
        return Err(MalformedRow {
            source,
            line,
            detail: "bad_time",
        });
    }
    // Check if it carries an explicit UTC/offset suffix (Z, +HH:MM, -HH:MM).
    let normalized = text.replace(' ', "T");
    if let Ok(ts) = normalized.parse::<Timestamp>() {
        return Ok(ParsedTimestamp::Exact(ts.as_microsecond()));
    }
    if let Ok(dt) = normalized.parse::<DateTime>() {
        return Ok(ParsedTimestamp::Naive(dt));
    }
    Err(MalformedRow {
        source,
        line,
        detail: "bad_time",
    })
}

fn parse_percent(text: &str, source: &'static str, line: usize) -> Result<f64, MalformedRow> {
    let val = text.parse::<f64>().map_err(|_| MalformedRow {
        source,
        line,
        detail: "bad_number",
    })?;
    if !val.is_finite() || !(0.0..=100.0).contains(&val) {
        return Err(MalformedRow {
            source,
            line,
            detail: "out_of_range",
        });
    }
    Ok(val)
}

fn data_lines(raw: Option<&[u8]>, source: &'static str) -> Result<Vec<(usize, String)>, MalformedRow> {
    let Some(bytes) = raw else {
        return Ok(Vec::new());
    };
    let parts: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
    let total = parts.len();
    let mut out = Vec::new();
    for (idx, slice) in parts.into_iter().enumerate() {
        let line_no = idx + 1;
        let text = std::str::from_utf8(slice)
            .map_err(|_| MalformedRow {
                source,
                line: line_no,
                detail: "not_utf8",
            })?
            .trim_start_matches('\u{feff}')
            .trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        if line_no == total {
            return Err(MalformedRow {
                source,
                line: line_no,
                detail: "unterminated_last_line",
            });
        }
        out.push((line_no, text.to_owned()));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
enum RawRowKind {
    RecordedReading {
        weekly_percent: f64,
        session_percent: Option<f64>,
    },
    Reset,
    WindowEnd {
        recorded_at: Option<ParsedTimestamp>,
    },
}

struct RawRow {
    kind_name: &'static str,
    source: &'static str,
    line: usize,
    time: ParsedTimestamp,
    kind: RawRowKind,
}

fn parse_all_rows(snap: &HistorySnapshot) -> Result<Vec<RawRow>, MalformedRow> {
    let mut rows = Vec::new();
    for (line, text) in data_lines(snap.readings.bytes.as_deref(), "readings")? {
        let cells: Vec<&str> = text.split(',').map(str::trim).collect();
        let t = parse_csv_time(cells[0], "readings", line)?;
        if cells.len() > 1 && cells[1].eq_ignore_ascii_case("RESET") {
            if cells.len() > 3 || (cells.len() == 3 && !cells[2].is_empty()) {
                return Err(MalformedRow {
                    source: "readings",
                    line,
                    detail: "wrong_field_count",
                });
            }
            rows.push(RawRow {
                kind_name: "reset",
                source: "readings",
                line,
                time: t,
                kind: RawRowKind::Reset,
            });
            continue;
        }
        if !(2..=3).contains(&cells.len()) {
            return Err(MalformedRow {
                source: "readings",
                line,
                detail: "wrong_field_count",
            });
        }
        let weekly = parse_percent(cells[1], "readings", line)?;
        let session = if cells.len() == 3 && !cells[2].is_empty() {
            Some(parse_percent(cells[2], "readings", line)?)
        } else {
            None
        };
        rows.push(RawRow {
            kind_name: "recorded_reading",
            source: "readings",
            line,
            time: t,
            kind: RawRowKind::RecordedReading {
                weekly_percent: weekly,
                session_percent: session,
            },
        });
    }

    for (line, text) in data_lines(snap.window_ends.bytes.as_deref(), "window_ends")? {
        let cells: Vec<&str> = text.split(',').map(str::trim).collect();
        if cells.len() > 2 {
            return Err(MalformedRow {
                source: "window_ends",
                line,
                detail: "wrong_field_count",
            });
        }
        let t = parse_csv_time(cells[0], "window_ends", line)?;
        let recorded = if cells.len() == 2 && !cells[1].is_empty() {
            Some(parse_csv_time(cells[1], "window_ends", line)?)
        } else {
            None
        };
        rows.push(RawRow {
            kind_name: "window_end",
            source: "window_ends",
            line,
            time: t,
            kind: RawRowKind::WindowEnd {
                recorded_at: recorded,
            },
        });
    }

    Ok(rows)
}

fn resolve_instants(ts: &ParsedTimestamp, tz: &TimeZone) -> Option<(i64, i64, Option<&'static str>)> {
    match ts {
        ParsedTimestamp::Exact(us) => Some((*us, *us, None)),
        ParsedTimestamp::Naive(dt) => {
            let ambig = tz.to_ambiguous_zoned_datetime(*dt);
            match ambig.offset() {
                AmbiguousOffset::Unambiguous { offset } => {
                    let exact = offset.to_timestamp(*dt).ok()?.as_microsecond();
                    Some((exact, exact, None))
                }
                AmbiguousOffset::Fold { before, after } => {
                    let a = before.to_timestamp(*dt).ok()?.as_microsecond();
                    let b = after.to_timestamp(*dt).ok()?.as_microsecond();
                    Some((a.min(b), a.max(b), Some("ambiguous_local_time")))
                }
                AmbiguousOffset::Gap { before, after } => {
                    let a = before.to_timestamp(*dt).ok()?.as_microsecond();
                    let b = after.to_timestamp(*dt).ok()?.as_microsecond();
                    Some((a.min(b), a.max(b), Some("nonexistent_local_time")))
                }
            }
        }
    }
}

fn compute_generation(snap: &HistorySnapshot, zone_name: &str) -> String {
    let mut h = Sha256::new();
    h.update(format!("fw-history-generation\0{SCHEMA_VERSION}\0{zone_name}\0").as_bytes());
    for (key, read) in [("readings", &snap.readings), ("window_ends", &snap.window_ends)] {
        let raw = read.bytes.as_deref().unwrap_or(&[]);
        h.update(format!("{key}\0{}\0{}\0", read.state.as_str(), raw.len()).as_bytes());
        h.update(raw);
    }
    hex::encode(h.finalize())[..32].to_owned()
}

/// One response page moved out of the sorted event list, plus the coverage metadata that
/// needs the full list.
struct EventPage {
    rows: Vec<Value>,
    matched: usize,
    first_at: Value,
    last_at: Value,
}

/// Consume the sorted `(instant, order, event)` list and move the `[position, position + limit)`
/// window into an owned page without cloning the selected rows. Only the two coverage `at`
/// strings are copied. Callers guarantee `position <= events.len()`.
fn take_page(events: Vec<(i64, usize, Value)>, position: usize, limit: usize) -> EventPage {
    let at_of = |e: Option<&(i64, usize, Value)>| {
        e.and_then(|e| e.2.get("at"))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let matched = events.len();
    let first_at = at_of(events.first());
    let last_at = at_of(events.last());
    let rows = events
        .into_iter()
        .skip(position)
        .take(limit)
        .map(|(_, _, ev)| ev)
        .collect();
    EventPage {
        rows,
        matched,
        first_at,
        last_at,
    }
}

pub fn handle_call(
    skill_dir: &Path,
    args: &Map<String, Value>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let allowed = ["start", "end", "limit", "cursor", "format"];
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(BadArguments("usage_history: unknown argument".to_owned()));
        }
    }

    let row_format = match args.get("format") {
        None => "full",
        Some(Value::String(s)) if s == "full" || s == "compact" => s.as_str(),
        Some(_) => {
            return Err(BadArguments(
                "usage_history: format must be \"full\" or \"compact\"".to_owned(),
            ))
        }
    };

    let limit: usize = match args.get("limit") {
        None => DEFAULT_LIMIT,
        Some(v) => {
            let Some(n) = v.as_i64() else {
                return Err(BadArguments(format!(
                    "usage_history: limit must be an integer from 1 to {MAX_LIMIT}"
                )));
            };
            if !(1..=(MAX_LIMIT as i64)).contains(&n) {
                return Err(BadArguments(format!(
                    "usage_history: limit must be an integer from 1 to {MAX_LIMIT}"
                )));
            }
            n as usize
        }
    };

    let cursor = match args.get("cursor") {
        None => None,
        Some(Value::String(s)) => Some(decode_cursor(s)?),
        Some(_) => {
            return Err(BadArguments(
                "usage_history: cursor is not valid; call again without it".to_owned(),
            ))
        }
    };
    let legacy = cursor.as_ref().is_some_and(|c| c.start < 0);

    let req_start = match args.get("start") {
        None => None,
        Some(Value::String(s)) => Some(parse_rfc3339_utc(s, "start", legacy)?),
        Some(_) => {
            return Err(BadArguments(
                "usage_history: start must be an RFC3339 UTC time like 2026-11-14T00:00:00Z"
                    .to_owned(),
            ))
        }
    };
    let req_end = match args.get("end") {
        None => None,
        Some(Value::String(s)) => Some(parse_rfc3339_utc(s, "end", false)?),
        Some(_) => {
            return Err(BadArguments(
                "usage_history: end must be an RFC3339 UTC time like 2026-11-14T00:00:00Z"
                    .to_owned(),
            ))
        }
    };

    let (start, end) = if let Some(ref cur) = cursor {
        let normalized_start = cur.start.max(0);
        if req_start.is_some_and(|s| s != cur.start && s != normalized_start)
            || req_end.is_some_and(|e| e != cur.end)
        {
            return Err(BadArguments(
                "usage_history: start and end must match the cursor; call again without it"
                    .to_owned(),
            ));
        }
        (normalized_start, cur.end)
    } else {
        let end_us = req_end.unwrap_or_else(|| (now.trunc() as i64) * US_PER_SEC);
        let start_us = req_start.unwrap_or_else(|| (end_us - DEFAULT_SPAN_US).max(0));
        (start_us, end_us)
    };

    if start >= end && !(legacy && start == 0 && end == 0) {
        return Err(BadArguments(
            "usage_history: start must be before end".to_owned(),
        ));
    }
    if end - start > MAX_DAYS * 86_400 * US_PER_SEC {
        return Err(BadArguments(format!(
            "usage_history: the range is at most {MAX_DAYS} days"
        )));
    }

    let Some(snap) = snapshot_history_files(skill_dir) else {
        return Ok(history_error(
            "history_unreadable",
            &[("source", json!("skill_folder"))],
            None,
        ));
    };

    for (key, read) in [
        ("config", &snap.config),
        ("readings", &snap.readings),
        ("window_ends", &snap.window_ends),
    ] {
        if read.state == SourceState::ChangedDuringRead {
            return Ok(history_error(
                "history_changed_during_read",
                &[("source", json!(key))],
                None,
            ));
        }
    }

    let (zone_name, tz_source, tz_note) = match config_zone(&snap.config) {
        ConfigZone::Resolved {
            name,
            source,
            warning,
        } => (name, source, warning),
        ConfigZone::Error { reason, detail } => {
            return Ok(history_error(
                reason,
                &[("source", json!("config")), ("detail", json!(detail))],
                None,
            ));
        }
    };

    for (key, read) in [("readings", &snap.readings), ("window_ends", &snap.window_ends)] {
        if read.state == SourceState::Missing && key == "window_ends" {
            continue;
        }
        if read.state != SourceState::Ok {
            let reason = format!("history_{}", read.state.as_str());
            return Ok(history_error(&reason, &[("source", json!(key))], None));
        }
    }

    let tz = match resolve_iana_zone(&zone_name) {
        Ok(z) => z,
        Err(reason) => {
            return Ok(history_error(
                reason,
                &[
                    ("source", json!("config")),
                    ("timezone_source", json!(tz_source)),
                ],
                None,
            ));
        }
    };

    let generation = compute_generation(&snap, &zone_name);
    if let Some(ref cur) = cursor {
        if cur.generation != generation {
            return Ok(history_error("restart_scan", &[], None));
        }
    }

    let rows = match parse_all_rows(&snap) {
        Ok(r) => r,
        Err(e) => {
            return Ok(history_error(
                "malformed_history",
                &[
                    ("source", json!(e.source)),
                    ("line", json!(e.line)),
                    ("detail", json!(e.detail)),
                ],
                Some(e.detail),
            ));
        }
    };

    let cursor_start = cursor.as_ref().map_or(start, |c| c.start);
    let mut excluded: usize = 0;
    let mut events: Vec<(i64, usize, Value)> = Vec::new();
    let mut uncertain: Vec<Value> = Vec::new();
    let mut warnings: Vec<Value> = Vec::new();
    let mut last_by_source: HashMap<&str, i64> = HashMap::new();
    let mut seen_by_source: HashMap<&str, HashSet<i64>> = HashMap::new();
    let mut disorder: BTreeMap<&str, usize> = BTreeMap::new();
    let mut repeats: BTreeMap<&str, usize> = BTreeMap::new();
    let mut outside_uncertain: usize = 0;
    let mut first_at: Option<i64> = None;
    let mut last_at: Option<i64> = None;

    for (order, row) in rows.iter().enumerate() {
        let Some((low, high, doubt)) = resolve_instants(&row.time, &tz) else {
            return Ok(history_error(
                "malformed_history",
                &[
                    ("source", json!(row.source)),
                    ("line", json!(row.line)),
                    ("detail", json!("bad_time")),
                ],
                Some("bad_time"),
            ));
        };
        let (r_low, r_high, r_doubt) = match &row.kind {
            RawRowKind::WindowEnd {
                recorded_at: Some(rec),
            } => match resolve_instants(rec, &tz) {
                Some((a, b, d)) => (Some(a), Some(b), d),
                None => {
                    return Ok(history_error(
                        "malformed_history",
                        &[
                            ("source", json!(row.source)),
                            ("line", json!(row.line)),
                            ("detail", json!("bad_time")),
                        ],
                        Some("bad_time"),
                    ));
                }
            },
            _ => (None, None, None),
        };

        let out_of_bounds = [Some(low), Some(high), r_low, r_high]
            .into_iter()
            .flatten()
            .any(|u| !(MIN_US..=MAX_US).contains(&u));
        if out_of_bounds {
            return Ok(history_error(
                "malformed_history",
                &[
                    ("source", json!(row.source)),
                    ("line", json!(row.line)),
                    ("detail", json!("bad_time")),
                ],
                Some("bad_time"),
            ));
        }

        if let Some(detail) = doubt {
            if start < end && low < end && high >= start {
                uncertain.push(json!({
                    "kind": row.kind_name,
                    "source": row.source,
                    "line": row.line,
                    "detail": detail,
                    "earliest_at": format_iso_utc(low),
                    "latest_at": format_iso_utc(high)
                }));
            } else {
                outside_uncertain += 1;
            }
            continue;
        }

        first_at = Some(first_at.map_or(low, |f| f.min(low)));
        last_at = Some(last_at.map_or(low, |l| l.max(low)));
        if let Some(&prev) = last_by_source.get(row.source) {
            if low < prev {
                *disorder.entry(row.source).or_insert(0) += 1;
            }
        }
        last_by_source.insert(row.source, low);
        let seen_set = seen_by_source.entry(row.source).or_default();
        if !seen_set.insert(low) {
            *repeats.entry(row.source).or_insert(0) += 1;
        }

        if cursor_start <= low && low < start {
            excluded += 1;
        }
        if !(start <= low && low < end) {
            continue;
        }

        let mut ev = Map::new();
        ev.insert("kind".to_owned(), json!(row.kind_name));
        ev.insert("at".to_owned(), json!(format_iso_utc(low)));
        match &row.kind {
            RawRowKind::RecordedReading {
                weekly_percent,
                session_percent,
            } => {
                ev.insert("weekly_percent".to_owned(), json!(weekly_percent));
                ev.insert("session_percent".to_owned(), json!(session_percent));
            }
            RawRowKind::Reset => {}
            RawRowKind::WindowEnd { .. } => {
                let rec_val = match (r_low, r_doubt) {
                    (Some(rl), None) => Value::String(format_iso_utc(rl)),
                    _ => Value::Null,
                };
                ev.insert("recorded_at".to_owned(), rec_val);
                if r_doubt.is_some() {
                    warnings.push(json!({
                        "code": "uncertain_recorded_at",
                        "source": row.source,
                        "line": row.line
                    }));
                }
            }
        }
        events.push((low, order, Value::Object(ev)));
    }

    events.sort_by_key(|(instant, order, _)| (*instant, *order));
    let position = match cursor {
        None => 0,
        Some(ref c) => c.position.saturating_sub(excluded),
    };
    if position > events.len() {
        return Ok(history_error("restart_scan", &[], None));
    }

    let EventPage {
        rows: page,
        matched,
        first_at: coverage_first_at,
        last_at: coverage_last_at,
    } = take_page(events, position, limit);
    let page_len = page.len();
    let after = position + page_len;
    let more = after < matched;

    for (code, counts) in [
        ("out_of_order_rows", &disorder),
        ("duplicate_times", &repeats),
    ] {
        for (src, count) in counts {
            warnings.push(json!({
                "code": code,
                "source": src,
                "count": count
            }));
        }
    }
    if outside_uncertain > 0 {
        warnings.push(json!({
            "code": "uncertain_times_outside_range",
            "count": outside_uncertain
        }));
    }
    if let Some(note) = tz_note {
        warnings.push(json!({
            "code": note,
            "source": "config"
        }));
    }

    let mtime = snap.readings.mtime;
    let source_age_s = mtime
        .filter(|m| *m <= now)
        .map(|m| round_ties_even(now - m, 3));
    let has_rows = !rows.is_empty();
    let reason = if matched > 0 {
        "recorded"
    } else if has_rows {
        "none_in_range"
    } else {
        "no_recorded_rows"
    };
    let observations_val = if row_format == "compact" {
        compact_rows(&page)
    } else {
        Value::Array(page)
    };
    let next_cursor = if more {
        Value::String(encode_cursor(&generation, start, end, after))
    } else {
        Value::Null
    };
    let uncertain_truncated = uncertain.len() > UNCERTAIN_CAP;
    let uncertain_slice: Vec<Value> = uncertain.iter().take(UNCERTAIN_CAP).cloned().collect();

    Ok(ToolOutput {
        payload: json!({
            "available": true,
            "reason": reason,
            "observations": observations_val,
            "count": page_len,
            "limit": limit,
            "partial": more,
            "next_cursor": next_cursor,
            "coverage": {
                "start": format_iso_utc(start),
                "end": format_iso_utc(end),
                "matched": matched,
                "position": position,
                "first_at": coverage_first_at,
                "last_at": coverage_last_at,
                "history_first_at": first_at.map(format_iso_utc),
                "history_last_at": last_at.map(format_iso_utc),
                "uncertain": uncertain.len(),
                "complete": !more && uncertain.is_empty()
            },
            "uncertain": uncertain_slice,
            "uncertain_truncated": uncertain_truncated,
            "warnings": warnings,
            "timezone": zone_name,
            "timezone_source": tz_source,
            "sources": {
                "readings": snap.readings.state.as_str(),
                "window_ends": snap.window_ends.state.as_str(),
                "config": snap.config.state.as_str()
            },
            "source_mtime": mtime,
            "source_age_s": source_age_s,
            "scope": {
                "readings": "advisory_saved_local",
                "account_identity": "unverified",
                "samples": "recorded_only"
            }
        }),
        is_error: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const FIXED_NOW: f64 = 1_795_155_900.0; // 2026-11-20T06:25:00Z
    const GOLDEN_REL: &str = "src/tools/testdata/usage_history_page_golden.json";
    const BLESS_ENV: &str = "FW_MCP_BLESS_USAGE_HISTORY_GOLDEN";

    static TMP_ID: AtomicUsize = AtomicUsize::new(0);

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(label: &str) -> Self {
            let n = TMP_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "fw_mcp_uh_{}_{}_{}",
                std::process::id(),
                label,
                n
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp skill dir");
            Self(fs::canonicalize(&dir).unwrap_or(dir))
        }

        fn write(&self, rel: &str, content: &str) {
            fs::write(self.0.join(rel), content).expect("write fixture");
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Fixture exercising same-instant ties (within and across sources), out-of-order rows,
    /// duplicate times, an in-range DST-ambiguous row, an out-of-range ambiguous row, an
    /// ambiguous `recorded_at`, exact-UTC rows, and window ends with/without `recorded_at`.
    fn history_fixture(label: &str) -> Tmp {
        let tmp = Tmp::new(label);
        tmp.write("config.json", r#"{"timezone":"America/Los_Angeles"}"#);
        tmp.write(
            "readings.csv",
            "# comment line\n\
             2026-11-18 10:00:00, 20.0, 10.0\n\
             2026-11-18 10:00:00, RESET\n\
             2026-11-17 09:00:00, 18.0\n\
             2026-11-01 01:30:00, 12.5, 5.0\n\
             2025-11-02 01:30:00, 3.0\n\
             2026-11-19T10:00:00Z, 35.0, 15.0\n\
             2026-11-19 02:00:00, 30.0\n\
             2026-11-05 08:15:30.250000, 7.25, 1.5\n\
             2026-10-30 23:59:59, 4.0\n",
        );
        tmp.write(
            "window_ends.csv",
            "2026-11-18 10:00:00, 2026-11-18 10:01:00\n\
             2026-11-02 12:00:00, 2026-11-01 01:30:00\n\
             2026-11-19 15:00:00\n\
             2026-11-10 06:00:00Z, 2026-11-10T06:00:05Z\n",
        );
        tmp
    }

    fn call(dir: &Path, args: Value) -> Value {
        let Value::Object(map) = args else {
            panic!("args must be an object");
        };
        match handle_call(dir, &map, FIXED_NOW) {
            Ok(out) => {
                let mut payload = out.payload;
                // Source mtimes depend on when the fixture was written; everything else is
                // deterministic and compared byte-for-byte.
                if let Some(obj) = payload.as_object_mut() {
                    for key in ["source_mtime", "source_age_s"] {
                        if obj.contains_key(key) {
                            obj.insert(key.to_owned(), json!("<varies>"));
                        }
                    }
                }
                json!({"is_error": out.is_error, "payload": payload})
            }
            Err(BadArguments(msg)) => json!({"bad_arguments": msg}),
        }
    }

    fn range_args(format: &str, limit: usize) -> Value {
        json!({
            "start": "2026-10-25T00:00:00Z",
            "end": "2026-11-20T00:00:00Z",
            "limit": limit,
            "format": format
        })
    }

    fn next_cursor(case: &Value) -> Option<String> {
        case["payload"]["next_cursor"].as_str().map(str::to_owned)
    }

    /// Run every fixture case and return `(name, serialized response)` pairs in a fixed order.
    fn collect_cases() -> Vec<(String, Value)> {
        let tmp = history_fixture("golden");
        let dir = tmp.0.as_path();
        let mut cases: Vec<(String, Value)> = Vec::new();

        for format in ["full", "compact"] {
            // Walk every page: first, middle, final.
            let first = call(dir, range_args(format, 4));
            let mut cursor = next_cursor(&first);
            cases.push((format!("{format}_first_page"), first.clone()));
            let mut page_no = 2;
            while let Some(cur) = cursor {
                let page = call(dir, json!({"cursor": cur, "limit": 4, "format": format}));
                cursor = next_cursor(&page);
                let name = if cursor.is_none() {
                    "final_page".to_owned()
                } else {
                    format!("page_{page_no}")
                };
                cases.push((format!("{format}_{name}"), page));
                page_no += 1;
            }

            // Whole range in one max-size page.
            cases.push((
                format!("{format}_single_page"),
                call(dir, range_args(format, MAX_LIMIT)),
            ));

            // Empty range: no matched events, existing rows.
            cases.push((
                format!("{format}_none_in_range"),
                call(
                    dir,
                    json!({
                        "start": "2026-11-11T00:00:00Z",
                        "end": "2026-11-12T00:00:00Z",
                        "format": format
                    }),
                ),
            ));

            // Cursor-derived fixtures: exactly at the end, past the end, stale generation,
            // and a tampered seal.
            let token = next_cursor(&first).expect("first page must be partial");
            let decoded = decode_cursor(&token).expect("server cursor decodes");
            let matched = first["payload"]["coverage"]["matched"].as_u64().unwrap() as usize;
            let at_end = encode_cursor(&decoded.generation, decoded.start, decoded.end, matched);
            cases.push((
                format!("{format}_cursor_at_end"),
                call(dir, json!({"cursor": at_end, "limit": 4, "format": format})),
            ));
            let past_end =
                encode_cursor(&decoded.generation, decoded.start, decoded.end, matched + 1);
            cases.push((
                format!("{format}_invalid_cursor_past_end"),
                call(
                    dir,
                    json!({"cursor": past_end, "limit": 4, "format": format}),
                ),
            ));
            let stale = encode_cursor(&"0".repeat(32), decoded.start, decoded.end, 4);
            cases.push((
                format!("{format}_invalid_cursor_stale_generation"),
                call(dir, json!({"cursor": stale, "limit": 4, "format": format})),
            ));
            let mut tampered = token.clone();
            let last = tampered.pop().unwrap();
            tampered.push(if last == '0' { '1' } else { '0' });
            cases.push((
                format!("{format}_invalid_cursor_tampered"),
                call(
                    dir,
                    json!({"cursor": tampered, "limit": 4, "format": format}),
                ),
            ));
        }
        cases
    }

    #[test]
    fn usage_history_responses_match_byte_identical_golden() {
        let cases = collect_cases();
        let golden_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN_REL);

        if std::env::var_os(BLESS_ENV).is_some() {
            let mut obj = Map::new();
            for (name, value) in &cases {
                obj.insert(name.clone(), value.clone());
            }
            let text = serde_json::to_string_pretty(&Value::Object(obj)).unwrap() + "\n";
            fs::write(&golden_path, text).expect("write golden");
            return;
        }

        let raw = fs::read(&golden_path).expect("golden file present");
        let golden: Value = serde_json::from_slice(&raw).expect("golden is JSON");
        let golden = golden.as_object().expect("golden is an object");
        assert_eq!(
            golden.keys().cloned().collect::<Vec<_>>(),
            cases.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
            "golden case list drifted"
        );
        for (name, actual) in &cases {
            let expected = serde_json::to_string(&golden[name]).unwrap();
            let got = serde_json::to_string(actual).unwrap();
            assert_eq!(got, expected, "case {name} is not byte-identical to golden");
        }
    }

    /// The pre-change slice-and-clone page projection, kept as the reference for `take_page`.
    fn legacy_page(
        events: &[(i64, usize, Value)],
        position: usize,
        limit: usize,
    ) -> (Vec<Value>, Value, Value) {
        let page_end = (position + limit).min(events.len());
        let page = events[position..page_end]
            .iter()
            .map(|(_, _, ev)| ev.clone())
            .collect();
        let first = events
            .first()
            .and_then(|e| e.2.get("at"))
            .cloned()
            .unwrap_or(Value::Null);
        let last = events
            .last()
            .and_then(|e| e.2.get("at"))
            .cloned()
            .unwrap_or(Value::Null);
        (page, first, last)
    }

    #[test]
    fn take_page_moves_rows_identically_to_legacy_clone() {
        let ev = |at: &str, extra: Value| {
            let mut m = Map::new();
            m.insert("kind".to_owned(), json!("recorded_reading"));
            m.insert("at".to_owned(), json!(at));
            if let Value::Object(x) = extra {
                m.extend(x);
            }
            Value::Object(m)
        };
        // Insertion order deliberately unsorted with same-instant ties (broken by `order`).
        let mut events: Vec<(i64, usize, Value)> = vec![
            (
                30,
                0,
                ev(
                    "t30",
                    json!({"weekly_percent": 3.0, "session_percent": null}),
                ),
            ),
            (
                10,
                1,
                ev(
                    "t10",
                    json!({"weekly_percent": 1.0, "session_percent": 0.5}),
                ),
            ),
            (20, 2, ev("t20a", json!({"recorded_at": "r"}))),
            (20, 3, ev("t20b", json!({}))),
            (
                10,
                4,
                ev(
                    "t10b",
                    json!({"weekly_percent": 1.5, "session_percent": null}),
                ),
            ),
            (40, 5, ev("t40", json!({"recorded_at": null}))),
            (
                20,
                6,
                ev(
                    "t20c",
                    json!({"weekly_percent": 2.0, "session_percent": 2.0}),
                ),
            ),
        ];
        events.sort_by_key(|(instant, order, _)| (*instant, *order));

        for len in 0..=events.len() {
            let subset: Vec<(i64, usize, Value)> = events[..len].to_vec();
            for position in 0..=len {
                for limit in 1..=len + 2 {
                    let (want_rows, want_first, want_last) = legacy_page(&subset, position, limit);
                    let got = take_page(subset.clone(), position, limit);
                    assert_eq!(got.matched, len);
                    assert_eq!(got.first_at, want_first);
                    assert_eq!(got.last_at, want_last);
                    assert_eq!(
                        serde_json::to_string(&compact_rows(&got.rows)).unwrap(),
                        serde_json::to_string(&compact_rows(&want_rows)).unwrap(),
                        "compact len={len} position={position} limit={limit}"
                    );
                    assert_eq!(
                        serde_json::to_string(&Value::Array(got.rows)).unwrap(),
                        serde_json::to_string(&Value::Array(want_rows)).unwrap(),
                        "full len={len} position={position} limit={limit}"
                    );
                }
            }
        }
    }

    #[test]
    fn usage_history_fixture_covers_ties_warnings_and_paging() {
        let cases: BTreeMap<String, Value> = collect_cases().into_iter().collect();
        let first = &cases["full_first_page"]["payload"];
        assert_eq!(first["count"], 4);
        assert_eq!(first["partial"], true);
        let codes: Vec<&str> = first["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["code"].as_str())
            .collect();
        for code in [
            "uncertain_recorded_at",
            "out_of_order_rows",
            "duplicate_times",
            "uncertain_times_outside_range",
        ] {
            assert!(
                codes.contains(&code),
                "fixture must raise {code}: {codes:?}"
            );
        }
        // Same-instant ties keep input order across pages.
        let single = cases["full_single_page"]["payload"]["observations"]
            .as_array()
            .unwrap();
        let mut walked: Vec<Value> = Vec::new();
        let mut order = vec!["full_first_page".to_owned()];
        let mut n = 2;
        while cases.contains_key(&format!("full_page_{n}")) {
            order.push(format!("full_page_{n}"));
            n += 1;
        }
        order.push("full_final_page".to_owned());
        for name in &order {
            walked.extend(
                cases[name]["payload"]["observations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .cloned(),
            );
        }
        assert_eq!(
            &walked, single,
            "paging must reproduce the single-page order"
        );
        let ats: Vec<&str> = single.iter().map(|e| e["at"].as_str().unwrap()).collect();
        assert!(ats.windows(2).all(|w| w[0] <= w[1]));
        assert!(
            ats.windows(2).any(|w| w[0] == w[1]),
            "fixture must contain ties"
        );
        assert!(cases["full_final_page"]["payload"]["next_cursor"].is_null());
        assert_eq!(
            cases["full_invalid_cursor_past_end"]["payload"]["reason"],
            "restart_scan"
        );
        assert_eq!(
            cases["full_invalid_cursor_stale_generation"]["payload"]["reason"],
            "restart_scan"
        );
        assert!(cases["full_invalid_cursor_tampered"]["bad_arguments"].is_string());
        assert_eq!(cases["full_cursor_at_end"]["payload"]["count"], 0);
        assert_eq!(
            cases["compact_none_in_range"]["payload"]["reason"],
            "none_in_range"
        );
    }
}
