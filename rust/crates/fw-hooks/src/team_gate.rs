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
pub use fw_core::pacing::team_gate::{
    RateLimits, DEFAULT_HOLD_AT_PCT, MAX_RATE_LIMIT, MAX_THROTTLE_EVENTS,
};

pub const MAX_POOLS: usize = 32;
pub const MAX_LABELS: usize = 24;
pub const MAX_METERS: usize = 8;
pub const MAX_NOTE_CHARS: usize = 200;
pub const MAX_NAME_CHARS: usize = 40;
pub const HOOK_STDIN_MAX_BYTES: usize = MIB;
pub const HOOK_TEXT_MAX_CHARS: usize = 4 * KIB;
pub const MAX_PROVIDERS: usize = 32;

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
        self.kind_for(crate::event::ToolName::flat(tool))
    }
    pub(crate) fn kind_for(&self, tool: crate::event::ToolName<'_>) -> Option<&str> {
        self.tools.iter().find(|(k, _)| tool.matches(k)).map(|(_, v)| v.as_str())
    }

    pub fn has_shell_tool(&self, tool: &str) -> bool {
        self.shell_tools.iter().any(|s| s == tool || s == crate::event::tool_alias(tool))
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
            worker_tiers: fw_core::pacing::team_gate::default_worker_tiers(),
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

mod config;
mod decision;
mod dispatch;

pub use config::{burn_providers, load_pools, load_pools_over, parse_pool, settings};
pub use decision::{decide, decide_with_throttle, meter_state};
pub use dispatch::{
    admit_dispatch, agent_pools, apply_pace_exemption, dispatch_roster, execution_role,
    is_orchestrator, is_step_down_model, match_label, pace_exempt, pool_labels, resolve_destination,
};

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

#[test]
fn explicit_empty_pool_limits_fail_closed() {
    for limits in [Value::Null, serde_json::json!({})] {
        let pool = serde_json::json!({"agents": ["Worker"], "meters": [], "rate_limits": limits});
        assert_eq!(parse_pool("workers", &pool), Err("pool_rate_limits_invalid"));
    }
}

#[test]
fn empty_config_uses_shared_worker_tiers() {
    let (gate, errors) = settings(&Map::new());
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(gate.worker_tiers, fw_core::pacing::team_gate::default_worker_tiers());
}

#[test]
fn default_tiers_admit_current_sonnet_as_a_step_down() {
    let (gate, _) = settings(&Map::from_iter([("step_down".into(), Value::Bool(true))]));
    let held = PoolDecision {
        state: HOLD.into(),
        reason: "over_pace".into(),
        meter: None,
        gap_pts: None,
        usage_percent: None,
        agents: vec![],
        dispatchers: vec![],
        meters: vec![],
        enabled: true,
        latched: true,
        since: 0.0,
        previous: None,
        burn_providers: vec![],
        pace_only: true,
        step_down: Some("anthropic".into()),
        provider: None,
        retry_at: None,
        failover: None,
    };
    let (driver, _) = gate.worker_drivers.iter().find(|(_, p)| *p == "anthropic").unwrap();
    let admits = |model| is_step_down_model(&held, Some(driver), Some(model), &gate);
    assert!(admits("claude-sonnet-5-6"));
    assert!(admits("claude-haiku-5-5"));
    for refused in ["claude-opus-5-6", "claude-sonnet-5-5"] {
        assert!(!admits(refused), "{refused}");
    }
}
