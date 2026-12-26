//! `team_gate` MCP tool: fail-closed dispatch gate evaluation with commercial-neutral defaults.
#![forbid(unsafe_code)]

use crate::pacing::{json_finite, PROVIDERS};
use crate::sources::{read_json_object, resolve_skill_root, SourceState};
use crate::strict_json::casefold;
use crate::tools::usage_status::evaluate_usage_status;
use crate::tools::{read_only_annotations, BadArguments, ToolOutput};
use jiff::Timestamp;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

const SCHEMA: &str = "fw.team_gate/1";
const THROTTLE_SCHEMA: &str = "fw.throttle/1";
const GATE_FILE: &str = "team_gate.json";
const DEFAULT_HOLD_AT_PCT: f64 = 99.0;
const THROTTLE_FILE: &str = "throttle.json";
const CONFIG_FILE: &str = "config.json";
const CONFIG_KEY: &str = "dispatch_gate";
const UNREADABLE: &str = "config_unreadable";

const OPEN: &str = "open";
const HOLD: &str = "hold";
const STEP_DOWN_STATE: &str = "step_down";

const MAX_POOLS: usize = 32;
const MAX_LABELS: usize = 24;
const MAX_METERS: usize = 8;
const MAX_NOTE_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 40;
const MAX_THROTTLE_EVENTS: usize = 512;
const MAX_PROVIDERS: usize = 32;
const MAX_RATE_LIMIT: u64 = 1_000_000_000;

const MINUTE_S: f64 = 60.0;
const HOUR_S: f64 = 3600.0;
const DAY_S: f64 = 86400.0;

pub fn descriptor() -> Value {
    json!({
        "name": "team_gate",
        "description": "Dispatch gate decision for one pool, an agent's pools, or all pools: open, step_down, or hold with reason, meter, gap, and dispatcher. Capped, unknown, or stale meters hold; unmetered pools stay open.",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "pool": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_NAME_CHARS,
                    "description": "Pool name, e.g. \"openai-workers\"."
                },
                "agent": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_NAME_CHARS,
                    "description": "An agent name listed by a pool, e.g. \"Worker A\"."
                },
                "compact": {
                    "type": "boolean",
                    "description": "Omit open pools and return summary counts."
                }
            }
        }
    })
}

fn pool_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,39}$").unwrap())
}

fn label_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 ._-]{0,39}$").unwrap())
}

fn meter_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_]{0,39}/(five_hour|weekly)$").unwrap())
}

fn provider_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_]{0,39}$").unwrap())
}

fn model_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$").unwrap())
}

const DEFAULT_TITLE_DELIMS: [&str; 4] = [":", " -", " (", " \u{2014}"];
const DEFAULT_PACE_EXEMPT_AGENTS: [&str; 2] = ["local lm", "local-workers"];
const MAX_HOOK_TEXT_CHARS: usize = 4096;

/// Load `config.json` from `skill_dir`. Missing file -> empty config, no error.
/// Unreadable / malformed / unsafe -> empty config + `config_unreadable:<state>`.
pub fn load_config(skill_dir: &Path) -> (Value, Vec<String>) {
    let Some(root) = resolve_skill_root(skill_dir) else {
        return (json!({}), vec![format!("{UNREADABLE}:unreadable")]);
    };
    let read = read_json_object(&root.join(CONFIG_FILE), Some(&root));
    if read.state == SourceState::Missing {
        return (json!({}), Vec::new());
    }
    match read.value {
        Some(val) if read.state == SourceState::Ok => (val, Vec::new()),
        _ => (
            json!({}),
            vec![format!("{UNREADABLE}:{}", read.state.as_str())],
        ),
    }
}

/// Providers explicitly opted into burn mode through `config.json`.
pub fn burn_providers(config: &Value) -> HashSet<String> {
    let mut out = HashSet::new();
    let Some(obj) = config.as_object() else {
        return out;
    };
    let global_burn = obj.get("burn").and_then(Value::as_bool) == Some(true);
    let overrides = obj.get("burn_mode").and_then(Value::as_object);
    for provider in PROVIDERS {
        let on = match overrides.and_then(|m| m.get(provider)) {
            Some(v) => v.as_bool() == Some(true),
            None => global_burn,
        };
        if on {
            out.insert(provider.to_owned());
        }
    }
    out
}

/// Return whether `dispatch_gate.mcp_tool` is enabled (defaults to `true`, even on missing/unreadable config).
pub fn mcp_tool_enabled(skill_dir: &Path) -> bool {
    let (cfg, _) = load_config(skill_dir);
    let block = cfg.get(CONFIG_KEY).and_then(Value::as_object);
    match block.and_then(|b| b.get("mcp_tool")) {
        Some(Value::Bool(b)) => *b,
        _ => true,
    }
}

#[derive(Debug, Clone)]
struct GateSettings {
    enabled: bool,
    step_down: bool,
    pace_exemptions: bool,
    daemon_file: bool,
    mcp_tool: bool,
    throttle: bool,
    failover: bool,
    reopen_margin_pts: f64,
    hold_at_pct: f64,
    prior_max_age_s: f64,
    clock_skew_s: f64,
    rate_window_s: f64,
    worker_tiers: HashMap<String, Vec<String>>,
    worker_drivers: HashMap<String, String>,
    orchestrators: HashSet<String>,
    no_step_down_pools: HashSet<String>,
    pace_exempt_agents: HashSet<String>,
    title_delims: Vec<String>,
    burn_providers: HashSet<String>,
}

fn parse_policy_list(val: &Value, re: &Regex) -> Option<HashSet<String>> {
    let arr = val.as_array()?;
    if arr.len() > MAX_LABELS {
        return None;
    }
    let mut out = HashSet::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?;
        if !re.is_match(s) {
            return None;
        }
        let folded = casefold(s.trim());
        if !out.insert(folded) {
            return None;
        }
    }
    Some(out)
}

fn parse_worker_tiers(val: &Value) -> Option<HashMap<String, Vec<String>>> {
    let obj = val.as_object()?;
    if obj.len() > MAX_PROVIDERS {
        return None;
    }
    let mut out = HashMap::with_capacity(obj.len());
    for (prov, tiers_val) in obj {
        if !provider_re().is_match(prov) {
            return None;
        }
        let arr = tiers_val.as_array()?;
        if arr.len() < 2 || arr.len() > MAX_LABELS {
            return None;
        }
        let mut seen = HashSet::with_capacity(arr.len());
        let mut models = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item.as_str()?;
            if !model_re().is_match(s) || !seen.insert(casefold(s)) {
                return None;
            }
            models.push(s.to_owned());
        }
        out.insert(prov.clone(), models);
    }
    Some(out)
}

fn parse_worker_drivers(val: &Value) -> Option<HashMap<String, String>> {
    let obj = val.as_object()?;
    if obj.len() > MAX_PROVIDERS {
        return None;
    }
    let mut out = HashMap::with_capacity(obj.len());
    for (drv, prov_val) in obj {
        let prov = prov_val.as_str()?;
        if !model_re().is_match(drv) || !provider_re().is_match(prov) {
            return None;
        }
        out.insert(drv.clone(), prov.to_owned());
    }
    Some(out)
}

impl GateSettings {
    fn from_config(config: &Value) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        let block = match config.get(CONFIG_KEY) {
            None | Some(Value::Null) => None,
            Some(Value::Object(m)) => Some(m),
            Some(_) => {
                errors.push(format!("{UNREADABLE}:block_invalid"));
                None
            }
        };

        let read_bool = |key: &str, default: bool, errs: &mut Vec<String>| -> bool {
            match block.and_then(|b| b.get(key)) {
                None => default,
                Some(Value::Bool(v)) => *v,
                Some(_) => {
                    errs.push(format!("setting_invalid:{key}"));
                    default
                }
            }
        };

        let read_num = |key: &str, default: f64, lo: f64, hi: f64, errs: &mut Vec<String>| -> f64 {
            match block.and_then(|b| b.get(key)) {
                None => default,
                Some(v) => match json_finite(Some(v)) {
                    Some(n) if (lo..=hi).contains(&n) => n,
                    _ => {
                        errs.push(format!("setting_invalid:{key}"));
                        default
                    }
                },
            }
        };

        let enabled = read_bool("enabled", true, &mut errors);
        let step_down = read_bool("step_down", true, &mut errors);
        let pace_exemptions = read_bool("pace_exemptions", true, &mut errors);
        let daemon_file = read_bool("daemon_file", true, &mut errors);
        let mcp_tool = read_bool("mcp_tool", true, &mut errors);
        let throttle = read_bool("throttle", false, &mut errors);
        let failover = read_bool("failover", false, &mut errors);

        let reopen_margin_pts = read_num("reopen_margin_pts", 0.5, 0.0, 50.0, &mut errors);
        let hold_at_pct = read_num("hold_at_pct", DEFAULT_HOLD_AT_PCT, 1.0, fw_core::pacing::QUOTA_EXHAUSTED_PCT, &mut errors);
        let prior_max_age_s = read_num("prior_max_age_s", 30.0 * MINUTE_S, MINUTE_S, DAY_S, &mut errors);
        let clock_skew_s = read_num("clock_skew_s", MINUTE_S, 0.0, HOUR_S, &mut errors);
        let rate_window_s = read_num("rate_window_s", MINUTE_S, 1.0, HOUR_S, &mut errors);

        let mut worker_tiers: HashMap<String, Vec<String>> = HashMap::from([
            (
                "anthropic".to_owned(),
                vec![
                    "claude-opus".to_owned(),
                    "claude-sonnet".to_owned(),
                    "claude-haiku".to_owned(),
                ],
            ),
            (
                "openai".to_owned(),
                vec!["gpt-5".to_owned(), "gpt-5-mini".to_owned()],
            ),
            (
                "gemini".to_owned(),
                vec!["gemini-pro".to_owned(), "gemini-flash".to_owned()],
            ),
        ]);
        if let Some(wt_val) = block.and_then(|b| b.get("worker_tiers")) {
            match parse_worker_tiers(wt_val) {
                Some(parsed) => worker_tiers = parsed,
                None => errors.push("setting_invalid:worker_tiers".to_owned()),
            }
        }

        let mut worker_drivers: HashMap<String, String> = HashMap::from([
            ("claudeAgent".to_owned(), "anthropic".to_owned()),
            ("codex".to_owned(), "openai".to_owned()),
            ("antigravity".to_owned(), "gemini".to_owned()),
        ]);
        if let Some(wd_val) = block.and_then(|b| b.get("worker_drivers")) {
            match parse_worker_drivers(wd_val) {
                Some(parsed) => worker_drivers = parsed,
                None => errors.push("setting_invalid:worker_drivers".to_owned()),
            }
        }

        let mut orchestrators: HashSet<String> = HashSet::from(["orchestrator".to_owned()]);
        if let Some(orch_val) = block.and_then(|b| b.get("orchestrators")) {
            match parse_policy_list(orch_val, label_re()) {
                Some(parsed) => orchestrators = parsed,
                None => errors.push("setting_invalid:orchestrators".to_owned()),
            }
        }

        let mut no_step_down_pools: HashSet<String> =
            HashSet::from(["antigravity-claude".to_owned()]);
        if let Some(nsd_val) = block.and_then(|b| b.get("no_step_down_pools")) {
            match parse_policy_list(nsd_val, pool_re()) {
                Some(parsed) => no_step_down_pools = parsed,
                None => errors.push("setting_invalid:no_step_down_pools".to_owned()),
            }
        }

        let mut pace_exempt_agents: HashSet<String> = DEFAULT_PACE_EXEMPT_AGENTS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if let Some(v) = block.and_then(|b| b.get("pace_exempt_agents")) {
            match parse_policy_list(v, label_re()) {
                Some(parsed) => pace_exempt_agents = parsed,
                None => {
                    errors.push("setting_invalid:pace_exempt_agents".to_owned());
                    pace_exempt_agents.clear();
                }
            }
        }

        let mut title_delims: Vec<String> = DEFAULT_TITLE_DELIMS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if let Some(hook_obj) = block.and_then(|b| b.get("hook")).and_then(Value::as_object) {
            if let Some(delims_val) = hook_obj.get("title_delims") {
                if let Some(arr) = delims_val.as_array() {
                    if arr.iter().all(Value::is_string) {
                        title_delims = arr
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect();
                    } else {
                        errors.push("setting_invalid:hook.title_delims".to_owned());
                    }
                } else {
                    errors.push("setting_invalid:hook.title_delims".to_owned());
                }
            }
        }

        (
            Self {
                enabled,
                step_down,
                pace_exemptions,
                daemon_file,
                mcp_tool,
                throttle,
                failover,
                reopen_margin_pts,
                hold_at_pct,
                prior_max_age_s,
                clock_skew_s,
                rate_window_s,
                worker_tiers,
                worker_drivers,
                orchestrators,
                no_step_down_pools,
                pace_exempt_agents,
                title_delims,
                burn_providers: burn_providers(config),
            },
            errors,
        )
    }
}

#[derive(Debug, Clone)]
struct PoolSpec {
    agents: Vec<String>,
    dispatchers: Vec<String>,
    meters: Vec<String>,
    enabled: bool,
    rate_limits: Option<(Option<u64>, Option<u64>)>, // (requests, tokens)
    failover: Option<String>,
    invalid: Option<&'static str>,
}

fn default_pools() -> BTreeMap<String, Value> {
    BTreeMap::from([
        (
            "anthropic-workers".to_owned(),
            json!({
                "agents": ["Claude worker", "anthropic-workers"],
                "dispatchers": ["Orchestrator"],
                "meters": ["anthropic/weekly"],
                "note": "Anthropic workers spend the Anthropic weekly quota."
            }),
        ),
        (
            "antigravity-claude".to_owned(),
            json!({
                "agents": ["Antigravity Claude", "antigravity-claude"],
                "dispatchers": ["Orchestrator"],
                "meters": ["antigravity_claude/weekly"],
                "note": "Antigravity Claude workers spend the Antigravity Claude weekly quota."
            }),
        ),
        (
            "gemini-workers".to_owned(),
            json!({
                "agents": ["Gemini worker", "gemini-workers"],
                "dispatchers": ["Orchestrator"],
                "meters": ["gemini/weekly"],
                "note": "Gemini workers spend the Gemini weekly quota."
            }),
        ),
        (
            "local-workers".to_owned(),
            json!({
                "agents": ["Local LM", "local-workers"],
                "dispatchers": ["Orchestrator"],
                "meters": [],
                "note": "Local models draw on no metered quota: always open."
            }),
        ),
        (
            "openai-workers".to_owned(),
            json!({
                "agents": ["Worker A", "Worker B", "openai-workers"],
                "dispatchers": ["Orchestrator"],
                "meters": ["openai/weekly"],
                "note": "OpenAI workers spend the OpenAI weekly quota."
            }),
        ),
    ])
}

fn parse_labels(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array()?;
    if arr.len() > MAX_LABELS {
        return None;
    }
    let mut out = Vec::new();
    for item in arr {
        let s = item.as_str()?.trim();
        if !label_re().is_match(s) {
            return None;
        }
        if !out.iter().any(|x| x == s) {
            out.push(s.to_owned());
        }
    }
    Some(out)
}

fn salvage_labels(val: Option<&Value>, defaults: &[String]) -> Vec<String> {
    let mut out: Vec<String> = defaults.to_vec();
    let mut added = 0;
    if let Some(arr) = val.and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() && trimmed.chars().count() <= MAX_NAME_CHARS {
                    if !out.iter().any(|x| x == trimmed) {
                        out.push(trimmed.to_owned());
                    }
                    added += 1;
                    if added == MAX_LABELS {
                        break;
                    }
                }
            }
        }
    }
    out
}

fn parse_pool(name: &str, raw: &Value) -> Result<PoolSpec, &'static str> {
    if !pool_re().is_match(name) {
        return Err("pool_name_invalid");
    }
    let Some(obj) = raw.as_object() else {
        return Err("pool_fields_invalid");
    };
    let valid_fields = [
        "agents",
        "dispatchers",
        "meters",
        "note",
        "enabled",
        "rate_limits",
        "failover",
    ];
    if obj.keys().any(|k| !valid_fields.contains(&k.as_str())) {
        return Err("pool_fields_invalid");
    }
    let agents = parse_labels(obj.get("agents")).ok_or("pool_labels_invalid")?;
    if agents.is_empty() {
        return Err("pool_labels_invalid");
    }
    let dispatchers = match obj.get("dispatchers") {
        None => Vec::new(),
        Some(v) => parse_labels(Some(v)).ok_or("pool_labels_invalid")?,
    };
    let meters_arr = obj
        .get("meters")
        .and_then(Value::as_array)
        .ok_or("pool_meters_invalid")?;
    if meters_arr.len() > MAX_METERS {
        return Err("pool_meters_invalid");
    }
    let mut meters = Vec::new();
    for m in meters_arr {
        let s = m.as_str().ok_or("pool_meters_invalid")?;
        if !meter_re().is_match(s) {
            return Err("pool_meters_invalid");
        }
        if !meters.iter().any(|x| x == s) {
            meters.push(s.to_owned());
        }
    }
    if let Some(note_val) = obj.get("note") {
        let s = note_val.as_str().ok_or("pool_note_invalid")?;
        if s.chars().count() > MAX_NOTE_CHARS {
            return Err("pool_note_invalid");
        }
    }
    let enabled = match obj.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("pool_enabled_invalid"),
    };
    let rate_limits = match obj.get("rate_limits") {
        None | Some(Value::Null) => None,
        Some(Value::Object(rl)) => {
            if rl.is_empty() || rl.keys().any(|k| k != "requests" && k != "tokens") {
                return Err("pool_rate_limits_invalid");
            }
            let req = match rl.get("requests") {
                None => None,
                Some(v) => {
                    let n = v.as_u64().ok_or("pool_rate_limits_invalid")?;
                    if n == 0 || n > MAX_THROTTLE_EVENTS as u64 {
                        return Err("pool_rate_limits_invalid");
                    }
                    Some(n)
                }
            };
            let tok = match rl.get("tokens") {
                None => None,
                Some(v) => {
                    let n = v.as_u64().ok_or("pool_rate_limits_invalid")?;
                    if n == 0 || n > MAX_RATE_LIMIT {
                        return Err("pool_rate_limits_invalid");
                    }
                    Some(n)
                }
            };
            Some((req, tok))
        }
        Some(_) => return Err("pool_rate_limits_invalid"),
    };
    let failover = match obj.get("failover") {
        None | Some(Value::Null) => None,
        Some(Value::String(target)) if pool_re().is_match(target) && target != name => {
            Some(target.clone())
        }
        Some(_) => return Err("pool_failover_invalid"),
    };

    Ok(PoolSpec {
        agents,
        dispatchers,
        meters,
        enabled,
        rate_limits,
        failover,
        invalid: None,
    })
}

fn load_pools(config: &Value) -> (BTreeMap<String, PoolSpec>, Vec<String>) {
    let mut errors = Vec::new();
    let defaults = default_pools();
    let mut raw = defaults.clone();

    let block = match config.get(CONFIG_KEY) {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => {
            errors.push(format!("{UNREADABLE}:block_invalid"));
            None
        }
    };

    if let Some(extra_val) = block.and_then(|b| b.get("pools")) {
        if let Some(extra) = extra_val.as_object() {
            for (name, val) in extra {
                if val.is_null() {
                    raw.remove(name);
                } else {
                    raw.insert(name.clone(), val.clone());
                }
            }
        } else {
            errors.push(format!("{UNREADABLE}:pools_invalid"));
        }
    }

    if raw.len() > MAX_POOLS {
        errors.push(format!("{UNREADABLE}:too_many_pools"));
        raw = defaults.clone();
    }

    let mut pools = BTreeMap::new();
    for (name, val) in raw {
        let named = pool_re().is_match(&name);
        match parse_pool(&name, &val) {
            Ok(spec) => {
                pools.insert(name, spec);
            }
            Err(err) => {
                errors.push(format!("{err}:{}", if named { name.as_str() } else { "?" }));
                if named {
                    let builtin = defaults.get(&name).and_then(Value::as_object);
                    let default_agents: Vec<String> = builtin
                        .and_then(|b| b.get("agents"))
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
                        .unwrap_or_default();
                    let default_dispatchers: Vec<String> = builtin
                        .and_then(|b| b.get("dispatchers"))
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
                        .unwrap_or_default();
                    let raw_obj = val.as_object();
                    pools.insert(
                        name,
                        PoolSpec {
                            agents: salvage_labels(raw_obj.and_then(|o| o.get("agents")), &default_agents),
                            dispatchers: salvage_labels(
                                raw_obj.and_then(|o| o.get("dispatchers")),
                                &default_dispatchers,
                            ),
                            meters: Vec::new(),
                            enabled: true,
                            rate_limits: None,
                            failover: None,
                            invalid: Some(err),
                        },
                    );
                }
            }
        }
    }

    (pools, errors)
}

#[derive(Debug, Clone)]
struct MeterDecision {
    state: &'static str,
    reason: &'static str,
    gap_pts: Option<f64>,
    usage_percent: Option<f64>,
    burn_mode: bool,
}

fn evaluate_meter(row: Option<&Value>, hold_at: f64, burn_mode: bool) -> MeterDecision {
    let unknown = MeterDecision {
        state: HOLD,
        reason: "unknown",
        gap_pts: None,
        usage_percent: None,
        burn_mode,
    };
    let Some(obj) = row.and_then(Value::as_object) else {
        return unknown;
    };
    if obj.get("freshness").and_then(Value::as_str) != Some("fresh") {
        return unknown;
    }
    let pace = obj.get("pace").and_then(Value::as_object);
    let used = json_finite(obj.get("usage_percent"));
    let gap = pace.and_then(|p| json_finite(p.get("gap_pts")));
    let elapsed = pace.and_then(|p| json_finite(p.get("elapsed_pct")));
    let level = pace.and_then(|p| p.get("level")).and_then(Value::as_str);

    let (Some(used), Some(gap), Some(elapsed)) = (used, gap, elapsed) else {
        return unknown;
    };
    if level == Some("unknown") || used < 0.0 || !(0.0..=100.0).contains(&elapsed) {
        return unknown;
    }
    if used >= hold_at {
        MeterDecision {
            state: HOLD,
            reason: "at_cap",
            gap_pts: Some(gap),
            usage_percent: Some(used),
            burn_mode,
        }
    } else if !burn_mode && gap > 0.0 {
        MeterDecision {
            state: HOLD,
            reason: "over_pace",
            gap_pts: Some(gap),
            usage_percent: Some(used),
            burn_mode,
        }
    } else {
        MeterDecision {
            state: OPEN,
            reason: "at_or_under_pace",
            gap_pts: Some(gap),
            usage_percent: Some(used),
            burn_mode,
        }
    }
}

#[derive(Debug, Clone)]
struct PriorPool {
    state: String,
    latched: bool,
    since: Option<f64>,
    observed_at: f64,
}

fn load_prior_pools(prior: Option<&Value>, now: f64, skew: f64) -> HashMap<String, PriorPool> {
    let mut out = HashMap::new();
    let Some(obj) = prior.and_then(Value::as_object) else {
        return out;
    };
    if obj.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return out;
    }
    let Some(t) = json_finite(obj.get("updated_at")).filter(|t| *t >= 0.0 && *t <= now + skew) else {
        return out;
    };
    if now - t > DAY_S {
        return out;
    }
    if let Some(deferred) = obj.get("deferred_latches").and_then(Value::as_object) {
        if deferred.len() <= MAX_POOLS {
            for (name, row) in deferred {
                if let Some(obs) = row
                    .as_object()
                    .and_then(|r| json_finite(r.get("observed_at")))
                {
                    if pool_re().is_match(name) && obs >= 0.0 && obs <= t && now - obs <= DAY_S {
                        out.insert(
                            name.clone(),
                            PriorPool {
                                state: HOLD.to_owned(),
                                latched: true,
                                since: row.as_object().and_then(|r| json_finite(r.get("since"))),
                                observed_at: obs,
                            },
                        );
                    }
                }
            }
        }
    }
    if let Some(pools) = obj.get("pools").and_then(Value::as_object) {
        for (name, row) in pools {
            let Some(r) = row.as_object() else {
                continue;
            };
            let Some(st) = r.get("state").and_then(Value::as_str) else {
                continue;
            };
            if pool_re().is_match(name) && (st == OPEN || st == HOLD) {
                let reason = r.get("reason").and_then(Value::as_str).unwrap_or("");
                let latched = st == HOLD
                    && (r.get("latched").and_then(Value::as_bool) == Some(true)
                        || matches!(reason, "over_pace" | "at_cap" | "reopen_wait"));
                out.insert(
                    name.clone(),
                    PriorPool {
                        state: st.to_owned(),
                        latched,
                        since: json_finite(r.get("since")),
                        observed_at: t.min(now),
                    },
                );
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
struct ProviderThrottle {
    cooldown_until: Option<f64>,
    events: Vec<(f64, u64)>,
    trimmed_at: Option<f64>,
}

fn load_throttle_state(
    throttle: Option<&Value>,
    now: f64,
    settings: &GateSettings,
) -> HashMap<String, ProviderThrottle> {
    let mut out = HashMap::new();
    let Some(obj) = throttle.and_then(Value::as_object) else {
        return out;
    };
    if obj.get("schema").and_then(Value::as_str) != Some(THROTTLE_SCHEMA) {
        return out;
    }
    let Some(provs) = obj.get("providers").and_then(Value::as_object) else {
        return out;
    };
    if provs.len() > MAX_PROVIDERS {
        return out;
    }
    let cutoff = now - settings.rate_window_s;
    for (prov, entry) in provs {
        if !provider_re().is_match(prov) {
            continue;
        }
        let Some(e) = entry.as_object() else {
            continue;
        };
        let cooldown = json_finite(e.get("cooldown_until")).filter(|u| *u > now);
        let trimmed = json_finite(e.get("trimmed_at")).filter(|t| *t > cutoff && *t <= now + settings.clock_skew_s);
        let mut events = Vec::new();
        if let Some(arr) = e.get("events").and_then(Value::as_array) {
            for item in arr.iter().take(MAX_THROTTLE_EVENTS) {
                if let Some(pair) = item.as_array() {
                    if pair.len() == 2 {
                        if let (Some(ts), Some(tok)) = (json_finite(pair.first()), pair[1].as_u64()) {
                            if ts > cutoff && ts <= now + settings.clock_skew_s {
                                events.push((ts, tok));
                            }
                        }
                    }
                }
            }
        }
        out.insert(
            prov.clone(),
            ProviderThrottle {
                cooldown_until: cooldown,
                events,
                trimmed_at: trimmed,
            },
        );
    }
    out
}

fn check_throttled(
    pool: &PoolSpec,
    throttle_state: &HashMap<String, ProviderThrottle>,
    settings: &GateSettings,
    now: f64,
) -> Option<(&'static str, String, f64)> {
    let mut provs: Vec<&str> = pool
        .meters
        .iter()
        .filter_map(|m| m.split('/').next())
        .collect();
    provs.sort_unstable();
    provs.dedup();

    // Cooldown takes precedence over rate_window.
    let mut worst_cd: Option<(f64, String)> = None;
    for &p in &provs {
        if let Some(cd) = throttle_state.get(p).and_then(|st| st.cooldown_until) {
            if cd > now && worst_cd.as_ref().is_none_or(|(cur, _)| cd > *cur) {
                worst_cd = Some((cd, p.to_owned()));
            }
        }
    }
    if let Some((until, prov)) = worst_cd {
        return Some(("cooldown", prov, until));
    }

    let (req_lim, tok_lim) = pool.rate_limits?;
    let since = now - settings.rate_window_s;
    if tok_lim.is_some() {
        for &p in &provs {
            if let Some(t) = throttle_state.get(p).and_then(|st| st.trimmed_at) {
                if t > since {
                    return Some(("rate_window", p.to_owned(), t + settings.rate_window_s));
                }
            }
        }
    }
    let mut recent: Vec<(f64, u64, &str)> = Vec::new();
    for &p in &provs {
        if let Some(st) = throttle_state.get(p) {
            for &(t, n) in &st.events {
                if t > since {
                    recent.push((t, n, p));
                }
            }
        }
    }
    recent.sort_by(|a, b| a.0.total_cmp(&b.0));
    if recent.is_empty() {
        return None;
    }
    let req_count = recent.len() as u64;
    let tok_sum: u64 = recent.iter().map(|(_, n, _)| *n).fold(0u64, u64::saturating_add);
    let exceeded = req_lim.is_some_and(|lim| req_count >= lim)
        || tok_lim.is_some_and(|lim| tok_sum >= lim);
    if exceeded {
        return Some((
            "rate_window",
            recent[0].2.to_owned(),
            recent[0].0 + settings.rate_window_s,
        ));
    }
    None
}

fn match_label(text: &str, labels: &HashSet<String>, delims: &[String]) -> Option<String> {
    let trimmed: String = text.chars().take(MAX_HOOK_TEXT_CHARS).collect();
    let t = casefold(trimmed.trim());
    if t.is_empty() {
        return None;
    }
    let folded_delims: Vec<String> = delims.iter().map(|d| casefold(d)).collect();
    labels
        .iter()
        .filter(|lab| !lab.is_empty())
        .filter(|lab| {
            t == **lab
                || folded_delims
                    .iter()
                    .any(|d| t.starts_with(&format!("{lab}{d}")))
        })
        .max_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
        .cloned()
}

fn is_orchestrator(text: &str, settings: &GateSettings) -> bool {
    match_label(text, &settings.orchestrators, &settings.title_delims).is_some()
}

fn is_pace_exempt(agent: &str, settings: &GateSettings) -> bool {
    settings.pace_exemptions && settings.pace_exempt_agents.contains(&casefold(agent.trim()))
}

fn pool_labels(
    pools: &BTreeMap<String, PoolSpec>,
    settings: &GateSettings,
    include_pool_names: bool,
) -> HashMap<String, Vec<String>> {
    let mut recipient_names: HashSet<String> = DEFAULT_PACE_EXEMPT_AGENTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    recipient_names.extend(settings.pace_exempt_agents.iter().cloned());

    let mut labels: HashMap<String, Vec<String>> = HashMap::new();
    for (name, pool) in pools {
        let dispatchers: HashSet<String> = pool.dispatchers.iter().map(|d| casefold(d)).collect();
        let mut agents: HashSet<String> = pool
            .agents
            .iter()
            .map(|a| casefold(a))
            .filter(|a| !dispatchers.contains(a) || recipient_names.contains(a))
            .collect();
        if include_pool_names {
            agents.insert(casefold(name));
        }
        for label in agents {
            labels.entry(label).or_default().push(name.clone());
        }
    }
    labels
}

fn is_step_down_model(
    row: &Map<String, Value>,
    driver: &str,
    model: &str,
    settings: &GateSettings,
) -> bool {
    if !settings.step_down || row.get("state").and_then(Value::as_str) != Some(HOLD) {
        return false;
    }
    if !matches!(
        row.get("reason").and_then(Value::as_str),
        Some("over_pace") | Some("reopen_wait")
    ) {
        return false;
    }
    let Some(provider) = settings.worker_drivers.get(driver) else {
        return false;
    };
    if row.get("step_down").and_then(Value::as_str) != Some(provider.as_str()) {
        return false;
    }
    settings
        .worker_tiers
        .get(provider)
        .is_some_and(|tiers| tiers.len() >= 2 && tiers[1..].iter().any(|m| m == model))
}

/// True iff at least one recipient passes authoritative admission via `STEP_DOWN` on `pool_name`
/// using a configured `(worker_driver, cheaper_worker_tier_model)` combination
/// (parity with `usage-ledger/scripts/team_gate.py::_candidate_step_down`).
fn candidate_step_down(
    evaluated_pools: &BTreeMap<String, Map<String, Value>>,
    pools: &BTreeMap<String, PoolSpec>,
    pool_name: &str,
    recipients: &[String],
    settings: &GateSettings,
) -> bool {
    if !settings.step_down || settings.worker_drivers.is_empty() {
        return false;
    }

    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for (drv, prov) in &settings.worker_drivers {
        if let Some(tiers) = settings.worker_tiers.get(prov) {
            if tiers.len() >= 2 {
                for mdl in &tiers[1..] {
                    pairs.push((drv.as_str(), mdl.as_str()));
                }
            }
        }
    }
    if pairs.is_empty() {
        return false;
    }

    let labels = pool_labels(pools, settings, true);
    let workers = pool_labels(pools, settings, false);
    let label_keys: HashSet<String> = labels.keys().cloned().collect();
    let worker_keys: HashSet<String> = workers.keys().cloned().collect();
    let pool_names: HashSet<String> = pools.keys().map(|n| casefold(n)).collect();

    let mut standing: HashSet<String> = DEFAULT_PACE_EXEMPT_AGENTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    standing.extend(settings.pace_exempt_agents.iter().cloned());

    let mut dispatchers: HashSet<String> = HashSet::new();
    for pool in pools.values() {
        for d in &pool.dispatchers {
            let folded = casefold(d);
            if !standing.contains(&folded) && !worker_keys.contains(&folded) {
                dispatchers.insert(folded);
            }
        }
    }

    for recipient in recipients {
        let title = casefold(recipient.trim());
        if title.is_empty() {
            continue;
        }
        let label = match_label(&title, &label_keys, &settings.title_delims);
        let worker = match_label(&title, &worker_keys, &settings.title_delims);
        let dispatcher = match_label(&title, &dispatchers, &settings.title_delims);
        let blocked = is_orchestrator(&title, settings)
            || dispatcher
                .as_ref()
                .is_some_and(|d| worker.as_ref().is_none_or(|w| d.len() >= w.len()));
        if blocked {
            continue;
        }
        let eligible_worker = worker
            .as_ref()
            .filter(|w| label.as_ref().is_none_or(|l| w.len() >= l.len()) && !pool_names.contains(w.as_str()));
        let Some(worker_name) = eligible_worker else {
            continue;
        };

        let exempt = is_pace_exempt(worker_name, settings);

        // Resolve all pools bound to this recipient + `pool_name`.
        let mut matched_pools: Vec<String> = vec![pool_name.to_owned()];
        for (n, spec) in pools {
            if (casefold(n) == title || spec.agents.iter().any(|a| casefold(a) == title))
                && !matched_pools.contains(n)
            {
                matched_pools.push(n.clone());
            }
        }
        if let Some(ref lab) = label {
            if let Some(lab_pools) = labels.get(lab) {
                for n in lab_pools {
                    if !matched_pools.contains(n) {
                        matched_pools.push(n.clone());
                    }
                }
            }
        }

        for &(drv, mdl) in &pairs {
            let mut all_admitted = true;
            let mut stepped_target = false;
            for m_name in &matched_pools {
                let Some(row) = evaluated_pools.get(m_name) else {
                    all_admitted = false;
                    break;
                };
                let state = row.get("state").and_then(Value::as_str).unwrap_or(HOLD);
                let reason = row.get("reason").and_then(Value::as_str).unwrap_or("");
                if state == OPEN {
                    continue;
                }
                if exempt
                    && matches!(reason, "over_pace" | "reopen_wait")
                    && row.get("retry_at").is_none()
                {
                    // Admitted via pace_exempt, not STEP_DOWN.
                    continue;
                }
                if is_step_down_model(row, drv, mdl, settings) {
                    if m_name == pool_name {
                        stepped_target = true;
                    }
                    continue;
                }
                all_admitted = false;
                break;
            }
            if all_admitted && stepped_target {
                return true;
            }
        }
    }

    false
}

fn format_iso_sec(now: f64) -> String {
    let ts = Timestamp::from_second(now.trunc() as i64).unwrap_or(Timestamp::UNIX_EPOCH);
    let dt = jiff::tz::Offset::UTC.to_datetime(ts);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

fn compact_gate_pool(pool: &Map<String, Value>) -> Value {
    let mut row = Map::new();
    for k in ["pool", "state", "reason"] {
        if let Some(v) = pool.get(k) {
            row.insert(k.to_owned(), v.clone());
        }
    }
    for k in [
        "meter",
        "usage_percent",
        "gap_pts",
        "step_down",
        "failover",
        "retry_at",
        "provider",
        "burn_providers",
    ] {
        if let Some(v) = pool.get(k) {
            if !v.is_null() && !matches!(v, Value::Array(a) if a.is_empty()) {
                row.insert(k.to_owned(), v.clone());
            }
        }
    }
    if pool.get("latched").and_then(Value::as_bool) == Some(true) {
        row.insert("latched".to_owned(), Value::Bool(true));
    }
    Value::Object(row)
}

fn compact_team_gate(result: &Map<String, Value>) -> Value {
    let pools = result
        .get("pools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut non_open = Vec::new();
    let mut open_n = 0usize;
    let mut step_down_n = 0usize;
    let mut hold_n = 0usize;

    for p in &pools {
        let Some(pm) = p.as_object() else {
            continue;
        };
        if pm.get("state").and_then(Value::as_str) == Some(OPEN) {
            open_n += 1;
        } else {
            if pm.get("step_down").and_then(Value::as_str).is_some() {
                step_down_n += 1;
            } else {
                hold_n += 1;
            }
            non_open.push(compact_gate_pool(pm));
        }
    }

    let mut out = Map::new();
    out.insert(
        "available".to_owned(),
        result.get("available").cloned().unwrap_or(json!(false)),
    );
    out.insert(
        "state".to_owned(),
        result.get("state").cloned().unwrap_or(json!(HOLD)),
    );
    out.insert(
        "reason".to_owned(),
        result.get("reason").cloned().unwrap_or(json!("unknown")),
    );
    out.insert(
        "admitted".to_owned(),
        result.get("admitted").cloned().unwrap_or(json!(false)),
    );
    out.insert(
        "observed_at".to_owned(),
        result.get("observed_at").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "enabled".to_owned(),
        result.get("enabled").cloned().unwrap_or(json!(true)),
    );
    out.insert(
        "input_unreadable".to_owned(),
        result
            .get("input_unreadable")
            .cloned()
            .unwrap_or(json!(false)),
    );
    out.insert(
        "counts".to_owned(),
        json!({
            "total": pools.len(),
            "open": open_n,
            "step_down": step_down_n,
            "hold": hold_n
        }),
    );
    out.insert("pools".to_owned(), Value::Array(non_open));
    if let Some(fo) = result.get("failover").filter(|v| !v.is_null()) {
        out.insert("failover".to_owned(), fo.clone());
    }
    if let Some(errs) = result
        .get("errors")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        out.insert("errors".to_owned(), Value::Array(errs.clone()));
    }
    Value::Object(out)
}

pub fn handle_call(
    skill_dir: &Path,
    args: &Map<String, Value>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let (config, cfg_errors) = load_config(skill_dir);
    let (settings, set_errors) = GateSettings::from_config(&config);
    if !settings.mcp_tool {
        return Ok(ToolOutput {
            payload: json!({
                "available": false,
                "state": HOLD,
                "reason": "tool_switched_off"
            }),
            is_error: true,
        });
    }

    let compact = match args.get("compact") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(BadArguments(
                "team_gate compact must be a boolean".to_owned(),
            ))
        }
    };

    let mut selector_count = 0usize;
    let mut pool_arg: Option<&str> = None;
    let mut agent_arg: Option<&str> = None;

    for (k, v) in args {
        if k == "compact" {
            continue;
        }
        if k != "pool" && k != "agent" {
            return Err(BadArguments(
                "team_gate takes one of pool or agent (a short string)".to_owned(),
            ));
        }
        let Some(s) = v.as_str() else {
            return Err(BadArguments(
                "team_gate takes one of pool or agent (a short string)".to_owned(),
            ));
        };
        let len = s.chars().count();
        if len == 0 || len > MAX_NAME_CHARS {
            return Err(BadArguments(
                "team_gate takes one of pool or agent (a short string)".to_owned(),
            ));
        }
        selector_count += 1;
        if k == "pool" {
            pool_arg = Some(s);
        } else {
            agent_arg = Some(s);
        }
    }
    if selector_count > 1 {
        return Err(BadArguments(
            "team_gate takes one of pool or agent (a short string)".to_owned(),
        ));
    }

    let (pools, pool_errors) = load_pools(&config);
    let mut errors: Vec<String> = Vec::new();
    for e in cfg_errors
        .into_iter()
        .chain(set_errors)
        .chain(pool_errors)
    {
        if !errors.contains(&e) {
            errors.push(e);
        }
    }
    let unreadable = errors.iter().any(|e| e.starts_with(UNREADABLE));

    let mut by_key: HashMap<String, Option<Value>> = HashMap::new();
    if settings.enabled && !unreadable {
        let usage = evaluate_usage_status(skill_dir, now);
        if let Some(rows) = usage.get("windows").and_then(Value::as_array) {
            for r in rows {
                if let (Some(prov), Some(win)) = (
                    r.get("provider").and_then(Value::as_str),
                    r.get("window").and_then(Value::as_str),
                ) {
                    if win == "five_hour" || win == "weekly" {
                        let key = format!("{prov}/{win}");
                        by_key
                            .entry(key)
                            .and_modify(|slot| *slot = None)
                            .or_insert(Some(r.clone()));
                    }
                }
            }
        }
    }

    let prior_val = if settings.daemon_file {
        resolve_skill_root(skill_dir)
            .and_then(|root| read_json_object(&root.join("daemon").join(GATE_FILE), Some(&root)).value)
    } else {
        None
    };
    let prior_pools = load_prior_pools(prior_val.as_ref(), now, settings.clock_skew_s);

    let throttle_val = if settings.throttle {
        resolve_skill_root(skill_dir).and_then(|root| {
            read_json_object(&root.join("daemon").join(THROTTLE_FILE), Some(&root)).value
        })
    } else {
        None
    };
    let throttle_state = load_throttle_state(throttle_val.as_ref(), now, &settings);

    let pacing = resolve_skill_root(skill_dir).and_then(|root| {
        let result = read_json_object(&root.join("daemon").join("toggles.json"), Some(&root));
        match result.state {
            SourceState::Ok => result.value.map(|v| v["provider_pacing"].clone()),
            SourceState::Missing => Some(Value::Null),
            _ => None,
        }
    });
    let mut meter_decisions: HashMap<String, MeterDecision> = HashMap::new();
    for spec in pools.values() {
        for m in &spec.meters {
            if !meter_decisions.contains_key(m) {
                let prov = m.split('/').next().unwrap_or("");
                let burn = settings.burn_providers.contains(prov);
                let row = by_key.get(m).and_then(Option::as_ref);
                let auto_burn = pacing.as_ref().is_some_and(|profiles| {
                    fw_core::pacing::gate_pre_reset_burn_active(profiles, prov, |window| {
                        let row = by_key.get(&format!("{prov}/{window}"))?.as_ref()?;
                        if row["freshness"] != "fresh" || row["pace"]["level"] == "unknown" {
                            return None;
                        }
                        Some((
                            row["usage_percent"].as_f64()?,
                            row["observed_at"].as_f64()?,
                            row["reset_at"].as_f64()?,
                        ))
                    }, now)
                });
                let cap = if auto_burn && settings.hold_at_pct == DEFAULT_HOLD_AT_PCT {
                    fw_core::pacing::QUOTA_EXHAUSTED_PCT
                } else {
                    settings.hold_at_pct
                };
                meter_decisions.insert(m.clone(), evaluate_meter(row, cap, burn || auto_burn));
            }
        }
    }

    let hold_rank = |reason: &str| match reason {
        "unknown" => 0usize,
        "at_cap" => 1,
        "over_pace" => 2,
        _ => 3,
    };

    let stopped = resolve_skill_root(skill_dir)
        .is_none_or(|root| fw_core::storage::estop_active(&root, "daemon"));
    let mut evaluated_pools: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for (name, spec) in &pools {
        let was = prior_pools
            .get(name)
            .filter(|w| now - w.observed_at <= settings.prior_max_age_s);
        let was_latched = was.is_some_and(|w| w.latched);

        let mut p = Map::new();
        p.insert("pool".to_owned(), json!(name));
        p.insert("state".to_owned(), json!(HOLD));
        p.insert("reason".to_owned(), json!("config_invalid"));
        p.insert("meter".to_owned(), Value::Null);
        p.insert("gap_pts".to_owned(), Value::Null);
        p.insert("usage_percent".to_owned(), Value::Null);
        p.insert("agents".to_owned(), json!(spec.agents));
        p.insert("dispatchers".to_owned(), json!(spec.dispatchers));
        p.insert("meters".to_owned(), json!(spec.meters));
        p.insert("enabled".to_owned(), Value::Bool(spec.enabled));
        p.insert("latched".to_owned(), Value::Bool(false));

        let mut burning_provs: Vec<String> = spec
            .meters
            .iter()
            .filter(|m| meter_decisions.get(*m).is_some_and(|d| d.burn_mode))
            .filter_map(|m| m.split('/').next().map(ToOwned::to_owned))
            .collect();
        burning_provs.sort();
        burning_provs.dedup();
        if !burning_provs.is_empty() {
            p.insert("burn_providers".to_owned(), json!(burning_provs));
        }

        if unreadable {
            p.insert("reason".to_owned(), json!(UNREADABLE));
            p.insert("latched".to_owned(), Value::Bool(was_latched));
        } else if !settings.enabled {
            p.insert("state".to_owned(), json!(OPEN));
            p.insert("reason".to_owned(), json!("gate_disabled"));
        } else if spec.invalid.is_some() {
            p.insert("latched".to_owned(), Value::Bool(was_latched));
        } else if !spec.enabled {
            p.insert("state".to_owned(), json!(OPEN));
            p.insert("reason".to_owned(), json!("pool_disabled"));
        } else if spec.meters.is_empty() {
            p.insert("state".to_owned(), json!(OPEN));
            p.insert("reason".to_owned(), json!("no_meter"));
        } else {
            let ms: Vec<(&String, &MeterDecision)> = spec
                .meters
                .iter()
                .filter_map(|m| meter_decisions.get(m).map(|d| (m, d)))
                .collect();
            let held: Vec<(&String, &MeterDecision)> =
                ms.iter().copied().filter(|(_, d)| d.state == HOLD).collect();
            if !held.is_empty() {
                let (m, d) = held
                    .into_iter()
                    .min_by(|(m1, d1), (m2, d2)| {
                        hold_rank(d1.reason)
                            .cmp(&hold_rank(d2.reason))
                            .then_with(|| {
                                let g1 = -(d1.gap_pts.unwrap_or(0.0));
                                let g2 = -(d2.gap_pts.unwrap_or(0.0));
                                g1.total_cmp(&g2)
                            })
                            .then_with(|| m1.cmp(m2))
                    })
                    .unwrap();
                let any_latch_reason = ms
                    .iter()
                    .any(|(_, x)| matches!(x.reason, "over_pace" | "at_cap" | "reopen_wait"));
                p.insert("reason".to_owned(), json!(d.reason));
                p.insert("meter".to_owned(), json!(m));
                p.insert("gap_pts".to_owned(), json!(d.gap_pts));
                p.insert("usage_percent".to_owned(), json!(d.usage_percent));
                p.insert(
                    "latched".to_owned(),
                    Value::Bool(any_latch_reason || was_latched),
                );
            } else {
                let paced: Vec<(&String, &MeterDecision)> =
                    ms.iter().copied().filter(|(_, d)| !d.burn_mode).collect();
                let pool_set = if !paced.is_empty() { &paced } else { &ms };
                let (m, d) = pool_set
                    .iter()
                    .copied()
                    .max_by(|(m1, d1), (m2, d2)| {
                        d1.gap_pts
                            .unwrap_or(f64::NEG_INFINITY)
                            .total_cmp(&d2.gap_pts.unwrap_or(f64::NEG_INFINITY))
                            .then_with(|| m1.cmp(m2))
                    })
                    .unwrap();
                p.insert("meter".to_owned(), json!(m));
                p.insert("gap_pts".to_owned(), json!(d.gap_pts));
                p.insert("usage_percent".to_owned(), json!(d.usage_percent));
                if was_latched
                    && !paced.is_empty()
                    && d.gap_pts.is_some_and(|g| g > -settings.reopen_margin_pts)
                {
                    p.insert("reason".to_owned(), json!("reopen_wait"));
                    p.insert("latched".to_owned(), Value::Bool(true));
                } else {
                    p.insert("state".to_owned(), json!(OPEN));
                    p.insert("reason".to_owned(), json!("at_or_under_pace"));
                }
            }

            let cur_state = p.get("state").and_then(Value::as_str).unwrap_or(HOLD);
            let cur_reason = p.get("reason").and_then(Value::as_str).unwrap_or("");
            let soft_hold = matches!(cur_reason, "over_pace" | "reopen_wait");
            let hit = if !throttle_state.is_empty() && (cur_state == OPEN || soft_hold) {
                check_throttled(spec, &throttle_state, &settings, now)
            } else {
                None
            };
            if let Some((why, prov, retry_at)) = hit {
                if cur_state == OPEN {
                    p.insert("state".to_owned(), json!(HOLD));
                    p.insert("reason".to_owned(), json!(why));
                    p.insert("provider".to_owned(), json!(prov));
                    p.insert("retry_at".to_owned(), json!(retry_at));
                }
            } else if soft_hold {
                if settings.pace_exemptions
                    && !spec.agents.is_empty()
                    && spec
                        .agents
                        .iter()
                        .all(|a| settings.pace_exempt_agents.contains(&casefold(a.trim())))
                {
                    p.insert("state".to_owned(), json!(OPEN));
                    p.insert("reason".to_owned(), json!("pace_exempt"));
                    p.insert("latched".to_owned(), Value::Bool(false));
                } else if settings.step_down && !settings.no_step_down_pools.contains(&casefold(name))
                {
                    let unique_provs: HashSet<&str> = spec
                        .meters
                        .iter()
                        .filter_map(|m| m.split('/').next())
                        .collect();
                    if unique_provs.len() == 1 {
                        let prov = *unique_provs.iter().next().unwrap();
                        if settings
                            .worker_tiers
                            .get(prov)
                            .is_some_and(|tiers| tiers.len() >= 2)
                        {
                            p.insert("step_down".to_owned(), json!(prov));
                        }
                    }
                }
            }
        }

        if stopped {
            p.insert("state".to_owned(), json!(HOLD));
            p.insert("reason".to_owned(), json!("estop_active"));
            p.remove("step_down");
        }
        let cur_state = p.get("state").and_then(Value::as_str).unwrap_or(HOLD);
        let since = was
            .filter(|w| w.state == cur_state)
            .and_then(|w| w.since.filter(|s| *s >= 0.0 && *s <= w.observed_at.min(now)))
            .unwrap_or(now);
        p.insert("since".to_owned(), json!(since));
        p.insert(
            "previous".to_owned(),
            was.map(|w| Value::String(w.state.clone()))
                .unwrap_or(Value::Null),
        );
        evaluated_pools.insert(name.clone(), p);
    }

    // Failover resolution (one hop to an open healthy target pool).
    let open_healthy: HashSet<String> = evaluated_pools
        .iter()
        .filter(|(_, p)| {
            p.get("state").and_then(Value::as_str) == Some(OPEN)
                && matches!(
                    p.get("reason").and_then(Value::as_str),
                    Some("at_or_under_pace") | Some("no_meter")
                )
        })
        .map(|(k, _)| k.clone())
        .collect();

    for (name, p) in &mut evaluated_pools {
        let target = pools.get(name).and_then(|s| s.failover.as_ref());
        let state = p.get("state").and_then(Value::as_str).unwrap_or("");
        let reason = p.get("reason").and_then(Value::as_str).unwrap_or("");
        let eligible_reason = matches!(
            reason,
            "cooldown" | "rate_window" | "at_cap" | "over_pace" | "reopen_wait"
        );
        let resolved = if settings.failover && state == HOLD && eligible_reason {
            target
                .filter(|t| open_healthy.contains(*t))
                .cloned()
                .map(Value::String)
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        p.insert("failover".to_owned(), resolved);
    }

    // Query selection (pool, agent, or all pools).
    let selected_names: Vec<String> = if let Some(pool_name) = pool_arg {
        if !evaluated_pools.contains_key(pool_name) {
            return Ok(ToolOutput {
                payload: json!({
                    "available": false,
                    "state": HOLD,
                    "reason": "unknown_pool",
                    "error": "unknown pool"
                }),
                is_error: true,
            });
        }
        vec![pool_name.to_owned()]
    } else if let Some(agent_name) = agent_arg {
        let needle = casefold(agent_name.trim());
        let matches: Vec<String> = pools
            .iter()
            .filter(|(n, spec)| {
                casefold(n) == needle || spec.agents.iter().any(|a| casefold(a) == needle)
            })
            .map(|(n, _)| n.clone())
            .collect();
        if matches.is_empty() {
            return Ok(ToolOutput {
                payload: json!({
                    "available": false,
                    "state": HOLD,
                    "reason": "unknown_pool",
                    "error": "no pool lists agent"
                }),
                is_error: true,
            });
        }
        matches
    } else {
        evaluated_pools.keys().cloned().collect()
    };

    let mut picked: Vec<Map<String, Value>> = selected_names
        .iter()
        .filter_map(|n| evaluated_pools.get(n).cloned())
        .collect();
    for row in &mut picked {
        if row.get("state").and_then(Value::as_str) == Some(HOLD)
            && row.get("step_down").and_then(Value::as_str).is_some()
        {
            let pool_name = row
                .get("pool")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let recipients: Vec<String> = if let Some(agent_name) = agent_arg {
                vec![agent_name.to_owned()]
            } else {
                let pool_agents: Vec<String> = row
                    .get("agents")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                if pool_agents.is_empty() {
                    vec![pool_name.clone()]
                } else {
                    pool_agents
                }
            };
            if !candidate_step_down(
                &evaluated_pools,
                &pools,
                &pool_name,
                &recipients,
                &settings,
            ) {
                row.remove("step_down");
            }
        }
    }
    let held: Vec<&Map<String, Value>> = picked
        .iter()
        .filter(|p| p.get("state").and_then(Value::as_str) == Some(HOLD))
        .collect();
    let hard: Vec<&Map<String, Value>> = held
        .iter()
        .copied()
        .filter(|p| {
            !(p.get("step_down").and_then(Value::as_str).is_some()
                && matches!(
                    p.get("reason").and_then(Value::as_str),
                    Some("over_pace") | Some("reopen_wait")
                ))
        })
        .collect();

    let empty_reason = if settings.enabled {
        "no_pools"
    } else {
        "gate_disabled"
    };
    let first_row = hard.first().or_else(|| held.first()).copied().or_else(|| picked.first());
    let mut reason = first_row
        .and_then(|r| r.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or(empty_reason)
        .to_owned();
    if stopped {
        reason = "estop_active".to_owned();
    } else if unreadable && pool_arg.is_none() && agent_arg.is_none() {
        reason = "input_unreadable".to_owned();
    }
    let state = if stopped || !hard.is_empty() || unreadable {
        HOLD
    } else if !held.is_empty() {
        STEP_DOWN_STATE
    } else {
        OPEN
    };
    let admitted = state == OPEN && !unreadable;
    let failover = if !held.is_empty() {
        first_row.and_then(|r| r.get("failover")).cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };

    let mut answer = Map::new();
    answer.insert("available".to_owned(), Value::Bool(!unreadable));
    answer.insert("state".to_owned(), json!(state));
    answer.insert("reason".to_owned(), json!(reason));
    answer.insert("admitted".to_owned(), Value::Bool(admitted));
    answer.insert("observed_at".to_owned(), json!(format_iso_sec(now)));
    answer.insert(
        "pools".to_owned(),
        Value::Array(picked.into_iter().map(Value::Object).collect()),
    );
    answer.insert("errors".to_owned(), json!(errors));
    answer.insert("input_unreadable".to_owned(), Value::Bool(unreadable));
    answer.insert("enabled".to_owned(), Value::Bool(settings.enabled));
    answer.insert("failover".to_owned(), failover);

    let payload = if compact {
        compact_team_gate(&answer)
    } else {
        Value::Object(answer)
    };

    Ok(ToolOutput {
        payload,
        is_error: unreadable,
    })
}
