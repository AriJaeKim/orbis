//! Live evaluation and routing integration for persisted [`BurnTimeGoal`] entries.
use super::*;
use crate::ports::models::CATALOG;
use crate::toggles::{BurnGoalMode, BurnTimeGoal};
use std::collections::BTreeMap;

/// Live operational state of a configured [`BurnTimeGoal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnGoalState {
    Burning,
    Met,
    Expired,
    Paused,
    UnknownMeter,
}

/// Live computed status for one configured burn time goal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BurnGoalStatus {
    pub active: bool,
    pub status: BurnGoalState,
    pub remaining_secs: Option<i64>,
    pub required_pct_per_hour: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub even_pace_pct: Option<f64>,
}

/// Target of a burn goal key: either a whole cloud provider or a specific model on one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GoalTarget {
    Provider(ProviderKind),
    Model(ProviderKind, String),
}

impl GoalTarget {
    #[must_use]
    pub(crate) fn provider(&self) -> ProviderKind {
        match self {
            Self::Provider(p) | Self::Model(p, _) => *p,
        }
    }
}

fn round_1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round_2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Resolve a burn goal key (`"codex"`, `"gemini"`, `"claude"`, `"antigravity"`, or a model ID)
/// to its owning cloud [`ProviderKind`] and optional canonical model ID.
#[must_use]
pub(crate) fn resolve_goal_target(key: &str, providers: &Value) -> Option<GoalTarget> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "claude" | "anthropic" => return Some(GoalTarget::Provider(ProviderKind::Claude)),
        "codex" | "openai" => return Some(GoalTarget::Provider(ProviderKind::Codex)),
        "antigravity" | "gemini" | "agy" => {
            return Some(GoalTarget::Provider(ProviderKind::Antigravity));
        }
        _ => {}
    }
    let succ = effort_matrix::successor(&lower);
    if let Some(model) = CATALOG
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(trimmed) || m.id.eq_ignore_ascii_case(succ))
    {
        return model
            .provider
            .has_weekly_quota()
            .then(|| GoalTarget::Model(model.provider, model.id.to_owned()));
    }
    for kind in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let Some(rows) = provider_entry(providers, kind)
            .and_then(|entry| entry.get("models"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for row in rows {
            let id = row.as_str().or_else(|| row["id"].as_str());
            if let Some(id) = id
                && (id.eq_ignore_ascii_case(trimmed) || id.eq_ignore_ascii_case(succ))
            {
                return Some(GoalTarget::Model(kind, id.to_owned()));
            }
        }
    }
    None
}

fn explicit_weekly_elapsed_pct(status: &Value, provider: ProviderKind) -> Option<f64> {
    if let Some(meter) = cloud_meter(status, provider) {
        for slot in ["seven_day", "weekly", "secondary", "primary"] {
            let Some(window) = meter.get(slot) else {
                continue;
            };
            let window_min = window.get("window_min").and_then(Value::as_f64);
            let is_weekly_slot = match slot {
                "seven_day" | "weekly" => true,
                "secondary" => window_min.is_none_or(|m| m >= WEEKLY_WINDOW_MINS as f64),
                "primary" => window_min.is_some_and(|m| m >= WEEKLY_WINDOW_MINS as f64),
                _ => false,
            };
            if !is_weekly_slot {
                continue;
            }
            if let Some(pct) = window.get("elapsed_pct").and_then(valid_pct) {
                return Some(round_1(pct));
            }
        }
        if let Some(pct) = meter.get("weekly_elapsed_pct").and_then(valid_pct) {
            return Some(round_1(pct));
        }
    }
    if provider == ProviderKind::Claude {
        return status.get("weekly_elapsed_pct").and_then(valid_pct).map(round_1);
    }
    None
}

fn weekly_even_pace_pct(
    status: &Value,
    provider: ProviderKind,
    weekly: QuotaWindow,
) -> Option<f64> {
    if let Some(left_s) = weekly.reset_in_s {
        let length_s = WEEKLY_WINDOW_MINS as f64 * SECONDS_PER_MINUTE;
        if left_s.is_finite() && (0.0..=length_s).contains(&left_s) {
            return Some(round_1(
                (100.0 * (length_s - left_s) / length_s).clamp(0.0, 100.0),
            ));
        }
    }
    explicit_weekly_elapsed_pct(status, provider)
}

fn unknown_status(remaining_secs: Option<i64>) -> BurnGoalStatus {
    BurnGoalStatus {
        active: false,
        status: BurnGoalState::UnknownMeter,
        remaining_secs,
        required_pct_per_hour: None,
        current_pct: None,
        even_pace_pct: None,
    }
}

/// Burn decisions need a common observation inside every advertised window.
/// Normal dispatch and independent exhaustion holds still use the original reader.
pub(crate) fn read_burn_meter(status: &Value, provider: ProviderKind, now: DateTime<Utc>) -> MeterReading {
    let reading = read_cloud_meter(status, provider, now);
    if let MeterReading::Known { session, weekly, .. } = &reading {
        let now_s = now.timestamp_millis() as f64 / MILLIS_PER_SECOND;
        let observed = meter_observation_s(status, provider, now_s);
        for (window, minutes) in [(session, SESSION_WINDOW_MINS), (weekly, WEEKLY_WINDOW_MINS)] {
            if let Some(w) = window
                && w.reset_advertised
                && !observed.zip(w.reset_in_s).is_some_and(|(at, left)| {
                    fw_core::pacing::observation_in_window(at, now_s, now_s + left, minutes as f64 * SECONDS_PER_MINUTE)
                })
            {
                return MeterReading::Unusable("unknown_telemetry");
            }
        }
    }
    reading
}

/// Evaluate a single burn goal against live meters at `now`. Fail-closed on unknown/stale/demo meters.
#[must_use]
pub fn evaluate_burn_goal(
    key: &str,
    goal: &BurnTimeGoal,
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> BurnGoalStatus {
    let deadline = goal.parsed_deadline();
    let deadline_rem = deadline.map(|d| (d - now).num_seconds().max(0));

    if !goal.enabled {
        return BurnGoalStatus {
            active: false,
            status: BurnGoalState::Paused,
            remaining_secs: deadline_rem,
            required_pct_per_hour: None,
            current_pct: None,
            even_pace_pct: None,
        };
    }

    match goal.mode {
        BurnGoalMode::ByDeadline => {
            let Some(deadline) = deadline else {
                return unknown_status(None);
            };
            if now >= deadline {
                return BurnGoalStatus {
                    active: false,
                    status: BurnGoalState::Expired,
                    remaining_secs: Some(0),
                    required_pct_per_hour: None,
                    current_pct: None,
                    even_pace_pct: None,
                };
            }
            let rem_ms = (deadline - now).num_milliseconds();
            let rem_secs = (rem_ms as f64 / MILLIS_PER_SECOND).ceil().max(1.0) as i64;
            let Some(target) = resolve_goal_target(key, providers) else {
                return unknown_status(Some(rem_secs));
            };
            if is_demo_object(status) {
                return unknown_status(Some(rem_secs));
            }
            let MeterReading::Known {
                session,
                weekly,
                limit_reached,
            } = read_burn_meter(status, target.provider(), now)
            else {
                return unknown_status(Some(rem_secs));
            };
            let raw_pct = match (session, weekly) {
                (Some(s), Some(w)) => s.pct.max(w.pct),
                (Some(s), None) => s.pct,
                (None, Some(w)) => w.pct,
                (None, None) => return unknown_status(Some(rem_secs)),
            };
            let current_pct = if limit_reached {
                raw_pct.max(100.0)
            } else {
                raw_pct
            };
            let effective_target = goal.target_pct.clamp(1.0, 100.0);
            if limit_reached || current_pct >= effective_target || current_pct >= 100.0 {
                return BurnGoalStatus {
                    active: false,
                    status: BurnGoalState::Met,
                    remaining_secs: Some(rem_secs),
                    required_pct_per_hour: Some(0.0),
                    current_pct: Some(round_1(current_pct)),
                    even_pace_pct: None,
                };
            }
            let rem_hours = (rem_ms as f64 / MILLIS_PER_SECOND) / 3600.0;
            let rate = if rem_hours > 0.0 {
                let r = (effective_target - current_pct) / rem_hours;
                r.is_finite().then(|| round_2(r))
            } else {
                None
            };
            BurnGoalStatus {
                active: true,
                status: BurnGoalState::Burning,
                remaining_secs: Some(rem_secs),
                required_pct_per_hour: rate,
                current_pct: Some(round_1(current_pct)),
                even_pace_pct: None,
            }
        }
        BurnGoalMode::ToOnPace => {
            if let Some(deadline) = deadline
                && now >= deadline
            {
                return BurnGoalStatus {
                    active: false,
                    status: BurnGoalState::Expired,
                    remaining_secs: Some(0),
                    required_pct_per_hour: None,
                    current_pct: None,
                    even_pace_pct: None,
                };
            }
            let Some(target) = resolve_goal_target(key, providers) else {
                return unknown_status(deadline_rem);
            };
            if is_demo_object(status) {
                return unknown_status(deadline_rem);
            }
            let MeterReading::Known {
                session,
                weekly: Some(weekly),
                limit_reached,
            } = read_burn_meter(status, target.provider(), now)
            else {
                return unknown_status(deadline_rem);
            };
            let rem_secs = deadline_rem.or_else(|| {
                weekly
                    .reset_in_s
                    .filter(|s| s.is_finite() && *s >= 0.0)
                    .map(|s| s.round() as i64)
            });
            let Some(even_pace) = weekly_even_pace_pct(status, target.provider(), weekly) else {
                return unknown_status(rem_secs);
            };
            let current_pct = if limit_reached {
                weekly.pct.max(100.0)
            } else {
                weekly.pct
            };
            let cap_pct = goal.target_pct.clamp(1.0, 100.0);
            let effective_target = even_pace.min(cap_pct).min(100.0);
            if limit_reached
                || current_pct >= effective_target
                || current_pct >= 100.0
                || session.is_some_and(|s| s.pct >= cap_pct || s.pct >= 100.0)
            {
                return BurnGoalStatus {
                    active: false,
                    status: BurnGoalState::Met,
                    remaining_secs: rem_secs,
                    required_pct_per_hour: Some(0.0),
                    current_pct: Some(round_1(current_pct)),
                    even_pace_pct: Some(even_pace),
                };
            }
            let rate = rem_secs.filter(|&s| s > 0).and_then(|s| {
                let r = (cap_pct - current_pct).max(0.0) / (s as f64 / 3600.0);
                r.is_finite().then(|| round_2(r))
            });
            BurnGoalStatus {
                active: true,
                status: BurnGoalState::Burning,
                remaining_secs: rem_secs,
                required_pct_per_hour: rate,
                current_pct: Some(round_1(current_pct)),
                even_pace_pct: Some(even_pace),
            }
        }
    }
}

/// Evaluate all configured burn time goals against `status` and `now`.
#[must_use]
pub fn evaluate_burn_goals(
    goals: &BTreeMap<String, BurnTimeGoal>,
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> BTreeMap<String, BurnGoalStatus> {
    goals
        .iter()
        .map(|(key, goal)| {
            (
                key.clone(),
                evaluate_burn_goal(key, goal, status, providers, now),
            )
        })
        .collect()
}

/// Read persisted burn goals embedded in a status overlay snapshot.
#[must_use]
pub(crate) fn goals_from_status(status: &Value) -> BTreeMap<String, BurnTimeGoal> {
    status
        .get("burn_goals")
        .and_then(|v| serde_json::from_value::<BTreeMap<String, BurnTimeGoal>>(v.clone()).ok())
        .unwrap_or_default()
}

fn provider_matches(provider: ProviderKind, name: &str) -> bool {
    let aliases = crate::web_host_routes::provider_name_aliases(provider.as_str());
    provider.as_str().eq_ignore_ascii_case(name)
        || aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
}

pub(crate) fn model_matches(goal_model: &str, candidate_model: &str) -> bool {
    let cand_lower = candidate_model.trim().to_ascii_lowercase();
    let cand_succ = effort_matrix::successor(&cand_lower);
    goal_model.eq_ignore_ascii_case(candidate_model) || goal_model.eq_ignore_ascii_case(cand_succ)
}

fn goal_target_burn_allowed(target: &GoalTarget) -> bool {
    match target {
        GoalTarget::Provider(_) => true,
        GoalTarget::Model(_, model_id) => burn_model_allowed(model_id),
    }
}

/// Returns `true` when any active provider-level goal targets `provider`.
#[must_use]
pub(crate) fn provider_goal_active_in_status(
    status: &Value,
    providers: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    let goals = goals_from_status(status);
    goals.iter().any(|(key, goal)| {
        matches!(resolve_goal_target(key, providers), Some(GoalTarget::Provider(p)) if p == provider)
            && evaluate_burn_goal(key, goal, status, providers, now).active
    })
}

/// Returns `true` when any active model-level goal targets `model` on `provider`.
#[must_use]
pub(crate) fn model_goal_active_in_status(
    status: &Value,
    providers: &Value,
    provider: ProviderKind,
    model: &str,
    now: DateTime<Utc>,
) -> bool {
    if !burn_model_allowed(model) {
        return false;
    }
    let goals = goals_from_status(status);
    goals.iter().any(|(key, goal)| {
        matches!(
            resolve_goal_target(key, providers),
            Some(GoalTarget::Model(p, ref goal_model)) if p == provider && model_matches(goal_model, model)
        ) && evaluate_burn_goal(key, goal, status, providers, now).active
    })
}

/// Returns `true` when any active provider-level burn goal covers `provider`.
#[must_use]
pub(crate) fn has_active_provider_burn_goal(
    goals: &BTreeMap<String, BurnTimeGoal>,
    status: &Value,
    providers: &Value,
    provider: &str,
    now: DateTime<Utc>,
) -> bool {
    goals.iter().any(|(key, goal)| {
        matches!(
            resolve_goal_target(key, providers),
            Some(GoalTarget::Provider(p)) if provider_matches(p, provider)
        ) && evaluate_burn_goal(key, goal, status, providers, now).active
    })
}

/// Canonical model IDs for active burn-allowed model-level goals on `provider`.
#[must_use]
pub(crate) fn active_goal_models(
    goals: &BTreeMap<String, BurnTimeGoal>,
    status: &Value,
    providers: &Value,
    provider: &str,
    now: DateTime<Utc>,
) -> Vec<String> {
    goals
        .iter()
        .filter_map(|(key, goal)| {
            let GoalTarget::Model(p, model_id) = resolve_goal_target(key, providers)? else {
                return None;
            };
            if !provider_matches(p, provider) || !burn_model_allowed(&model_id) {
                return None;
            }
            evaluate_burn_goal(key, goal, status, providers, now)
                .active
                .then_some(model_id)
        })
        .collect()
}

/// Returns `true` when any active burn goal (provider-level or burn-allowed model-level) covers
/// `provider` (and optionally `model`).
#[must_use]
pub(crate) fn has_active_burn_goal(
    goals: &BTreeMap<String, BurnTimeGoal>,
    status: &Value,
    providers: &Value,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    goals.iter().any(|(key, goal)| {
        let Some(target) = resolve_goal_target(key, providers) else {
            return false;
        };
        if !goal_target_burn_allowed(&target) || !provider_matches(target.provider(), provider) {
            return false;
        }
        if let Some(m) = model {
            if !burn_model_allowed(m) {
                return false;
            }
            if let GoalTarget::Model(_, ref goal_model) = target
                && !model_matches(goal_model, m)
            {
                return false;
            }
        }
        evaluate_burn_goal(key, goal, status, providers, now).active
    })
}

/// Convenience wrapper for optional [`ToggleState`].
#[must_use]
pub(crate) fn has_active_burn_goal_opt(
    toggles: Option<&ToggleState>,
    status: &Value,
    providers: &Value,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    toggles.is_some_and(|t| has_active_burn_goal(&t.burn_goals, status, providers, provider, model, now))
}

/// Earliest active `by_deadline` timestamp matching `provider` (provider-level or burn-allowed
/// model-level). Automatically returns `None` once expired or target percentage is met.
#[must_use]
pub(crate) fn active_goal_deadline(
    toggles: Option<&ToggleState>,
    status: &Value,
    providers: &Value,
    provider: &str,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let goals = &toggles?.burn_goals;
    goals
        .iter()
        .filter(|(key, goal)| {
            goal.mode == BurnGoalMode::ByDeadline
                && resolve_goal_target(key, providers).is_some_and(|t| {
                    goal_target_burn_allowed(&t) && provider_matches(t.provider(), provider)
                })
                && evaluate_burn_goal(key, goal, status, providers, now).active
        })
        .filter_map(|(_, goal)| goal.parsed_deadline())
        .filter(|&at| at > now)
        .min()
}

/// Lowest `target_pct` among active burn goals for `provider`, so refill plans respect lower user caps.
#[must_use]
pub(crate) fn active_goal_target_cap(
    toggles: &ToggleState,
    status: &Value,
    providers: &Value,
    provider: &str,
    now: DateTime<Utc>,
) -> Option<f64> {
    toggles
        .burn_goals
        .iter()
        .filter(|(key, goal)| {
            resolve_goal_target(key, providers).is_some_and(|t| {
                goal_target_burn_allowed(&t) && provider_matches(t.provider(), provider)
            }) && evaluate_burn_goal(key, goal, status, providers, now).active
        })
        .map(|(_, goal)| goal.target_pct.clamp(1.0, 100.0))
        .reduce(f64::min)
}
