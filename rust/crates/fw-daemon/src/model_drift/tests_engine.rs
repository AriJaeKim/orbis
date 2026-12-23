//! Engine tests: passive EWMA drift, hysteresis, canaries and grading.

use super::{
    canary::{
        CanaryError, CanaryProbe, CanaryResponse, CanaryResult, CanaryRunner, CanarySkip, grade,
    },
    config::{DriftConfig, DriftConfigPatch, MAX_CANARY_TOKENS, MIN_CANARY_COOLDOWN_SECS},
    state::{LoadState, LoadTracker, Transition},
    store::{ModelDriftStore, OutcomeReport, TransitionCause},
    telemetry::{Assessment, DriftReason, TurnOutcome},
};
use crate::storage::tests::temp_root;
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

pub(super) const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;
pub(super) const T0: i64 = 1_800_000_000_000 - (1_800_000_000_000 % DAY) + 60 * MIN;
pub(super) const PROVIDER: &str = "anthropic";
pub(super) const MODEL: &str = "claude-sonnet-4";

/// Answers every probe correctly (or with `tokens` billed) and counts calls.
pub(super) struct ScriptedRunner {
    calls: AtomicU32,
    tokens: u32,
    correct: bool,
}

impl ScriptedRunner {
    pub(super) fn new(tokens: u32, correct: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicU32::new(0),
            tokens,
            correct,
        })
    }
    pub(super) fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl CanaryRunner for ScriptedRunner {
    fn run(&self, probe: &CanaryProbe) -> Result<CanaryResponse, CanaryError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // The total (prompt + output) budget is fixed before the runner runs.
        assert_eq!(
            probe.prompt_tokens + probe.max_output_tokens,
            MAX_CANARY_TOKENS
        );
        assert!(probe.prompt_tokens > 0 && probe.max_output_tokens > 0);
        let sum = u64::from(probe.a) + u64::from(probe.b) + u64::from(!self.correct);
        Ok(CanaryResponse {
            text: format!(
                r#"{{"tool":"fw_canary","args":{{"nonce":"{}","sum":{sum}}}}}"#,
                probe.nonce
            ),
            tokens_used: self.tokens,
        })
    }
}

pub(super) fn enabled_store(
    name: &str,
    runner: Option<Arc<dyn CanaryRunner>>,
    canaries: bool,
) -> ModelDriftStore {
    let dir = temp_root(&format!("model_drift_{name}"));
    let store = match runner {
        Some(r) => ModelDriftStore::with_runner(&dir, r),
        None => ModelDriftStore::new(&dir),
    };
    let patch = DriftConfigPatch {
        enabled: Some(true),
        canaries_enabled: Some(canaries),
        ..DriftConfigPatch::default()
    };
    store.patch_config(&patch, T0).unwrap();
    store
}

pub(super) fn turn(model: &str, ttft: f64) -> TurnOutcome {
    TurnOutcome {
        provider: PROVIDER.into(),
        model: model.into(),
        ttft_ms: Some(ttft),
        tool_parse_error: Some(false),
        http_status: Some(200),
        first_try_verify_pass: Some(true),
        ..TurnOutcome::default()
    }
}

/// Feed `n` turns one minute apart starting at `*t`; return the last report.
pub(super) fn feed(
    store: &ModelDriftStore,
    o: &TurnOutcome,
    n: usize,
    t: &mut i64,
) -> OutcomeReport {
    let mut last = None;
    for _ in 0..n {
        *t += MIN;
        last = Some(store.record_outcome(o, *t).unwrap());
    }
    last.unwrap()
}

/// Feed latency spikes until the first unhealthy report (the anomaly turn).
pub(super) fn spike_until_unhealthy(store: &ModelDriftStore, t: &mut i64) -> OutcomeReport {
    for _ in 0..6 {
        let r = feed(store, &turn(MODEL, 2000.0), 1, t);
        if r.load_state.is_unhealthy() {
            return r;
        }
    }
    panic!("latency spike never detected");
}
fn assessment(health: f64, err: Option<f64>) -> Assessment {
    Assessment {
        health: Some(health),
        server_error_rate: err,
        reasons: Vec::new(),
    }
}

#[test]
fn unknown_until_min_samples_and_unseen_metrics_stay_none() {
    let store = enabled_store("unknown", None, false);
    let mut t = T0;
    let r = feed(&store, &turn(MODEL, 400.0), 3, &mut t);
    assert_eq!(r.load_state, LoadState::Unknown);
    let file = store.load().unwrap();
    let e = file.models.values().next().unwrap();
    assert_eq!(e.telemetry.tokens_per_sec.live.value, None);
    assert_eq!(e.telemetry.truncation_or_empty_rate.value, None);
    assert_eq!(e.telemetry.user_retry_rate.live.value, None);
    assert_eq!(e.health, None);
}

#[test]
fn healthy_traffic_reaches_optimal_with_zero_canary_tokens() {
    let runner = ScriptedRunner::new(100, true);
    let store = enabled_store("healthy", Some(runner.clone()), true);
    let mut t = T0;
    let r = feed(&store, &turn(MODEL, 400.0), 40, &mut t);
    assert_eq!(r.load_state, LoadState::Optimal);
    assert_eq!(r.canary.skipped, Some(CanarySkip::Healthy));
    assert_eq!(runner.calls(), 0);
    assert_eq!(store.load().unwrap().canary_tokens_spent_total, 0);
}

#[test]
fn latency_spike_is_detected_from_passive_ewma() {
    let store = enabled_store("spike", None, false);
    let mut t = T0;
    feed(&store, &turn(MODEL, 400.0), 20, &mut t);
    let r = feed(&store, &turn(MODEL, 2000.0), 3, &mut t);
    assert_eq!(r.load_state, LoadState::Degraded);
    assert!(r.reasons.contains(&DriftReason::LatencySpike));
    let hist = store.load().unwrap().history;
    assert_eq!(hist.last().unwrap().to, LoadState::Degraded);
    assert_eq!(hist.last().unwrap().cause, TransitionCause::Passive);
}

#[test]
fn server_errors_throttle_and_quality_drop_degrades() {
    let store = enabled_store("throttle", None, false);
    let mut t = T0;
    feed(&store, &turn(MODEL, 400.0), 20, &mut t);
    let mut bad = turn(MODEL, 400.0);
    bad.http_status = Some(429);
    let r = feed(&store, &bad, 3, &mut t);
    assert_eq!(r.load_state, LoadState::Throttled);
    assert!(r.reasons.contains(&DriftReason::ServerErrors));

    let mut q = turn("claude-opus-4", 400.0);
    feed(&store, &q, 20, &mut t);
    q.first_try_verify_pass = Some(false);
    q.tool_parse_error = Some(true);
    let r = feed(&store, &q, 4, &mut t);
    assert_eq!(r.load_state, LoadState::Degraded);
    assert!(r.reasons.contains(&DriftReason::QualityDrop));
    assert!(r.reasons.contains(&DriftReason::ToolParseErrors));
}

#[test]
fn hysteresis_band_prevents_flapping() {
    let cfg = DriftConfig::default();
    let mut tr = LoadTracker {
        state: LoadState::Optimal,
        since_ms: T0,
        consecutive_healthy: 0,
    };
    // Oscillating inside the band never leaves Optimal.
    for (i, h) in [0.66, 0.79, 0.66, 0.79, 0.70].iter().enumerate() {
        assert_eq!(
            tr.step(&assessment(*h, Some(0.0)), 50, &cfg, T0 + i as i64 * MIN),
            None
        );
    }
    let mut transitions: Vec<Transition> = Vec::new();
    let mut now = T0 + 10 * MIN;
    // Oscillating across the enter threshold: one escalation, then stuck in Degraded.
    for h in [0.60, 0.70, 0.60, 0.75, 0.62, 0.78] {
        now += MIN / 6;
        transitions.extend(tr.step(&assessment(h, Some(0.0)), 50, &cfg, now));
    }
    assert_eq!(transitions.len(), 1);
    assert_eq!(tr.state, LoadState::Degraded);
    // Healthy before the dwell elapses does not improve.
    assert_eq!(
        tr.step(&assessment(0.95, Some(0.0)), 50, &cfg, now + MIN),
        None
    );
    // After the dwell it moves to Recovering, not straight to Optimal.
    let t = tr
        .step(&assessment(0.95, Some(0.0)), 50, &cfg, now + 6 * MIN)
        .unwrap();
    assert_eq!(t.to, LoadState::Recovering);
    // A band sample resets the confirmation run.
    for i in 0..4 {
        assert_eq!(
            tr.step(&assessment(0.95, None), 50, &cfg, now + (7 + i) * MIN),
            None
        );
    }
    assert_eq!(
        tr.step(&assessment(0.70, None), 50, &cfg, now + 12 * MIN),
        None
    );
    assert_eq!(tr.consecutive_healthy, 0);
    for i in 0..4 {
        assert_eq!(
            tr.step(&assessment(0.95, None), 50, &cfg, now + (13 + i) * MIN),
            None
        );
    }
    let t = tr
        .step(&assessment(0.95, None), 50, &cfg, now + 18 * MIN)
        .unwrap();
    assert_eq!(t.to, LoadState::Optimal);
    // Throttle needs the error rate to fall to the exit threshold, not just below enter.
    let mut th = LoadTracker {
        state: LoadState::Throttled,
        since_ms: T0,
        consecutive_healthy: 0,
    };
    assert_eq!(
        th.step(&assessment(0.95, Some(0.2)), 50, &cfg, T0 + DAY),
        None
    );
    assert_eq!(
        th.step(&assessment(0.95, Some(0.05)), 50, &cfg, T0 + DAY)
            .unwrap()
            .to,
        LoadState::Recovering
    );
}

#[test]
fn cleared_errors_inside_health_band_leave_throttled_for_degraded() {
    let cfg = DriftConfig::default();
    let throttled = || LoadTracker {
        state: LoadState::Throttled,
        since_ms: T0,
        consecutive_healthy: 0,
    };
    let later = T0 + DAY;
    // Both band edges: the enter threshold is not yet low, just under exit is not yet healthy.
    for h in [
        cfg.degraded_enter_health,
        0.70,
        cfg.degraded_exit_health - 0.001,
    ] {
        let mut tr = throttled();
        let t = tr
            .step(&assessment(h, Some(0.05)), 50, &cfg, later)
            .unwrap();
        assert_eq!(
            (t.from, t.to),
            (LoadState::Throttled, LoadState::Degraded),
            "{h}"
        );
        assert_eq!(tr.since_ms, later);
        // Staying in the band does not flap; recovery still needs health and a new dwell.
        let next = later + DAY;
        assert_eq!(tr.step(&assessment(h, Some(0.05)), 50, &cfg, next), None);
        let t = tr.step(&assessment(0.95, Some(0.05)), 50, &cfg, next);
        assert_eq!(t.unwrap().to, LoadState::Recovering);
    }
    // Uncleared errors, an unfinished dwell, or unknown health keep it Throttled.
    let unknown = Assessment {
        health: None,
        ..assessment(0.0, Some(0.05))
    };
    for (a, now) in [
        (assessment(0.70, Some(0.2)), later),
        (assessment(0.70, Some(0.05)), T0 + 1),
        (unknown, later),
    ] {
        let mut tr = throttled();
        assert_eq!(tr.step(&a, 50, &cfg, now), None);
        assert_eq!(tr.state, LoadState::Throttled);
    }
}

#[test]
fn anomaly_triggers_one_canary_then_cooldown_then_recovery_probe() {
    let runner = ScriptedRunner::new(120, true);
    let store = enabled_store("canary", Some(runner.clone()), true);
    let mut t = T0;
    feed(&store, &turn(MODEL, 400.0), 20, &mut t);
    let r = spike_until_unhealthy(&store, &mut t);
    assert_eq!(r.load_state, LoadState::Degraded);
    assert!(r.canary.ran);
    assert_eq!(r.canary.result, Some(CanaryResult::Pass));
    // Pass inside the dwell window confirms nothing early: still Degraded.
    assert_eq!(runner.calls(), 1);
    let r = feed(&store, &turn(MODEL, 2000.0), 10, &mut t);
    assert_eq!(r.canary.skipped, Some(CanarySkip::Cooldown));
    assert_eq!(runner.calls(), 1);
    // After the 30-minute cooldown a single recovery probe runs and promotes.
    t += i64::try_from(MIN_CANARY_COOLDOWN_SECS).unwrap() * 1000;
    let r = store.record_outcome(&turn(MODEL, 2000.0), t).unwrap();
    assert!(r.canary.ran);
    assert_eq!(r.load_state, LoadState::Recovering);
    assert_eq!(runner.calls(), 2);
    let file = store.load().unwrap();
    assert_eq!(file.canary_tokens_spent_total, 240);
    assert_eq!(file.history.last().unwrap().cause, TransitionCause::Canary);
}

#[test]
fn canary_token_cap_and_daily_cap_are_enforced() {
    let greedy = ScriptedRunner::new(MAX_CANARY_TOKENS + 1, true);
    let store = enabled_store("token_cap", Some(greedy.clone()), true);
    store
        .patch_config(
            &DriftConfigPatch {
                max_canaries_per_day: Some(2),
                ..Default::default()
            },
            T0,
        )
        .unwrap();
    let mut t = T0;
    feed(&store, &turn(MODEL, 400.0), 20, &mut t);
    let r = spike_until_unhealthy(&store, &mut t);
    assert_eq!(r.canary.result, Some(CanaryResult::Fail));
    assert_eq!(r.canary.fail_code.as_deref(), Some("token_cap_exceeded"));
    assert!(r.reasons.contains(&DriftReason::CanaryFailed));
    let cooldown = i64::try_from(MIN_CANARY_COOLDOWN_SECS).unwrap() * 1000;
    t += cooldown;
    assert!(
        store
            .record_outcome(&turn(MODEL, 2000.0), t)
            .unwrap()
            .canary
            .ran
    );
    t += cooldown;
    let r = store.record_outcome(&turn(MODEL, 2000.0), t).unwrap();
    assert_eq!(r.canary.skipped, Some(CanarySkip::DailyCap));
    assert_eq!(greedy.calls(), 2);
    // Reported tokens are charged transparently even when over the cap.
    assert_eq!(
        store.load().unwrap().canary_tokens_spent_total,
        2 * u64::from(MAX_CANARY_TOKENS + 1)
    );
    // A failing model never reaches Recovering from canaries.
    assert_eq!(r.load_state, LoadState::Degraded);
}

#[test]
fn unconfigured_runner_fails_closed_and_never_fakes_a_pass() {
    let store = enabled_store("unconfigured", None, true);
    let mut t = T0;
    feed(&store, &turn(MODEL, 400.0), 20, &mut t);
    let r = spike_until_unhealthy(&store, &mut t);
    assert_eq!(r.canary.result, Some(CanaryResult::Unconfigured));
    assert_eq!(r.canary.tokens_used, 0);
    t += 2 * i64::try_from(MIN_CANARY_COOLDOWN_SECS).unwrap() * 1000;
    let r = store.record_outcome(&turn(MODEL, 2000.0), t).unwrap();
    assert_eq!(r.canary.result, Some(CanaryResult::Unconfigured));
    assert_eq!(r.load_state, LoadState::Degraded);
    let file = store.load().unwrap();
    let ledger = &file.models.values().next().unwrap().canary;
    let budget = file.canary_budgets.values().next().unwrap();
    assert_eq!(
        (ledger.passes, budget.count_today, ledger.tokens_spent),
        (0, 0, 0)
    );
    assert_eq!(budget.attempts_total, 2);
    assert_eq!(file.canary_tokens_spent_total, 0);
}

#[test]
fn grader_is_exact_and_deterministic() {
    let p = CanaryProbe::new(PROVIDER, MODEL, "k", 1).unwrap();
    assert_eq!(p, CanaryProbe::new(PROVIDER, MODEL, "k", 1).unwrap());
    let ok = format!(
        r#"{{"tool":"fw_canary","args":{{"nonce":"{}","sum":{}}}}}"#,
        p.nonce,
        p.a + p.b
    );
    let resp = |text: &str, tokens| CanaryResponse {
        text: text.into(),
        tokens_used: tokens,
    };
    assert_eq!(grade(&p, &resp(&ok, 40)), Ok(()));
    assert_eq!(
        grade(&p, &resp(&ok, MAX_CANARY_TOKENS + 1)),
        Err("token_cap_exceeded")
    );
    assert_eq!(
        grade(&p, &resp("Sure! here it is", 40)),
        Err("invalid_json")
    );
    assert_eq!(grade(&p, &resp("", 0)), Err("empty_response"));
    let extra = ok.replacen("{\"tool\"", "{\"x\":1,\"tool\"", 1);
    assert_eq!(grade(&p, &resp(&extra, 40)), Err("schema_mismatch"));
    let wrong_nonce = ok.replace(&p.nonce, "000000000000");
    assert_eq!(grade(&p, &resp(&wrong_nonce, 40)), Err("nonce_mismatch"));
    let wrong_sum = format!(
        r#"{{"tool":"fw_canary","args":{{"nonce":"{}","sum":{}}}}}"#,
        p.nonce,
        p.a + p.b + 1
    );
    assert_eq!(grade(&p, &resp(&wrong_sum, 40)), Err("wrong_answer"));
}
