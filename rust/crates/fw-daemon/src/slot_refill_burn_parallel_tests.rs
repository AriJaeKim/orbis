use super::*;
use super::super::normal;
use crate::slot_refill_concurrency::burn_requests_parallel;

const SCALING_OFF: &str = r#"{"slot_refill":{"dynamic_scaling_enabled":false}}"#;
/// Minutes left in a weekly window: about 86% gone, and about 14% gone.
const ONE_DAY_LEFT_MIN: i64 = 1_440;
const SIX_DAYS_LEFT_MIN: i64 = 8_640;

struct Refill {
    dir: std::path::PathBuf,
    svc: SessionService,
    runner: Arc<StubAgentRunner>,
}

impl Refill {
    fn new(name: &str) -> Self {
        let root = crate::storage::tests::temp_root(name);
        let dir = root.join("daemon");
        seed_repos(&dir, 5);
        configure_refill(&dir, 1, None, None, Some(90));
        fs::write(root.join("config.json"), SCALING_OFF).unwrap();
        let (svc, runner) = service(&dir);
        Self { dir, svc, runner }
    }

    fn config(&self, text: &str) {
        fs::write(self.dir.parent().unwrap().join("config.json"), text).unwrap();
    }

    fn patch(&self, patch: Value) {
        ToggleStore::new(&self.dir).apply_patch(&serde_json::from_value(patch).unwrap(), 456).unwrap();
    }

    /// One pass with a quiet CPU. Returns the summary and how many streams have started so far.
    fn tick(&self, status: &Value, ram: impl FnMut() -> Option<f64>) -> (Value, usize) {
        let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&self.dir));
        rt.sample_cpu = || Some(20.0);
        let active = || Some(0);
        let at = poll_observation(status, true, epoch_now());
        super::super::super::tick(&mut rt, &status.clone().into(), at, active, Some(&self.svc), ram).unwrap();
        (summary(&self.dir), self.runner.recorded_runs().len())
    }
}

fn mode(mode: &str) -> Value {
    let mut status = normal();
    status["provider_pacing_modes"]["codex"] = json!(mode);
    status
}

fn weekly(mut status: Value, used_pct: f64, minutes_left: i64) -> Value {
    let reset = chrono::Utc::now() + chrono::Duration::minutes(minutes_left);
    status["meters"]["codex"]["weekly"] =
        json!({"pct":used_pct,"window_min":10_080,"resets_at":reset.to_rfc3339()});
    status
}

#[test]
fn burn_tick_launches_two_streams() {
    let refill = Refill::new("burn-two");
    let (s, launched) = refill.tick(&mode("burn"), || Some(40.0));
    assert_eq!((s["launched"].as_u64(), launched), (Some(2), 2));
    let runs = refill.runner.recorded_runs();
    assert_ne!(runs[0].parent_thread_id, runs[1].parent_thread_id);
    assert_eq!(s["burn_active"], true);
    assert_eq!(s["burn_mode_floor"], 2);
    assert_eq!(s["effective_slots"], 2);
    assert_eq!(s["parallel_providers"], json!(["codex"]));
    assert_eq!(s["serial_providers"], json!([]));
}

#[test]
fn normal_tick_launches_one_stream() {
    let (s, launched) = Refill::new("burn-off").tick(&normal(), || Some(40.0));
    assert_eq!((s["launched"].as_u64(), launched), (Some(1), 1));
    assert_eq!(s["burn_active"], false);
    assert_eq!(s["parallel_providers"], json!([]));
}

#[test]
fn burn_tick_respects_provider_global_engine_and_pr_caps() {
    let limits = |agents: Value, prs: Value| {
        json!({"engine_settings":{
            "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"",
            "phone_https_bridge":false,"parallel_streams":null,
            "slot_refill":{"enabled":true,"min_active_streams":1},
            "limits":{"max_concurrent_agents":agents,"max_open_prs":prs,"max_backlog_items":null}
        }})
    };
    let mut global = limits(json!(null), json!(null));
    global["engine_settings"]["slot_refill"]["max_active_streams"] = json!(1);
    for (cap, patch, expected) in [
        ("provider", json!({"provider_pacing":{"codex":{"max_streams":1}}}), 1),
        ("global", global, 1),
        ("engine", limits(json!(1), json!(null)), 1),
        // No pull request count is available here, so the cap closes the gate.
        ("pr", limits(json!(null), json!(1)), 0),
    ] {
        let refill = Refill::new("burn-caps");
        refill.patch(patch);
        let (s, launched) = refill.tick(&mode("burn"), || Some(40.0));
        assert_eq!(launched, expected, "{cap}: {s}");
    }
}

#[test]
fn burn_tick_stops_when_ram_rises_after_first_launch() {
    let refill = Refill::new("burn-ram");
    let mut samples = [40.0, 40.0].into_iter();
    let (s, launched) = refill.tick(&mode("burn"), || Some(samples.next().unwrap_or(95.0)));
    assert_eq!(launched, 1, "{s}");
    assert_eq!(s["dispatch_status"], "ram_guard");
}

#[test]
fn gemini_burn_gets_parallel_slots_but_keeps_85_percent_cap() {
    let status = |pct: f64| {
        json!({"provider_pacing_modes":{"gemini":"burn"},"meters":{"gemini":{
            "as_of":chrono::Utc::now().to_rfc3339(),"ok":true,"stale":false,
            "primary":{"pct":pct,"window_min":300},"secondary":{"pct":30.0,"window_min":10_080}
        }}})
    };
    assert!(burn_requests_parallel(&status(20.0), None, "antigravity"));
    assert!(!burn_raises_quota_cap(&status(20.0), None, "antigravity"));
    let gate = |pct| pacing_gate(&status(pct), &json!({}), "antigravity");
    assert_eq!(gate(84.0), ProviderGateDecision::Allow);
    assert_eq!(gate(85.0), ProviderGateDecision::Hold);

    let (s, launched) = Refill::new("burn-gemini").tick(&status(20.0), || Some(40.0));
    assert_eq!(launched, 2, "{s}");
    let (s, launched) = Refill::new("burn-gemini-cap").tick(&status(85.0), || Some(40.0));
    assert_eq!(launched, 0, "{s}");
}

#[test]
fn alias_burn_patch_does_not_raise_canonical_hard_cap() {
    for (canonical, alias) in [("antigravity", "gemini"), ("claude", "anthropic")] {
        let dir = crate::storage::tests::temp_root("alias-burn-cap");
        let store = ToggleStore::new(&dir);
        let apply = |patch: Value| {
            store.apply_patch(&serde_json::from_value(patch).unwrap(), 1).unwrap();
            store.load().unwrap()
        };
        apply(json!({"provider_pacing":{(canonical):{"mode":"normal","hard_cap_pct":99}}}));
        let state = apply(json!({"provider_pacing":{(alias):{"mode":"burn"}}}));
        assert_eq!(state.provider_pacing[canonical].mode, None);
        assert_eq!(state.provider_pacing[alias].mode.as_deref(), Some("burn"));
        let mut modes = json!({});
        crate::runtime::overlay_persisted_pacing_modes(&mut modes, &Value::Null, Some(&state));
        assert!(!burn_raises_quota_cap(&modes, Some(&state), canonical));
        assert!(burn_requests_parallel(&modes, Some(&state), canonical));
        let status = |pct: f64| {
            json!({"meters":{(canonical):{
                "as_of":chrono::Utc::now().to_rfc3339(),"ok":true,"stale":false,
                "five_hour":{"pct":pct},"weekly":{"pct":30.0}
            }}})
        };
        assert_eq!(
            pacing_gate_with_toggles(&status(94.9), &modes, Some(&state), canonical),
            ProviderGateDecision::Allow
        );
        assert_eq!(
            pacing_gate_with_toggles(&status(95.0), &modes, Some(&state), canonical),
            ProviderGateDecision::Hold
        );
    }
}

#[test]
fn never_hold_auto_over_pace_is_serial_under_pace_is_parallel() {
    let auto = || mode("never_hold_auto");
    let over = weekly(auto(), 70.0, SIX_DAYS_LEFT_MIN);
    let under = weekly(auto(), 20.0, ONE_DAY_LEFT_MIN);

    let refill = Refill::new("auto-over");
    refill.config("{}"); // Scaling may add slots. A serial provider must still get one.
    let (s, launched) = refill.tick(&over, || Some(30.0));
    assert_eq!(launched, 1, "{s}");
    assert_eq!(s["serial_providers"], json!(["codex"]));
    assert_eq!(refill.tick(&over, || Some(30.0)).1, 1, "a busy host gets no second stream");

    let (s, launched) = Refill::new("auto-under").tick(&under, || Some(40.0));
    assert_eq!(launched, 2, "{s}");
    assert_eq!(s["parallel_providers"], json!(["codex"]));

    // The configured 90% limit cannot override the heavy start guard.
    let (s, launched) = Refill::new("auto-ram").tick(&under, || Some(86.0));
    assert_eq!(launched, 0, "{s}");
    assert_eq!(s["dispatch_status"], "ram_guard");
    assert_eq!(s["serial_providers"], json!(["codex"]));

    // Pace is unknown without a reset time.
    let (s, launched) = Refill::new("auto-unknown").tick(&auto(), || Some(40.0));
    assert_eq!(launched, 1, "{s}");
    assert_eq!((&s["serial_providers"], &s["parallel_providers"]), (&json!([]), &json!([])));
}

#[test]
fn never_hold_auto_never_raises_the_quota_cap() {
    let mut status = weekly(mode("never_hold_auto"), 20.0, ONE_DAY_LEFT_MIN);
    assert!(!burn_raises_quota_cap(&status, None, "codex"));
    status["meters"]["codex"]["five_hour"]["pct"] = json!(85.0);
    assert_eq!(pacing_gate(&status, &json!({}), "codex"), ProviderGateDecision::Hold);
    let (s, launched) = Refill::new("auto-cap").tick(&status, || Some(40.0));
    assert_eq!(launched, 0, "{s}");
    assert_eq!(s["parallel_providers"], json!([]), "a held provider runs no streams");
}

#[test]
fn changing_burn_floor_invalidates_the_cached_summary() {
    let refill = Refill::new("burn-floor-cache");
    refill.tick(&mode("burn"), || Some(40.0));
    assert_eq!(summary(&refill.dir)["burn_active"], true);
    refill.config(r#"{"slot_refill":{"dynamic_scaling_enabled":false,"burn_mode_floor":3}}"#);
    let s = summary(&refill.dir);
    assert_eq!(s["burn_mode_floor"], 3);
    for key in ["effective_slots", "burn_active", "parallel_providers", "serial_providers"] {
        assert!(s[key].is_null(), "{key}: {s}");
    }
}

#[test]
fn pre_reset_burn_refills_codex_on_a_partial_poll_but_never_on_a_failed_poll() {
    let refill = Refill::new("codex-partial-poll");
    refill.patch(json!({"provider_pacing": {"codex": {"pre_reset_burn_window_mins": 60}}}));
    let mut status = weekly(mode("never_hold_auto"), 70., SIX_DAYS_LEFT_MIN);
    status["meters"]["codex"]["five_hour"]["resets_at"] =
        json!(chrono::Utc::now() + chrono::Duration::minutes(20));
    status["provider_pacing_modes"]["claude"] = json!("normal");
    status["error"] = json!(fw_core::pacing::NO_CLAUDE_USAGE);
    assert!(poll_observation(&status, false, epoch_now()).is_none());
    assert_eq!(pacing_gate(&status, &status, "claude"), ProviderGateDecision::Hold);
    let mut failed = status.clone();
    failed["error"] = json!("poll failed");
    assert_eq!(refill.tick(&failed, || Some(40.)).1, 0);
    let mut stale = status.clone();
    stale["meters"]["codex"]["stale"] = json!(true);
    assert_eq!(refill.tick(&stale, || Some(40.)).1, 0);
    let (summary, launched) = refill.tick(&status, || Some(40.));
    assert_eq!(launched, 2, "{summary}");
    assert_eq!(summary["parallel_providers"], json!(["codex"]));
}

#[test]
fn never_hold_auto_honors_persisted_pre_reset_burn_windows() {
    let now = chrono::Utc::now();
    let soon = (now + chrono::Duration::minutes(20)).to_rfc3339();
    let over_week = (now + chrono::Duration::minutes(SIX_DAYS_LEFT_MIN)).to_rfc3339();

    // Codex over pace but inside its configured 60m pre-reset burn window -> escalates to Parallel (2 streams).
    let codex_status = json!({
        "provider_pacing_modes": {"codex": "never_hold_auto"},
        "meters": {"codex": {
            "as_of": now.to_rfc3339(), "ok": true, "stale": false,
            "five_hour": {"pct": 25.0, "window_min": 300, "resets_at": soon},
            "weekly": {"pct": 70.0, "window_min": 10_080, "resets_at": over_week}
        }}
    });
    let codex = Refill::new("auto-codex-pre-reset");
    codex.patch(json!({"provider_pacing": {"codex": {"pre_reset_burn_window_mins": 60}}}));
    let (s, launched) = codex.tick(&codex_status, || Some(40.0));
    assert_eq!(launched, 2, "{s}");
    assert_eq!(s["parallel_providers"], json!(["codex"]));

    // Claude over pace and resetting in 20m, but pre_reset_burn_window_mins = 0 disables pre-reset burn -> stays Serial (1 stream).
    let claude_status = json!({
        "provider_pacing_modes": {"claude": "never_hold_auto"},
        "meters": {"claude": {
            "as_of": now.to_rfc3339(), "ok": true, "stale": false,
            "five_hour": {"pct": 25.0, "window_min": 300, "resets_at": soon},
            "seven_day": {"pct": 70.0, "window_min": 10_080, "resets_at": over_week}
        }}
    });
    let claude = Refill::new("auto-claude-zero-window");
    claude.patch(json!({"provider_pacing": {"claude": {"pre_reset_burn_window_mins": 0}}}));
    let (s, launched) = claude.tick(&claude_status, || Some(40.0));
    assert_eq!(launched, 1, "{s}");
    assert_eq!(s["serial_providers"], json!(["claude"]));
}
