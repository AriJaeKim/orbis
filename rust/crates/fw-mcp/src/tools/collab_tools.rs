//! Agent-collab MCP tools: `collab_read`, `collab_post`, `collab_status`, `roster_status`,
//! `collab_headers`, and `collab_fetch`.
//!
//! Listed only when the server runs with `--collab-file PATH` (`ServerConfig::collab_file`). They
//! follow the Python collab server's contract (`agent-collab/scripts/collab_mcp.py`,
//! `agent-collab/scripts/collab.py`, `usage-ledger/scripts/collab_store.py`,
//! and `usage-ledger/scripts/collab_rules.py`): the same
//! arguments, limits, error texts, output keys, key order, and fail-closed safety invariants
//! (append-only file-locked writes, no symlink/reparse traversal, bounded entry bytes, secret
//! refusal).
//!
//! Settings are read from `<skill_dir>/config.json` on every call, as the Python server does:
//! `collab.store` "off" refuses every call (`reason: collab_off`), and `collab.headers` holds the
//! headers-first switches and limits (an invalid or unreadable block switches both off).

use crate::collab::{
    char_len, is_header_line, is_markdown_h3, load_channel, py_rstrip, py_splitlines, py_strip,
    take_chars, Channel, ChannelError, Section, BINDING_PREFIX, MAX_CHANNEL_BYTES, RECEIPT_PREFIX,
    TYPES,
};
use crate::sources::{
    append_regular_file, is_safe_path, is_windows_device_path, read_json_object,
    resolve_skill_root, AppendFileError, SourceState,
};
use crate::strict_json::{casefold, parse_strict_str, redact_secrets, MAX_FILE_JSON_DEPTH};
use crate::tools::{
    append_only_annotations, read_only_annotations, team_gate, BadArguments, ToolOutput,
};
use jiff::civil::DateTime;
use jiff::tz::{Offset, TimeZone};
use jiff::Timestamp;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

pub const READ_TOOL: &str = "collab_read";
pub const POST_TOOL: &str = "collab_post";
pub const STATUS_TOOL: &str = "collab_status";
pub const ROSTER_STATUS_TOOL: &str = "roster_status";
pub const HEADERS_TOOL: &str = "collab_headers";
pub const FETCH_TOOL: &str = "collab_fetch";
pub const TOOL_NAMES: [&str; 6] = [
    READ_TOOL,
    POST_TOOL,
    STATUS_TOOL,
    ROSTER_STATUS_TOOL,
    HEADERS_TOOL,
    FETCH_TOOL,
];

/// `initialize` instructions added when the collab tools are configured.
pub const INSTRUCTIONS: &str =
    " Agent-collab channel enabled: use collab_status, collab_read, collab_post, and roster_status.";
/// collab_mcp.HEADERS_HINT, added while collab_headers is listed.
pub const HEADERS_HINT: &str =
    " Use collab_headers to page or search, then collab_fetch for selected bodies.";

/// Characters of one heading-derived field (collab_mcp.FIELD_CAP).
pub const FIELD_CAP: usize = 300;
pub const READ_LAST: i64 = 20;
pub const READ_LAST_MAX: i64 = 200;
pub const BODY_CHARS: i64 = 4_000;
pub const BODY_CHARS_MAX: i64 = 20_000;
pub const READ_BODY_BUDGET: usize = 200_000;
pub const POST_BODY_MAX: i64 = 20_000;
pub const POST_FIELD_MAX: i64 = 200;
pub const SUMMARY_MAX: usize = 60;
pub const QUALIFIER_MAX: usize = 40;
pub const ID_MAX: i64 = 40;
/// Maximum UTF-8 bytes of a single formatted entry written by `collab_post`.
pub const POST_MAX_ENTRY_BYTES: usize = 64 * 1024;
pub const TYPE_FILTER_MAX: i64 = 20;
pub const STATUS_LAST: i64 = 10;
pub const STATUS_LAST_MAX: i64 = 50;
pub const STATUS_AGENTS_MAX: usize = 50;
pub const ADDRESSED_MAX: usize = 20;
pub const ADDRESSED_SCAN: usize = 50;
pub const FILTER_MAX: i64 = 60;
pub const FORMAT_MAX: i64 = 20;
pub const COMPACT: &str = "compact";
pub const IDENTITY: &str = "self-declared";
/// collab.MAX_COUNT: the largest count or index any argument may carry.
pub const MAX_COUNT: i128 = i64::MAX as i128;
/// Hex digits of a whole entry anchor (SHA-256).
pub const ANCHOR_HEX: usize = 64;

const LOCK_TIMEOUT_SECS: u64 = 15;
const LOCK_STALE_SECS: u64 = 30;
const LOCK_POLL_MS: u64 = 35;

const CODE_REFUSED: i64 = 1;
const CODE_BAD_INPUT: i64 = 2;
const CODE_SECRET: i64 = 3;
const CODE_LOCK: i64 = 4;
const CODE_IO: i64 = 5;
const CODE_STALE: i64 = 6;
const CODE_ROTATION_HOLD: i64 = 8;

const SEVERITIES: [&str; 4] = ["P0", "P1", "P2", "P3"];
const OUTCOMES: [&str; 4] = ["fixed", "declined", "needs-user", "duplicate"];
const MAX_ID_RANGE_SPAN: u32 = 50;

/// Legacy config section key for the internal roster rule (also accepts `"roster"`).
const ROSTER_SECTION_LEGACY: &str = concat!("ma", "i_roster");
const ROSTER_SECTION: &str = "roster";
const ROSTER_AGENT_LEGACY: &str = concat!("MA", "I");
const ROSTER_RECORD: &str = "FW-ROSTER";
const ROSTER_DEFAULT_TARGET: i64 = 5;
const ROSTER_DEFAULT_RESERVE: i64 = 1;
const ROSTER_DEFAULT_GRACE_S: i64 = 300;
const ROSTER_DEFAULT_COOLDOWN_S: i64 = 900;
const ROSTER_DEFAULT_ESCALATE_AFTER: i64 = 3;
const ROSTER_DEFAULT_REPORT_MAX_AGE_S: i64 = 14_400;
const ROSTER_DEFAULT_ROUTE_MAX_AGE_S: i64 = 600;
const MAX_ROSTER_COUNT: i64 = i32::MAX as i64;
const LAST_ROSTER_TIMESTAMP: f64 = 253_402_300_799.0; // 9999-12-31T23:59:59Z
const ROSTER_POOL_NAME: &str = "codex-teams";
const ROSTER_REPORT_TYPES: [&str; 5] = ["STATUS", "READY", "NOTE", "HANDOFF", "RESPONSE"];

const AGENT_DESCRIPTION: &str = "Roster prefix (self-declared on shared servers). Required unless --agent PREFIX pins and enforces it.";

const HISTORY_OK: &str = "ok";
const CURSOR_MISMATCH: &str = "cursor_mismatch";
const ROTATION_HOLD: &str = "rotation_hold";
const HOT_PART: i64 = 0;

const HEADERS_KEY: &str = "headers";
const HEADERS_SWITCH: &str = "enabled";
const FETCH_SWITCH: &str = "fetch_enabled";
const HEADERS_OFF: &str = "headers_off";
const FETCH_OFF: &str = "fetch_off";
const INVALID_CONFIG: &str = "invalid_config";
const CONFIG_UNREADABLE: &str = "config_unreadable";
const OFF_REASON: &str = "collab_off";
const STORE_OFF_MODE: &str = "off";
const STORE_MODES: [&str; 3] = ["off", "markdown", "indexed"];
const STORE_KEYS: [&str; 3] = ["mode", "rotation", "index_dir"];
const OWNER_NAMES: [&str; 2] = ["o", "owner"];

/// collab_store.HEADER_LIMITS, in its order, with each default, floor and optional ceiling.
const LIMITS: [(&str, i64, i64, Option<i64>); 9] = [
    ("page_size", 50, 1, None),
    ("page_size_max", 500, 1, None),
    ("preview_chars", 80, 0, None),
    ("preview_max", 500, 1, None),
    ("anchor_chars", 12, 1, Some(ANCHOR_HEX as i64)),
    ("field_chars", 200, 1, None),
    ("query_chars", 200, 1, None),
    ("fetch_max", 20, 1, None),
    ("fetch_chars", 100_000, 1, None),
];

/// True for a tool name this module answers.
pub fn is_collab_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

// ── settings ─────────────────────────────────────────────────────────────────

/// collab_store.HeaderSettings: the two switches and the limits.
#[derive(Debug, Clone)]
pub struct HeaderSettings {
    pub enabled: bool,
    pub fetch_enabled: bool,
    limits: [i64; 9],
    source: &'static str,
    error: Option<&'static str>,
    problems: Vec<String>,
}

impl Default for HeaderSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            fetch_enabled: true,
            limits: LIMITS.map(|(_, default, _, _)| default),
            source: "default",
            error: None,
            problems: Vec::new(),
        }
    }
}

impl HeaderSettings {
    fn off(error: &'static str, problems: Vec<String>) -> Self {
        Self {
            enabled: false,
            fetch_enabled: false,
            source: "config",
            error: Some(error),
            problems,
            ..Self::default()
        }
    }

    pub fn limit(&self, key: &str) -> i64 {
        LIMITS
            .iter()
            .position(|(k, ..)| *k == key)
            .map(|i| self.limits[i])
            .expect("known header limit")
    }

    fn usize_limit(&self, key: &str) -> usize {
        usize::try_from(self.limit(key)).unwrap_or(usize::MAX)
    }

    fn on(&self, switch: &str) -> bool {
        if switch == HEADERS_SWITCH {
            self.enabled
        } else {
            self.fetch_enabled
        }
    }

    /// HeaderSettings.status(): switches, limits, source, error, problems.
    pub fn status(&self) -> Value {
        let mut doc = Map::new();
        doc.insert(HEADERS_SWITCH.into(), json!(self.enabled));
        doc.insert(FETCH_SWITCH.into(), json!(self.fetch_enabled));
        for (i, (key, ..)) in LIMITS.iter().enumerate() {
            doc.insert((*key).into(), json!(self.limits[i]));
        }
        doc.insert("source".into(), json!(self.source));
        doc.insert("error".into(), json!(self.error));
        doc.insert("problems".into(), json!(self.problems));
        Value::Object(doc)
    }

    /// The refusal for a switched-off feature (collab_store.HeadersOff).
    fn off_doc(&self, switch: &str) -> Value {
        let reason = if switch == HEADERS_SWITCH {
            HEADERS_OFF
        } else {
            FETCH_OFF
        };
        let error = if self.problems.is_empty() {
            let verb = if switch == HEADERS_SWITCH {
                "headers"
            } else {
                "fetch"
            };
            format!(
                "collab.{HEADERS_KEY}.{switch} is false: `collab.py {verb} --set-enabled on` turns it on"
            )
        } else {
            format!(
                "collab.{HEADERS_KEY} is off until config.json is fixed: {}",
                self.problems.join("; ")
            )
        };
        json!({"ok": false, "reason": reason, "error": error, "headers": self.status()})
    }
}

fn header_keys() -> Vec<&'static str> {
    let mut keys = vec![HEADERS_SWITCH, FETCH_SWITCH];
    keys.extend(LIMITS.iter().map(|(k, ..)| *k));
    keys
}

/// A JSON whole number (not a bool, not a float) as i128.
fn json_int(value: &Value) -> Option<i128> {
    let n = value.as_number()?;
    n.as_i64()
        .map(i128::from)
        .or_else(|| n.as_u64().map(i128::from))
}

/// collab_store.headers_problems.
fn headers_problems(col: &Map<String, Value>) -> Vec<String> {
    let Some(hd) = col.get(HEADERS_KEY).filter(|v| !v.is_null()) else {
        return Vec::new();
    };
    let keys = header_keys();
    let known = keys.join(", ");
    let Some(hd) = hd.as_object() else {
        return vec![format!(
            "collab.{HEADERS_KEY} must be an object (keys: {known})"
        )];
    };
    let mut unknown: Vec<&String> = hd.keys().filter(|k| !keys.contains(&k.as_str())).collect();
    unknown.sort();
    let mut out: Vec<String> = unknown
        .into_iter()
        .map(|k| format!("collab.{HEADERS_KEY}.{k} is not a known key (known: {known})"))
        .collect();
    for switch in [HEADERS_SWITCH, FETCH_SWITCH] {
        if hd.get(switch).is_some_and(|v| !v.is_boolean()) {
            out.push(format!(
                "collab.{HEADERS_KEY}.{switch} must be true or false"
            ));
        }
    }
    for (key, _, floor, ceiling) in LIMITS {
        let Some(v) = hd.get(key) else { continue };
        let ok = json_int(v)
            .is_some_and(|n| n >= i128::from(floor) && ceiling.is_none_or(|c| n <= i128::from(c)));
        if !ok {
            let top = ceiling.map(|c| format!(" to {c}")).unwrap_or_default();
            out.push(format!(
                "collab.{HEADERS_KEY}.{key} must be a whole number from {floor}{top}"
            ));
        }
    }
    if out.is_empty() {
        let lim = |key: &str| {
            hd.get(key).and_then(json_int).unwrap_or_else(|| {
                i128::from(LIMITS.iter().find(|(k, ..)| *k == key).map_or(0, |l| l.1))
            })
        };
        for (low, high) in [
            ("page_size", "page_size_max"),
            ("preview_chars", "preview_max"),
        ] {
            if lim(low) > lim(high) {
                out.push(format!("collab.{HEADERS_KEY}.{low} must not exceed {high}"));
            }
        }
    }
    out
}

fn settings_from_block(col: Option<&Map<String, Value>>) -> HeaderSettings {
    let Some(col) = col else {
        return HeaderSettings::default();
    };
    let Some(hd) = col.get(HEADERS_KEY).filter(|v| !v.is_null()) else {
        return HeaderSettings::default();
    };
    let problems = headers_problems(col);
    if !problems.is_empty() {
        return HeaderSettings::off(INVALID_CONFIG, problems);
    }
    let hd = hd.as_object().expect("checked by headers_problems");
    let mut hs = HeaderSettings {
        source: "config",
        ..HeaderSettings::default()
    };
    hs.enabled = hd
        .get(HEADERS_SWITCH)
        .and_then(Value::as_bool)
        .unwrap_or(true);
    hs.fetch_enabled = hd
        .get(FETCH_SWITCH)
        .and_then(Value::as_bool)
        .unwrap_or(true);
    for (i, (key, ..)) in LIMITS.iter().enumerate() {
        if let Some(n) = hd.get(*key).and_then(json_int) {
            hs.limits[i] = i64::try_from(n).unwrap_or(i64::MAX);
        }
    }
    hs
}

/// The collab.store setting, as far as this read-only server needs it: on, or off with its status.
#[derive(Debug, Clone)]
enum StoreSetting {
    On,
    Off { index_dir: Value, rotation: Value },
}

fn store_problem(st: &Value) -> bool {
    match st {
        Value::String(s) => !STORE_MODES.contains(&s.as_str()),
        Value::Object(m) => {
            m.keys().any(|k| !STORE_KEYS.contains(&k.as_str()))
                || m.get("mode")
                    .is_some_and(|v| !v.as_str().is_some_and(|s| STORE_MODES.contains(&s)))
                || m.get("rotation")
                    .is_some_and(|v| !v.is_null() && !v.is_boolean())
                || m.get("index_dir").is_some_and(|v| match v {
                    Value::Null => false,
                    Value::String(s) => {
                        let s = py_strip(s);
                        s.is_empty() || !Path::new(s).is_absolute()
                    }
                    _ => true,
                })
        }
        _ => true,
    }
}

fn store_from_block(col: Option<&Map<String, Value>>) -> StoreSetting {
    let Some(st) = col.and_then(|c| c.get("store")).filter(|v| !v.is_null()) else {
        return StoreSetting::On;
    };
    if store_problem(st) {
        return StoreSetting::On; // an invalid setting falls back to plain Markdown: on
    }
    match st {
        Value::String(s) if s == STORE_OFF_MODE => StoreSetting::Off {
            index_dir: Value::Null,
            rotation: Value::Null,
        },
        Value::Object(m) if m.get("mode").and_then(Value::as_str) == Some(STORE_OFF_MODE) => {
            StoreSetting::Off {
                index_dir: m
                    .get("index_dir")
                    .and_then(Value::as_str)
                    .map_or(Value::Null, |s| json!(py_strip(s))),
                rotation: m.get("rotation").cloned().unwrap_or(Value::Null),
            }
        }
        _ => StoreSetting::On,
    }
}

/// Both settings from `<skill_dir>/config.json` (read on every call).
fn load_settings(skill_dir: &Path) -> (HeaderSettings, StoreSetting) {
    let (cfg, errors) = team_gate::load_config(skill_dir);
    let missing_dir = resolve_skill_root(skill_dir).is_none() && !skill_dir.exists();
    if !errors.is_empty() && !missing_dir {
        let problems = vec![format!("config.json can not be read ({CONFIG_UNREADABLE})")];
        return (
            HeaderSettings::off(CONFIG_UNREADABLE, problems),
            StoreSetting::On,
        );
    }
    let col = cfg.get("collab").and_then(Value::as_object);
    (settings_from_block(col), store_from_block(col))
}

fn posix(path: &Path) -> String {
    let shown = path.display().to_string();
    if cfg!(windows) {
        shown.replace('\\', "/")
    } else {
        shown
    }
}

fn store_off_doc(tool: &str, channel: &Path, index_dir: &Value, rotation: &Value) -> Value {
    json!({
        "ok": false,
        "reason": OFF_REASON,
        "error": format!(
            "collab store is off for {} (config.json collab.store); {tool} skipped, nothing read or written",
            posix(channel)
        ),
        "store": {
            "mode": STORE_OFF_MODE, "configured": true, "setting": STORE_OFF_MODE, "source": "config",
            "backend": null, "state": STORE_OFF_MODE, "reason": OFF_REASON, "index": null,
            "index_dir": index_dir, "rotation": rotation
        }
    })
}

// ── arguments ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Object,
    List,
    Bool,
    Int,
    Str,
}

/// One argument's kind and bounds (strings and lists: length; ints: value).
#[derive(Debug, Clone, Copy)]
struct Spec {
    name: &'static str,
    kind: Kind,
    low: i128,
    high: Option<i128>,
}

const fn spec(name: &'static str, kind: Kind, low: i128, high: Option<i128>) -> Spec {
    Spec {
        name,
        kind,
        low,
        high,
    }
}

fn bad(tool: &str, message: impl std::fmt::Display) -> BadArguments {
    BadArguments(format!("{tool}: {message}"))
}

/// collab_mcp.check_args. Messages name only the argument, never echo its value.
fn check_args(tool: &str, args: &Map<String, Value>, specs: &[Spec]) -> Result<(), BadArguments> {
    for (key, value) in args {
        let Some(s) = specs.iter().find(|s| s.name == key) else {
            return Err(bad(tool, "unknown argument (see the tool schema)"));
        };
        let name = s.name;
        let high = s.high.unwrap_or(MAX_COUNT);
        if value.is_null() {
            return Err(bad(
                tool,
                format_args!("{name} must not be null (leave it out instead)"),
            ));
        }
        match s.kind {
            Kind::Object if !value.is_object() => {
                return Err(bad(tool, format_args!("{name} must be an object")));
            }
            Kind::List => {
                let ok = value
                    .as_array()
                    .is_some_and(|a| (s.low..=high).contains(&(a.len() as i128)));
                if !ok {
                    return Err(bad(
                        tool,
                        format_args!("{name} must be a list of {}-{high} items", s.low),
                    ));
                }
            }
            Kind::Bool if !value.is_boolean() => {
                return Err(bad(tool, format_args!("{name} must be a boolean")));
            }
            Kind::Int => {
                let Some(n) = json_int(value) else {
                    return Err(bad(tool, format_args!("{name} must be an integer")));
                };
                if n < s.low || s.high.is_some_and(|h| n > h) {
                    let range = match s.high {
                        Some(h) => format!("{}-{h}", s.low),
                        None => format!(">= {}", s.low),
                    };
                    return Err(bad(tool, format_args!("{name} must be {range}")));
                }
                if n > MAX_COUNT {
                    return Err(bad(tool, format_args!("{name} must be <= {MAX_COUNT}")));
                }
            }
            Kind::Str => {
                let Some(text) = value.as_str() else {
                    return Err(bad(tool, format_args!("{name} must be a string")));
                };
                if !(s.low..=high).contains(&(char_len(text) as i128)) {
                    return Err(bad(
                        tool,
                        format_args!("{name} must be {}-{high} characters", s.low),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// collab_mcp.compact_format: whether format="compact" was asked for.
fn compact_format(tool: &str, args: &Map<String, Value>) -> Result<bool, BadArguments> {
    match args.get("format") {
        None => Ok(false),
        Some(v) if v.as_str() == Some(COMPACT) => Ok(true),
        Some(_) => Err(bad(tool, "format must be compact")),
    }
}

fn without_format(args: &Map<String, Value>) -> Map<String, Value> {
    args.iter()
        .filter(|(k, _)| k.as_str() != "format")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn as_count(value: Option<&Value>) -> Option<i128> {
    value.and_then(json_int)
}

fn as_usize(n: i128) -> usize {
    usize::try_from(n.max(0)).unwrap_or(usize::MAX)
}

fn prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\A(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3})\z")
            .expect("prefix regex")
    })
}

fn legacy_question_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[Qq][0-9]*\z").expect("question regex"))
}

/// collab.valid_prefix for the optional `agent` argument: a Roster prefix, upper-cased.
fn resolve_agent(value: Option<&Value>) -> Result<Option<String>, BadArguments> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(raw) = value.as_str() else {
        return Err(BadArguments("agent must be a string".to_owned()));
    };
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(BadArguments(
            "agent contains a line break or control character; it must be one line".to_owned(),
        ));
    }
    let v = py_strip(raw);
    if OWNER_NAMES.contains(&casefold(v).as_str()) {
        return Err(BadArguments(
            "agent is reserved for the owner: post under your own Roster prefix".to_owned(),
        ));
    }
    if legacy_question_re().is_match(v) {
        return Err(BadArguments(
            "agent is reserved for legacy question IDs (PROTOCOL §2)".to_owned(),
        ));
    }
    if !prefix_re().is_match(v) {
        return Err(BadArguments(
            "agent must be your Roster prefix: 1-4 alphanumeric characters starting with a letter, or a two-letter orchestrator prefix followed by -ORCH"
                .to_owned(),
        ));
    }
    Ok(Some(v.to_uppercase()))
}

// ── rows ─────────────────────────────────────────────────────────────────────

fn cap(text: &str, cut: &mut bool) -> String {
    let (kept, was_cut) = take_chars(text, FIELD_CAP);
    *cut |= was_cut;
    kept.to_owned()
}

/// collab_mcp.canonical_heading over a row's own fields (`id` / `qualifier` may be null or "").
fn canonical_heading(row: &Map<String, Value>) -> String {
    let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("");
    let mut heading = format!(
        "### [{}] {} · {}",
        text("agent"),
        text("time"),
        text("type")
    );
    if !text("id").is_empty() {
        heading.push(' ');
        heading.push_str(text("id"));
    }
    if !text("qualifier").is_empty() {
        heading.push_str(" · ");
        heading.push_str(text("qualifier"));
    }
    if !text("summary").is_empty() {
        heading.push_str(" — ");
        heading.push_str(text("summary"));
    }
    heading
}

/// collab_mcp.entry_view without a body (collab_status rows).
fn entry_view(index: usize, s: &Section, headings: bool) -> Map<String, Value> {
    entry_view_with_body(index, s, None, headings, false)
}

/// collab_mcp.entry_view with optional body truncation (`collab_read` rows).
fn entry_view_with_body(
    index: usize,
    s: &Section,
    body_limit: Option<usize>,
    headings: bool,
    verbose: bool,
) -> Map<String, Value> {
    let mut cut = false;
    let mut row = Map::new();
    row.insert("index".into(), json!(index));
    row.insert("agent".into(), json!(cap(&s.agent, &mut cut)));
    row.insert("time".into(), json!(cap(&s.when, &mut cut)));
    row.insert("type".into(), json!(s.type_));
    row.insert("id".into(), json!(cap(&s.ident, &mut cut)));
    row.insert("qualifier".into(), json!(cap(&s.qualifier, &mut cut)));
    row.insert("summary".into(), json!(cap(&s.summary, &mut cut)));
    row.insert("heading".into(), json!(cap(&s.heading, &mut cut)));
    row.insert("line".into(), json!(s.line_no));
    if !headings
        && !cut
        && row.get("heading").and_then(Value::as_str) == Some(&canonical_heading(&row))
    {
        row.shift_remove("heading");
    }
    let mut body_cut = false;
    if let Some(limit) = body_limit {
        let body = if verbose {
            s.body_text()
        } else {
            s.visible_text()
        };
        let total_chars = char_len(&body);
        let (kept, was_cut) = take_chars(&body, limit);
        row.insert("body".into(), json!(kept));
        row.insert("body_chars".into(), json!(total_chars));
        body_cut = was_cut;
    }
    row.insert("truncated".into(), json!(cut || body_cut));
    row
}

/// collab_mcp.table: first-seen columns, positional values, null where a row lacks a key.
fn table(rows: &[Map<String, Value>]) -> Value {
    let mut columns: Vec<String> = Vec::new();
    for row in rows {
        for key in row.keys() {
            if !columns.contains(key) {
                columns.push(key.clone());
            }
        }
    }
    let values: Vec<Value> = rows
        .iter()
        .map(|row| {
            Value::Array(
                columns
                    .iter()
                    .map(|c| row.get(c).cloned().unwrap_or(Value::Null))
                    .collect(),
            )
        })
        .collect();
    json!({"columns": columns, "rows": values})
}

/// The body preview: receipt-free words joined by single spaces.
fn flat_preview(text: &str) -> String {
    py_splitlines(text)
        .into_iter()
        .filter(|line| {
            let lead = line.trim_start_matches(crate::collab::is_py_space);
            !(lead.starts_with(RECEIPT_PREFIX) || lead.starts_with(BINDING_PREFIX))
        })
        .flat_map(|line| {
            line.split(crate::collab::is_py_space)
                .filter(|w| !w.is_empty())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// ChannelStore._header: one entry's header row, no body.
fn header_row(
    hs: &HeaderSettings,
    index: usize,
    s: &Section,
    preview: usize,
    headings: bool,
) -> Map<String, Value> {
    let text = s.visible_text();
    let anchor = s.anchor();
    let (short, _) = take_chars(&anchor, hs.usize_limit("anchor_chars"));
    let opt = |v: &str| if v.is_empty() { Value::Null } else { json!(v) };
    let mut row = Map::new();
    row.insert("index".into(), json!(index));
    row.insert("anchor".into(), json!(short));
    row.insert("agent".into(), json!(s.agent));
    row.insert("time".into(), json!(s.when));
    row.insert("type".into(), json!(s.type_));
    row.insert("id".into(), opt(&s.ident));
    row.insert("qualifier".into(), opt(&s.qualifier));
    row.insert("summary".into(), json!(s.summary));
    row.insert("part".into(), json!(HOT_PART));
    row.insert("archive".into(), Value::Null);
    row.insert("line".into(), json!(s.line_no));
    row.insert("body_chars".into(), json!(char_len(&text)));
    if headings {
        row.insert(
            "heading".into(),
            json!(crate::collab::py_rstrip(&s.heading)),
        );
    }
    if preview > 0 {
        let flat = flat_preview(&text);
        let (kept, cut) = take_chars(&flat, preview);
        row.insert("preview".into(), json!(kept));
        row.insert("truncated".into(), json!(cut));
    }
    row
}

fn channel_error(err: &ChannelError) -> ToolOutput {
    let message = match err {
        ChannelError::Read(m) | ChannelError::RotationHold(m) => m,
    };
    ToolOutput {
        payload: json!({"ok": false, "error": message}),
        is_error: true,
    }
}

// ── collab_status ────────────────────────────────────────────────────────────

const STATUS_SPEC: [Spec; 5] = [
    spec("agent", Kind::Str, 1, Some(FILTER_MAX as i128)),
    spec("last", Kind::Int, 1, Some(STATUS_LAST_MAX as i128)),
    spec("addressed", Kind::Bool, 0, None),
    spec("headings", Kind::Bool, 0, None),
    spec("format", Kind::Str, 1, Some(FORMAT_MAX as i128)),
];

/// The addressed-to-me heuristics of collab_mcp.addressed_reasons (lookarounds as edge classes).
struct AddressRules {
    tagged_text: Regex,
    tagged_body: Regex,
    addressed_body: Regex,
    addressed_text: Regex,
    named: Option<Regex>,
    /// `ME\d` at the start of an upper-cased id (Unicode decimal digits, as Python's `\d`).
    numbered: Regex,
}

impl AddressRules {
    fn new(me: &str) -> Self {
        let e = regex::escape(me);
        let build = |pattern: String| Regex::new(&pattern).expect("addressed regex");
        Self {
            tagged_text: build(format!(r"(?i)(?:\A|[^A-Za-z0-9])@{e}(?:[^A-Za-z0-9]|\z)")),
            tagged_body: build(format!(r"(?i)\[{e}\]")),
            addressed_body: build(format!(r"(?im)^[ \t>*-]*(?:to:?[ \t]+)?{e}[:,](?:[ \t]|$)")),
            addressed_text: build(format!(
                r"(?i:\b(?:to|for|cc|ask|asking))[ \t]+{e}(?:[^A-Za-z0-9:/\\]|\z)"
            )),
            named: (me.chars().count() > 1)
                .then(|| build(format!(r"(?:\A|[^A-Za-z0-9]){e}(?:[^A-Za-z0-9]|\z)"))),
            numbered: build(format!(r"\A{e}\d")),
        }
    }

    fn reasons(&self, s: &Section, me: &str) -> Vec<&'static str> {
        let body = s.body_text();
        let text = format!("{}\n{}", s.heading, body);
        let mut why = BTreeSet::new();
        if self.tagged_text.is_match(&text) || self.tagged_body.is_match(&body) {
            why.insert("tagged");
        }
        if self.addressed_body.is_match(&body) || self.addressed_text.is_match(&text) {
            why.insert("addressed");
        }
        if self.named.as_ref().is_some_and(|re| re.is_match(&text)) {
            why.insert("named");
        }
        let ident = s.ident.to_uppercase();
        let answers = ident.starts_with(&format!("{me}-Q")) || self.numbered.is_match(&ident);
        if matches!(s.type_.as_str(), "ANSWER" | "RESPONSE") && answers {
            why.insert("answers_yours");
        }
        why.into_iter().collect()
    }
}

fn collab_status(channel: &Path, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    check_args(STATUS_TOOL, args, &STATUS_SPEC)?;
    let compact = compact_format(STATUS_TOOL, args)?;
    let args = without_format(args);
    let headings = args
        .get("headings")
        .and_then(Value::as_bool)
        .unwrap_or(!compact);
    let me = resolve_agent(args.get("agent"))?;
    let last = as_usize(as_count(args.get("last")).unwrap_or(i128::from(STATUS_LAST)));
    let ch: Channel = match load_channel(channel) {
        Ok(ch) => ch,
        Err(e) => return Ok(channel_error(&e)),
    };
    let entries = ch.parsed.entries();
    let total = entries.len();

    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut last_pos: HashMap<String, usize> = HashMap::new();
    for (i, s) in entries.iter().enumerate() {
        let upper = s.agent.to_uppercase();
        let key = take_chars(&upper, FIELD_CAP).0.to_owned();
        *counts.entry(key.clone()).or_default() += 1;
        last_pos.insert(key, i);
    }
    let mut recent: Vec<(&String, &usize)> = last_pos.iter().collect();
    recent.sort_by(|a, b| b.1.cmp(a.1));
    recent.truncate(STATUS_AGENTS_MAX);
    let mut agents = Map::new();
    let mut agent_rows = Vec::new();
    for (key, &pos) in &recent {
        let (when, _) = take_chars(&entries[pos].when, FIELD_CAP);
        let doc = json!({"entries": counts[*key], "last_index": pos, "last_time": when});
        let mut row = Map::new();
        row.insert("agent".into(), json!(key));
        if let Value::Object(fields) = &doc {
            row.extend(fields.clone());
        }
        agent_rows.push(row);
        agents.insert((*key).clone(), doc);
    }
    let last_rows: Vec<Map<String, Value>> = (total.saturating_sub(last)..total)
        .map(|i| entry_view(i, entries[i], headings))
        .collect();

    let mut result = Map::new();
    result.insert("ok".into(), json!(true));
    result.insert("channel".into(), json!(channel.display().to_string()));
    result.insert("size_bytes".into(), json!(ch.size_bytes));
    result.insert("mtime".into(), json!(ch.mtime));
    result.insert("total_entries".into(), json!(total));
    result.insert("next_since".into(), json!(total));
    result.insert(
        "unparsed_headings".into(),
        json!(ch.parsed.unparsed_headings()),
    );
    result.insert(
        "last".into(),
        if compact {
            table(&last_rows)
        } else {
            json!(last_rows)
        },
    );
    result.insert(
        "agents".into(),
        if compact {
            table(&agent_rows)
        } else {
            Value::Object(agents)
        },
    );
    result.insert(
        "agents_truncated".into(),
        json!(counts.len() > recent.len()),
    );
    result.insert("me".into(), json!(me));
    result.insert("identity".into(), json!(IDENTITY));
    result.insert("my_last_index".into(), Value::Null);
    result.insert("addressed_to_me".into(), Value::Null);
    // Ack suppression lives in the Python server's state folder; unknown is never reported as 0.
    result.insert(
        "ack_suppression".into(),
        json!({"enabled": null, "suppressed_total": null}),
    );
    if let Some(me) = me.filter(|_| {
        args.get("addressed")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }) {
        let mine: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, s)| s.agent.to_uppercase() == me)
            .map(|(i, _)| i)
            .collect();
        let start = mine
            .last()
            .map_or(total.saturating_sub(ADDRESSED_SCAN), |m| m + 1);
        let rules = AddressRules::new(&me);
        let mut hits = Vec::new();
        for (i, s) in entries.iter().enumerate().skip(start) {
            if s.agent.to_uppercase() == me {
                continue;
            }
            let why = rules.reasons(s, &me);
            if !why.is_empty() {
                let mut row = entry_view(i, s, headings);
                row.insert("why".into(), json!(why));
                hits.push(row);
            }
        }
        let more = hits.len() > ADDRESSED_MAX;
        let kept = hits.split_off(hits.len().saturating_sub(ADDRESSED_MAX));
        result.insert("my_last_index".into(), json!(mine.last()));
        result.insert("addressed_scanned_from".into(), json!(start));
        result.insert(
            "addressed_to_me".into(),
            if compact { table(&kept) } else { json!(kept) },
        );
        result.insert("addressed_more".into(), json!(more));
    }
    Ok(ToolOutput {
        payload: Value::Object(result),
        is_error: false,
    })
}

// ── collab_headers ───────────────────────────────────────────────────────────

fn headers_spec(hs: &HeaderSettings) -> [Spec; 10] {
    let field = i128::from(hs.limit("field_chars"));
    [
        spec("since", Kind::Int, 0, None),
        spec("until", Kind::Int, 0, None),
        spec("cursor", Kind::Object, 0, None),
        spec(
            "limit",
            Kind::Int,
            1,
            Some(i128::from(hs.limit("page_size_max"))),
        ),
        spec("agent", Kind::Str, 1, Some(field)),
        spec("type", Kind::Str, 1, Some(field)),
        spec(
            "query",
            Kind::Str,
            1,
            Some(i128::from(hs.limit("query_chars"))),
        ),
        spec("search_body", Kind::Bool, 0, None),
        spec(
            "preview",
            Kind::Int,
            0,
            Some(i128::from(hs.limit("preview_max"))),
        ),
        spec("headings", Kind::Bool, 0, None),
    ]
}

/// ChannelStore._text_arg: stripped text of 1..=most characters.
fn text_arg(
    tool: &str,
    name: &str,
    value: Option<&Value>,
    most: i64,
) -> Result<Option<String>, BadArguments> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value.as_str() {
        Some(s) if !py_strip(s).is_empty() && char_len(s) as i128 <= i128::from(most) => {
            Ok(Some(py_strip(s).to_owned()))
        }
        _ => Err(bad(
            tool,
            format_args!("{name} must be text of 1 to {most} characters"),
        )),
    }
}

/// Cursor.from_json: `{index, anchor}` with a null anchor exactly at index 0.
fn parse_cursor(doc: &Map<String, Value>) -> Result<(usize, Option<String>), BadArguments> {
    let is_pair = doc.len() == 2 && doc.contains_key("index") && doc.contains_key("anchor");
    if !is_pair {
        return Err(bad(
            HEADERS_TOOL,
            "cursor must be a cursor a headers read returned, or a saved bridge cursor",
        ));
    }
    let malformed = || {
        bad(
            HEADERS_TOOL,
            format_args!(
                "cursor must be {{\"index\": N, \"anchor\": {ANCHOR_HEX} hex digits, or null at 0}}"
            ),
        )
    };
    let index = json_int(&doc["index"])
        .filter(|n| (0..=MAX_COUNT).contains(n))
        .ok_or_else(malformed)?;
    let anchor = &doc["anchor"];
    if index == 0 {
        return if anchor.is_null() {
            Ok((0, None))
        } else {
            Err(malformed())
        };
    }
    match anchor.as_str() {
        Some(a)
            if a.len() == ANCHOR_HEX
                && a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Ok((as_usize(index), Some(a.to_owned())))
        }
        _ => Err(malformed()),
    }
}

fn cursor_json(entries: &[&Section], next: usize) -> Value {
    let anchor = next.checked_sub(1).map(|i| entries[i].anchor());
    json!({"index": next, "anchor": anchor})
}

fn headers_base() -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("state".into(), json!(HISTORY_OK));
    out.insert("reason".into(), Value::Null);
    out.insert("total_entries".into(), Value::Null);
    out.insert("returned".into(), json!(0));
    out.insert("more".into(), json!(false));
    out.insert("next_since".into(), Value::Null);
    out.insert("prev_until".into(), Value::Null);
    out.insert("cursor".into(), Value::Null);
    out.insert("since_beyond_end".into(), json!(false));
    out.insert("entries".into(), json!([]));
    out
}

fn with_channel(mut out: Map<String, Value>, channel: &Path, is_error: bool) -> ToolOutput {
    out.insert("channel".into(), json!(channel.display().to_string()));
    ToolOutput {
        payload: Value::Object(out),
        is_error,
    }
}

fn collab_headers(
    channel: &Path,
    hs: &HeaderSettings,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    let tool = HEADERS_TOOL;
    let compact = compact_format(tool, args)?;
    let args = without_format(args);
    if !hs.on(HEADERS_SWITCH) {
        return Ok(ToolOutput {
            payload: hs.off_doc(HEADERS_SWITCH),
            is_error: false,
        });
    }
    check_args(tool, &args, &headers_spec(hs))?;
    let loaded = load_channel(channel);
    if let Err(e @ ChannelError::Read(_)) = &loaded {
        return Ok(channel_error(e));
    }
    let type_ = match args.get("type").and_then(Value::as_str) {
        Some(t) => {
            let t = py_strip(t).to_uppercase();
            if !TYPES.contains(&t.as_str()) {
                return Err(bad(
                    tool,
                    format_args!("type must be one of {}", TYPES.join(", ")),
                ));
            }
            Some(t)
        }
        None => None,
    };
    let limit = as_usize(as_count(args.get("limit")).unwrap_or(i128::from(hs.limit("page_size"))));
    let preview =
        as_usize(as_count(args.get("preview")).unwrap_or(i128::from(hs.limit("preview_chars"))));
    let since = as_count(args.get("since"));
    let until = as_count(args.get("until"));
    let agent = text_arg(tool, "agent", args.get("agent"), hs.limit("field_chars"))?;
    let query = text_arg(tool, "query", args.get("query"), hs.limit("query_chars"))?;
    let search_body = args
        .get("search_body")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let headings = args
        .get("headings")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let cursor_arg = args.get("cursor");
    if cursor_arg.is_some() && since.is_some() {
        return Err(bad(tool, "pass since or cursor, not both"));
    }
    if let (Some(s), Some(u)) = (since, until) {
        if u < s {
            return Err(bad(tool, "until must not be below since"));
        }
    }
    let cursor = match cursor_arg.and_then(Value::as_object) {
        Some(doc) => Some(parse_cursor(doc)?),
        None => None,
    };
    let mut out = headers_base();
    let ch = match loaded {
        Ok(ch) => ch,
        Err(ChannelError::RotationHold(reason)) | Err(ChannelError::Read(reason)) => {
            out.insert("ok".into(), json!(false));
            out.insert("state".into(), json!(ROTATION_HOLD));
            out.insert("reason".into(), json!(reason));
            out.insert("cursor".into(), cursor_arg.cloned().unwrap_or(Value::Null));
            return Ok(with_channel(out, channel, true));
        }
    };
    let entries = ch.parsed.entries();
    let total = entries.len();
    out.insert("total_entries".into(), json!(total));

    let start: Option<usize> = match &cursor {
        Some((index, _)) => Some(*index),
        None => since.map(as_usize),
    };
    let forward = start.is_some();
    let until = until.map(as_usize);
    let (lower, end) = match start {
        Some(st) => {
            let lower = st.min(total).saturating_sub(1);
            let end = until.map_or(total, |u| u.max(st).min(total));
            (lower, end)
        }
        None => {
            let end = until.map_or(total, |u| u.min(total));
            let filtered = agent.is_some() || type_.is_some() || query.is_some();
            (
                if filtered {
                    0
                } else {
                    end.saturating_sub(limit)
                },
                end,
            )
        }
    };
    if let Some((index, Some(anchor))) = &cursor {
        if *index > total || entries[*index - 1].anchor() != *anchor {
            out.insert("state".into(), json!(CURSOR_MISMATCH));
            out.insert(
                "reason".into(),
                json!("the entry before the cursor is not there"),
            );
            out.insert("next_since".into(), json!(total));
            out.insert("cursor".into(), cursor_json(&entries, total));
            return Ok(with_channel(out, channel, false));
        }
    }
    let lo = if forward { start.unwrap_or(0) } else { lower };
    let folded_agent = agent.as_deref().map(casefold);
    let folded_query = query.as_deref().map(casefold);
    let hit = |s: &Section| -> Option<Vec<&'static str>> {
        if folded_agent
            .as_ref()
            .is_some_and(|a| casefold(&s.agent) != *a)
        {
            return None;
        }
        if type_.as_ref().is_some_and(|t| s.type_ != *t) {
            return None;
        }
        let Some(q) = &folded_query else {
            return Some(Vec::new());
        };
        let mut where_ = Vec::new();
        if casefold(&s.heading).contains(q.as_str()) {
            where_.push("heading");
        }
        if search_body && casefold(&s.body_text()).contains(q.as_str()) {
            where_.push("body");
        }
        (!where_.is_empty()).then_some(where_)
    };
    let matched: Vec<(usize, Vec<&'static str>)> = (lo..end.max(lo))
        .filter_map(|i| hit(entries[i]).map(|h| (i, h)))
        .collect();
    let chosen: &[(usize, Vec<&'static str>)] = if forward {
        &matched[..matched.len().min(limit)]
    } else {
        &matched[matched.len().saturating_sub(limit)..]
    };
    let more = matched.len() > limit || (!forward && lower > 0);
    let next = match chosen.last() {
        Some((i, _)) if forward && matched.len() > limit => i + 1,
        _ => end,
    };
    let first = chosen.first().map_or(lo, |(i, _)| *i);
    let mut rows: Vec<Map<String, Value>> = chosen
        .iter()
        .map(|(i, where_)| {
            let mut row = header_row(hs, *i, entries[*i], preview, headings);
            if query.is_some() {
                row.insert("hit".into(), json!(where_));
            }
            row
        })
        .collect();
    out.insert("returned".into(), json!(rows.len()));
    out.insert("more".into(), json!(more));
    out.insert("next_since".into(), json!(next));
    out.insert(
        "prev_until".into(),
        if first == 0 {
            Value::Null
        } else {
            json!(first)
        },
    );
    out.insert("cursor".into(), cursor_json(&entries, next));
    out.insert(
        "since_beyond_end".into(),
        json!(since.is_some_and(|s| s > total as i128)),
    );
    let entries_value = if compact {
        for row in &mut rows {
            if row.get("heading").and_then(Value::as_str) == Some(&canonical_heading(row)) {
                row.insert("heading".into(), Value::Null);
            }
        }
        let columns: Vec<String> = rows
            .first()
            .map(|r| r.keys().cloned().collect())
            .unwrap_or_default();
        let values: Vec<Value> = rows
            .iter()
            .map(|r| Value::Array(columns.iter().map(|c| r[c].clone()).collect()))
            .collect();
        json!({"columns": columns, "rows": values})
    } else {
        json!(rows)
    };
    out.insert("entries".into(), entries_value);
    Ok(with_channel(out, channel, false))
}

// ── collab_fetch ─────────────────────────────────────────────────────────────

fn fetch_spec(hs: &HeaderSettings) -> [Spec; 6] {
    let most = Some(i128::from(hs.limit("fetch_max")));
    [
        spec("indexes", Kind::List, 1, most),
        spec("start", Kind::Int, 0, None),
        spec("end", Kind::Int, 0, None),
        spec("anchors", Kind::List, 1, most),
        spec("ids", Kind::List, 1, most),
        spec(
            "max_chars",
            Kind::Int,
            1,
            Some(i128::from(hs.limit("fetch_chars"))),
        ),
    ]
}

fn collab_fetch(
    channel: &Path,
    hs: &HeaderSettings,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    let tool = FETCH_TOOL;
    if !hs.on(FETCH_SWITCH) {
        return Ok(ToolOutput {
            payload: hs.off_doc(FETCH_SWITCH),
            is_error: false,
        });
    }
    check_args(tool, args, &fetch_spec(hs))?;
    let loaded = load_channel(channel);
    if let Err(e @ ChannelError::Read(_)) = &loaded {
        return Ok(channel_error(e));
    }
    let list = |key: &str| {
        args.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut indexes = Vec::new();
    for v in list("indexes") {
        match json_int(&v).filter(|n| (0..=MAX_COUNT).contains(n)) {
            Some(n) => indexes.push(as_usize(n)),
            None => {
                return Err(bad(
                    tool,
                    format_args!("index must be a whole number from 0 to {MAX_COUNT}"),
                ))
            }
        }
    }
    let (start, end) = (as_count(args.get("start")), as_count(args.get("end")));
    if start.is_some() != end.is_some() {
        return Err(bad(tool, "a range needs both start and end"));
    }
    if let (Some(s), Some(e)) = (start, end) {
        if e < s {
            return Err(bad(tool, "the range end must not be below its start"));
        }
    }
    let anchor_min = hs.usize_limit("anchor_chars");
    let mut anchors = Vec::new();
    for v in list("anchors") {
        match v.as_str() {
            Some(a)
                if (anchor_min..=ANCHOR_HEX).contains(&a.len())
                    && a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                anchors.push(a.to_owned());
            }
            _ => {
                return Err(bad(
                    tool,
                    format_args!(
                        "an anchor must be {anchor_min} to {ANCHOR_HEX} lowercase hex digits"
                    ),
                ))
            }
        }
    }
    let mut ids = Vec::new();
    for v in list("ids") {
        let id = text_arg(tool, "id", Some(&v), hs.limit("field_chars"))?.unwrap_or_default();
        ids.push(id);
    }
    if indexes.is_empty() && anchors.is_empty() && ids.is_empty() && start.is_none() {
        return Err(bad(tool, "name an index, a range, an anchor or an id"));
    }
    let max_chars =
        as_usize(as_count(args.get("max_chars")).unwrap_or(i128::from(hs.limit("fetch_chars"))));

    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("state".into(), json!(HISTORY_OK));
    out.insert("reason".into(), Value::Null);
    out.insert("total_entries".into(), Value::Null);
    out.insert("returned".into(), json!(0));
    out.insert("more".into(), json!(false));
    out.insert(
        "missing".into(),
        json!({"indexes": [], "anchors": [], "ids": []}),
    );
    out.insert("ambiguous".into(), json!([]));
    out.insert("entries".into(), json!([]));
    let ch = match loaded {
        Ok(ch) => ch,
        Err(ChannelError::RotationHold(reason)) | Err(ChannelError::Read(reason)) => {
            out.insert("ok".into(), json!(false));
            out.insert("state".into(), json!(ROTATION_HOLD));
            out.insert("reason".into(), json!(reason));
            return Ok(with_channel(out, channel, true));
        }
    };
    let entries = ch.parsed.entries();
    let total = entries.len();
    out.insert("total_entries".into(), json!(total));

    let mut want: BTreeSet<usize> = indexes.iter().copied().filter(|i| *i < total).collect();
    let missing_indexes: BTreeSet<usize> =
        indexes.iter().copied().filter(|i| *i >= total).collect();
    if let (Some(s), Some(e)) = (start, end) {
        let stop = as_usize(e).saturating_add(1).min(total);
        want.extend(as_usize(s)..stop.max(as_usize(s).min(stop)));
    }
    let full: Vec<String> = if anchors.is_empty() {
        Vec::new()
    } else {
        entries.iter().map(|s| s.anchor()).collect()
    };
    let (mut missing_anchors, mut ambiguous) = (Vec::new(), Vec::new());
    for a in &anchors {
        let hits: Vec<usize> = (0..full.len())
            .filter(|i| full[*i].starts_with(a.as_str()))
            .collect();
        match hits.len() {
            1 => {
                want.insert(hits[0]);
            }
            0 => missing_anchors.push(a.clone()),
            _ => ambiguous.push(a.clone()),
        }
    }
    let mut missing_ids = Vec::new();
    for x in &ids {
        let folded = casefold(x);
        let hits: Vec<usize> = (0..total)
            .filter(|i| !entries[*i].ident.is_empty() && casefold(&entries[*i].ident) == folded)
            .collect();
        if hits.is_empty() {
            missing_ids.push(x.clone());
        }
        want.extend(hits);
    }
    let fetch_max = hs.usize_limit("fetch_max");
    let mut budget = max_chars;
    let mut rows = Vec::new();
    for &i in want.iter().take(fetch_max) {
        let s = entries[i];
        let text = s.visible_text();
        let mut row = header_row(hs, i, s, 0, true);
        let (body, cut) = take_chars(&text, budget);
        budget -= char_len(body);
        row.insert("body".into(), json!(body));
        row.insert("body_truncated".into(), json!(cut));
        row.insert("anchor_sha256".into(), json!(s.anchor()));
        rows.push(Value::Object(row));
    }
    out.insert("returned".into(), json!(rows.len()));
    out.insert("more".into(), json!(want.len() > fetch_max));
    out.insert(
        "missing".into(),
        json!({"indexes": missing_indexes, "anchors": missing_anchors, "ids": missing_ids}),
    );
    out.insert("ambiguous".into(), json!(ambiguous));
    out.insert("entries".into(), json!(rows));
    Ok(with_channel(out, channel, false))
}

// ── collab_read ──────────────────────────────────────────────────────────────

const READ_SPEC: [Spec; 8] = [
    spec("since", Kind::Int, 0, None),
    spec("last", Kind::Int, 1, Some(READ_LAST_MAX as i128)),
    spec("agent", Kind::Str, 1, Some(FILTER_MAX as i128)),
    spec("type", Kind::Str, 1, Some(TYPE_FILTER_MAX as i128)),
    spec("include_body", Kind::Bool, 0, None),
    spec(
        "max_body_chars",
        Kind::Int,
        0,
        Some(BODY_CHARS_MAX as i128),
    ),
    spec("verbose", Kind::Bool, 0, None),
    spec("headings", Kind::Bool, 0, None),
];

fn parse_entry_type(tool: &str, value: &str) -> Result<String, BadArguments> {
    let t = py_strip(value).to_uppercase();
    if !TYPES.contains(&t.as_str()) {
        return Err(bad(
            tool,
            format_args!("type must be one of {}", TYPES.join(", ")),
        ));
    }
    Ok(t)
}

fn collab_read(channel: &Path, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    check_args(READ_TOOL, args, &READ_SPEC)?;
    let since = as_count(args.get("since"));
    let last = as_usize(as_count(args.get("last")).unwrap_or(i128::from(READ_LAST)));
    let want_type = match args.get("type").and_then(Value::as_str) {
        Some(t) => Some(parse_entry_type(READ_TOOL, t)?),
        None => None,
    };
    let want_agent = args
        .get("agent")
        .and_then(Value::as_str)
        .map(|a| casefold(py_strip(a)));
    let include_body = args
        .get("include_body")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let verbose = args
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let headings = args
        .get("headings")
        .and_then(Value::as_bool)
        .unwrap_or(verbose);
    let max_body = as_usize(as_count(args.get("max_body_chars")).unwrap_or(i128::from(BODY_CHARS)));

    let ch: Channel = match load_channel(channel) {
        Ok(ch) => ch,
        Err(e) => return Ok(channel_error(&e)),
    };
    let entries = ch.parsed.entries();
    let total = entries.len();
    let start = since.map_or(0, |s| as_usize(s).min(total));

    let (chosen, more, next_since): (Vec<usize>, bool, usize) =
        if want_type.is_none() && want_agent.is_none() {
            if since.is_none() {
                let lo = total.saturating_sub(last);
                ((lo..total).collect(), total > last, total)
            } else {
                let stop = start.saturating_add(last).min(total);
                let chosen: Vec<usize> = (start..stop).collect();
                let more = total.saturating_sub(start) > last;
                let next_since = if more {
                    chosen.last().map_or(total, |i| i + 1)
                } else {
                    total
                };
                (chosen, more, next_since)
            }
        } else if since.is_none() {
            let mut found = Vec::new();
            for i in (0..total).rev() {
                let s = entries[i];
                if want_type.as_ref().is_none_or(|t| s.type_ == *t)
                    && want_agent.as_ref().is_none_or(|a| casefold(&s.agent) == *a)
                {
                    found.push(i);
                    if found.len() > last {
                        break;
                    }
                }
            }
            let more = found.len() > last;
            found.truncate(last);
            found.reverse();
            (found, more, total)
        } else {
            let mut found = Vec::new();
            for (i, s) in entries.iter().enumerate().skip(start) {
                if want_type.as_ref().is_none_or(|t| s.type_ == *t)
                    && want_agent.as_ref().is_none_or(|a| casefold(&s.agent) == *a)
                {
                    found.push(i);
                    if found.len() > last {
                        break;
                    }
                }
            }
            let more = found.len() > last;
            found.truncate(last);
            let next_since = if more {
                found.last().map_or(total, |i| i + 1)
            } else {
                total
            };
            (found, more, next_since)
        };

    let mut budget = READ_BODY_BUDGET;
    let mut rows = Vec::with_capacity(chosen.len());
    for i in chosen {
        let limit = include_body.then_some(max_body.min(budget));
        let row = entry_view_with_body(i, entries[i], limit, headings, verbose);
        if include_body {
            if let Some(body) = row.get("body").and_then(Value::as_str) {
                budget = budget.saturating_sub(char_len(body));
            }
        }
        rows.push(Value::Object(row));
    }

    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    if verbose {
        out.insert("channel".into(), json!(channel.display().to_string()));
    }
    out.insert("total_entries".into(), json!(total));
    out.insert("next_since".into(), json!(next_since));
    out.insert("returned".into(), json!(rows.len()));
    out.insert("more".into(), json!(more));
    out.insert(
        "since_beyond_end".into(),
        json!(since.is_some_and(|s| s > total as i128)),
    );
    out.insert("entries".into(), Value::Array(rows));
    Ok(ToolOutput {
        payload: Value::Object(out),
        is_error: false,
    })
}

// ── collab_post ──────────────────────────────────────────────────────────────

const POST_SPEC: [Spec; 8] = [
    spec("agent", Kind::Str, 1, Some(FILTER_MAX as i128)),
    spec("type", Kind::Str, 1, Some(TYPE_FILTER_MAX as i128)),
    spec("summary", Kind::Str, 0, Some(POST_FIELD_MAX as i128)),
    spec("body", Kind::Str, 1, Some(POST_BODY_MAX as i128)),
    spec("id", Kind::Str, 1, Some(ID_MAX as i128)),
    spec("qualifier", Kind::Str, 1, Some(POST_FIELD_MAX as i128)),
    spec("expect_total", Kind::Int, 0, None),
    spec("allow_stale", Kind::Bool, 0, None),
];

fn post_error(code: i64, msg: impl Into<String>, warnings: Vec<String>) -> ToolOutput {
    ToolOutput {
        payload: json!({
            "ok": false,
            "error": redact_secrets(&msg.into()),
            "code": code,
            "warnings": warnings,
        }),
        is_error: true,
    }
}

fn has_single_line_bad_char(s: &str) -> Option<char> {
    s.chars().find(|&c| {
        ('\u{0000}'..='\u{001f}').contains(&c)
            || matches!(c, '\u{007f}' | '\u{0085}' | '\u{2028}' | '\u{2029}')
    })
}

fn check_single_line_field(flag: &str, value: Option<&str>) -> Result<(), String> {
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
            r"\A(?P<p>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z]{1,4}|[A-Za-z][A-Za-z0-9]{0,3}\.))(?P<lo>\d{1,4})(?:[-–](?P<p2>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z]{1,4}|[A-Za-z][A-Za-z0-9]{0,3}\.))?(?P<hi>\d{1,4}))?\z",
        )
        .expect("fid regex")
    })
}

fn qid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\A(?:(?P<p>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3}))-)?q(?P<lo>\d{1,4})(?:[-–](?:(?P<p2>(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3}))-)?q?(?P<hi>\d{1,4}))?\z",
        )
        .expect("qid regex")
    })
}

fn other_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z0-9][A-Za-z0-9._–-]{0,19}\z").expect("other id regex"))
}

fn board_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\A(?:claim|sign)\s+(?:row\s+)?#?\d{1,3}(?:\s+(?:lead|partner))?\z")
            .expect("board regex")
    })
}

fn channel_handoff_re() -> &'static Regex {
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

fn validate_post_id(t: &str, ident: Option<&str>, me: &str) -> Result<Option<String>, String> {
    let stem = finding_prefix(me);
    let Some(raw) = ident else {
        return match t {
            "FINDING" => Err(format!(
                "a FINDING needs --id {stem}<n> (your prefix plus a number) and --qualifier P0-P3"
            )),
            "RESPONSE" => {
                Err("a RESPONSE needs --id of the finding(s) it closes, e.g. S3 or S1-S3".to_owned())
            }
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
                return Err(format!("--id {ident:?} looks wrong; use a short token like S3"));
            }
        }
    }
    Ok(Some(ident.to_owned()))
}

fn normalize_post_body(raw: &str) -> Result<String, String> {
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
            '\u{000b}' | '\u{000c}' | '\u{001c}'..='\u{001e}' | '\u{0085}' | '\u{2028}'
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

// ── secret scanner (collab.py parity) ────────────────────────────────────────

const DEFAULT_PASSWORDS: [&str; 15] = [
    "postgres",
    "password",
    "pass",
    "minioadmin",
    "minio123",
    "changeme",
    "example",
    "guest",
    "admin",
    "root",
    "test",
    "secret",
    "dev",
    "local",
    "localdev",
];

const TYPE_WORDS: [&str; 10] = [
    "none",
    "null",
    "nil",
    "true",
    "false",
    "undefined",
    "string",
    "optional",
    "secretstr",
    "bytes",
];

fn secret_token_rules() -> &'static [(&'static str, Regex)] {
    static RULES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            (
                "AWS access key",
                Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").unwrap(),
            ),
            (
                "GitHub token",
                Regex::new(
                    r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\b|\bgithub_pat_[A-Za-z0-9_]{40,}\b",
                )
                .unwrap(),
            ),
            (
                "Slack token",
                Regex::new(r"\bxox[abprs]-[A-Za-z0-9-]{10,}").unwrap(),
            ),
            (
                "Google API key",
                Regex::new(r"\bAIza[0-9A-Za-z_-]{35}\b").unwrap(),
            ),
            (
                "Google OAuth client secret",
                Regex::new(r"\bGOCSPX-[A-Za-z0-9_-]{20,}").unwrap(),
            ),
            (
                "Stripe key",
                Regex::new(
                    r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}|\bwhsec_[A-Za-z0-9]{24,}",
                )
                .unwrap(),
            ),
            (
                "Anthropic key",
                Regex::new(r"\bsk-ant-[A-Za-z0-9_-]{20,}").unwrap(),
            ),
            (
                "OpenAI key",
                Regex::new(r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{32,}").unwrap(),
            ),
            (
                "Doppler token",
                Regex::new(r"\bdp\.(?:st|pt|ct|sa|scim|audit)\.[A-Za-z0-9._-]{20,}").unwrap(),
            ),
            (
                "Telegram bot token",
                Regex::new(r"\b\d{8,10}:[A-Za-z0-9_-]{35}\b").unwrap(),
            ),
            (
                "JWT",
                Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}")
                    .unwrap(),
            ),
            (
                "private key",
                Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----").unwrap(),
            ),
            (
                "session cookie",
                Regex::new(r"\b(?:sAccessToken|sRefreshToken|sessionid)=[^\s;]{12,}").unwrap(),
            ),
            (
                "bearer token",
                Regex::new(r"\bBearer\s+[A-Za-z0-9._~+/-]{24,}").unwrap(),
            ),
            (
                "basic auth",
                Regex::new(r"\bBasic\s+[A-Za-z0-9+/]{16,}={0,2}").unwrap(),
            ),
        ]
    })
}

fn url_cred_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b[a-z][a-z0-9+.-]*://[^\s:/@]+:(?P<pw>[^\s@]{3,})@")
            .expect("url cred regex")
    })
}

fn assign_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:^|[^A-Za-z0-9_])(?P<key>[A-Za-z0-9_-]*?(?:password|passwd|secret|api[_-]?key|access[_-]?key|private[_-]?key|token|credentials?))["'`]?[ \t]*(?P<sep>[:=|])[ \t]*(?:(?P<q>["'`])(?P<qv>[^"'`\n]*)|(?P<uv>[^\s"'`|,;)\]\}>]+))"#,
        )
        .expect("assign regex")
    })
}

fn is_placeholder_secret(v: &str) -> bool {
    let low = v.to_ascii_lowercase();
    v.chars().any(|c| "()[]{}$<>*%…".contains(c))
        || v.contains("...")
        || [
            "your",
            "xxx",
            "redacted",
            "example",
            "placeholder",
            "changeme",
            "dummy",
            "fake",
        ]
        .iter()
        .any(|p| low.starts_with(p))
        || v.chars().all(|c| "x*.-_#".contains(c))
}

fn is_literal_secret(key: &str, sep: &str, value: &str, quoted: bool) -> bool {
    static WORDY_RE: OnceLock<Regex> = OnceLock::new();
    static REF_DOT_RE: OnceLock<Regex> = OnceLock::new();
    static REF_CONST_RE: OnceLock<Regex> = OnceLock::new();
    static SCHEME_RE: OnceLock<Regex> = OnceLock::new();

    let v = value.trim();
    if v.len() < 8
        || v.contains(' ')
        || v.chars().all(|c| c.is_ascii_digit())
        || is_placeholder_secret(v)
    {
        return false;
    }
    let low = v.to_ascii_lowercase();
    let scheme_re = SCHEME_RE.get_or_init(|| Regex::new(r"\A[a-z][a-z0-9+.-]*://").unwrap());
    if DEFAULT_PASSWORDS.contains(&low.as_str())
        || TYPE_WORDS.contains(&low.as_str())
        || scheme_re.is_match(&low)
    {
        return false;
    }
    let ref_dot =
        REF_DOT_RE.get_or_init(|| Regex::new(r"\A[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)+\z").unwrap());
    let ref_const = REF_CONST_RE.get_or_init(|| Regex::new(r"\A[A-Z][A-Z0-9_]*\z").unwrap());
    if ref_dot.is_match(v) || ref_const.is_match(v) {
        return false;
    }
    let env_style =
        sep == "=" && key == key.to_uppercase() && key.chars().any(|c| c.is_alphabetic());
    let wordy = WORDY_RE.get_or_init(|| Regex::new(r"\A[a-z]+(?:[_.-][a-z]+)*\z").unwrap());
    if wordy.is_match(v) {
        return env_style;
    }
    if env_style || quoted {
        return true;
    }
    v.len() >= 10
        && v.chars().any(|c| c.is_ascii_alphabetic())
        && v.chars().any(|c| c.is_ascii_digit())
}

fn secret_findings(text: &str) -> Vec<(&'static str, usize)> {
    static PORT_RE: OnceLock<Regex> = OnceLock::new();
    let port_re = PORT_RE.get_or_init(|| Regex::new(r"\A\d{1,5}(?:/.*)?\z").unwrap());
    let mut hits = Vec::new();
    for (idx, line) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        for (name, re) in secret_token_rules() {
            if *name == "OpenAI key" {
                if re
                    .find_iter(line)
                    .any(|m| !m.as_str().starts_with("sk-ant-"))
                {
                    hits.push((*name, line_no));
                }
            } else if re.is_match(line) {
                hits.push((*name, line_no));
            }
        }
        if line.contains("://") && line.contains('@') {
            for caps in url_cred_re().captures_iter(line) {
                let pw = &caps["pw"];
                if !port_re.is_match(pw)
                    && !is_placeholder_secret(pw)
                    && !DEFAULT_PASSWORDS.contains(&pw.to_ascii_lowercase().as_str())
                {
                    hits.push(("URL with credentials", line_no));
                    break;
                }
            }
        }
        for caps in assign_re().captures_iter(line) {
            let quoted = caps.name("q").is_some();
            let val = if quoted {
                caps.name("qv").map(|m| m.as_str())
            } else {
                caps.name("uv").map(|m| m.as_str())
            };
            if let Some(val) = val {
                if is_literal_secret(&caps["key"], &caps["sep"], val, quoted) {
                    hits.push(("secret assignment", line_no));
                    break;
                }
            }
        }
    }
    hits
}

fn now_stamp() -> String {
    let ts = Timestamp::now();
    let tz = TimeZone::system();
    let offset = tz.to_offset(ts);
    let dt = offset.to_datetime(ts);
    let secs = offset.seconds();
    let sign = if secs < 0 { '-' } else { '+' };
    let abs = secs.unsigned_abs();
    let oh = abs / 3600;
    let om = (abs % 3600) / 60;
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} {sign}{oh:02}{om:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
    )
}

/// Exclusive `<channel>.lock` guard matching `collab.py`'s `file_lock`.
struct ChannelLock {
    path: PathBuf,
}

impl ChannelLock {
    fn acquire(channel: &Path) -> Result<Self, String> {
        let name = channel
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "invalid channel file name".to_owned())?;
        let lock_path = channel.with_file_name(format!("{name}.lock"));
        if (cfg!(windows) && is_windows_device_path(&lock_path)) || !is_safe_path(&lock_path, None)
        {
            return Err("refusing unsafe channel lock path".to_owned());
        }
        let deadline = Instant::now() + Duration::from_secs(LOCK_TIMEOUT_SECS);
        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut f) => {
                    let _ = writeln!(f, "{} {}", std::process::id(), now_stamp());
                    return Ok(Self { path: lock_path });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !is_safe_path(&lock_path, None) {
                        return Err("refusing unsafe existing channel lock".to_owned());
                    }
                    if let Ok(meta) = fs::symlink_metadata(&lock_path) {
                        if let Ok(modified) = meta.modified() {
                            if modified
                                .elapsed()
                                .is_ok_and(|age| age > Duration::from_secs(LOCK_STALE_SECS))
                            {
                                let _ = fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    } else {
                        continue;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    // Windows can report a lock file being unlinked as PermissionDenied.
                }
                Err(err) => {
                    return Err(format!("could not create channel lock: {err}"));
                }
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "waited {LOCK_TIMEOUT_SECS}s for channel lock; if no writer is running, remove the .lock file"
                ));
            }
            thread::sleep(Duration::from_millis(LOCK_POLL_MS));
        }
    }
}

impl Drop for ChannelLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn collab_post(channel: &Path, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    check_args(POST_TOOL, args, &POST_SPEC)?;
    for key in ["type", "body"] {
        if !args.contains_key(key) {
            return Err(bad(POST_TOOL, format_args!("{key} is required")));
        }
    }
    let allow_stale = args
        .get("allow_stale")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let expect_total = as_count(args.get("expect_total"));
    if expect_total.is_none() && !allow_stale {
        return Err(bad(
            POST_TOOL,
            "use expect_total=total_entries or allow_stale=true",
        ));
    }
    if let Some(s) = args.get("summary").and_then(Value::as_str) {
        if char_len(py_strip(s)) > SUMMARY_MAX {
            return Err(bad(
                POST_TOOL,
                format_args!("summary must be at most {SUMMARY_MAX} characters"),
            ));
        }
    }
    if let Some(q) = args.get("qualifier").and_then(Value::as_str) {
        if char_len(py_strip(q)) > QUALIFIER_MAX {
            return Err(bad(
                POST_TOOL,
                format_args!("qualifier must be at most {QUALIFIER_MAX} characters"),
            ));
        }
    }
    let me = match resolve_agent(args.get("agent"))? {
        Some(agent) => agent,
        None => {
            return Err(BadArguments(
                "agent is required: pass your Roster prefix (e.g. C, AB or CB1). This server is shared, so it does not know who you are"
                    .to_owned(),
            ));
        }
    };
    let t = parse_entry_type(
        POST_TOOL,
        args.get("type").and_then(Value::as_str).unwrap_or(""),
    )?;

    let warnings: Vec<String> = Vec::new();
    let raw_id = args.get("id").and_then(Value::as_str);
    let raw_qualifier = args.get("qualifier").and_then(Value::as_str);
    let raw_summary = args.get("summary").and_then(Value::as_str);
    let raw_body = args.get("body").and_then(Value::as_str).unwrap_or("");

    for (flag, val) in [
        ("--id", raw_id),
        ("--qualifier", raw_qualifier),
        ("--summary", raw_summary),
    ] {
        if let Err(msg) = check_single_line_field(flag, val) {
            return Ok(post_error(CODE_BAD_INPUT, msg, warnings));
        }
    }

    let ident = match validate_post_id(&t, raw_id, &me) {
        Ok(id) => id,
        Err(msg) => return Ok(post_error(CODE_BAD_INPUT, msg, warnings)),
    };

    let qualifier = if let Some(q) = raw_qualifier {
        let stripped = py_strip(q);
        if stripped.is_empty() {
            return Ok(post_error(CODE_BAD_INPUT, "--qualifier is empty", warnings));
        }
        if char_len(stripped) > QUALIFIER_MAX
            || stripped.contains(" — ")
            || stripped.contains(" -- ")
        {
            return Ok(post_error(
                CODE_BAD_INPUT,
                format!("--qualifier must be at most {QUALIFIER_MAX} characters, without ' — '"),
                warnings,
            ));
        }
        Some(stripped.to_owned())
    } else {
        None
    };

    let first_word = qualifier
        .as_deref()
        .and_then(|q| q.split_whitespace().next())
        .unwrap_or("");
    if t == "FINDING" && !SEVERITIES.contains(&first_word.to_uppercase().as_str()) {
        return Ok(post_error(
            CODE_BAD_INPUT,
            "a FINDING needs --qualifier starting with its severity: P0, P1, P2 or P3",
            warnings,
        ));
    }
    if t == "RESPONSE" && !OUTCOMES.contains(&first_word.to_ascii_lowercase().as_str()) {
        return Ok(post_error(
            CODE_BAD_INPUT,
            format!(
                "a RESPONSE needs --qualifier starting with one of {}",
                OUTCOMES.join(", ")
            ),
            warnings,
        ));
    }
    if t == "STATUS" {
        if let Some(q) = qualifier.as_deref() {
            let low_first = first_word.to_ascii_lowercase();
            if (low_first == "claim" || low_first == "sign") && !board_re().is_match(q) {
                return Ok(post_error(
                    CODE_BAD_INPUT,
                    "a Board qualifier looks like 'claim 2 lead', 'claim 2 partner' or 'sign 2'",
                    warnings,
                ));
            }
        }
    }
    if t == "HANDOFF" {
        if let Some(q) = qualifier.as_deref() {
            if q.to_ascii_lowercase().starts_with("channel") {
                let Some(caps) = channel_handoff_re().captures(q) else {
                    return Ok(post_error(
                        CODE_BAD_INPUT,
                        "hand the channel's tables over with --qualifier 'channel to <prefix>'",
                        warnings,
                    ));
                };
                if resolve_agent(Some(&Value::String(caps[1].to_owned()))).is_err() {
                    return Ok(post_error(
                        CODE_BAD_INPUT,
                        "hand the channel's tables over with --qualifier 'channel to <prefix>'",
                        warnings,
                    ));
                }
            }
        }
    }

    let summary = raw_summary.map(py_strip).unwrap_or("");
    if char_len(summary) > SUMMARY_MAX || summary.contains(" — ") || summary.contains(" -- ") {
        return Ok(post_error(
            CODE_BAD_INPUT,
            format!("--summary must be one line, at most {SUMMARY_MAX} characters, without ' — '"),
            warnings,
        ));
    }

    let body = match normalize_post_body(raw_body) {
        Ok(b) => b,
        Err(msg) => return Ok(post_error(CODE_BAD_INPUT, msg, warnings)),
    };

    let mut header = format!("### [{me}] {} · {t}", now_stamp());
    if let Some(ref id) = ident {
        header.push(' ');
        header.push_str(id);
    }
    if let Some(ref q) = qualifier {
        header.push_str(" · ");
        header.push_str(q);
    }
    if !summary.is_empty() {
        header.push_str(" — ");
        header.push_str(summary);
    }

    let entry = format!("{header}\n\n{body}\n");
    if entry.len() > POST_MAX_ENTRY_BYTES {
        return Ok(post_error(
            CODE_BAD_INPUT,
            format!("entry exceeds maximum size ({POST_MAX_ENTRY_BYTES} bytes)"),
            warnings,
        ));
    }
    let heading_count = entry.split('\n').filter(|l| is_markdown_h3(l)).count();
    if !is_header_line(&header) || heading_count != 1 {
        return Ok(post_error(
            CODE_IO,
            "internal check failed: the entry would not parse as exactly one entry",
            warnings,
        ));
    }

    let hits = secret_findings(&entry);
    if !hits.is_empty() {
        let kinds: BTreeSet<&str> = hits.iter().map(|(k, _)| *k).collect();
        let lines: Vec<String> = hits.iter().map(|(_, n)| n.to_string()).collect();
        return Ok(post_error(
            CODE_SECRET,
            format!(
                "refusing to post: the entry looks like it contains a secret ({}; entry line {}). Describe the secret instead of pasting it.",
                kinds.into_iter().collect::<Vec<_>>().join(", "),
                lines.join(", ")
            ),
            warnings,
        ));
    }

    if (cfg!(windows) && is_windows_device_path(channel)) || !is_safe_path(channel, None) {
        return Ok(post_error(
            CODE_REFUSED,
            "channel is not a plain file (links, junctions and devices are refused)",
            warnings,
        ));
    }

    let _lock = match ChannelLock::acquire(channel) {
        Ok(guard) => guard,
        Err(msg) => return Ok(post_error(CODE_LOCK, msg, warnings)),
    };

    let ch = match load_channel(channel) {
        Ok(ch) => ch,
        Err(ChannelError::RotationHold(msg)) => {
            return Ok(post_error(CODE_ROTATION_HOLD, msg, warnings))
        }
        Err(ChannelError::Read(msg)) => return Ok(post_error(CODE_BAD_INPUT, msg, warnings)),
    };
    if ch.utf16 {
        return Ok(post_error(
            CODE_REFUSED,
            "the channel is saved as UTF-16 and collab_post appends UTF-8; save it as UTF-8 first",
            warnings,
        ));
    }
    let total = ch.parsed.entries().len();
    if !ch.has_channel_mark && total == 0 {
        return Ok(post_error(
            CODE_REFUSED,
            "channel is not an agent-collab channel (no channel marker and no entries)",
            warnings,
        ));
    }
    if let Some(expected) = expect_total {
        if expected != total as i128 {
            return Ok(post_error(
                CODE_STALE,
                format!(
                    "the channel moved on: it has {total} entries, not the {expected} you expected. Re-read the end of the channel, then post again (PROTOCOL §2: re-read immediately before writing)"
                ),
                warnings,
            ));
        }
    }

    let lead = match ch.trailing_newlines {
        2 => "",
        1 => "\n",
        _ => "\n\n",
    };
    let payload = format!("{lead}{entry}");
    if ch.size_bytes.saturating_add(payload.len()) > MAX_CHANNEL_BYTES {
        return Ok(post_error(
            CODE_REFUSED,
            format!("appending would exceed maximum channel size ({MAX_CHANNEL_BYTES} bytes); archive it"),
            warnings,
        ));
    }

    if let Err(err) = append_regular_file(channel, payload.as_bytes()) {
        let msg = match err {
            AppendFileError::Missing => "channel disappeared before append".to_owned(),
            AppendFileError::UnsafePath => {
                "channel is not a plain file (links, junctions and devices are refused)".to_owned()
            }
            AppendFileError::ChangedDuringWrite => {
                "channel changed during append; re-read before retrying".to_owned()
            }
            AppendFileError::Io(e) => format!("couldn't append to channel: {e}"),
        };
        return Ok(post_error(CODE_IO, msg, warnings));
    }

    match load_channel(channel) {
        Ok(after) if after.parsed.entries().len() == total + 1 => {}
        Ok(_) => {
            return Ok(post_error(
                CODE_IO,
                "wrote the entry, but reading back did not confirm exactly one new entry; read the end of the channel before retrying",
                warnings,
            ));
        }
        Err(e) => {
            let msg = match e {
                ChannelError::Read(m) | ChannelError::RotationHold(m) => m,
            };
            return Ok(post_error(
                CODE_IO,
                format!("appended, but couldn't read channel back to confirm it: {msg}"),
                warnings,
            ));
        }
    }

    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "agent": me,
            "index": total,
            "heading": header,
            "total_entries": total + 1,
            "next_since": total + 1,
            "warnings": warnings,
        }),
        is_error: false,
    })
}

// ── roster_status ────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct RosterConfig {
    enabled: bool,
    channel: Option<PathBuf>,
    target: i64,
    reserve: i64,
    grace_s: i64,
    cooldown_s: i64,
    escalate_after: i64,
    report_max_age_s: i64,
    switched_at: Option<f64>,
}

impl Default for RosterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            channel: None,
            target: ROSTER_DEFAULT_TARGET,
            reserve: ROSTER_DEFAULT_RESERVE,
            grace_s: ROSTER_DEFAULT_GRACE_S,
            cooldown_s: ROSTER_DEFAULT_COOLDOWN_S,
            escalate_after: ROSTER_DEFAULT_ESCALATE_AFTER,
            report_max_age_s: ROSTER_DEFAULT_REPORT_MAX_AGE_S,
            switched_at: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RosterState {
    report_id: Option<String>,
    idle_since: Option<f64>,
    last_nudge: Option<f64>,
    unanswered: i64,
    escalated: bool,
    switched_at: Option<f64>,
    wake_result: Option<String>,
}

#[derive(Debug, Clone)]
struct RosterReport {
    active: i64,
    open: i64,
    at: f64,
    id: String,
}

fn parse_roster_config(cfg: &Value) -> Result<RosterConfig, String> {
    let Some(root) = cfg.as_object() else {
        return Err("config must be an object".to_owned());
    };
    let mut out = RosterConfig::default();
    let Some(raw) = root
        .get(ROSTER_SECTION_LEGACY)
        .or_else(|| root.get(ROSTER_SECTION))
    else {
        return Ok(out);
    };
    let Some(own) = raw.as_object() else {
        return Err("roster config must be an object".to_owned());
    };
    if let Some(v) = own.get("enabled") {
        out.enabled = v
            .as_bool()
            .ok_or_else(|| "invalid roster.enabled".to_owned())?;
    }
    let read_bound = |key: &str, floor: i64, ceiling: i64, default: i64| -> Result<i64, String> {
        let Some(v) = own.get(key) else {
            return Ok(default);
        };
        let n = json_int(v)
            .and_then(|x| i64::try_from(x).ok())
            .ok_or_else(|| format!("invalid roster.{key}"))?;
        if !(floor..=ceiling).contains(&n) {
            return Err(format!("invalid roster.{key}"));
        }
        Ok(n)
    };
    out.target = read_bound("target", 1, MAX_ROSTER_COUNT, out.target)?;
    out.reserve = read_bound("reserve", 0, MAX_ROSTER_COUNT, out.reserve)?;
    out.grace_s = read_bound("grace_s", 0, MAX_ROSTER_COUNT, out.grace_s)?;
    out.cooldown_s = read_bound("cooldown_s", 1, MAX_ROSTER_COUNT, out.cooldown_s)?;
    out.escalate_after = read_bound("escalate_after", 1, MAX_ROSTER_COUNT, out.escalate_after)?;
    out.report_max_age_s = read_bound(
        "report_max_age_s",
        1,
        MAX_ROSTER_COUNT,
        out.report_max_age_s,
    )?;
    let _ = read_bound(
        "route_max_age_s",
        1,
        MAX_ROSTER_COUNT,
        ROSTER_DEFAULT_ROUTE_MAX_AGE_S,
    )?;
    if let Some(v) = own.get("channel") {
        if !v.is_null() {
            let s = v
                .as_str()
                .ok_or_else(|| "roster.channel must be a usable absolute path".to_owned())?;
            if s.contains('\0') {
                return Err("roster.channel must be a usable absolute path".to_owned());
            }
            let p = PathBuf::from(s);
            if !p.is_absolute() {
                return Err("roster.channel must be a usable absolute path".to_owned());
            }
            out.channel = Some(p);
        }
    }
    if let Some(v) = own.get("switched_at") {
        if !v.is_null() {
            let at = v
                .as_f64()
                .filter(|f| f.is_finite() && (0.0..=LAST_ROSTER_TIMESTAMP).contains(f))
                .ok_or_else(|| "invalid roster.switched_at".to_owned())?;
            out.switched_at = Some(at);
        }
    }
    Ok(out)
}

fn same_channel(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    if cfg!(windows) {
        posix(a).eq_ignore_ascii_case(&posix(b))
    } else {
        a == b
    }
}

fn report_prose_lines(body: &str) -> Vec<&str> {
    static FENCE_RE: OnceLock<Regex> = OnceLock::new();
    let fence_re = FENCE_RE.get_or_init(|| Regex::new(r"^ {0,3}(`{3,}|~{3,})(.*)$").unwrap());
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for line in py_splitlines(body) {
        if let Some(active) = fence {
            if let Some(caps) = fence_re.captures(line) {
                if caps.get(1).is_some_and(|m| m.as_str().starts_with(active))
                    && caps.get(2).is_some_and(|m| m.as_str().trim().is_empty())
                {
                    fence = None;
                }
            }
            continue;
        }
        if let Some(caps) = fence_re.captures(line) {
            let marker = caps.get(1).map_or("", |m| m.as_str());
            let rest = caps.get(2).map_or("", |m| m.as_str());
            if marker.starts_with('~') || !rest.contains('`') {
                fence = Some(marker);
                continue;
            }
        }
        out.push(line);
    }
    out
}

fn parse_entry_timestamp(when: &str) -> Option<f64> {
    static ENTRY_TS_RE: OnceLock<Regex> = OnceLock::new();
    let trimmed = py_strip(when);
    if let Ok(ts) = trimmed.parse::<Timestamp>() {
        return Some(ts.as_second() as f64);
    }
    let re = ENTRY_TS_RE.get_or_init(|| {
        Regex::new(
            r"\A(?P<y>\d{4})-(?P<mo>\d{2})-(?P<d>\d{2})[ T](?P<h>\d{2}):(?P<mi>\d{2})(?::(?P<s>\d{2}))?\s*(?P<sign>[+-])(?P<oh>\d{2}):?(?P<om>\d{2})\z",
        )
        .expect("entry timestamp regex")
    });
    let caps = re.captures(trimmed)?;
    let y: i16 = caps.name("y")?.as_str().parse().ok()?;
    let mo: i8 = caps.name("mo")?.as_str().parse().ok()?;
    let d: i8 = caps.name("d")?.as_str().parse().ok()?;
    let h: i8 = caps.name("h")?.as_str().parse().ok()?;
    let mi: i8 = caps.name("mi")?.as_str().parse().ok()?;
    let s: i8 = caps
        .name("s")
        .map_or(Ok(0), |m| m.as_str().parse())
        .ok()?;
    let oh: i32 = caps.name("oh")?.as_str().parse().ok()?;
    let om: i32 = caps.name("om")?.as_str().parse().ok()?;
    let mut off_secs = oh.checked_mul(3600)?.checked_add(om.checked_mul(60)?)?;
    if caps.name("sign")?.as_str() == "-" {
        off_secs = -off_secs;
    }
    let dt = DateTime::new(y, mo, d, h, mi, s, 0).ok()?;
    let offset = Offset::from_seconds(off_secs).ok()?;
    let ts = offset.to_timestamp(dt).ok()?;
    Some(ts.as_second() as f64)
}

fn roster_snapshot(entries: &[&Section]) -> Option<RosterReport> {
    static PAIR_RE: OnceLock<Regex> = OnceLock::new();
    let pair_re = PAIR_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[.!?]\s+)(?:[KWDHROB]:\s+)?(?:internal roster(?: verified)?|roster verified|verified(?: roster)?)[: ]+([^\s:]+) active\s*[,/]\s*([^\s]+) open\b",
        )
        .expect("roster pair regex")
    });

    for s in entries.iter().rev() {
        if !s.agent.eq_ignore_ascii_case(ROSTER_AGENT_LEGACY) {
            continue;
        }
        if !ROSTER_REPORT_TYPES.contains(&s.type_.as_str()) {
            continue;
        }
        let body = s.body_text();
        let lines = report_prose_lines(&body);
        let mut records = Vec::new();
        for line in &lines {
            let mut parts = line.split_whitespace();
            if parts.next() == Some(ROSTER_RECORD) {
                let prefix = format!("{ROSTER_RECORD} ");
                if !line.starts_with(&prefix) || parts.next().is_none() {
                    return None;
                }
                records.push(&line[prefix.len()..]);
            }
        }
        let (active, open) = if !records.is_empty() {
            if records.len() != 1 {
                return None;
            }
            let val = parse_strict_str(records[0], MAX_FILE_JSON_DEPTH).ok()?;
            let obj = val.as_object()?;
            let a = json_int(obj.get("active")?).and_then(|n| i64::try_from(n).ok())?;
            let o = json_int(obj.get("open")?).and_then(|n| i64::try_from(n).ok())?;
            (a, o)
        } else {
            let mut pairs: BTreeSet<(&str, &str)> = BTreeSet::new();
            for line in lines.iter().copied().chain(std::iter::once(s.summary.as_str())) {
                let lead = line.trim_start();
                if lead.starts_with('>') || lead.starts_with('`') {
                    continue;
                }
                for caps in pair_re.captures_iter(line) {
                    if let (Some(a), Some(o)) = (caps.get(1), caps.get(2)) {
                        pairs.insert((a.as_str(), o.as_str()));
                    }
                }
            }
            if pairs.is_empty() {
                continue;
            }
            if pairs.len() != 1 {
                return None;
            }
            let (a_str, o_str) = pairs.into_iter().next()?;
            let a = a_str.parse::<i64>().ok()?;
            let o = o_str.parse::<i64>().ok()?;
            (a, o)
        };
        if !(0..=MAX_ROSTER_COUNT).contains(&active) || !(0..=MAX_ROSTER_COUNT).contains(&open) {
            return None;
        }
        let at = parse_entry_timestamp(&s.when)?;
        let id = hex::encode(Sha256::digest(format!("{}\n{}", s.heading, body).as_bytes()));
        return Some(RosterReport {
            active,
            open,
            at,
            id,
        });
    }
    None
}

fn load_persisted_roster_state(channel: &Path) -> RosterState {
    let (Some(parent), Some(stem)) = (
        channel.parent(),
        channel.file_stem().and_then(|s| s.to_str()),
    ) else {
        return RosterState::default();
    };
    let state_path = parent
        .join(".state")
        .join(format!("{stem}.usage-service.json"));
    let read = read_json_object(&state_path, None);
    if read.state != SourceState::Ok {
        return RosterState::default();
    }
    let Some(own) = read
        .value
        .as_ref()
        .and_then(|v| {
            v.get(ROSTER_SECTION_LEGACY)
                .or_else(|| v.get(ROSTER_SECTION))
        })
        .and_then(Value::as_object)
    else {
        return RosterState::default();
    };
    RosterState {
        report_id: own
            .get("report_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        idle_since: own.get("idle_since").and_then(Value::as_f64),
        last_nudge: own.get("last_nudge").and_then(Value::as_f64),
        unanswered: own
            .get("unanswered")
            .and_then(json_int)
            .and_then(|n| i64::try_from(n).ok())
            .unwrap_or(0),
        escalated: own
            .get("escalated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        switched_at: own.get("switched_at").and_then(Value::as_f64),
        wake_result: own
            .get("wake_result")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

fn roster_pool_state(skill_dir: &Path, now: f64) -> &'static str {
    let mut pool_args = Map::new();
    pool_args.insert("pool".into(), json!(ROSTER_POOL_NAME));
    let Ok(out) = team_gate::handle_call(skill_dir, &pool_args, now) else {
        return "unknown";
    };
    let Some(obj) = out.payload.as_object() else {
        return "unknown";
    };
    let has_errors = obj
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let enabled = obj
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reason = obj.get("reason").and_then(Value::as_str).unwrap_or("");
    if has_errors || !enabled || reason == "pool_disabled" {
        return "unknown";
    }
    match obj.get("state").and_then(Value::as_str) {
        Some("step_down") | Some("hold") => "hold",
        Some("open") => "open",
        _ => "unknown",
    }
}

fn roster_status(
    skill_dir: &Path,
    channel: &Path,
    args: &Map<String, Value>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    check_args(ROSTER_STATUS_TOOL, args, &[])?;
    let (cfg_doc, errors) = team_gate::load_config(skill_dir);
    let missing_dir = resolve_skill_root(skill_dir).is_none() && !skill_dir.exists();
    if !errors.is_empty() && !missing_dir {
        return Ok(ToolOutput {
            payload: json!({"ok": false, "error": errors.join("; ")}),
            is_error: true,
        });
    }
    let cfg = match parse_roster_config(&cfg_doc) {
        Ok(c) => c,
        Err(msg) => {
            return Ok(ToolOutput {
                payload: json!({"ok": false, "error": msg}),
                is_error: true,
            });
        }
    };
    if let Some(ref configured) = cfg.channel {
        if !same_channel(configured, channel) {
            return Ok(ToolOutput {
                payload: json!({"ok": false, "error": "roster belongs to a different channel"}),
                is_error: true,
            });
        }
    }

    let mut state = RosterState::default();
    let mut report: Option<RosterReport> = None;
    let mut pool = "unknown";
    let mut posting = false;

    if cfg.enabled {
        state = load_persisted_roster_state(channel);
        if let Ok(ch) = load_channel(channel) {
            report = roster_snapshot(&ch.parsed.entries());
            let collab_enabled = cfg_doc
                .get("collab")
                .and_then(|c| c.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            posting = collab_enabled && !ch.utf16 && (ch.has_channel_mark || !ch.parsed.entries().is_empty());
        }
        pool = roster_pool_state(skill_dir, now);
    }

    let mut active: Option<i64> = None;
    let mut open: Option<i64> = None;
    let mut effective_target: Option<i64> = None;
    let mut reported_at: Option<f64> = None;
    let mut decision = "off";

    if cfg.enabled {
        if state.switched_at != cfg.switched_at {
            state.idle_since = None;
            state.unanswered = 0;
            state.escalated = false;
            state.switched_at = cfg.switched_at;
            state.wake_result = None;
        }
        if let Some(ref rep) = report {
            reported_at = Some(rep.at);
            let age = now - rep.at;
            if age >= 0.0 && age <= cfg.report_max_age_s as f64 {
                active = Some(rep.active);
                open = Some(rep.open);
                let avail = (rep.active + rep.open - cfg.reserve).max(0);
                effective_target = Some(cfg.target.min(avail));
            }
            if state.report_id.as_deref() != Some(rep.id.as_str()) {
                state.report_id = Some(rep.id.clone());
                state.unanswered = 0;
                state.escalated = false;
                state.wake_result = None;
            }
        }
        decision = if !posting {
            "channel_inactive"
        } else if pool != "open" {
            if pool == "hold" {
                "pool_hold"
            } else {
                "pool_unknown"
            }
        } else if active.is_none() {
            "roster_unknown"
        } else if active.unwrap_or(0) >= effective_target.unwrap_or(0) {
            "at_target"
        } else {
            let since = match state.idle_since {
                Some(s) if now >= s => s,
                _ => {
                    state.idle_since = Some(now);
                    now
                }
            };
            if now - since < cfg.grace_s as f64 {
                "grace"
            } else if state
                .last_nudge
                .is_some_and(|last| now - last < cfg.cooldown_s as f64)
            {
                "cooldown"
            } else if state.unanswered >= cfg.escalate_after {
                if state.escalated {
                    "awaiting_reply"
                } else {
                    "escalate"
                }
            } else {
                "nudge"
            }
        };
        if matches!(
            decision,
            "channel_inactive" | "pool_hold" | "pool_unknown" | "roster_unknown" | "at_target"
        ) {
            state.idle_since = None;
        }
        if decision == "at_target" {
            state.unanswered = 0;
            state.escalated = false;
        }
    }

    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("enabled".into(), json!(cfg.enabled));
    out.insert("target".into(), json!(cfg.target));
    out.insert("reserve".into(), json!(cfg.reserve));
    out.insert("active".into(), json!(active));
    out.insert("open".into(), json!(open));
    out.insert("effective_target".into(), json!(effective_target));
    out.insert("reported_at".into(), json!(reported_at));
    out.insert("pool".into(), json!(pool));
    out.insert("decision".into(), json!(decision));
    out.insert("idle_since".into(), json!(state.idle_since));
    out.insert("last_nudge".into(), json!(state.last_nudge));
    out.insert("unanswered".into(), json!(state.unanswered));
    out.insert("wake_result".into(), json!(state.wake_result));
    Ok(ToolOutput {
        payload: Value::Object(out),
        is_error: false,
    })
}

// ── descriptors + dispatch ───────────────────────────────────────────────────

fn read_descriptor() -> Value {
    json!({
        "name": READ_TOOL,
        "annotations": read_only_annotations(),
        "description": "Read entries. No since: newest `last`. since (next_since of your last read/post): oldest first from that index, at most `last`, skipping none. Rows: index, agent, time, type, id, qualifier, summary, body, truncated, heading. total_entries = collab_post expect_total.",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "since": {"type": "integer", "minimum": 0, "description": "first index (0-based)"},
            "last": {"type": "integer", "minimum": 1, "maximum": READ_LAST_MAX, "default": READ_LAST},
            "agent": {"type": "string", "minLength": 1, "maxLength": FILTER_MAX,
                      "description": "author prefix filter (case-insensitive)"},
            "type": {"type": "string", "enum": TYPES},
            "include_body": {"type": "boolean", "default": true},
            "verbose": {"type": "boolean"},
            "headings": {"type": "boolean",
                         "description": "false: omit heading when canonical"},
            "max_body_chars": {"type": "integer", "minimum": 0, "maximum": BODY_CHARS_MAX,
                               "default": BODY_CHARS,
                               "description": format!("per entry; {READ_BODY_BUDGET} in all")}
        }}
    })
}

fn post_descriptor() -> Value {
    json!({
        "name": POST_TOOL,
        "annotations": append_only_annotations(),
        "description": "Append one entry; expect_total = total_entries of your latest read (re-read if moved). FINDING: id + P0-P3. RESPONSE: finding id + fixed/declined/needs-user/duplicate. QUESTION: <prefix>-Q<n>. ANSWER: question id.",
        "inputSchema": {"type": "object", "additionalProperties": false, "required": ["type", "body"],
            "properties": {
                "agent": {"type": "string", "minLength": 1, "maxLength": FILTER_MAX,
                          "description": AGENT_DESCRIPTION},
                "type": {"type": "string", "enum": TYPES},
                "summary": {"type": "string", "maxLength": SUMMARY_MAX, "description": "one line"},
                "body": {"type": "string", "minLength": 1, "maxLength": POST_BODY_MAX,
                         "description": "markdown; no line may start with ###"},
                "id": {"type": "string", "maxLength": ID_MAX, "description": "e.g. S3, S-Q2, S1-S3"},
                "qualifier": {"type": "string", "maxLength": QUALIFIER_MAX,
                              "description": "FINDING P0-P3, RESPONSE outcome, Board STATUS \"claim 2 lead\""},
                "expect_total": {"type": "integer", "minimum": 0,
                                 "description": "refused if the channel moved past it"},
                "allow_stale": {"type": "boolean", "default": false,
                                "description": "post without expect_total"}
            }
        }
    })
}

fn roster_status_descriptor() -> Value {
    json!({
        "name": ROSTER_STATUS_TOOL,
        "annotations": read_only_annotations(),
        "description": "Fleet Watch internal roster status for this channel: target, active, idle_since, last_nudge, latest wake result.",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}}
    })
}

fn status_descriptor() -> Value {
    json!({
        "name": STATUS_TOOL,
        "annotations": read_only_annotations(),
        "description": "Channel size, counts, recent headings, agent activity, and entries addressed to you since your last post (heuristic). Read-only.",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "agent": {"type": "string", "minLength": 1, "maxLength": FILTER_MAX,
                      "description": "Optional; omitted: no addressed part. Roster prefix (self-declared)."},
            "last": {"type": "integer", "minimum": 1, "maximum": STATUS_LAST_MAX, "default": STATUS_LAST},
            "addressed": {"type": "boolean", "default": true},
            "headings": {"type": "boolean", "description": "as collab_read (default: not compact)"},
            "format": {"type": "string", "enum": [COMPACT],
                       "description": "tables for last, agents and addressed_to_me"}
        }}
    })
}

fn headers_descriptor(hs: &HeaderSettings) -> Value {
    let count = json!({"type": "integer", "minimum": 0});
    let with = |base: &Value, description: &str| {
        let mut v = base.clone();
        v["description"] = json!(description);
        v
    };
    json!({
        "name": HEADERS_TOOL,
        "annotations": read_only_annotations(),
        "description": "Entry headers. Default newest (older: until=prev_until). since/cursor: oldest first (next: cursor or since=next_since). query: headings, case-insensitive; search_body adds bodies. Bodies: collab_fetch by index or anchor.",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "since": with(&count, "first absolute index"),
            "until": with(&count, "below this index"),
            "cursor": {"type": "object", "description": "from a previous collab_headers"},
            "limit": {"type": "integer", "minimum": 1, "maximum": hs.limit("page_size_max"),
                      "default": hs.limit("page_size")},
            "agent": {"type": "string", "minLength": 1, "maxLength": hs.limit("field_chars")},
            "type": {"type": "string", "enum": TYPES},
            "query": {"type": "string", "minLength": 1, "maxLength": hs.limit("query_chars")},
            "search_body": {"type": "boolean", "default": false},
            "preview": {"type": "integer", "minimum": 0, "maximum": hs.limit("preview_max"),
                        "default": hs.limit("preview_chars"),
                        "description": format!("body preview chars per row (0–{})", hs.limit("preview_max"))},
            "headings": {"type": "boolean", "default": true},
            "format": {"type": "string", "enum": [COMPACT],
                       "description": "columns + rows; canonical heading null"}
        }}
    })
}

fn fetch_descriptor(hs: &HeaderSettings) -> Value {
    let count = json!({"type": "integer", "minimum": 0});
    let most = hs.limit("fetch_max");
    json!({
        "name": FETCH_TOOL,
        "annotations": read_only_annotations(),
        "description": format!(
            "Bodies by indexes, inclusive start..end, anchor prefixes (>={} hex, from collab_headers) or ids (all matches). At most {most} entries, max_chars in all; missing / ambiguous list misses.",
            hs.limit("anchor_chars")
        ),
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "indexes": {"type": "array", "items": count, "minItems": 1, "maxItems": most},
            "start": count,
            "end": count,
            "anchors": {"type": "array", "minItems": 1, "maxItems": most,
                        "items": {"type": "string", "minLength": hs.limit("anchor_chars"), "maxLength": ANCHOR_HEX}},
            "ids": {"type": "array", "minItems": 1, "maxItems": most,
                    "items": {"type": "string", "minLength": 1, "maxLength": hs.limit("field_chars")}},
            "max_chars": {"type": "integer", "minimum": 1, "maximum": hs.limit("fetch_chars"),
                          "default": hs.limit("fetch_chars")}
        }}
    })
}

/// The collab descriptors for `tools/list`: `collab_read`, `collab_post`, `collab_status`,
/// `roster_status` always, and the headers-first pair while their switches are on.
pub fn descriptors(skill_dir: &Path) -> Vec<Value> {
    let (hs, _) = load_settings(skill_dir);
    let mut out = vec![
        read_descriptor(),
        post_descriptor(),
        status_descriptor(),
        roster_status_descriptor(),
    ];
    if hs.enabled {
        out.push(headers_descriptor(&hs));
    }
    if hs.fetch_enabled {
        out.push(fetch_descriptor(&hs));
    }
    out
}

/// The `initialize` instructions suffix for a server with collab tools.
pub fn instructions(skill_dir: &Path) -> String {
    let (hs, _) = load_settings(skill_dir);
    let mut text = INSTRUCTIONS.to_owned();
    if hs.enabled {
        text.push_str(HEADERS_HINT);
    }
    text
}

/// Dispatch one collab tool call against `channel`.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    channel: &Path,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let (hs, store) = load_settings(skill_dir);
    if let StoreSetting::Off {
        index_dir,
        rotation,
    } = &store
    {
        return Ok(ToolOutput {
            payload: store_off_doc(name, channel, index_dir, rotation),
            is_error: false,
        });
    }
    match name {
        READ_TOOL => collab_read(channel, args),
        POST_TOOL => collab_post(channel, args),
        STATUS_TOOL => collab_status(channel, args),
        ROSTER_STATUS_TOOL => roster_status(skill_dir, channel, args, now),
        HEADERS_TOOL => collab_headers(channel, &hs, args),
        FETCH_TOOL => collab_fetch(channel, &hs, args),
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}
