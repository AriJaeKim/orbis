//! `team_gate` MCP tool: fail-closed dispatch gate evaluation with commercial-neutral defaults.
#![forbid(unsafe_code)]

use crate::pacing::{json_finite, PROVIDERS};
use crate::sources::{read_json_object, resolve_skill_root, SourceState};
use crate::strict_json::casefold;
use crate::tools::usage_status::evaluate_usage_status;
use crate::tools::{read_only_annotations, BadArguments, ToolOutput};
use fw_core::pacing::team_gate::{
    evaluate_meter, MeterDecision, RateLimits, DEFAULT_HOLD_AT_PCT, MAX_THROTTLE_EVENTS,
};
use jiff::Timestamp;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

const SCHEMA: &str = "fw.team_gate/1";
const THROTTLE_SCHEMA: &str = "fw.throttle/1";
const GATE_FILE: &str = "team_gate.json";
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
const MAX_PROVIDERS: usize = 32;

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
    rate_limits: RateLimits,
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
    let rate_limits = RateLimits::parse(obj.get("rate_limits"))?;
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
                            rate_limits: RateLimits::default(),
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

mod evaluation;
pub use evaluation::handle_call;
