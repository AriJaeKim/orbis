//! Native dispatch gate evaluation matching `origin/main` `team_gate.py`.
//!
//! Includes burn mode, throttle (cooldowns & rolling-window RPM/TPM), failover,
//! step-down model admission, pace exemptions, dispatch roster resolution, and hysteresis.
//!
//! Commercial neutrality & cutover rule (Blueprint Section 2 + Trap 5):
//! `pools`, `pace_exempt_agents`, `orchestrators`, and `no_step_down_pools` default to empty
//! so native `fw-hooks` contains no personal team labels and requires explicit config.

#![forbid(unsafe_code)]

use crate::core_compat::json::{finite_number, format_py_g, strict_u64};
use crate::core_compat::pacing::casefold;
use crate::core_compat::storage::{expand_user, read_json_object, resolve_path, ReadState};
use crate::saved_view::{usage_status_windows, ProjectedWindow};
pub use fw_contract::delegation_contract::ExecutionRole;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

pub const SCHEMA: &str = "fw.team_gate/1";
pub const FILE: &str = "team_gate.json";
pub const THROTTLE_SCHEMA: &str = "fw.throttle/1";
pub const THROTTLE_FILE: &str = "throttle.json";
pub const DAEMON_DIR: &str = "daemon";
pub const CONFIG_FILE: &str = "config.json";
pub const CONFIG_KEY: &str = "dispatch_gate";
pub const WINDOWS: [&str; 2] = ["five_hour", "weekly"];
pub const OPEN: &str = "open";
pub const HOLD: &str = "hold";
pub const STEP_DOWN_STATE: &str = "step_down";
pub const STEP_DOWN: &str = "STEP_DOWN";
pub const UNREADABLE: &str = "config_unreadable";

pub const MINUTE_S: i64 = 60;
pub const HOUR_S: i64 = 3600;
pub const DAY_S: i64 = 86400;
pub const WEEK_S: i64 = 7 * 86400;
pub const KIB: usize = 1 << 10;
pub const MIB: usize = 1 << 20;
pub const PCT_MAX: f64 = 100.0;
pub const DEFAULT_HOLD_AT_PCT: f64 = 99.0;

pub const MAX_POOLS: usize = 32;
pub const MAX_LABELS: usize = 24;
pub const MAX_METERS: usize = 8;
pub const MAX_NOTE_CHARS: usize = 200;
pub const MAX_NAME_CHARS: usize = 40;
pub const HOOK_STDIN_MAX_BYTES: usize = MIB;
pub const HOOK_TEXT_MAX_CHARS: usize = 4 * KIB;
pub const MAX_THROTTLE_EVENTS: usize = 512;
pub const MAX_PROVIDERS: usize = 32;
pub const MAX_RATE_LIMIT: u64 = 1_000_000_000;

const HOLD_REASONS: [&str; 3] = ["unknown", "at_cap", "over_pace"];
const LATCH_REASONS: [&str; 3] = ["over_pace", "at_cap", "reopen_wait"];
const PACE_HOLDS: [&str; 2] = ["over_pace", "reopen_wait"];
const FAILOVER_REASONS: [&str; 5] = [
    "cooldown",
    "rate_window",
    "at_cap",
    "over_pace",
    "reopen_wait",
];
const FAILOVER_TARGET_REASONS: [&str; 2] = ["at_or_under_pace", "no_meter"];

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

fn notify_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9:_-]{0,127}$").unwrap())
}

fn notify_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9]{0,3}$").unwrap())
}

#[derive(Debug, Clone, PartialEq)]
pub struct HookSettings {
    pub tools: Vec<(String, String)>,
    pub shell_tools: Vec<String>,
    pub scripts: Vec<String>,
    pub title_delims: Vec<String>,
    pub threads: Vec<(String, String)>,
    pub targets: Vec<(String, String)>,
}

impl HookSettings {
    pub fn defaults() -> Self {
        Self {
            tools: vec![
                (
                    "mcp__t3-code__delegate_task".to_owned(),
                    "delegate".to_owned(),
                ),
                (
                    "mcp__t3-code__t3_thread_launch".to_owned(),
                    "launch".to_owned(),
                ),
                (
                    "mcp__t3-code__t3_thread_send".to_owned(),
                    "thread".to_owned(),
                ),
                (
                    "mcp__t3_code_direct__delegate_task".to_owned(),
                    "delegate".to_owned(),
                ),
                (
                    "mcp__t3_code__delegate_task".to_owned(),
                    "delegate".to_owned(),
                ),
                (
                    "mcp__t3_code__t3_thread_launch".to_owned(),
                    "launch".to_owned(),
                ),
                (
                    "mcp__t3_code__t3_thread_send".to_owned(),
                    "thread".to_owned(),
                ),
            ],
            shell_tools: vec!["Bash".to_owned(), "PowerShell".to_owned()],
            scripts: vec!["codex_send.ps1".to_owned()],
            title_delims: vec![
                ":".to_owned(),
                " -".to_owned(),
                " (".to_owned(),
                " \u{2014}".to_owned(),
            ],
            threads: Vec::new(),
            targets: Vec::new(),
        }
    }

    pub fn tool_kind(&self, tool: &str) -> Option<&str> {
        self.tools
            .iter()
            .find(|(k, _)| k == tool)
            .map(|(_, v)| v.as_str())
    }

    pub fn has_shell_tool(&self, tool: &str) -> bool {
        self.shell_tools.iter().any(|s| s == tool)
    }

    pub fn thread_pool(&self, thread_id: &str) -> Option<&str> {
        self.threads
            .iter()
            .find(|(k, _)| k == thread_id)
            .map(|(_, v)| v.as_str())
    }

    pub fn target_pool(&self, target: &str) -> Option<&str> {
        self.targets
            .iter()
            .find(|(k, _)| k == target)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GateSettings {
    pub enabled: bool,
    pub step_down: bool,
    pub pace_exemptions: bool,
    pub worker_tiers: BTreeMap<String, Vec<String>>,
    pub worker_drivers: BTreeMap<String, String>,
    pub pace_exempt_agents: Vec<String>,
    pub orchestrators: Vec<String>,
    pub no_step_down_pools: Vec<String>,
    pub daemon_file: bool,
    pub posts: bool,
    pub mcp_tool: bool,
    pub enforce: bool,
    pub throttle: bool,
    pub failover: bool,
    pub reopen_margin_pts: f64,
    pub hold_at_pct: f64,
    pub prior_max_age_s: i64,
    pub post_min_gap_s: i64,
    pub doc_max_age_s: i64,
    pub stuck_after_s: i64,
    pub clock_skew_s: i64,
    pub max_doc_bytes: usize,
    pub hook_log_max_bytes: usize,
    pub team_status_max_age_s: i64,
    pub retry_after_default_s: i64,
    pub retry_after_max_s: i64,
    pub rate_window_s: i64,
    pub channel: Option<String>,
    pub hook: HookSettings,
    pub burn_providers: BTreeSet<String>,
    pub provider_pacing: Value,
    pub pre_reset_burn_available: bool,
}

fn default_worker_tiers() -> BTreeMap<String, Vec<String>> {
    let mut m = BTreeMap::new();
    m.insert(
        "anthropic".to_owned(),
        vec![
            "claude-opus-5-6".to_owned(),
            "claude-sonnet-5-6".to_owned(),
            "claude-sonnet-5-5".to_owned(),
            "claude-haiku-5-5".to_owned(),
        ],
    );
    m.insert(
        "openai".to_owned(),
        vec![
            "gpt-6.2-sol".to_owned(),
            "gpt-6.1-terra".to_owned(),
            "gpt-6-luna".to_owned(),
        ],
    );
    m.insert(
        "gemini".to_owned(),
        vec!["gemini-4-neon".to_owned(), "gemini-4-hydrogen".to_owned(), "gemini-4-carbon".to_owned()],
    );
    m
}

fn default_worker_drivers() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("claudeAgent".to_owned(), "anthropic".to_owned());
    m.insert("codex".to_owned(), "openai".to_owned());
    m.insert("antigravity".to_owned(), "gemini".to_owned());
    m
}

impl Default for GateSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            step_down: true,
            pace_exemptions: true,
            worker_tiers: default_worker_tiers(),
            worker_drivers: default_worker_drivers(),
            // Commercial-neutral defaults: no personal team labels baked in.
            pace_exempt_agents: Vec::new(),
            orchestrators: Vec::new(),
            no_step_down_pools: Vec::new(),
            daemon_file: true,
            posts: true,
            mcp_tool: true,
            enforce: true,
            throttle: false,
            failover: false,
            reopen_margin_pts: 0.5,
            hold_at_pct: DEFAULT_HOLD_AT_PCT,
            prior_max_age_s: 30 * MINUTE_S,
            post_min_gap_s: 15 * MINUTE_S,
            doc_max_age_s: 10 * MINUTE_S,
            stuck_after_s: 30 * MINUTE_S,
            clock_skew_s: MINUTE_S,
            max_doc_bytes: MIB,
            hook_log_max_bytes: 256 * KIB,
            team_status_max_age_s: 5 * MINUTE_S,
            retry_after_default_s: MINUTE_S,
            retry_after_max_s: HOUR_S,
            rate_window_s: MINUTE_S,
            channel: None,
            hook: HookSettings::defaults(),
            burn_providers: BTreeSet::new(),
            provider_pacing: Value::Null,
            pre_reset_burn_available: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateLimits {
    pub requests: Option<u64>,
    pub tokens: Option<u64>,
}

impl RateLimits {
    pub fn is_empty(&self) -> bool {
        self.requests.is_none() && self.tokens.is_none()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PoolConfig {
    pub agents: Vec<String>,
    pub dispatchers: Vec<String>,
    pub meters: Vec<String>,
    pub note: String,
    pub enabled: bool,
    pub rate_limits: RateLimits,
    pub failover: Option<String>,
    pub invalid: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeterDecision {
    pub state: String,
    pub reason: String,
    pub gap_pts: Option<f64>,
    pub usage_percent: Option<f64>,
    pub elapsed_pct: Option<f64>,
    pub observed_at: Option<f64>,
    pub reset_at: Option<f64>,
    pub burn_mode: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PoolDecision {
    pub state: String,
    pub reason: String,
    pub meter: Option<String>,
    pub gap_pts: Option<f64>,
    pub usage_percent: Option<f64>,
    pub agents: Vec<String>,
    pub dispatchers: Vec<String>,
    pub meters: Vec<String>,
    pub enabled: bool,
    pub latched: bool,
    pub since: f64,
    pub previous: Option<String>,
    pub burn_providers: Vec<String>,
    pub pace_only: bool,
    pub step_down: Option<String>,
    pub provider: Option<String>,
    pub retry_at: Option<f64>,
    pub failover: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeferredLatch {
    pub observed_at: f64,
    pub since: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchState {
    pub enabled: bool,
    pub since: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GateDoc {
    pub schema: String,
    pub updated_at: f64,
    pub observed_at: String,
    pub enabled: bool,
    pub switch: SwitchState,
    pub meters: BTreeMap<String, MeterDecision>,
    pub pools: BTreeMap<String, PoolDecision>,
    pub errors: Vec<String>,
    pub deferred_latches: Option<BTreeMap<String, DeferredLatch>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Destination {
    pub pools: Vec<String>,
    pub identified: bool,
    pub worker: Option<String>,
    pub exempt: Option<String>,
    pub driver: Option<String>,
    pub model: Option<String>,
    pub issue: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DispatchRoster {
    pub by_name: HashMap<String, BTreeSet<String>>,
    pub by_thread: HashMap<String, Vec<String>>,
    pub targets: HashMap<String, Map<String, Value>>,
    pub providers: HashMap<String, Map<String, Value>>,
    pub thread_pools: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdmissionVerdict {
    pub allowed: bool,
    pub state: String,
    pub reason: String,
    pub pool: Option<String>,
    pub row: Option<PoolDecision>,
    pub pools: Vec<String>,
    pub admissions: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub state: String,
    pub reason: String,
    pub observed_at: String,
    pub pools: Vec<(String, PoolDecision)>,
    pub errors: Vec<String>,
    pub input_unreadable: bool,
    pub enabled: bool,
}

fn iso_utc(t: f64) -> String {
    let secs = t.floor() as i64;
    DateTime::<Utc>::from_timestamp(secs, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
}

pub fn burn_providers(config: &Map<String, Value>) -> BTreeSet<String> {
    let modes = config.get("burn_mode").and_then(Value::as_object);
    let global_burn = config.get("burn");
    let mut out = BTreeSet::new();
    for provider in ["anthropic", "openai", "gemini", "antigravity_claude"] {
        let effective = modes.and_then(|m| m.get(provider)).or(global_burn);
        if effective == Some(&Value::Bool(true)) {
            out.insert(provider.to_owned());
        }
    }
    out
}

fn dispatch_block(config: &Map<String, Value>) -> (Option<&Map<String, Value>>, Vec<String>) {
    match config.get(CONFIG_KEY) {
        None | Some(Value::Null) => (None, Vec::new()),
        Some(Value::Object(m)) => (Some(m), Vec::new()),
        Some(_) => (None, vec![format!("{UNREADABLE}:block_invalid")]),
    }
}

fn parse_hook_settings(raw: Option<&Value>, errors: &mut Vec<String>) -> HookSettings {
    let mut out = HookSettings::defaults();
    let Some(raw) = raw else {
        return out;
    };
    if raw.is_null() {
        return out;
    }
    let Some(obj) = raw.as_object() else {
        errors.push("setting_invalid:hook".to_owned());
        return out;
    };

    let parse_str_map = |key: &str, target: &mut Vec<(String, String)>, errs: &mut Vec<String>| {
        if let Some(v) = obj.get(key) {
            if let Some(m) = v.as_object() {
                if m.values().all(Value::is_string) {
                    *target = m
                        .iter()
                        .map(|(k, val)| (k.clone(), val.as_str().unwrap().to_owned()))
                        .collect();
                    return;
                }
            }
            errs.push(format!("setting_invalid:hook.{key}"));
        }
    };

    let parse_str_list = |key: &str, target: &mut Vec<String>, errs: &mut Vec<String>| {
        if let Some(v) = obj.get(key) {
            if let Some(arr) = v.as_array() {
                if arr.iter().all(Value::is_string) {
                    *target = arr
                        .iter()
                        .map(|item| item.as_str().unwrap().to_owned())
                        .collect();
                    return;
                }
            }
            errs.push(format!("setting_invalid:hook.{key}"));
        }
    };

    parse_str_map("tools", &mut out.tools, errors);
    parse_str_list("shell_tools", &mut out.shell_tools, errors);
    parse_str_list("scripts", &mut out.scripts, errors);
    parse_str_list("title_delims", &mut out.title_delims, errors);
    parse_str_map("threads", &mut out.threads, errors);
    parse_str_map("targets", &mut out.targets, errors);

    out
}

fn validate_policy_list(v: &Value, re: &Regex) -> Option<Vec<String>> {
    let arr = v.as_array()?;
    if arr.len() > MAX_LABELS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?;
        if !re.is_match(s) {
            return None;
        }
        let cf = casefold(s);
        if !seen.insert(cf.clone()) {
            return None;
        }
        out.push(cf);
    }
    Some(out)
}

fn validate_worker_tiers(v: &Value) -> Option<BTreeMap<String, Vec<String>>> {
    let obj = v.as_object()?;
    if obj.len() > MAX_PROVIDERS {
        return None;
    }
    let mut out = BTreeMap::new();
    for (prov, tiers_v) in obj {
        if !provider_re().is_match(prov) {
            return None;
        }
        let arr = tiers_v.as_array()?;
        if arr.len() < 2 || arr.len() > MAX_LABELS {
            return None;
        }
        let mut seen = HashSet::new();
        let mut tiers = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item.as_str()?;
            if !model_re().is_match(s) || !seen.insert(casefold(s)) {
                return None;
            }
            tiers.push(s.to_owned());
        }
        out.insert(prov.clone(), tiers);
    }
    Some(out)
}

fn validate_worker_drivers(v: &Value) -> Option<BTreeMap<String, String>> {
    let obj = v.as_object()?;
    if obj.len() > MAX_PROVIDERS {
        return None;
    }
    let mut out = BTreeMap::new();
    for (drv, prov_v) in obj {
        let prov = prov_v.as_str()?;
        if !model_re().is_match(drv) || !provider_re().is_match(prov) {
            return None;
        }
        out.insert(drv.clone(), prov.to_owned());
    }
    Some(out)
}

pub fn settings(config: &Map<String, Value>) -> (GateSettings, Vec<String>) {
    let (block_opt, mut errors) = dispatch_block(config);
    let mut out = GateSettings {
        burn_providers: burn_providers(config),
        ..GateSettings::default()
    };
    let Some(block) = block_opt else {
        return (out, errors);
    };

    let mut parse_bool = |key: &str, dest: &mut bool| {
        if let Some(v) = block.get(key) {
            if let Some(b) = v.as_bool() {
                *dest = b;
            } else {
                errors.push(format!("setting_invalid:{key}"));
            }
        }
    };
    parse_bool("enabled", &mut out.enabled);
    parse_bool("step_down", &mut out.step_down);
    parse_bool("pace_exemptions", &mut out.pace_exemptions);
    parse_bool("daemon_file", &mut out.daemon_file);
    parse_bool("posts", &mut out.posts);
    parse_bool("mcp_tool", &mut out.mcp_tool);
    parse_bool("enforce", &mut out.enforce);
    parse_bool("throttle", &mut out.throttle);
    parse_bool("failover", &mut out.failover);

    if let Some(v) = block.get("pace_exempt_agents") {
        match validate_policy_list(v, label_re()) {
            Some(list) => out.pace_exempt_agents = list,
            None => errors.push("setting_invalid:pace_exempt_agents".to_owned()),
        }
    }
    if let Some(v) = block.get("orchestrators") {
        match validate_policy_list(v, label_re()) {
            Some(list) => out.orchestrators = list,
            None => errors.push("setting_invalid:orchestrators".to_owned()),
        }
    }
    if let Some(v) = block.get("no_step_down_pools") {
        match validate_policy_list(v, pool_re()) {
            Some(list) => out.no_step_down_pools = list,
            None => errors.push("setting_invalid:no_step_down_pools".to_owned()),
        }
    }
    if let Some(v) = block.get("worker_tiers") {
        match validate_worker_tiers(v) {
            Some(tiers) => out.worker_tiers = tiers,
            None => errors.push("setting_invalid:worker_tiers".to_owned()),
        }
    }
    if let Some(v) = block.get("worker_drivers") {
        match validate_worker_drivers(v) {
            Some(drivers) => out.worker_drivers = drivers,
            None => errors.push("setting_invalid:worker_drivers".to_owned()),
        }
    }

    let mut parse_f64 = |key: &str, lo: f64, hi: f64, dest: &mut f64| {
        if let Some(v) = block.get(key) {
            if let Some(n) = finite_number(v) {
                if (lo..=hi).contains(&n) {
                    *dest = n;
                    return;
                }
            }
            errors.push(format!("setting_invalid:{key}"));
        }
    };
    parse_f64(
        "reopen_margin_pts",
        0.0,
        PCT_MAX / 2.0,
        &mut out.reopen_margin_pts,
    );
    parse_f64("hold_at_pct", 1.0, PCT_MAX, &mut out.hold_at_pct);

    let mut parse_i64 = |key: &str, lo: i64, hi: i64, dest: &mut i64| {
        if let Some(v) = block.get(key) {
            if let Some(n) = finite_number(v) {
                if (lo as f64..=hi as f64).contains(&n) {
                    *dest = n as i64;
                    return;
                }
            }
            errors.push(format!("setting_invalid:{key}"));
        }
    };
    parse_i64("prior_max_age_s", MINUTE_S, DAY_S, &mut out.prior_max_age_s);
    parse_i64("post_min_gap_s", 0, DAY_S, &mut out.post_min_gap_s);
    parse_i64("doc_max_age_s", MINUTE_S, DAY_S, &mut out.doc_max_age_s);
    parse_i64("stuck_after_s", MINUTE_S, WEEK_S, &mut out.stuck_after_s);
    parse_i64("clock_skew_s", 0, HOUR_S, &mut out.clock_skew_s);
    parse_i64(
        "team_status_max_age_s",
        MINUTE_S,
        DAY_S,
        &mut out.team_status_max_age_s,
    );
    parse_i64(
        "retry_after_default_s",
        1,
        HOUR_S,
        &mut out.retry_after_default_s,
    );
    parse_i64(
        "retry_after_max_s",
        MINUTE_S,
        DAY_S,
        &mut out.retry_after_max_s,
    );
    parse_i64("rate_window_s", 1, HOUR_S, &mut out.rate_window_s);

    let mut parse_usize = |key: &str, lo: usize, hi: usize, dest: &mut usize| {
        if let Some(v) = block.get(key) {
            if let Some(n) = finite_number(v) {
                if (lo as f64..=hi as f64).contains(&n) {
                    *dest = n as usize;
                    return;
                }
            }
            errors.push(format!("setting_invalid:{key}"));
        }
    };
    parse_usize("max_doc_bytes", KIB, 16 * MIB, &mut out.max_doc_bytes);
    parse_usize(
        "hook_log_max_bytes",
        KIB,
        16 * MIB,
        &mut out.hook_log_max_bytes,
    );

    if let Some(v) = block.get("channel") {
        if v.is_null() {
            out.channel = None;
        } else if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.channel = Some(trimmed.to_owned());
            } else {
                errors.push("setting_invalid:channel".to_owned());
            }
        } else {
            errors.push("setting_invalid:channel".to_owned());
        }
    }

    out.hook = parse_hook_settings(block.get("hook"), &mut errors);
    (out, errors)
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
    let mut configured = Vec::new();
    if let Some(arr) = val.and_then(Value::as_array) {
        for item in arr {
            let label = item.as_str().map(str::trim).unwrap_or("");
            let chars = label.chars().count();
            if chars > 0 && chars <= MAX_NAME_CHARS && !configured.iter().any(|x| x == label) {
                configured.push(label.to_owned());
                if configured.len() == MAX_LABELS {
                    break;
                }
            }
        }
    }
    let mut combined = Vec::new();
    for item in defaults.iter().chain(configured.iter()) {
        if !combined.iter().any(|x| x == item) {
            combined.push(item.clone());
        }
    }
    combined
}

pub fn parse_pool(name: &str, raw: &Value) -> Result<PoolConfig, &'static str> {
    if !pool_re().is_match(name) {
        return Err("pool_name_invalid");
    }
    let Some(obj) = raw.as_object() else {
        return Err("pool_fields_invalid");
    };
    const ALLOWED: [&str; 7] = [
        "agents",
        "dispatchers",
        "meters",
        "note",
        "enabled",
        "rate_limits",
        "failover",
    ];
    if obj.keys().any(|k| !ALLOWED.contains(&k.as_str())) {
        return Err("pool_fields_invalid");
    }
    let agents = parse_labels(obj.get("agents"));
    let dispatchers = if obj.contains_key("dispatchers") {
        parse_labels(obj.get("dispatchers"))
    } else {
        Some(Vec::new())
    };
    let (Some(agents), Some(dispatchers)) = (agents, dispatchers) else {
        return Err("pool_labels_invalid");
    };
    if agents.is_empty() {
        return Err("pool_labels_invalid");
    }
    let Some(meters_arr) = obj.get("meters").and_then(Value::as_array) else {
        return Err("pool_meters_invalid");
    };
    if meters_arr.len() > MAX_METERS {
        return Err("pool_meters_invalid");
    }
    let mut meters = Vec::new();
    for item in meters_arr {
        let Some(m) = item.as_str() else {
            return Err("pool_meters_invalid");
        };
        if !meter_re().is_match(m) {
            return Err("pool_meters_invalid");
        }
        if !meters.iter().any(|x| x == m) {
            meters.push(m.to_owned());
        }
    }
    let note = match obj.get("note") {
        None => String::new(),
        Some(Value::String(s)) if s.chars().count() <= MAX_NOTE_CHARS => s.clone(),
        _ => return Err("pool_note_invalid"),
    };
    let enabled = match obj.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        _ => return Err("pool_enabled_invalid"),
    };

    let mut rate_limits = RateLimits::default();
    if let Some(rl_val) = obj.get("rate_limits") {
        let Some(rl_obj) = rl_val.as_object() else {
            return Err("pool_rate_limits_invalid");
        };
        for (k, v) in rl_obj {
            if k != "requests" && k != "tokens" {
                return Err("pool_rate_limits_invalid");
            }
            let Some(n) = strict_u64(v) else {
                return Err("pool_rate_limits_invalid");
            };
            if n == 0 || n > MAX_RATE_LIMIT {
                return Err("pool_rate_limits_invalid");
            }
            if k == "requests" {
                if n > MAX_THROTTLE_EVENTS as u64 {
                    return Err("pool_rate_limits_invalid");
                }
                rate_limits.requests = Some(n);
            } else {
                rate_limits.tokens = Some(n);
            }
        }
    }

    let failover = match obj.get("failover") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => Some(String::new()), // triggers pool_failover_invalid in load_pools
    };

    Ok(PoolConfig {
        agents,
        dispatchers,
        meters,
        note,
        enabled,
        rate_limits,
        failover,
        invalid: None,
    })
}

/// Load pools from `config.json` `dispatch_gate.pools` (commercial-neutral: no built-in personal pools).
pub fn load_pools(config: &Map<String, Value>) -> (BTreeMap<String, PoolConfig>, Vec<String>) {
    load_pools_over(config, &BTreeMap::new())
}

pub fn load_pools_over(
    config: &Map<String, Value>,
    builtins: &BTreeMap<String, Value>,
) -> (BTreeMap<String, PoolConfig>, Vec<String>) {
    let (block_opt, mut errors) = dispatch_block(config);
    let mut raw: BTreeMap<String, Value> = builtins.clone();
    if let Some(block) = block_opt {
        if let Some(extra_val) = block.get("pools") {
            if let Some(extra) = extra_val.as_object() {
                for (name, pool) in extra {
                    if pool.is_null() {
                        raw.remove(name);
                    } else {
                        raw.insert(name.clone(), pool.clone());
                    }
                }
            } else {
                errors.push(format!("{UNREADABLE}:pools_invalid"));
            }
        }
    }
    if raw.len() > MAX_POOLS {
        errors.push(format!("{UNREADABLE}:too_many_pools"));
        raw = builtins.clone();
    }

    let mut pools = BTreeMap::new();
    for (name, val) in &raw {
        let named = pool_re().is_match(name);
        match parse_pool(name, val) {
            Ok(pool) => {
                pools.insert(name.clone(), pool);
            }
            Err(err) => {
                errors.push(format!("{err}:{}", if named { name.as_str() } else { "?" }));
                if named {
                    let obj = val.as_object();
                    let builtin_obj = builtins.get(name).and_then(Value::as_object);
                    let default_agents = builtin_obj
                        .and_then(|b| b.get("agents"))
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let default_dispatchers = builtin_obj
                        .and_then(|b| b.get("dispatchers"))
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    pools.insert(
                        name.clone(),
                        PoolConfig {
                            agents: salvage_labels(
                                obj.and_then(|o| o.get("agents")),
                                &default_agents,
                            ),
                            dispatchers: salvage_labels(
                                obj.and_then(|o| o.get("dispatchers")),
                                &default_dispatchers,
                            ),
                            meters: Vec::new(),
                            note: String::new(),
                            enabled: true,
                            rate_limits: RateLimits::default(),
                            failover: None,
                            invalid: Some(err.to_owned()),
                        },
                    );
                }
            }
        }
    }

    let existing_names: HashSet<String> = pools.keys().cloned().collect();
    for (name, pool) in pools.iter_mut() {
        if let Some(ref target) = pool.failover {
            if target.is_empty() || target == name || !existing_names.contains(target) {
                errors.push(format!("pool_failover_invalid:{name}"));
                pool.failover = None;
            }
        }
    }
    (pools, errors)
}

// ---------------------------------------------------------------- roster, labels, step-down, admission

pub fn pool_labels(
    pools: &BTreeMap<String, PoolConfig>,
    policy: &GateSettings,
    include_pool_names: bool,
) -> Vec<(String, Vec<String>)> {
    let recipient_names: HashSet<String> = policy.pace_exempt_agents.iter().cloned().collect();
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for (name, pool) in pools {
        let dispatchers: HashSet<String> = pool.dispatchers.iter().map(|d| casefold(d)).collect();
        let mut pool_labs: Vec<String> = Vec::new();
        for a in &pool.agents {
            let cf = casefold(a);
            if (!dispatchers.contains(&cf) || recipient_names.contains(&cf))
                && !pool_labs.contains(&cf)
            {
                pool_labs.push(cf);
            }
        }
        if include_pool_names {
            let ncf = casefold(name);
            if !pool_labs.contains(&ncf) {
                pool_labs.push(ncf);
            }
        }
        for label in pool_labs {
            if let Some((_, existing)) = out.iter_mut().find(|(k, _)| *k == label) {
                existing.push(name.clone());
            } else {
                out.push((label, vec![name.clone()]));
            }
        }
    }
    out
}

pub fn match_label<'a, I>(text: &str, labels: I, delims: &[String]) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let t = casefold(
        text.chars()
            .take(HOOK_TEXT_MAX_CHARS)
            .collect::<String>()
            .trim(),
    );
    if t.is_empty() {
        return None;
    }
    let delims_cf: Vec<String> = delims.iter().map(|d| casefold(d)).collect();
    let mut best: Option<(usize, String)> = None;
    for raw_lab in labels {
        let trimmed = raw_lab.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lab = casefold(trimmed);
        let matched = t == lab
            || delims_cf.iter().any(|d| {
                t.strip_prefix(lab.as_str())
                    .is_some_and(|rest| rest.starts_with(d.as_str()))
            });
        if matched {
            let len = lab.chars().count();
            if best.as_ref().is_none_or(|(bl, _)| len > *bl) {
                best = Some((len, lab));
            }
        }
    }
    best.map(|(_, s)| s)
}

pub fn agent_pools(pools: &BTreeMap<String, PoolConfig>, agent: &str) -> Vec<String> {
    let name = casefold(agent.trim());
    pools
        .iter()
        .filter(|(n, p)| name == casefold(n) || p.agents.iter().any(|a| name == casefold(a)))
        .map(|(n, _)| n.clone())
        .collect()
}

/// The role a dispatch title names. A title can only ever lose authority: one
/// that names an orchestrator, even as a prefix such as "Neon - worker", is
/// refused as a dispatch target and gets no worker identity or exemption. The
/// orchestrator's own pacing exemption is decided by the daemon from the run's
/// verified execution role, never from a title, seat name or model.
pub fn execution_role(text: &str, policy: &GateSettings) -> ExecutionRole {
    let named = match_label(
        text,
        policy.orchestrators.iter().map(String::as_str),
        &policy.hook.title_delims,
    );
    if named.is_some() {
        ExecutionRole::Orchestrator
    } else {
        ExecutionRole::Worker
    }
}

pub fn is_orchestrator(text: &str, policy: &GateSettings) -> bool {
    execution_role(text, policy).is_orchestrator()
}

pub fn pace_exempt(agent: Option<&str>, policy: &GateSettings) -> bool {
    if !policy.pace_exemptions {
        return false;
    }
    let Some(a) = agent else {
        return false;
    };
    let cf = casefold(a.trim());
    policy.pace_exempt_agents.iter().any(|x| x == &cf)
}

pub fn is_step_down_model(
    row: &PoolDecision,
    driver: Option<&str>,
    model: Option<&str>,
    policy: &GateSettings,
) -> bool {
    if !policy.step_down || row.state != HOLD || !PACE_HOLDS.contains(&row.reason.as_str()) {
        return false;
    }
    let Some(drv) = driver else {
        return false;
    };
    let Some(mdl) = model else {
        return false;
    };
    let Some(provider) = policy.worker_drivers.get(drv) else {
        return false;
    };
    if row.step_down.as_deref() != Some(provider.as_str()) {
        return false;
    }
    let Some(tiers) = policy.worker_tiers.get(provider) else {
        return false;
    };
    tiers.len() >= 2 && tiers[1..].iter().any(|m| m == mdl)
}

pub fn apply_pace_exemption(
    row: &PoolDecision,
    agent: Option<&str>,
    policy: &GateSettings,
) -> PoolDecision {
    if pace_exempt(agent, policy)
        && row.pace_only
        && row.state == HOLD
        && PACE_HOLDS.contains(&row.reason.as_str())
    {
        let mut out = row.clone();
        out.state = OPEN.to_owned();
        out.reason = "pace_exempt".to_owned();
        out.latched = false;
        out.step_down = None;
        out.pace_only = false;
        return out;
    }
    row.clone()
}

fn parse_notify_bindings(config: &Map<String, Value>) -> Vec<(String, String)> {
    let Some(block) = config.get("collab_t3_notify").and_then(Value::as_object) else {
        return Vec::new();
    };
    const VALID_KEYS: [&str; 6] = [
        "mode",
        "bindings",
        "send_timeout_s",
        "event_window_s",
        "max_candidates_per_cycle",
        "max_claims",
    ];
    if block.keys().any(|k| !VALID_KEYS.contains(&k.as_str())) {
        return Vec::new();
    }
    if let Some(mode) = block.get("mode") {
        if !matches!(mode.as_str(), Some("off" | "shadow" | "on")) {
            return Vec::new();
        }
    }
    for (k, max_v) in [
        ("send_timeout_s", 15u64),
        ("event_window_s", 3600),
        ("max_candidates_per_cycle", 16),
        ("max_claims", 100_000),
    ] {
        if let Some(v) = block.get(k) {
            if !strict_u64(v).is_some_and(|n| n > 0 && n <= max_v) {
                return Vec::new();
            }
        }
    }
    let Some(rows) = block.get("bindings").and_then(Value::as_array) else {
        return Vec::new();
    };
    if rows.len() > 16 {
        return Vec::new();
    }
    let mut threads = HashSet::new();
    let mut out = Vec::new();
    for row_v in rows {
        let Some(row) = row_v.as_object() else {
            return Vec::new();
        };
        const ROW_KEYS: [&str; 5] = [
            "channel",
            "recipient",
            "thread_id",
            "approved",
            "thresholds",
        ];
        if row.keys().any(|k| !ROW_KEYS.contains(&k.as_str())) {
            return Vec::new();
        }
        let Some(approved) = row.get("approved").and_then(Value::as_bool) else {
            return Vec::new();
        };
        let Some(channel) = row.get("channel").and_then(Value::as_str) else {
            return Vec::new();
        };
        if channel.contains('\0') || !expand_user(channel).is_absolute() {
            return Vec::new();
        }
        let Some(recipient) = row.get("recipient").and_then(Value::as_str) else {
            return Vec::new();
        };
        let rc_lower = recipient.to_ascii_lowercase();
        let is_bare_q =
            rc_lower.starts_with('q') && rc_lower[1..].bytes().all(|b| b.is_ascii_digit());
        if is_bare_q || !notify_prefix_re().is_match(recipient) {
            return Vec::new();
        }
        let Some(thread) = row.get("thread_id").and_then(Value::as_str) else {
            return Vec::new();
        };
        if !notify_id_re().is_match(thread) || !threads.insert(thread.to_owned()) {
            return Vec::new();
        }
        if let Some(th) = row.get("thresholds") {
            let Some(th_obj) = th.as_object() else {
                return Vec::new();
            };
            for (k, v) in th_obj {
                if k != "weekly_pct" && k != "session_pct" {
                    return Vec::new();
                }
                let Some(n) = finite_number(v) else {
                    return Vec::new();
                };
                if n <= 0.0 || n > 100.0 {
                    return Vec::new();
                }
            }
        }
        if approved {
            out.push((casefold(recipient), thread.to_owned()));
        }
    }
    out
}

pub fn dispatch_roster(config: &Map<String, Value>, policy: &GateSettings) -> DispatchRoster {
    let mut roster = DispatchRoster::default();
    let block = config.get("dispatch_router").and_then(Value::as_object);
    if let Some(prov_obj) = block
        .and_then(|b| b.get("providers"))
        .and_then(Value::as_object)
    {
        for (k, v) in prov_obj {
            if let Some(m) = v.as_object() {
                roster.providers.insert(k.clone(), m.clone());
            }
        }
    }
    if let Some(tgt_obj) = block
        .and_then(|b| b.get("targets"))
        .and_then(Value::as_object)
    {
        for (k, v) in tgt_obj {
            if let Some(m) = v.as_object() {
                roster.targets.insert(casefold(k.trim()), m.clone());
            }
        }
    }
    for (recipient, thread_id) in parse_notify_bindings(config) {
        roster
            .by_name
            .entry(recipient.clone())
            .or_default()
            .insert(thread_id.clone());
        roster
            .by_thread
            .entry(thread_id)
            .or_default()
            .push(recipient);
    }
    for (name, row) in &roster.targets {
        if let Some(thread) = row.get("thread_id").and_then(Value::as_str) {
            if !thread.is_empty() {
                let mut set = BTreeSet::new();
                set.insert(thread.to_owned());
                roster.by_name.insert(name.clone(), set);
                roster
                    .by_thread
                    .entry(thread.to_owned())
                    .or_default()
                    .push(name.clone());
            }
        }
    }
    for (t, p) in &policy.hook.threads {
        roster.thread_pools.insert(t.clone(), p.clone());
    }
    roster
}

fn selection_scope(
    selection: Option<&Map<String, Value>>,
    providers: &HashMap<String, Map<String, Value>>,
    defaults: &BTreeSet<String>,
) -> (Option<String>, Option<String>, Vec<String>, Option<String>) {
    let mut keys: Vec<String> = Vec::new();
    if let Some(sel) = selection {
        for v in sel.values() {
            if let Some(s) = v.as_str() {
                keys.push(s.to_owned());
            }
        }
    }
    let mut driver = selection
        .and_then(|s| s.get("driverKind").or_else(|| s.get("provider")))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let model = selection
        .and_then(|s| s.get("model"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut instances: BTreeSet<String> = BTreeSet::new();
    if let Some(sel) = selection {
        for k in ["instanceId", "providerInstanceId"] {
            if let Some(s) = sel.get(k).and_then(Value::as_str) {
                if !s.is_empty() {
                    instances.insert(s.to_owned());
                }
            }
        }
    }
    if instances.is_empty() && (driver.is_some() || model.is_some()) {
        let mut all_inst: BTreeSet<String> = providers.keys().cloned().collect();
        all_inst.extend(defaults.iter().cloned());
        for instance in all_inst {
            let row = providers.get(&instance);
            if row.is_none() && !defaults.contains(&instance) {
                continue;
            }
            let kind = row
                .and_then(|r| r.get("driver"))
                .and_then(Value::as_str)
                .unwrap_or(instance.as_str());
            let models = row.and_then(|r| r.get("models")).and_then(Value::as_object);
            let driver_ok = driver.as_deref().is_none_or(|d| d == kind);
            let model_ok = model
                .as_deref()
                .is_none_or(|m| models.is_none_or(|ms| ms.contains_key(m)));
            if driver_ok && model_ok {
                instances.insert(instance);
            }
        }
    }

    let mut issue = if instances.len() > 1 {
        Some("ambiguous_provider".to_owned())
    } else {
        None
    };
    for instance in &instances {
        if let Some(row) = providers.get(instance) {
            let drv = row
                .get("driver")
                .and_then(Value::as_str)
                .unwrap_or(instance.as_str());
            keys.push(drv.to_owned());
        }
    }
    if instances.len() == 1 {
        let instance = instances.iter().next().unwrap();
        let row = providers.get(instance);
        let kind = row
            .and_then(|r| r.get("driver"))
            .and_then(Value::as_str)
            .unwrap_or(instance.as_str());
        if let Some(r) = row {
            if driver.as_deref().is_some_and(|d| d != kind) {
                issue = Some("provider_driver_mismatch".to_owned());
            } else if let Some(models) = r.get("models").and_then(Value::as_object) {
                if model.as_deref().is_some_and(|m| !models.contains_key(m)) {
                    issue = Some("provider_model_mismatch".to_owned());
                }
            }
        }
        if driver.is_none() {
            driver = Some(kind.to_owned());
        }
    }
    if let Some(ref d) = driver {
        keys.push(d.clone());
    }
    if let Some(ref m) = model {
        keys.push(m.clone());
    }
    for inst in instances {
        keys.push(inst);
    }
    (driver, model, keys, issue)
}

pub fn resolve_destination(
    pools: &BTreeMap<String, PoolConfig>,
    titles: &[String],
    thread_ids: &[String],
    selection: Option<&Map<String, Value>>,
    current_selection: bool,
    roster: &DispatchRoster,
    policy: &GateSettings,
) -> Destination {
    let delims = &policy.hook.title_delims;
    let clean_titles: Vec<String> = titles
        .iter()
        .map(|t| casefold(t.trim()))
        .filter(|t| !t.is_empty())
        .collect();
    let mut names: Vec<String> = Vec::new();
    let labels = pool_labels(pools, policy, true);
    let workers = pool_labels(pools, policy, false);
    let worker_keys: HashSet<String> = workers.iter().map(|(k, _)| k.clone()).collect();
    let pool_names: HashSet<String> = pools.keys().map(|n| casefold(n)).collect();
    let standing: HashSet<String> = policy.pace_exempt_agents.iter().cloned().collect();
    let dispatchers: Vec<String> = pools
        .values()
        .flat_map(|p| p.dispatchers.iter().map(|d| casefold(d)))
        .filter(|d| !standing.contains(d) && !worker_keys.contains(d))
        .collect();

    let explicit_ids: BTreeSet<String> = thread_ids.iter().cloned().collect();
    let mut ids: Vec<String> = explicit_ids.iter().cloned().collect();
    let mut ambiguous_thread = false;
    for title in &clean_titles {
        if let Some(alias) = match_label(title, roster.by_name.keys().map(String::as_str), delims) {
            if let Some(cands) = roster.by_name.get(&alias) {
                if explicit_ids.is_empty() || cands.is_disjoint(&explicit_ids) {
                    for c in cands {
                        if !ids.contains(c) {
                            ids.push(c.clone());
                        }
                    }
                    if !explicit_ids.is_empty() || cands.len() > 1 {
                        ambiguous_thread = true;
                    }
                }
            }
        }
    }

    let mut bound: Vec<String> = Vec::new();
    for thread in &ids {
        if let Some(list) = roster.by_thread.get(thread) {
            for name in list {
                if !bound.contains(name) {
                    bound.push(name.clone());
                }
            }
        }
    }
    for thread in &ids {
        if let Some(pool) = roster.thread_pools.get(thread) {
            names.push(pool.clone());
        }
    }
    let id_set: BTreeSet<String> = ids.iter().cloned().collect();
    let mut defaults: BTreeSet<String> = BTreeSet::new();
    for name in &bound {
        if let Some(row) = roster.targets.get(name) {
            if roster
                .by_name
                .get(name)
                .is_some_and(|s| !s.is_disjoint(&id_set))
            {
                if let Some(p) = row.get("pool").and_then(Value::as_str) {
                    if !p.is_empty() {
                        names.push(p.to_owned());
                    }
                }
                if let Some(prov) = row.get("provider").and_then(Value::as_str) {
                    if !prov.is_empty() {
                        defaults.insert(prov.to_owned());
                    }
                }
            }
        }
    }

    let mut identity: Vec<String> = Vec::new();
    let mut blocked = ambiguous_thread;
    let combined_titles = dedup_ordered(
        clean_titles
            .into_iter()
            .chain(bound.iter().cloned())
            .collect(),
    );
    let mut worker_and_bound: Vec<&str> = workers.iter().map(|(k, _)| k.as_str()).collect();
    for b in &bound {
        worker_and_bound.push(b.as_str());
    }
    for title in &combined_titles {
        let label = match_label(title, labels.iter().map(|(k, _)| k.as_str()), delims);
        names.extend(agent_pools(pools, title));
        if let Some(ref lab) = label {
            if let Some((_, ps)) = labels.iter().find(|(k, _)| k == lab) {
                names.extend(ps.iter().cloned());
            }
        }
        let worker = match_label(title, worker_and_bound.iter().copied(), delims);
        let dispatcher = match_label(title, dispatchers.iter().map(String::as_str), delims);
        if execution_role(title, policy).is_orchestrator()
            || dispatcher.as_ref().is_some_and(|d| {
                worker
                    .as_ref()
                    .is_none_or(|w| d.chars().count() >= w.chars().count())
            })
        {
            blocked = true;
        }
        if let Some(w) = worker {
            if label
                .as_ref()
                .is_none_or(|l| w.chars().count() >= l.chars().count())
            {
                identity.push(w);
            }
        }
    }

    let identified = !names.is_empty() || !bound.is_empty();
    let (driver, model, mut keys, mut issue) =
        selection_scope(selection, &roster.providers, &defaults);
    if current_selection && identified {
        keys = policy.hook.targets.iter().map(|(k, _)| k.clone()).collect();
        issue = None;
    }
    if !bound.is_empty() && names.is_empty() && issue.is_none() {
        issue = Some("gate_missing_pool".to_owned());
    }
    for k in &keys {
        if let Some(p) = policy.hook.target_pool(k) {
            names.push(p.to_owned());
        }
    }
    if !identified && names.is_empty() {
        issue = None;
    }
    let worker = if !blocked {
        identity
            .iter()
            .find(|n| !pool_names.contains(n.as_str()))
            .cloned()
    } else {
        None
    };
    // Only a worker identity can carry a standing pace exemption.
    let exempt = if !blocked {
        identity
            .iter()
            .find(|n| {
                execution_role(n, policy) == ExecutionRole::Worker
                    && pace_exempt(Some(n.as_str()), policy)
            })
            .cloned()
    } else {
        None
    };
    Destination {
        pools: dedup_ordered(names),
        identified,
        worker,
        exempt,
        driver,
        model,
        issue: if ambiguous_thread {
            Some("ambiguous_thread".to_owned())
        } else {
            issue
        },
    }
}

pub fn admit_dispatch(
    doc: &GateDoc,
    destination: &Destination,
    allow_step_down: bool,
    policy: &GateSettings,
) -> AdmissionVerdict {
    let matched = destination.pools.clone();
    let hold = |reason: String, pool: Option<String>, row: Option<PoolDecision>| AdmissionVerdict {
        allowed: false,
        state: HOLD.to_owned(),
        reason,
        pool,
        row,
        pools: matched.clone(),
        admissions: Vec::new(),
    };

    if doc.errors.iter().any(|e| e.starts_with(UNREADABLE)) {
        return hold(UNREADABLE.to_owned(), None, None);
    }

    let mut admissions: Vec<(String, String)> = Vec::new();
    let mut denied: Vec<(String, PoolDecision)> = Vec::new();
    for name in &matched {
        let Some(row) = doc.pools.get(name) else {
            return hold("unknown_pool".to_owned(), Some(name.clone()), None);
        };
        let p = apply_pace_exemption(row, destination.exempt.as_deref(), policy);
        if p.state == OPEN {
            if p.reason == "pace_exempt" {
                admissions.push((name.clone(), "pace_exempt".to_owned()));
            }
        } else if allow_step_down
            && destination.worker.is_some()
            && destination.issue.is_none()
            && is_step_down_model(
                &p,
                destination.driver.as_deref(),
                destination.model.as_deref(),
                policy,
            )
        {
            admissions.push((name.clone(), STEP_DOWN.to_owned()));
        } else {
            denied.push((name.clone(), p));
        }
    }

    if let Some((name, row)) = denied
        .iter()
        .find(|(_, r)| !PACE_HOLDS.contains(&r.reason.as_str()))
    {
        return hold(row.reason.clone(), Some(name.clone()), Some(row.clone()));
    }
    if let Some(ref iss) = destination.issue {
        if doc.enabled {
            return hold(iss.clone(), None, None);
        }
    }
    if destination.identified && matched.is_empty() && doc.enabled {
        return hold("gate_missing_pool".to_owned(), None, None);
    }
    if !denied.is_empty() {
        let (name, row) = denied
            .iter()
            .find(|(_, r)| r.step_down.is_none())
            .unwrap_or(&denied[0]);
        return hold(row.reason.clone(), Some(name.clone()), Some(row.clone()));
    }

    if let Some((stepped_pool, _)) = admissions.iter().find(|(_, why)| why == STEP_DOWN) {
        let reason = doc
            .pools
            .get(stepped_pool)
            .map(|r| r.reason.clone())
            .unwrap_or_else(|| "over_pace".to_owned());
        return AdmissionVerdict {
            allowed: true,
            state: STEP_DOWN_STATE.to_owned(),
            reason,
            pool: None,
            row: None,
            pools: matched,
            admissions,
        };
    }

    let reason = if admissions.iter().any(|(_, why)| why == "pace_exempt") {
        "pace_exempt".to_owned()
    } else if let Some(first) = matched.first() {
        doc.pools
            .get(first)
            .map(|r| r.reason.clone())
            .unwrap_or_else(|| OPEN.to_owned())
    } else if doc.enabled {
        "no_pools".to_owned()
    } else {
        "gate_disabled".to_owned()
    };

    AdmissionVerdict {
        allowed: true,
        state: OPEN.to_owned(),
        reason,
        pool: None,
        row: None,
        pools: matched,
        admissions,
    }
}

// ---------------------------------------------------------------- decision (pure)

pub fn meter_state(row: Option<&ProjectedWindow>, hold_at: f64, burn_mode: bool) -> MeterDecision {
    let cap = if burn_mode {
        hold_at.min(DEFAULT_HOLD_AT_PCT)
    } else {
        hold_at
    };
    meter_state_with_cap(row, cap, burn_mode)
}

fn meter_state_with_cap(row: Option<&ProjectedWindow>, cap: f64, burn_mode: bool) -> MeterDecision {
    let unknown = MeterDecision {
        state: HOLD.to_owned(),
        reason: "unknown".to_owned(),
        gap_pts: None,
        usage_percent: None,
        elapsed_pct: None,
        observed_at: None,
        reset_at: None,
        burn_mode,
    };
    let Some(r) = row else {
        return unknown;
    };
    if r.freshness != "fresh" {
        return unknown;
    }
    let used = r.usage_percent.filter(|x| x.is_finite());
    let gap = r.pace.gap_pts.filter(|x| x.is_finite());
    let elapsed = r.pace.elapsed_pct.filter(|x| x.is_finite());
    let (Some(used), Some(gap), Some(elapsed)) = (used, gap, elapsed) else {
        return unknown;
    };
    if r.pace.level == "unknown" || used < 0.0 || !(0.0..=PCT_MAX).contains(&elapsed) {
        return unknown;
    }
    let (state, reason) = if used >= cap {
        (HOLD, "at_cap")
    } else if gap > 0.0 && !burn_mode {
        (HOLD, "over_pace")
    } else {
        (OPEN, "at_or_under_pace")
    };
    MeterDecision {
        state: state.to_owned(),
        reason: reason.to_owned(),
        gap_pts: Some(gap),
        usage_percent: Some(used),
        elapsed_pct: Some(elapsed),
        observed_at: r.observed_at.filter(|x| x.is_finite()),
        reset_at: r.reset_at.filter(|x| x.is_finite()),
        burn_mode,
    }
}

#[derive(Debug, Clone)]
struct ProviderThrottle {
    cooldown_until: Option<f64>,
    events: Vec<(f64, u64)>,
    trimmed_at: Option<f64>,
}

fn parse_throttle_state(
    doc: Option<&Map<String, Value>>,
    now: f64,
    settings: &GateSettings,
) -> HashMap<String, ProviderThrottle> {
    let mut out = HashMap::new();
    let Some(doc) = doc else {
        return out;
    };
    if doc.get("schema").and_then(Value::as_str) != Some(THROTTLE_SCHEMA) {
        return out;
    }
    let Some(provs) = doc.get("providers").and_then(Value::as_object) else {
        return out;
    };
    let skew = settings.clock_skew_s as f64;
    let oldest = now - HOUR_S as f64;
    let latest = now + settings.retry_after_max_s as f64 + skew;

    for (prov, raw_v) in provs.iter().take(MAX_PROVIDERS) {
        if !provider_re().is_match(prov) {
            continue;
        }
        let Some(raw) = raw_v.as_object() else {
            continue;
        };
        let until = raw
            .get("cooldown_until")
            .and_then(finite_number)
            .filter(|&u| u > now && u <= latest);
        let mut events = Vec::new();
        if let Some(arr) = raw.get("events").and_then(Value::as_array) {
            for e in arr {
                if let Some(pair) = e.as_array() {
                    if pair.len() == 2 {
                        if let (Some(t), Some(n)) = (finite_number(&pair[0]), strict_u64(&pair[1]))
                        {
                            if t > oldest && t <= now + skew {
                                events.push((t, n));
                            }
                        }
                    }
                }
            }
        }
        if events.len() > MAX_THROTTLE_EVENTS {
            let cut = events.len() - MAX_THROTTLE_EVENTS;
            events.drain(0..cut);
        }
        let trimmed = raw
            .get("trimmed_at")
            .and_then(finite_number)
            .filter(|&t| t > oldest && t <= now + skew);
        out.insert(
            prov.clone(),
            ProviderThrottle {
                cooldown_until: until,
                events,
                trimmed_at: trimmed,
            },
        );
    }
    out
}

fn check_throttled(
    pool: &PoolConfig,
    state: &HashMap<String, ProviderThrottle>,
    settings: &GateSettings,
    now: f64,
) -> Option<(&'static str, String, f64)> {
    let provs = dedup_ordered(
        pool.meters
            .iter()
            .filter_map(|m| m.split_once('/').map(|(p, _)| p.to_owned()))
            .collect(),
    );
    let mut best_cool: Option<(f64, String)> = None;
    for p in &provs {
        if let Some(st) = state.get(p) {
            if let Some(until) = st.cooldown_until {
                if best_cool
                    .as_ref()
                    .is_none_or(|(bu, bp)| until > *bu || (until == *bu && p > bp))
                {
                    best_cool = Some((until, p.clone()));
                }
            }
        }
    }
    if let Some((until, prov)) = best_cool {
        return Some(("cooldown", prov, until));
    }
    if pool.rate_limits.is_empty() {
        return None;
    }
    let since = now - settings.rate_window_s as f64;
    if pool.rate_limits.tokens.is_some() {
        let mut best_trim: Option<(f64, String)> = None;
        for p in &provs {
            if let Some(st) = state.get(p) {
                if let Some(t) = st.trimmed_at {
                    if t > since
                        && best_trim
                            .as_ref()
                            .is_none_or(|(bt, bp)| t > *bt || (t == *bt && p > bp))
                    {
                        best_trim = Some((t, p.clone()));
                    }
                }
            }
        }
        if let Some((t, prov)) = best_trim {
            return Some(("rate_window", prov, t + settings.rate_window_s as f64));
        }
    }
    let mut recent: Vec<(f64, u64, String)> = Vec::new();
    for p in &provs {
        if let Some(st) = state.get(p) {
            for &(t, n) in &st.events {
                if t > since {
                    recent.push((t, n, p.clone()));
                }
            }
        }
    }
    recent.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let used_reqs = recent.len() as u64;
    let used_toks: u128 = recent.iter().map(|(_, n, _)| *n as u128).sum();
    let req_hit = pool
        .rate_limits
        .requests
        .is_some_and(|lim| used_reqs >= lim);
    let tok_hit = pool
        .rate_limits
        .tokens
        .is_some_and(|lim| used_toks >= lim as u128);
    if !recent.is_empty() && (req_hit || tok_hit) {
        return Some((
            "rate_window",
            recent[0].2.clone(),
            recent[0].0 + settings.rate_window_s as f64,
        ));
    }
    None
}

#[derive(Debug, Clone)]
struct PriorPool {
    state: String,
    latched: bool,
    since: Option<f64>,
    observed_at: f64,
}

fn prior_ok(prior: Option<&Map<String, Value>>, now: f64, skew: i64) -> Option<f64> {
    let p = prior?;
    if p.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return None;
    }
    let t = p.get("updated_at").and_then(finite_number)?;
    (t >= 0.0 && t <= now + skew as f64).then_some(t)
}

fn prior_pools(
    prior: Option<&Map<String, Value>>,
    now: f64,
    skew: i64,
) -> HashMap<String, PriorPool> {
    let mut before = HashMap::new();
    let Some(p) = prior else {
        return before;
    };
    let Some(t) = prior_ok(Some(p), now, skew) else {
        return before;
    };
    let max_age = DAY_S as f64;
    if now - t > max_age {
        return before;
    }
    let Some(pools_map) = p.get("pools").and_then(Value::as_object) else {
        return before;
    };

    if let Some(deferred) = p.get("deferred_latches").and_then(Value::as_object) {
        if deferred.len() <= MAX_POOLS {
            for (name, row_val) in deferred {
                if let Some(row) = row_val.as_object() {
                    let observed = row.get("observed_at").and_then(finite_number);
                    if pool_re().is_match(name) {
                        if let Some(obs) = observed {
                            if obs >= 0.0 && obs <= t && now - obs <= max_age {
                                before.insert(
                                    name.clone(),
                                    PriorPool {
                                        state: HOLD.to_owned(),
                                        latched: true,
                                        since: row.get("since").and_then(finite_number),
                                        observed_at: obs,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    for (name, row_val) in pools_map {
        if !pool_re().is_match(name) {
            continue;
        }
        let Some(row) = row_val.as_object() else {
            continue;
        };
        let Some(state) = row.get("state").and_then(Value::as_str) else {
            continue;
        };
        if state != OPEN && state != HOLD {
            continue;
        }
        let reason = row.get("reason").and_then(Value::as_str).unwrap_or("");
        let latched = state == HOLD
            && (row.get("latched") == Some(&Value::Bool(true)) || LATCH_REASONS.contains(&reason));
        before.insert(
            name.clone(),
            PriorPool {
                state: state.to_owned(),
                latched,
                since: row.get("since").and_then(finite_number),
                observed_at: t.min(now),
            },
        );
    }

    before
}

fn switch_state(
    prior: Option<&Map<String, Value>>,
    enabled: bool,
    now: f64,
    skew: i64,
) -> SwitchState {
    let since = if prior_ok(prior, now, skew).is_some() {
        prior
            .and_then(|p| p.get("switch"))
            .and_then(Value::as_object)
            .filter(|sw| sw.get("enabled") == Some(&Value::Bool(enabled)))
            .and_then(|sw| sw.get("since"))
            .and_then(finite_number)
            .filter(|&s| s >= 0.0 && s <= now + skew as f64)
            .unwrap_or(now)
    } else {
        now
    };
    SwitchState { enabled, since }
}

pub fn decide(
    rows: &[ProjectedWindow],
    pools: &BTreeMap<String, PoolConfig>,
    settings: &GateSettings,
    now: f64,
    prior: Option<&Map<String, Value>>,
    raw_errors: &[String],
) -> GateDoc {
    decide_with_throttle(rows, pools, settings, now, prior, raw_errors, None)
}

pub fn decide_with_throttle(
    rows: &[ProjectedWindow],
    pools: &BTreeMap<String, PoolConfig>,
    settings: &GateSettings,
    now: f64,
    prior: Option<&Map<String, Value>>,
    raw_errors: &[String],
    throttle: Option<&Map<String, Value>>,
) -> GateDoc {
    let mut errors = Vec::new();
    for e in raw_errors {
        if !errors.contains(e) {
            errors.push(e.clone());
        }
    }
    let unreadable = errors.iter().any(|e| e.starts_with(UNREADABLE));
    let enabled = settings.enabled;

    let mut by_key: HashMap<String, Option<&ProjectedWindow>> = HashMap::new();
    for r in rows {
        if WINDOWS.contains(&r.window.as_str()) {
            let key = format!("{}/{}", r.provider, r.window);
            match by_key.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    e.insert(None);
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(Some(r));
                }
            }
        }
    }

    let mut meters: BTreeMap<String, MeterDecision> = BTreeMap::new();
    for pool in pools.values() {
        for m in &pool.meters {
            if !meters.contains_key(m) {
                let prov = m.split_once('/').map(|(p, _)| p).unwrap_or("");
                let burn = settings.burn_providers.contains(prov);
                let row = by_key.get(m).and_then(|opt| *opt);
                let auto_burn = settings.pre_reset_burn_available
                    && fw_core::pacing::gate_pre_reset_burn_active(
                        &settings.provider_pacing,
                        prov,
                        |window| {
                            let row = by_key.get(&format!("{prov}/{window}")).copied().flatten()?;
                            if row.freshness != "fresh" || row.pace.level == "unknown" {
                                return None;
                            }
                            Some((row.usage_percent?, row.reset_at?))
                        },
                        now,
                    );
                let decision = if auto_burn {
                    let cap = if settings.hold_at_pct == DEFAULT_HOLD_AT_PCT {
                        PCT_MAX
                    } else {
                        settings.hold_at_pct
                    };
                    meter_state_with_cap(row, cap, true)
                } else {
                    meter_state(row, settings.hold_at_pct, burn)
                };
                meters.insert(m.clone(), decision);
            }
        }
    }

    let before = prior_pools(prior, now, settings.clock_skew_s);
    let throttle_state = if settings.throttle {
        parse_throttle_state(throttle, now, settings)
    } else {
        HashMap::new()
    };
    let mut out: BTreeMap<String, PoolDecision> = BTreeMap::new();

    for (name, pool) in pools {
        let was = before
            .get(name)
            .filter(|w| now - w.observed_at <= settings.prior_max_age_s as f64);
        let was_latched = was.is_some_and(|w| w.latched);

        let burning: Vec<String> = {
            let mut set = BTreeSet::new();
            for m in &pool.meters {
                if meters.get(m).is_some_and(|md| md.burn_mode) {
                    if let Some((prov, _)) = m.split_once('/') {
                        set.insert(prov.to_owned());
                    }
                }
            }
            set.into_iter().collect()
        };

        let mut p = PoolDecision {
            state: HOLD.to_owned(),
            reason: "config_invalid".to_owned(),
            meter: None,
            gap_pts: None,
            usage_percent: None,
            agents: pool.agents.clone(),
            dispatchers: pool.dispatchers.clone(),
            meters: pool.meters.clone(),
            enabled: pool.enabled,
            latched: false,
            since: now,
            previous: was.map(|w| w.state.clone()),
            burn_providers: burning,
            pace_only: false,
            step_down: None,
            provider: None,
            retry_at: None,
            failover: None,
        };

        if unreadable {
            p.reason = UNREADABLE.to_owned();
            p.latched = was_latched;
        } else if !enabled {
            p.state = OPEN.to_owned();
            p.reason = "gate_disabled".to_owned();
        } else if pool.invalid.is_some() {
            p.latched = was_latched;
        } else if !pool.enabled {
            p.state = OPEN.to_owned();
            p.reason = "pool_disabled".to_owned();
        } else if pool.meters.is_empty() {
            p.state = OPEN.to_owned();
            p.reason = "no_meter".to_owned();
        } else {
            let ms: Vec<(&str, &MeterDecision)> = pool
                .meters
                .iter()
                .map(|m| (m.as_str(), &meters[m]))
                .collect();
            let held: Vec<(usize, f64, &str, &MeterDecision)> = ms
                .iter()
                .filter(|(_, s)| s.state == HOLD)
                .map(|&(m, s)| {
                    let prio = HOLD_REASONS
                        .iter()
                        .position(|r| *r == s.reason)
                        .unwrap_or(HOLD_REASONS.len());
                    let neg_gap = -(s.gap_pts.unwrap_or(0.0));
                    (prio, neg_gap, m, s)
                })
                .collect();
            if !held.is_empty() {
                let (_, _, m, s) = held
                    .into_iter()
                    .min_by(|a, b| {
                        a.0.cmp(&b.0)
                            .then_with(|| a.1.total_cmp(&b.1))
                            .then_with(|| a.2.cmp(b.2))
                    })
                    .unwrap();
                let over = ms
                    .iter()
                    .any(|(_, x)| LATCH_REASONS.contains(&x.reason.as_str()));
                p.reason = s.reason.clone();
                p.meter = Some(m.to_owned());
                p.latched = LATCH_REASONS.contains(&s.reason.as_str()) || over || was_latched;
                p.gap_pts = s.gap_pts;
                p.usage_percent = s.usage_percent;
            } else {
                let paced: Vec<(&str, &MeterDecision)> =
                    ms.iter().copied().filter(|(_, s)| !s.burn_mode).collect();
                let pick_from = if !paced.is_empty() { &paced } else { &ms };
                let (m, s) = pick_from
                    .iter()
                    .copied()
                    .max_by(|a, b| {
                        a.1.gap_pts
                            .unwrap_or(f64::NEG_INFINITY)
                            .total_cmp(&b.1.gap_pts.unwrap_or(f64::NEG_INFINITY))
                            .then_with(|| a.0.cmp(b.0))
                    })
                    .unwrap();
                let gap = s.gap_pts.unwrap_or(0.0);
                if was_latched && !paced.is_empty() && gap > -settings.reopen_margin_pts {
                    p.reason = "reopen_wait".to_owned();
                    p.meter = Some(m.to_owned());
                    p.latched = true;
                } else {
                    p.state = OPEN.to_owned();
                    p.reason = "at_or_under_pace".to_owned();
                    p.meter = Some(m.to_owned());
                }
                p.gap_pts = s.gap_pts;
                p.usage_percent = s.usage_percent;
            }

            let soft_hold = PACE_HOLDS.contains(&p.reason.as_str());
            let hit = if !throttle_state.is_empty() && (p.state == OPEN || soft_hold) {
                check_throttled(pool, &throttle_state, settings, now)
            } else {
                None
            };
            if let Some((reason, prov, retry_at)) = hit {
                if p.state == OPEN {
                    p.state = HOLD.to_owned();
                    p.reason = reason.to_owned();
                    p.provider = Some(prov);
                    p.retry_at = Some(retry_at);
                }
            } else if soft_hold {
                if settings.pace_exemptions {
                    p.pace_only = true;
                }
                if !pool.agents.is_empty()
                    && pool
                        .agents
                        .iter()
                        .all(|a| pace_exempt(Some(a.as_str()), settings))
                {
                    p = apply_pace_exemption(&p, Some(&pool.agents[0]), settings);
                } else if settings.step_down && !settings.no_step_down_pools.contains(name) {
                    let provs: BTreeSet<&str> = pool
                        .meters
                        .iter()
                        .filter_map(|m| m.split_once('/').map(|(pr, _)| pr))
                        .collect();
                    if provs.len() == 1 {
                        let prov = *provs.iter().next().unwrap();
                        if settings.worker_tiers.contains_key(prov) {
                            p.step_down = Some(prov.to_owned());
                        }
                    }
                }
            }
        }

        p.since = match was {
            Some(w) if w.state == p.state => match w.since {
                Some(s) if s >= 0.0 && s <= w.observed_at.min(now) => s,
                _ => now,
            },
            _ => now,
        };
        out.insert(name.clone(), p);
    }

    // One-hop failover tagging.
    if settings.failover {
        let states_snapshot: HashMap<String, (String, String)> = out
            .iter()
            .map(|(n, p)| (n.clone(), (p.state.clone(), p.reason.clone())))
            .collect();
        for (name, p) in out.iter_mut() {
            if let Some(ref target) = pools[name].failover {
                let ok = p.state == HOLD && FAILOVER_REASONS.contains(&p.reason.as_str());
                if ok {
                    if let Some((t_state, t_reason)) = states_snapshot.get(target) {
                        if t_state == OPEN && FAILOVER_TARGET_REASONS.contains(&t_reason.as_str()) {
                            p.failover = Some(target.clone());
                        }
                    }
                }
            }
        }
    }

    let deferred_latches = if unreadable {
        let missing: BTreeMap<String, DeferredLatch> = before
            .iter()
            .filter(|(n, row)| !out.contains_key(*n) && row.latched)
            .map(|(n, row)| {
                (
                    n.clone(),
                    DeferredLatch {
                        observed_at: row.observed_at,
                        since: row.since,
                    },
                )
            })
            .collect();
        if !missing.is_empty() && missing.len() <= MAX_POOLS {
            Some(missing)
        } else {
            None
        }
    } else {
        None
    };

    GateDoc {
        schema: SCHEMA.to_owned(),
        updated_at: now,
        observed_at: iso_utc(now),
        enabled,
        switch: switch_state(prior, enabled, now, settings.clock_skew_s),
        meters,
        pools: out,
        errors,
        deferred_latches,
    }
}

pub fn evaluate_with_snapshot(
    skill: &Path,
    now: f64,
    config: &Map<String, Value>,
    config_errors: &[String],
    rows_override: Option<&[ProjectedWindow]>,
) -> GateDoc {
    let (mut s, serr) = settings(config);
    let (pools, perr) = load_pools(config);
    let mut errors: Vec<String> = config_errors.to_vec();
    errors.extend(serr);
    errors.extend(perr);

    let owned_rows;
    let rows_slice: &[ProjectedWindow] =
        if s.enabled && !errors.iter().any(|e| e.starts_with(UNREADABLE)) {
            if let Some(override_rows) = rows_override {
                override_rows
            } else {
                match usage_status_windows(skill, now) {
                    Ok(r) => {
                        owned_rows = r;
                        &owned_rows
                    }
                    Err(_) => {
                        errors.push("usage_view_failed:OSError".to_owned());
                        &[]
                    }
                }
            }
        } else {
            &[]
        };

    let root_opt = resolve_path(skill).ok();
    s.pre_reset_burn_available = root_opt.as_ref().is_some_and(|root| {
        let (raw, state, _) = read_json_object(
            &root.join(DAEMON_DIR).join("toggles.json"),
            Some(root),
            false,
        );
        if let Some(raw) = raw {
            s.provider_pacing = raw["provider_pacing"].clone();
        }
        matches!(state, ReadState::Ok | ReadState::Missing)
    });
    let prior_val = if s.daemon_file {
        root_opt.as_ref().and_then(|root| {
            let path = root.join(DAEMON_DIR).join(FILE);
            let (val, state, _) = read_json_object(&path, Some(root), false);
            (state == ReadState::Ok).then_some(val).flatten()
        })
    } else {
        None
    };
    let throttle_val = if s.throttle {
        root_opt.as_ref().and_then(|root| {
            let path = root.join(DAEMON_DIR).join(THROTTLE_FILE);
            let (val, state, _) = read_json_object(&path, Some(root), false);
            (state == ReadState::Ok).then_some(val).flatten()
        })
    } else {
        None
    };

    decide_with_throttle(
        rows_slice,
        &pools,
        &s,
        now,
        prior_val.as_ref().and_then(Value::as_object),
        &errors,
        throttle_val.as_ref().and_then(Value::as_object),
    )
}

pub fn query(
    doc: &GateDoc,
    pool: Option<&str>,
    agent: Option<&str>,
) -> Result<QueryResult, String> {
    let names: Vec<String> = if let Some(p) = pool {
        if !doc.pools.contains_key(p) {
            return Err(format!("unknown pool: {p}"));
        }
        vec![p.to_owned()]
    } else if let Some(a) = agent {
        let a_cf = casefold(a.trim());
        let matched: Vec<String> = doc
            .pools
            .iter()
            .filter(|(n, p)| a_cf == **n || p.agents.iter().any(|x| casefold(x) == a_cf))
            .map(|(n, _)| n.clone())
            .collect();
        if matched.is_empty() {
            return Err(format!("no pool lists agent: {a}"));
        }
        matched
    } else {
        doc.pools.keys().cloned().collect()
    };

    let picked: Vec<(String, PoolDecision)> = names
        .into_iter()
        .map(|n| {
            let dec = doc.pools[&n].clone();
            (n, dec)
        })
        .collect();
    let held: Vec<&(String, PoolDecision)> =
        picked.iter().filter(|(_, p)| p.state == HOLD).collect();
    let unreadable = doc.errors.iter().any(|e| e.starts_with(UNREADABLE));
    let empty_reason = if doc.enabled {
        "no_pools"
    } else {
        "gate_disabled"
    };
    let mut reason = if let Some((_, first_held)) = held.first() {
        first_held.reason.clone()
    } else if let Some((_, first)) = picked.first() {
        first.reason.clone()
    } else {
        empty_reason.to_owned()
    };
    if unreadable && pool.is_none() && agent.is_none() {
        reason = "input_unreadable".to_owned();
    }
    let state = if !held.is_empty() || unreadable {
        HOLD
    } else {
        OPEN
    };
    Ok(QueryResult {
        state: state.to_owned(),
        reason,
        observed_at: doc.observed_at.clone(),
        pools: picked,
        errors: doc.errors.clone(),
        input_unreadable: unreadable,
        enabled: doc.enabled,
    })
}

/// Exact parity with `origin/main` `team_gate.line()`.
pub fn line(name: &str, p: &PoolDecision) -> String {
    let gap = match p.gap_pts {
        None => String::new(),
        Some(g) => format!(" {g:+.1} pts"),
    };
    let used = match p.usage_percent {
        None => String::new(),
        Some(u) => format!(" ({}% used)", format_py_g(u)),
    };
    let meter = match p.meter {
        None => String::new(),
        Some(ref m) => format!(" {m}"),
    };
    let retry = match p.retry_at {
        None => String::new(),
        Some(t) => format!(
            " {} until {}",
            p.provider.as_deref().unwrap_or("None"),
            iso_utc(t)
        ),
    };
    let burn = if p.burn_providers.is_empty() {
        String::new()
    } else {
        format!(" [BURN: {}]", p.burn_providers.join(", "))
    };
    let step_down = match p.step_down {
        None => String::new(),
        Some(ref sd) => format!(" [{STEP_DOWN}: {sd}]"),
    };
    let failover = match p.failover {
        None => String::new(),
        Some(ref f) => format!(" -> failover {f}"),
    };
    let who = if p.dispatchers.is_empty() {
        String::new()
    } else {
        format!("; dispatched by {}", p.dispatchers.join(", "))
    };
    format!(
        "{name}: {} {}{}{}{}{}{}{}{}{}",
        p.state.to_uppercase(),
        p.reason,
        meter,
        gap,
        used,
        retry,
        burn,
        step_down,
        failover,
        who
    )
}

/// Deduplicate strings while preserving insertion order (`list(dict.fromkeys(...))`).
pub fn dedup_ordered(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}
