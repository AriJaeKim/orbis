//! Advisory pacing projection. Use dispatch's verified windows, never heartbeat time.
use super::*;
use fw_core::maximize_usage::{
    FiveHourWindowState, GlidePathPosture, LeverAction, MaximizeSnapshot, MaximizeUsageConfig,
    SecondaryProviderTelemetry, WindowTelemetry, evaluate_maximize_plan,
};
use serde_json::json;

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
}

/// Reads the same windows and glide-path thresholds as Maximize Usage, even when that is off.
pub(crate) fn provider_pace(
    status: &Value,
    providers: &Value,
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
    ProviderPace {
        reset_burn: pre_reset_burn_active(status, kind, &read_cloud_meter(status, kind, now)),
        weekly_posture: weekly_posture(status, providers, kind, now),
    }
}

fn weekly_posture(
    status: &Value,
    providers: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> Option<GlidePathPosture> {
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
            LeverAction::WeeklyGlidePath { posture, .. } => Some(posture),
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
    if is_demo_object(status) || !status["error"].is_null() || status["stale"] == true {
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
    let meter = match provider {
        ProviderKind::Antigravity => status["meters"]
            .get("antigravity")
            .or_else(|| status["meters"].get("gemini"))
            .unwrap_or(&status["gemini_meter"]),
        _ => &status["meters"][provider.as_str()],
    };
    let observed_at = parse_timestamp_s(&meter["as_of"]);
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
        observed_at,
        reset_at: quota.reset_in_s.map(|s| now_s + s),
        window_minutes: Some(minutes as f64),
        elapsed_pct: None,
    };
    out.available = Some(true);
    out.weekly_only = session.is_none() && is_confirmed_weekly_only_codex(meter);
    out.five_hour = session.map(|w| window(w, SESSION_WINDOW_MINS));
    out.weekly = weekly.map(|w| window(w, WEEKLY_WINDOW_MINS));
    out
}
