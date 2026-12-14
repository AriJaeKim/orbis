//! Regression tests for the blind-review hardening: per-model canary budget,
//! total-token budget, corrupt persisted state, unseen baselines and
//! cross-instance locking.

use super::{
    DriftError,
    canary::{CanaryProbe, CanaryResult, CanarySkip, estimate_prompt_tokens, output_budget},
    config::{DriftConfigPatch, MAX_CANARY_TOKENS, MIN_CANARY_COOLDOWN_SECS},
    state::LoadState,
    store::{ModelDriftStore, budget_key},
    telemetry::{Ewma, Tracked, TurnOutcome},
    tests_engine::{
        MIN, MODEL, PROVIDER, ScriptedRunner, T0, enabled_store, feed, spike_until_unhealthy, turn,
    },
};
use serde_json::{Value, json};
use std::fs;

const COOLDOWN_MS: i64 = MIN_CANARY_COOLDOWN_SECS as i64 * 1000;

fn kind_turn(kind: &str, ttft: f64) -> TurnOutcome {
    TurnOutcome {
        task_kind: Some(kind.into()),
        ..turn(MODEL, ttft)
    }
}

fn cap_per_day(store: &ModelDriftStore, n: u32) {
    let patch = DriftConfigPatch {
        max_canaries_per_day: Some(n),
        ..Default::default()
    };
    store.patch_config(&patch, T0).unwrap();
}

fn spike_kind(store: &ModelDriftStore, kind: &str, t: &mut i64) -> super::store::OutcomeReport {
    for _ in 0..6 {
        let r = feed(store, &kind_turn(kind, 2000.0), 1, t);
        if r.load_state.is_unhealthy() {
            return r;
        }
    }
    panic!("spike never detected for {kind}");
}

#[test]
fn two_task_kinds_on_one_model_share_one_cooldown_and_daily_allowance() {
    let runner = ScriptedRunner::new(100, true);
    let store = enabled_store("shared_budget", Some(runner.clone()), true);
    cap_per_day(&store, 2);
    let mut t = T0;
    feed(&store, &kind_turn("chat", 400.0), 20, &mut t);
    feed(&store, &kind_turn("code", 400.0), 20, &mut t);
    assert!(spike_kind(&store, "chat", &mut t).canary.ran);
    // The sibling task kind is unhealthy too, but the model already probed.
    let r = spike_kind(&store, "code", &mut t);
    assert_eq!(r.canary.skipped, Some(CanarySkip::Cooldown));
    assert_eq!(runner.calls(), 1);
    let file = store.load().unwrap();
    assert_eq!(file.canary_budgets.len(), 1);
    let b = &file.canary_budgets[&budget_key(PROVIDER, MODEL)];
    assert_eq!((b.count_today, b.attempts_total), (1, 1));
    // After cooldown the second kind uses the model's second (last) slot...
    t += COOLDOWN_MS;
    assert!(
        store
            .record_outcome(&kind_turn("code", 2000.0), t)
            .unwrap()
            .canary
            .ran
    );
    // ...and then neither kind may probe: one shared daily allowance.
    t += COOLDOWN_MS;
    for kind in ["chat", "code"] {
        let r = store.record_outcome(&kind_turn(kind, 2000.0), t).unwrap();
        assert_eq!(r.canary.skipped, Some(CanarySkip::DailyCap), "{kind}");
    }
    assert_eq!(runner.calls(), 2);
}

#[test]
fn canary_budget_survives_task_kind_telemetry_eviction() {
    let runner = ScriptedRunner::new(100, true);
    let store = enabled_store("evict_budget", Some(runner.clone()), true);
    cap_per_day(&store, 1);
    let mut t = T0;
    feed(&store, &kind_turn("chat", 400.0), 20, &mut t);
    assert!(spike_kind(&store, "chat", &mut t).canary.ran);
    // Evict the `chat` bucket by tracking more keys than the store holds.
    for i in 0..super::store::MAX_TRACKED_MODELS + 4 {
        let o = TurnOutcome {
            provider: PROVIDER.into(),
            model: "other-model".into(),
            task_kind: Some(format!("k{i}")),
            ttft_ms: Some(10.0),
            ..TurnOutcome::default()
        };
        t += MIN;
        store.record_outcome(&o, t).unwrap();
    }
    let file = store.load().unwrap();
    assert!(file.models.values().all(|e| e.task_kind != "chat"));
    assert_eq!(
        file.canary_budgets[&budget_key(PROVIDER, MODEL)].count_today,
        1
    );
    // A rebuilt `chat` bucket cannot launder a fresh allowance.
    feed(&store, &kind_turn("chat", 400.0), 20, &mut t);
    let r = spike_kind(&store, "chat", &mut t);
    assert_eq!(r.canary.skipped, Some(CanarySkip::DailyCap));
    assert_eq!(runner.calls(), 1);
}

#[test]
fn canary_total_token_budget_is_fixed_before_the_runner_runs() {
    let p = CanaryProbe::new(PROVIDER, MODEL, "k", 1).unwrap();
    assert_eq!(p.prompt_tokens, estimate_prompt_tokens(&p.prompt));
    assert_eq!(p.prompt_tokens + p.max_output_tokens, MAX_CANARY_TOKENS);
    assert_eq!(output_budget(MAX_CANARY_TOKENS - 1), Some(1));
    assert_eq!(output_budget(MAX_CANARY_TOKENS), None);
    assert_eq!(output_budget(u32::MAX), None);
    assert_eq!(estimate_prompt_tokens("abcd"), 4);
    assert_eq!(estimate_prompt_tokens("{}[]\"\":,"), 8);
    // One token per byte is the worst case for any tokenizer.
    assert!(p.prompt.len() + p.max_output_tokens as usize <= MAX_CANARY_TOKENS as usize);
    // The reply needs room: a maximal reply is well under the output cap.
    let max_reply = r#"{"tool":"fw_canary","args":{"nonce":"abcdef012345","sum":1998}}"#;
    assert!(max_reply.len() <= p.max_output_tokens as usize);
    // A reply that bills exactly the total ceiling passes; one over fails.
    let runner = ScriptedRunner::new(MAX_CANARY_TOKENS, true);
    let store = enabled_store("total_budget", Some(runner), true);
    let mut t = T0;
    feed(&store, &turn(MODEL, 400.0), 20, &mut t);
    let r = spike_until_unhealthy(&store, &mut t);
    assert_eq!(r.canary.result, Some(CanaryResult::Pass));
    assert_eq!(r.canary.tokens_used, MAX_CANARY_TOKENS);
}

#[test]
fn corrupt_persisted_timestamps_fail_closed_and_never_panic() {
    let ewma = |last_ms| Ewma {
        value: Some(1.0),
        samples: 1,
        last_ms: Some(last_ms),
    };
    let mut e = ewma(i64::MIN);
    e.update(2.0, 0.3, 5); // overflow-checked builds must not panic
    assert_eq!(e.last_ms, Some(5));
    ewma(i64::MAX).update(2.0, 0.3, i64::MIN);

    for ptr in [
        "/models/*/telemetry/ttft_ms/live/last_ms",
        "/models/*/tracker/since_ms",
        "/models/*/last_seen_ms",
        "/updated_at_ms",
    ] {
        for bad in [i64::MIN, -1, i64::MAX] {
            let store = enabled_store("corrupt_ts", None, false);
            let mut t = T0;
            feed(&store, &turn(MODEL, 400.0), 3, &mut t);
            let mut v: Value = serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
            let target = match ptr.strip_prefix("/models/*/") {
                Some(rest) => {
                    let m = v["models"].as_object_mut().unwrap().values_mut().next();
                    m.unwrap().pointer_mut(&format!("/{rest}")).unwrap()
                }
                None => v.pointer_mut(ptr).unwrap(),
            };
            *target = json!(bad);
            fs::write(store.path(), serde_json::to_vec(&v).unwrap()).unwrap();
            assert_eq!(
                store.load().unwrap_err(),
                DriftError::StoreUnavailable,
                "{ptr} {bad}"
            );
            let err = store
                .record_outcome(&turn(MODEL, 400.0), t + MIN)
                .unwrap_err();
            assert_eq!(err, DriftError::StoreUnavailable, "{ptr} {bad}");
        }
    }
    let store = enabled_store("bad_clock", None, false);
    for now in [i64::MIN, -1] {
        assert_eq!(
            store.record_outcome(&turn(MODEL, 1.0), now),
            Err(DriftError::InvalidInput("invalid_timestamp"))
        );
    }
}

#[test]
fn invalid_persisted_config_is_store_unavailable() {
    let store = enabled_store("persisted_config", None, false);
    let mut v: Value = serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
    v["config"]["max_canaries_per_day"] = json!(0);
    fs::write(store.path(), serde_json::to_vec(&v).unwrap()).unwrap();
    assert_eq!(store.load().unwrap_err(), DriftError::StoreUnavailable);
    let patch = DriftConfigPatch {
        enabled: Some(false),
        ..Default::default()
    };
    assert_eq!(
        store.patch_config(&patch, T0),
        Err(DriftError::StoreUnavailable)
    );
    // An invalid incoming patch is still the caller's error.
    let store = enabled_store("incoming_config", None, false);
    let bad = DriftConfigPatch {
        max_canaries_per_day: Some(0),
        ..Default::default()
    };
    assert_eq!(
        store.patch_config(&bad, T0),
        Err(DriftError::InvalidInput("invalid_max_canaries_per_day"))
    );
}

#[test]
fn unseen_baseline_stays_none_while_unhealthy() {
    let mut tr = Tracked::default();
    tr.update(500.0, T0, true);
    assert_eq!(tr.live.value, Some(500.0));
    assert_eq!(tr.baseline.value, None);
    tr.update(400.0, T0 + MIN, false);
    assert_eq!(tr.baseline.value, Some(400.0));

    let store = enabled_store("baseline_unhealthy", None, false);
    let mut t = T0;
    let errors = TurnOutcome {
        provider: PROVIDER.into(),
        model: MODEL.into(),
        http_status: Some(429),
        ..TurnOutcome::default()
    };
    assert_eq!(
        feed(&store, &errors, 10, &mut t).load_state,
        LoadState::Throttled
    );
    let mut slow = turn(MODEL, 900.0);
    slow.http_status = Some(429);
    feed(&store, &slow, 5, &mut t);
    let file = store.load().unwrap();
    let e = file.models.values().next().unwrap();
    assert!(e.tracker.state.is_unhealthy());
    assert_eq!(e.telemetry.ttft_ms.baseline.value, None);
    assert!(e.telemetry.ttft_ms.live.value.is_some());
    // Healthy observations after the model recovers do establish it.
    feed(&store, &turn(MODEL, 400.0), 40, &mut t);
    let file = store.load().unwrap();
    let e = file.models.values().next().unwrap();
    assert!(!e.tracker.state.is_unhealthy());
    assert!(e.telemetry.ttft_ms.baseline.value.is_some());
}

#[test]
fn two_instances_on_one_directory_serialize_canary_reservations() {
    let runner = ScriptedRunner::new(100, true);
    let a = enabled_store("two_instances", Some(runner.clone()), true);
    let b = ModelDriftStore::with_runner(a.state_dir(), runner.clone());
    let mut t = T0;
    feed(&a, &turn(MODEL, 400.0), 20, &mut t);
    assert!(spike_until_unhealthy(&a, &mut t).canary.ran);
    assert_eq!(runner.calls(), 1);
    t += COOLDOWN_MS;
    let now = t;
    let before = a
        .load()
        .unwrap()
        .models
        .values()
        .next()
        .unwrap()
        .telemetry
        .samples;
    std::thread::scope(|s| {
        for i in 0..8 {
            let store = if i % 2 == 0 { &a } else { &b };
            s.spawn(move || store.record_outcome(&turn(MODEL, 2000.0), now).unwrap());
        }
    });
    assert_eq!(
        runner.calls(),
        2,
        "exactly one more canary may reserve a slot"
    );
    let file = a.load().unwrap();
    let budget = &file.canary_budgets[&budget_key(PROVIDER, MODEL)];
    assert_eq!((budget.count_today, budget.attempts_total), (2, 2));
    let samples = file.models.values().next().unwrap().telemetry.samples;
    assert_eq!(samples, before + 8, "no lost updates across instances");
}

#[test]
fn canary_prompt_stays_compact_for_every_operand_and_attempt() {
    for attempt in 0..2000 {
        let p = CanaryProbe::new(PROVIDER, MODEL, "compact", attempt).unwrap();
        assert!(p.prompt.len() <= 96, "{} bytes", p.prompt.len());
        assert!(p.prompt.len() + p.max_output_tokens as usize <= MAX_CANARY_TOKENS as usize);
    }
}

#[test]
fn backward_clock_cannot_reset_the_daily_count() {
    let runner = ScriptedRunner::new(100, true);
    let store = enabled_store("clock_back", Some(runner.clone()), true);
    cap_per_day(&store, 1);
    let day = super::config::MS_PER_DAY;
    let mut t = T0.max(2 * day);
    feed(&store, &turn(MODEL, 400.0), 20, &mut t);
    assert!(spike_until_unhealthy(&store, &mut t).canary.ran);
    let key = budget_key(PROVIDER, MODEL);
    let before = store.load().unwrap().canary_budgets[&key].clone();
    assert_eq!(before.count_today, 1);
    // A stale timestamp from an earlier UTC day fails closed and changes nothing.
    let stale = t - day - COOLDOWN_MS;
    let r = store.record_outcome(&turn(MODEL, 2000.0), stale).unwrap();
    assert_eq!(r.canary.skipped, Some(CanarySkip::ClockRegression));
    let after = store.load().unwrap().canary_budgets[&key].clone();
    assert_eq!((after.day_bucket, after.count_today), (before.day_bucket, 1));
    // Back on the current day there is still no fresh allowance.
    let now = t + COOLDOWN_MS;
    let r = store.record_outcome(&turn(MODEL, 2000.0), now).unwrap();
    assert_eq!(r.canary.skipped, Some(CanarySkip::DailyCap));
    assert_eq!(runner.calls(), 1);
    // A strictly later day does reset it.
    let next_day = (now.div_euclid(day) + 1) * day + 1;
    assert!(
        store
            .record_outcome(&turn(MODEL, 2000.0), next_day)
            .unwrap()
            .canary
            .ran
    );
}

#[test]
fn historical_budget_ignores_current_denylist_but_still_validates_format() {
    let store = enabled_store("historical", None, false);
    let denied = crate::dispatch_eval::FORBIDDEN_MODELS[0];
    assert!(store.record_outcome(&turn(denied, 400.0), T0).is_err());
    let mut file = store.load().unwrap();
    for model in [denied, "../invalid"] {
        file.canary_budgets
            .insert(budget_key(PROVIDER, model), Default::default());
        fs::write(store.path(), serde_json::to_vec(&file).unwrap()).unwrap();
        if model == denied {
            assert_eq!(store.load().unwrap(), file);
        } else {
            assert_eq!(store.load(), Err(DriftError::StoreUnavailable));
        }
    }
}

#[test]
fn passing_canary_cannot_clear_throttling_inside_hysteresis_band() {
    let store = enabled_store("exit_band", Some(ScriptedRunner::new(100, true)), true);
    let mut t = T0;
    let good = turn(MODEL, 400.0);
    feed(&store, &good, 20, &mut t);
    let mut bad = good.clone();
    bad.http_status = Some(429);
    assert_eq!(
        feed(&store, &bad, 1, &mut t).load_state,
        LoadState::Throttled
    );
    t += COOLDOWN_MS;
    // One good sample brings the error EWMA from 0.30 to 0.21 (exit is 0.10).
    let r = feed(&store, &good, 1, &mut t);
    assert_eq!(r.canary.result, Some(CanaryResult::Pass));
    assert_eq!(r.load_state, LoadState::Throttled);
}

#[test]
fn late_unconfigured_runner_cannot_refund_a_newer_reservation() {
    use super::canary::{CanaryError, CanaryResponse, CanaryRunner};
    use std::sync::Arc;
    struct Delayed(ModelDriftStore, i64);
    impl CanaryRunner for Delayed {
        fn run(&self, _: &CanaryProbe) -> Result<CanaryResponse, CanaryError> {
            let next = self.0.record_outcome(&turn(MODEL, 2000.0), self.1).unwrap();
            assert_eq!(next.canary.result, Some(CanaryResult::Pass));
            Err(CanaryError::Unconfigured)
        }
    }
    for (delay, expected) in [(super::config::MS_PER_DAY, 1), (2 * COOLDOWN_MS, 2)] {
        let newer = enabled_store("late", Some(ScriptedRunner::new(100, true)), true);
        let store = ModelDriftStore::with_runner(
            newer.state_dir(),
            Arc::new(Delayed(newer.clone(), T0 + delay)),
        );
        let mut t = T0;
        feed(&store, &turn(MODEL, 400.0), 20, &mut t);
        let mut bad = turn(MODEL, 400.0);
        bad.http_status = Some(429);
        let r = feed(&store, &bad, 1, &mut t);
        assert_eq!(r.canary.result, Some(CanaryResult::Unconfigured));
        let file = store.load().unwrap();
        let budget = &file.canary_budgets[&budget_key(PROVIDER, MODEL)];
        assert_eq!((budget.attempts_total, budget.count_today), (2, expected));
        assert_eq!(
            file.models[&r.key].canary.last_result,
            Some(CanaryResult::Pass)
        );
    }
}
