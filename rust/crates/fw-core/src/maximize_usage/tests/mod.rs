use super::*;

mod cache_and_spillover;
mod glide_and_burn;
mod levers;
mod robustness;
mod smith_schmitt;

const NOW: f64 = 1_800_000_000.0;

fn fresh_window(used_pct: f64, remaining_s: f64, window_minutes: f64) -> WindowTelemetry {
    WindowTelemetry {
        used_pct: Some(used_pct),
        observed_at: Some(NOW - 30.0),
        reset_at: Some(NOW + remaining_s),
        window_minutes: Some(window_minutes),
        elapsed_pct: None,
    }
}

fn base_on_track_snapshot() -> MaximizeSnapshot {
    // 5h: 35% used, 3h left; 7d: 50% used, 3.5d left (50% elapsed -> gap 0.0);
    // cache: warm 60s old (240s left > 90s), no context switch, no queued tasks.
    MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        five_hour: FiveHourWindowState::Active(fresh_window(
            35.0,
            3.0 * 3_600.0,
            FIVE_HOUR_WINDOW_MINUTES,
        )),
        weekly: Some(fresh_window(50.0, 3.5 * 86_400.0, WEEKLY_WINDOW_MINUTES)),
        queued_tasks: Vec::new(),
        cache_warmth: Some(CacheWarmthContext {
            last_repo: Some("claude-usage-watch".to_owned()),
            confirmed_identity: None,
            last_prefix_key: Some("prefix-a".to_owned()),
            last_activity_at: Some(NOW - 60.0),
            next_repo: Some("claude-usage-watch".to_owned()),
            next_prefix_key: Some("prefix-a".to_owned()),
        }),
        secondary_providers: Vec::new(),
    }
}
