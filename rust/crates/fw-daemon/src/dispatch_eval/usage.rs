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

#[derive(Default)]
enum CatchUpState {
    #[default]
    Fresh,
    Active,
    Settled,
}

#[derive(Default)]
struct CatchUpLatch(BTreeMap<&'static str, CatchUpState>);

impl CatchUpLatch {
    fn observe(&mut self, key: &'static str, gap: Option<f64>) -> bool {
        let Some(gap) = gap else {
            self.0.remove(key);
            return false;
        };
        let state = self.0.entry(key).or_default();
        let active = match state {
            CatchUpState::Settled => gap <= CATCH_UP_REENTRY_GAP_PTS,
            CatchUpState::Fresh | CatchUpState::Active => gap < CATCH_UP_EXIT_GAP_PTS,
        };
        *state = if active {
            CatchUpState::Active
        } else {
            CatchUpState::Settled
        };
        active
    }
}

/// The strictest saved settings across aliases apply to both refill and routing.
pub(crate) fn pacing_caps(toggles: Option<&ToggleState>, provider: &str) -> Option<(f64, f64)> {
    let mut cap = WORKER_CAP_PCT;
    let mut reserve: f64 = 0.0;
    if let Some(t) = toggles {
        for name in std::iter::once(provider).chain(provider_name_aliases(provider).iter().copied())
        {
            let Some(pacing) = t.provider_pacing.get(name) else {
                continue;
            };
            pacing.validate().ok()?;
            cap = cap.min(pacing.hard_cap_pct.unwrap_or(WORKER_CAP_PCT));
            reserve = reserve.max(pacing.reserve_5h_pct.unwrap_or_default());
        }
    }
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

/// Only the state transition is locked. A missing observation resets the next entry to Fresh.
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
    let key = kind.as_str();
    let gap = (|| {
        if !pacing_modes_in_effect(modes, toggles, provider).contains(&ProviderPacingMode::CatchUp)
            || held_with_modes(status, providers, toggles, provider, modes)
            || provider_is_disabled(providers, kind)
        {
            return None;
        }
        let pace = provider_pace(status, providers, toggles, provider, now);
        let gap = pace.weekly_gap_pct.filter(|v| v.is_finite())?;
        pace.weekly_used_pct.filter(|v| v.is_finite())?;
        let MeterReading::Known {
            session,
            weekly: Some(weekly),
            limit_reached: false,
        } = read_cloud_meter(status, kind, now)
        else {
            return None;
        };
        let (five_h_cap, cap) = match (toggles, status["provider_worker_caps"].get(key)) {
            (None, Some(v)) => (
                v[0].as_f64()?.min(WORKER_CAP_PCT),
                v[1].as_f64()?.min(WORKER_CAP_PCT),
            ),
            _ => pacing_caps(toggles, provider)?,
        };
        (weekly.pct < cap && session.is_none_or(|s| s.pct < five_h_cap)).then_some(gap)
    })();
    #[cfg(not(test))]
    {
        static LATCH: std::sync::Mutex<CatchUpLatch> =
            std::sync::Mutex::new(CatchUpLatch(BTreeMap::new()));
        LATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observe(key, gap)
    }
    #[cfg(test)]
    {
        thread_local!(static LATCH: std::cell::RefCell<CatchUpLatch> = std::cell::RefCell::default());
        LATCH.with_borrow_mut(|latch| latch.observe(key, gap))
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
    status["pace_models"] = json!(crate::toggles::pace_models(state));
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
    let snapshot = MaximizeSnapshot {
        now_epoch_s: now_s,
        primary_provider: pace.provider_id,
        weekly: pace.weekly,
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
    if is_demo_object(status) || !status.as_object().is_some_and(fw_core::pacing::poll_has_usable_meters) {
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
        || session.is_some_and(|w| w.pct >= session_cap.unwrap_or(HARD_CAP_PCT))
        || weekly.is_some_and(|w| w.pct >= weekly_cap.unwrap_or(HARD_CAP_PCT))
    {
        out.available = Some(false);
        return out;
    }
    let window = |quota: QuotaWindow, minutes: u64| WindowTelemetry {
        used_pct: Some(quota.pct),
        observed_at: Some(observed_at),
        reset_at: quota.reset_in_s.map(|s| now_s + s),
        window_minutes: Some(minutes as f64),
        elapsed_pct: None,
    };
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
