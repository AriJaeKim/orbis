//! Advisory pacing projection. Use dispatch's verified windows, never heartbeat time.
use super::*;
use crate::web_host_routes::{held_with_modes, pacing_modes_in_effect, provider_name_aliases};
use fw_contract::settings::ProviderPacingMode;
use fw_core::maximize_usage::{
    FiveHourWindowState, GlidePathPosture, LeverAction, MaximizeSnapshot, MaximizeUsageConfig,
    SecondaryProviderTelemetry, WindowTelemetry, evaluate_maximize_plan,
};
use serde_json::json;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "../catch_up_burn_tests.rs"]
pub(crate) mod catch_up_burn_tests;

pub(crate) const CATCH_UP_EXIT_GAP_PTS: f64 = 0.0;
pub(crate) const CATCH_UP_REENTRY_GAP_PTS: f64 = -2.0;

/// Reset times of one weekly window drift slightly between polls. A larger move is a new window.
const WEEKLY_RESET_JITTER_S: f64 = 3_600.0;

#[derive(Default)]
enum CatchUpState {
    #[default]
    Fresh,
    Active,
    Settled,
}

#[derive(Clone, Copy)]
struct WeeklyGap {
    gap_pts: f64,
    reset_at_epoch_s: f64,
    observed_at_s: f64,
}

/// Keep the last accepted meter observation per provider across requests and retries.
#[derive(Default)]
struct CatchUpLatch(BTreeMap<&'static str, (CatchUpState, WeeklyGap)>);

impl CatchUpLatch {
    fn observe(&mut self, key: &'static str, observed: Option<WeeklyGap>) -> bool {
        let Some(gap) = observed else {
            self.0.remove(key);
            return false;
        };
        let (state, latest) = self.0.entry(key).or_insert((CatchUpState::Fresh, gap));
        // A delayed fallback can replay a snapshot from before the last transition.
        if gap.observed_at_s < latest.observed_at_s {
            return matches!(state, CatchUpState::Active);
        }
        if (gap.reset_at_epoch_s - latest.reset_at_epoch_s).abs() > WEEKLY_RESET_JITTER_S {
            *state = CatchUpState::Fresh;
        }
        *latest = gap;
        let gap_pts = gap.gap_pts;
        let active = match state {
            CatchUpState::Settled => gap_pts <= CATCH_UP_REENTRY_GAP_PTS,
            CatchUpState::Fresh | CatchUpState::Active => gap_pts < CATCH_UP_EXIT_GAP_PTS,
        };
        *state = if active {
            CatchUpState::Active
        } else {
            CatchUpState::Settled
        };
        active
    }
}

/// Saved (5h, weekly) worker caps shared by refill and routing. The strictest explicit cap across
/// aliases applies, up to [`HARD_CAP_PCT`]. With none saved, the cap is [`WORKER_CAP_PCT`].
pub(crate) fn pacing_caps(toggles: Option<&ToggleState>, provider: &str) -> Option<(f64, f64)> {
    let mut explicit_cap: Option<f64> = None;
    let mut reserve: f64 = 0.0;
    if let Some(t) = toggles {
        for name in std::iter::once(provider).chain(provider_name_aliases(provider).iter().copied())
        {
            let Some(pacing) = t.provider_pacing.get(name) else {
                continue;
            };
            pacing.validate().ok()?;
            if let Some(saved_cap) = pacing.hard_cap_pct {
                let bounded = saved_cap.min(HARD_CAP_PCT);
                explicit_cap = Some(explicit_cap.map_or(bounded, |cur| cur.min(bounded)));
            }
            reserve = reserve.max(pacing.reserve_5h_pct.unwrap_or_default());
        }
    }
    let cap = explicit_cap.unwrap_or(WORKER_CAP_PCT);
    Some(((100.0 - reserve).min(cap), cap))
}

// Dispatch receives a snapshot without the toggle store.
pub(crate) fn overlay_pacing_caps(obj: &mut serde_json::Map<String, Value>, t: &ToggleState) {
    let mut caps = serde_json::Map::new();
    for kind in ProviderKind::ALL {
        let key = kind.as_str();
        let limits = pacing_caps(Some(t), key);
        if limits != Some((WORKER_CAP_PCT, WORKER_CAP_PCT)) {
            caps.insert(key.into(), json!(limits));
        }
    }
    if caps.is_empty() {
        obj.remove("provider_worker_caps");
    } else {
        obj.insert("provider_worker_caps".into(), Value::Object(caps));
    }
}

/// Apply the saved modes and caps to a snapshot that dispatch reads without the toggle store.
pub(crate) fn overlay_saved_pacing(status: &mut Value, config: &Value, t: &ToggleState) {
    crate::runtime::overlay_persisted_pacing_modes(status, config, Some(t));
    if let Some(obj) = status.as_object_mut() {
        overlay_pacing_caps(obj, t);
        obj.insert("burn_goals".into(), json!(t.burn_goals));
    }
}

/// Build the request-local view shared by routing, launch admission and fallback.
/// The burn-window overlay also projects the saved worker caps.
pub(crate) fn routing_status(status: &Value, settings: &ToggleState) -> Value {
    let mut status = status.clone();
    overlay_pre_reset_burn_windows(&mut status, settings);
    crate::runtime::overlay_persisted_pacing_modes(&mut status, &Value::Null, Some(settings));
    status
}

/// Saved 5h and weekly worker caps. Invalid settings give zero caps, which admit nothing.
pub(super) fn saved_worker_caps(
    status: &Value,
    toggles: Option<&ToggleState>,
    provider: ProviderKind,
) -> (f64, f64) {
    let key = provider.as_str();
    match (toggles, status["provider_worker_caps"].get(key)) {
        (None, Some(v)) => v[0].as_f64().zip(v[1].as_f64()),
        _ => pacing_caps(toggles, key),
    }
    .unwrap_or((0.0, 0.0))
}

/// Weekly pace from the meter alone, so quota caps and request filters cannot hide it.
fn weekly_gap(status: &Value, provider: ProviderKind, now: DateTime<Utc>) -> Option<WeeklyGap> {
    if !meters_are_usable(status) {
        return None;
    }
    let MeterReading::Known { weekly, .. } = read_cloud_meter(status, provider, now) else {
        return None;
    };
    let now_s = now.timestamp_millis() as f64 / MILLIS_PER_SECOND;
    let observed_at = meter_observation_s(status, provider, now_s)?;
    let window = window_telemetry(weekly?, WEEKLY_WINDOW_MINS, observed_at, now_s);
    let reset_at_epoch_s = window.reset_at?;
    let (_, gap_pts, _) = glide_path(provider.as_str().into(), Some(window), now_s)?;
    gap_pts.is_finite().then_some(WeeklyGap {
        gap_pts,
        reset_at_epoch_s,
        observed_at_s: observed_at,
    })
}

/// True when Catch Up gives this provider priority for this request.
///
/// The latch is shared by every request, so it follows only the provider: its mode, holds,
/// operator disable, telemetry and weekly window. Caps and request filters gate the result
/// without changing the latch. Unavailable settings give no priority and leave it unchanged.
pub(crate) fn catch_up_burn_active(
    status: &Value,
    modes: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    now: DateTime<Utc>,
) -> bool {
    let aliases = provider_name_aliases(provider);
    let Some(kind) = ProviderKind::ALL
        .into_iter()
        .find(|p| p.has_weekly_quota() && aliases.contains(&p.as_str()))
    else {
        return false;
    };
    if toggles.is_none() && status["pre_reset_burn_settings_unavailable"] == true {
        return false;
    }
    let in_catch_up = pacing_modes_in_effect(modes, toggles, provider)
        .contains(&ProviderPacingMode::CatchUp)
        && !held_with_modes(status, providers, toggles, provider, modes)
        && !provider_is_disabled_by_operator(providers, kind);
    let observed = in_catch_up.then(|| weekly_gap(status, kind, now)).flatten();
    observe_catch_up(kind.as_str(), observed)
        && !provider_is_disabled(providers, kind)
        && within_worker_caps(status, providers, toggles, kind, now)
}

fn within_worker_caps(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    let MeterReading::Known {
        session,
        weekly: Some(weekly),
        limit_reached: false,
    } = read_cloud_meter(status, provider, now)
    else {
        return false;
    };
    let (five_h_cap, weekly_cap) =
        worker_caps(providers, provider, saved_worker_caps(status, toggles, provider));
    weekly.pct < weekly_cap && session.is_none_or(|s| s.pct < five_h_cap)
}

/// Only the state transition is locked. A missing observation resets the next entry to Fresh.
fn observe_catch_up(key: &'static str, observed: Option<WeeklyGap>) -> bool {
    #[cfg(not(test))]
    {
        static LATCH: std::sync::Mutex<CatchUpLatch> =
            std::sync::Mutex::new(CatchUpLatch(BTreeMap::new()));
        LATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observe(key, observed)
    }
    #[cfg(test)]
    {
        thread_local!(static LATCH: std::cell::RefCell<CatchUpLatch> = std::cell::RefCell::default());
        LATCH.with_borrow_mut(|latch| latch.observe(key, observed))
    }
}

pub(crate) fn overlay(
    status: &mut Value,
    providers: &Value,
    state: &ToggleState,
    now: DateTime<Utc>,
) {
    if !status.is_object() {
        return;
    }
    status["pace_models"] = json!(crate::toggles::pace_models(state, providers));
    status.as_object_mut().unwrap().remove("maximize_usage");
    let Some(settings) = state.maximize_usage.as_ref().filter(|s| s.enabled) else {
        return;
    };
    let Ok(managed) = fw_core::managed_policy::read_system_managed_policy() else {
        return;
    };
    let modules = &settings.modules;
    let mut config = MaximizeUsageConfig::all_disabled();
    config.window_kickoff_5h.enabled = modules.kickoff;
    config.weekly_glide_path.enabled = modules.glide_path;
    config.end_of_window_burn.enabled = modules.end_burn;
    config.cache_warmth_batching.enabled = modules.cache_batch;
    config.cross_provider_spillover.enabled = modules.spillover;
    let now_s = now.timestamp_millis() as f64 / MILLIS_PER_SECOND;
    let candidates: Vec<_> = ProviderKind::ALL
        .into_iter()
        .filter(|p| {
            crate::managed::allows(managed.as_ref(), p.as_str())
                && !provider_is_disabled(providers, *p)
                && !crate::web_host_routes::endpoint_is_held(
                    status,
                    providers,
                    Some(state),
                    p.as_str(),
                )
        })
        .map(|provider| telemetry(status, providers, provider, now, now_s))
        .collect();
    let mut plans = serde_json::Map::new();
    for primary in candidates.iter().filter(|p| !p.is_local_bonsai) {
        let snapshot = MaximizeSnapshot {
            now_epoch_s: now_s,
            primary_provider: primary.provider_id.clone(),
            five_hour: primary
                .five_hour
                .clone()
                .map(FiveHourWindowState::Active)
                .unwrap_or_default(),
            weekly: primary.weekly.clone(),
            secondary_providers: candidates
                .iter()
                .filter(|p| p.provider_id != primary.provider_id)
                .cloned()
                .collect(),
            ..Default::default()
        };
        plans.insert(
            primary.provider_id.clone(),
            json!(evaluate_maximize_plan(&snapshot, &config)),
        );
    }
    status["maximize_usage"] = Value::Object(plans);
}

/// Pace of one provider. A field is None when its telemetry is missing, stale or invalid.
#[derive(Default)]
pub(crate) struct ProviderPace {
    pub reset_burn: Option<bool>,
    pub weekly_posture: Option<GlidePathPosture>,
    pub weekly_gap_pct: Option<f64>,
    pub weekly_used_pct: Option<f64>,
}

/// Reads the same windows and glide-path thresholds as Maximize Usage, even when that is off.
pub(crate) fn provider_pace(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    now: DateTime<Utc>,
) -> ProviderPace {
    let aliases = crate::web_host_routes::provider_name_aliases(provider);
    let Some(kind) = ProviderKind::ALL
        .into_iter()
        .find(|kind| kind.has_weekly_quota() && aliases.contains(&kind.as_str()))
    else {
        return ProviderPace::default();
    };
    let glide = weekly_glide(status, providers, kind, now);
    ProviderPace {
        reset_burn: pre_reset_burn_active_with_toggles(
            status,
            toggles,
            kind,
            &read_cloud_meter(status, kind, now),
            now,
        ),
        weekly_posture: glide.map(|(posture, _, _)| posture),
        weekly_gap_pct: glide.map(|(_, gap_pct, _)| gap_pct),
        weekly_used_pct: glide.map(|(_, _, used_pct)| used_pct),
    }
}

fn weekly_glide(
    status: &Value,
    providers: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> Option<(GlidePathPosture, f64, f64)> {
    let now_s = now.timestamp_millis() as f64 / MILLIS_PER_SECOND;
    let pace = telemetry(status, providers, provider, now, now_s);
    glide_path(pace.provider_id, pace.weekly, now_s)
}

fn glide_path(
    provider_id: String,
    weekly: Option<WindowTelemetry>,
    now_s: f64,
) -> Option<(GlidePathPosture, f64, f64)> {
    let snapshot = MaximizeSnapshot {
        now_epoch_s: now_s,
        primary_provider: provider_id,
        weekly,
        ..Default::default()
    };
    let mut config = MaximizeUsageConfig::all_disabled();
    config.weekly_glide_path.enabled = true;
    evaluate_maximize_plan(&snapshot, &config)
        .levers
        .into_iter()
        .find_map(|lever| match lever.action {
            LeverAction::WeeklyGlidePath {
                posture,
                used_pct,
                gap_pct,
                ..
            } => Some((posture, gap_pct, used_pct)),
            _ => None,
        })
}

fn meters_are_usable(status: &Value) -> bool {
    !is_demo_object(status) && status.as_object().is_some_and(fw_core::pacing::poll_has_usable_meters)
}

fn window_telemetry(
    quota: QuotaWindow,
    window_mins: u64,
    observed_at_epoch_s: f64,
    now_s: f64,
) -> WindowTelemetry {
    WindowTelemetry {
        used_pct: Some(quota.pct),
        observed_at: Some(observed_at_epoch_s),
        reset_at: quota.reset_in_s.map(|s| now_s + s),
        window_minutes: Some(window_mins as f64),
        elapsed_pct: None,
    }
}

fn telemetry(
    status: &Value,
    providers: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
    now_s: f64,
) -> SecondaryProviderTelemetry {
    let mut out = SecondaryProviderTelemetry {
        provider_id: provider.as_str().into(),
        display_name: None,
        weekly_only: false,
        is_local_bonsai: !provider.has_weekly_quota(),
        available: None,
        five_hour: None,
        weekly: None,
    };
    if !meters_are_usable(status) {
        return out;
    }
    if out.is_local_bonsai {
        out.available = Some(check_local_online(provider, status, providers, now).is_ok());
        return out;
    }
    let MeterReading::Known {
        session,
        weekly,
        limit_reached,
    } = read_cloud_meter(status, provider, now)
    else {
        return out;
    };
    let Some(observed_at) = meter_observation_s(status, provider, now_s) else {
        return out;
    };
    let (session_cap, weekly_cap) = provider_caps(providers, provider);
    if limit_reached
        || session.is_some_and(|w| w.pct >= session_cap.unwrap_or(HARD_CAP_PCT).min(HARD_CAP_PCT))
        || weekly.is_some_and(|w| w.pct >= weekly_cap.unwrap_or(HARD_CAP_PCT).min(HARD_CAP_PCT))
    {
        out.available = Some(false);
        return out;
    }
    let window = |quota, window_mins| window_telemetry(quota, window_mins, observed_at, now_s);
    out.available = Some(true);
    out.weekly_only = session.is_none()
        && cloud_meter(status, provider).is_some_and(is_confirmed_weekly_only_codex);
    out.five_hour = session.map(|w| window(w, SESSION_WINDOW_MINS));
    out.weekly = weekly.map(|w| window(w, WEEKLY_WINDOW_MINS));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot_refill_concurrency::stream_concurrency;
    use fw_core::pacing_concurrency::StreamConcurrency;

    #[test]
    fn provider_pace_reads_persisted_pre_reset_burn_window_from_toggles() {
        let now = DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let session_reset = (now + chrono::Duration::minutes(20)).to_rfc3339();
        let weekly_reset = (now + chrono::Duration::days(6)).to_rfc3339();
        let status = json!({
            "provider_pacing_modes": {"codex": "never_hold_auto", "claude": "never_hold_auto"},
            "meters": {
                "codex": {
                    "as_of": now.to_rfc3339(), "ok": true, "stale": false,
                    "five_hour": {"pct": 30.0, "window_min": 300, "resets_at": session_reset},
                    "weekly": {"pct": 70.0, "window_min": 10_080, "resets_at": weekly_reset}
                },
                "claude": {
                    "as_of": now.to_rfc3339(), "ok": true, "stale": false,
                    "five_hour": {"pct": 30.0, "window_min": 300, "resets_at": session_reset},
                    "seven_day": {"pct": 70.0, "window_min": 10_080, "resets_at": weekly_reset}
                }
            }
        });
        let mut toggles = ToggleState::default();
        toggles.provider_pacing.entry("codex".into()).or_default().pre_reset_burn_window_mins =
            Some(60);
        toggles.provider_pacing.entry("claude".into()).or_default().pre_reset_burn_window_mins =
            Some(0);

        let codex_pace = provider_pace(&status, &Value::Null, Some(&toggles), "codex", now);
        assert_eq!(codex_pace.reset_burn, Some(true));
        assert_eq!(
            stream_concurrency(&status, &status, &Value::Null, Some(&toggles), "codex", false, now),
            StreamConcurrency::Parallel
        );

        let claude_pace = provider_pace(&status, &Value::Null, Some(&toggles), "claude", now);
        assert_eq!(claude_pace.reset_burn, Some(false));
        assert_eq!(
            stream_concurrency(&status, &status, &Value::Null, Some(&toggles), "claude", false, now),
            StreamConcurrency::Serial
        );
    }
}
