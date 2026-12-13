use super::ROSTER_STATUS_TOOL;
use super::arguments::check_args;
use super::settings::{json_int, posix};
use crate::collab::{Section, load_channel, py_splitlines, py_strip};
use crate::sources::{SourceState, read_json_object, resolve_skill_root};
use crate::strict_json::{MAX_FILE_JSON_DEPTH, parse_strict_str};
use crate::tools::{BadArguments, ToolOutput, team_gate};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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
    let s: i8 = caps.name("s").map_or(Ok(0), |m| m.as_str().parse()).ok()?;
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
            for line in lines
                .iter()
                .copied()
                .chain(std::iter::once(s.summary.as_str()))
            {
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
        let id = hex::encode(Sha256::digest(
            format!("{}\n{}", s.heading, body).as_bytes(),
        ));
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
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(false);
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

pub(super) fn roster_status(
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
            posting = collab_enabled
                && !ch.utf16
                && (ch.has_channel_mark || !ch.parsed.entries().is_empty());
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
