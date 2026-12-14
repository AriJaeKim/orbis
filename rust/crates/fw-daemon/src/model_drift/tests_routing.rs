//! Routing, persistence and config tests: smooth traffic shift, post-cooldown
//! recovery, advisory limits, atomic round-trip, fail-closed corruption.

use super::{
    DriftError,
    config::{DriftConfig, DriftConfigPatch, MIN_CANARY_COOLDOWN_SECS},
    routing::{Candidate, LiveSnapshot, effective_capability_score},
    state::{LoadState, Transition},
    store::{MAX_HISTORY_EVENTS, ModelDriftStore, TransitionCause},
    tests_engine::{MODEL, PROVIDER, T0, enabled_store, feed, turn},
};
use crate::storage::tests::temp_root;
use std::fs;

fn cand(model: &str, prior: f64) -> Candidate {
    Candidate {
        provider: PROVIDER.into(),
        model: model.into(),
        base_prior: prior,
        user_pinned: false,
        guard_blocked: false,
    }
}

#[test]
fn effective_score_orders_states_and_keeps_unknown_prior() {
    let snap = |state| LiveSnapshot {
        state,
        health: Some(1.0),
        canary_failed: false,
        recovery_probe_eligible: false,
    };
    assert!((effective_capability_score(0.8, None) - 0.8).abs() < 1e-9);
    assert!((effective_capability_score(0.8, Some(&snap(LoadState::Unknown))) - 0.8).abs() < 1e-9);
    let s = |st| effective_capability_score(0.8, Some(&snap(st)));
    assert!(s(LoadState::Optimal) > s(LoadState::Recovering));
    assert!(s(LoadState::Recovering) > s(LoadState::Degraded));
    assert!(s(LoadState::Degraded) > s(LoadState::Throttled));
    assert!(s(LoadState::Throttled) > 0.0);
}

#[test]
fn traffic_shifts_smoothly_and_recovers_after_cooldown() {
    let store = enabled_store("routing", None, false);
    let (a, b) = ("claude-opus-4", "claude-sonnet-4");
    let cands = [cand(a, 0.9), cand(b, 0.8)];
    let mut t = T0;
    for _ in 0..20 {
        feed(&store, &turn(a, 400.0), 1, &mut t);
        feed(&store, &turn(b, 400.0), 1, &mut t);
    }
    let rank = |t| {
        store
            .rank_eligible_candidates(&cands, "general", None, t)
            .unwrap()
    };
    assert_eq!(rank(t)[0].model, a);
    let r = feed(&store, &turn(a, 2000.0), 3, &mut t);
    assert_eq!(r.load_state, LoadState::Degraded);
    let ranked = rank(t);
    assert_eq!(ranked.len(), 2, "degraded peer stays rankable");
    assert_eq!(ranked[0].model, b);
    assert!(!ranked[1].recovery_probe_due);
    t += i64::try_from(MIN_CANARY_COOLDOWN_SECS).unwrap() * 1000;
    let ranked = rank(t);
    assert!(ranked[1].recovery_probe_due && ranked[1].model == a);
    // The bounded probe turn comes back healthy: Recovering, then Optimal.
    let r = feed(&store, &turn(a, 400.0), 2, &mut t);
    assert_eq!(r.load_state, LoadState::Recovering);
    let r = feed(&store, &turn(a, 400.0), 5, &mut t);
    assert_eq!(r.load_state, LoadState::Optimal);
    assert_eq!(rank(t)[0].model, a);

    // Advisory limits: pins win, guards and project restrictions are never relaxed.
    let mut pinned = cands.clone();
    pinned[1].user_pinned = true;
    let out = store
        .rank_eligible_candidates(&pinned, "general", None, t)
        .unwrap();
    assert_eq!((out.len(), out[0].model.as_str()), (1, b));
    let mut blocked = cands.clone();
    blocked[0].guard_blocked = true;
    let out = store
        .rank_eligible_candidates(&blocked, "general", None, t)
        .unwrap();
    assert!(out.iter().all(|c| c.model != a));
    let only_openai = ["openai".to_owned()];
    assert!(
        store
            .rank_eligible_candidates(&cands, "general", Some(&only_openai), t)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn persistence_round_trips_and_fails_closed_on_corruption() {
    let store = enabled_store("persist", None, false);
    let mut t = T0;
    feed(&store, &turn(MODEL, 400.0), 12, &mut t);
    let before = store.load().unwrap();
    let reopened = ModelDriftStore::new(store.state_dir());
    assert_eq!(reopened.load().unwrap(), before);

    let mut file = before.clone();
    let tr = Transition {
        from: LoadState::Optimal,
        to: LoadState::Degraded,
    };
    for i in 0..(MAX_HISTORY_EVENTS + 40) {
        file.push_history(i64::try_from(i).unwrap(), "k", tr, TransitionCause::Passive);
    }
    assert_eq!(file.history.len(), MAX_HISTORY_EVENTS);
    assert_eq!(file.history[0].at_ms, 40);

    fs::write(store.path(), b"{not json").unwrap();
    assert_eq!(store.load(), Err(DriftError::StoreUnavailable));
    assert_eq!(
        store.record_outcome(&turn(MODEL, 400.0), t),
        Err(DriftError::StoreUnavailable)
    );
    assert_eq!(fs::read(store.path()).unwrap(), b"{not json");
}

#[test]
fn disabled_engine_records_nothing_and_config_is_strict() {
    let dir = temp_root("model_drift_disabled");
    let store = ModelDriftStore::new(&dir);
    let r = store.record_outcome(&turn(MODEL, 400.0), T0).unwrap();
    assert!(!r.recorded);
    assert!(store.load().unwrap().models.is_empty());
    let bad = |p: DriftConfigPatch| store.patch_config(&p, T0).unwrap_err();
    assert_eq!(
        bad(DriftConfigPatch::default()),
        DriftError::InvalidInput("empty_patch")
    );
    assert_eq!(
        bad(DriftConfigPatch {
            canary_cooldown_secs: Some(60),
            ..Default::default()
        }),
        DriftError::InvalidInput("invalid_canary_cooldown_secs")
    );
    assert_eq!(
        bad(DriftConfigPatch {
            max_canaries_per_day: Some(13),
            ..Default::default()
        }),
        DriftError::InvalidInput("invalid_max_canaries_per_day")
    );
    assert_eq!(
        bad(DriftConfigPatch {
            degraded_exit_health: Some(0.66),
            ..Default::default()
        }),
        DriftError::InvalidInput("hysteresis_gap_too_small")
    );
    assert_eq!(store.load().unwrap().config, DriftConfig::default());
}
