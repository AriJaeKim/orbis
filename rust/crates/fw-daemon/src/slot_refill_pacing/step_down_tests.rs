use super::*;
use crate::{
    dispatch_eval::ProviderConsideration, slot_refill_publisher::live::pacing_gate_with_toggles,
};
use Band::{CrossFamilyFailover, EffortDrop, HardHold, ModelDowngrade, Normal, Offload};
use EffortLevel::{High, Low, Max, Medium, Xhigh};
use ProviderKind::{Antigravity, Bonsai, Claude, Codex};
use TaskTier::{Complex, Light, Standard, Trivial};
use serde_json::json;

const HELIUM: &str = "gemini-helium";
const NEON: &str = "gemini-4-neon";
const HYDROGEN: &str = "gemini-4-hydrogen";
const OPUS: &str = "claude-opus-5-6";
const SOL: &str = "gpt-6.2-sol";

fn used(ladder: &mut Ladder, pct: f64) -> Band {
    ladder.observe(Claude, pct, None)
}

fn work(tier: TaskTier) -> Work {
    Work {
        tier,
        critical: false,
        pinned: false,
        ml: false,
        escalated: false,
    }
}

/// The first route is the evaluator's pick, the rest are its fallbacks.
fn decision(routes: &[(ProviderKind, &str, EffortLevel)]) -> DispatchDecision {
    let route = |&(provider, model, effort): &(ProviderKind, &str, EffortLevel)| FallbackRoute {
        provider,
        model: model.into(),
        effort,
    };
    let fallbacks: Vec<_> = routes[1..].iter().map(route).collect();
    DispatchDecision {
        shadow: None,
        allowed: true,
        provider: Some(routes[0].0),
        model: Some(routes[0].1.into()),
        effort: Some(routes[0].2),
        effective_risk: RiskLevel::Low,
        escalated_risk: false,
        reason: "selected".into(),
        considered_providers: routes
            .iter()
            .map(|&(provider, model, effort)| ProviderConsideration {
                provider,
                eligible: true,
                model: Some(model.into()),
                effort: Some(effort),
                session_pct: None,
                weekly_pct: None,
                reason: "eligible".into(),
            })
            .collect(),
        fallback: fallbacks.first().cloned(),
        eligible_fallbacks: fallbacks,
    }
}

fn stepped(
    routes: &[(ProviderKind, &str, EffortLevel)],
    work: Work,
    bands: &[(ProviderKind, Band)],
) -> DispatchDecision {
    let mut out = decision(routes);
    step_down(&mut out, work, &|_, _, effort| Some(effort), |kind| {
        bands
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or(Normal, |(_, band)| *band)
    });
    out
}

fn pick(d: &DispatchDecision) -> (ProviderKind, &str, EffortLevel) {
    (
        d.provider.unwrap(),
        d.model.as_deref().unwrap(),
        d.effort.unwrap(),
    )
}

#[test]
fn step_down_used_bands_start_at_their_lower_bound() {
    for (pct, band) in [
        (0.0, Normal),
        (59.9, Normal),
        (60.0, Offload),
        (69.9, Offload),
        (70.0, EffortDrop),
        (77.9, EffortDrop),
        (78.0, CrossFamilyFailover),
        (81.9, CrossFamilyFailover),
        (82.0, ModelDowngrade),
        (84.9, ModelDowngrade),
        (85.0, HardHold),
        (100.0, HardHold),
    ] {
        assert_eq!(used(&mut Ladder::default(), pct), band, "{pct}");
    }
}

#[test]
fn step_down_weekly_gap_bands_start_above_their_bound_and_never_pass_failover() {
    for (gap, band) in [
        (-20.0, Normal),
        (5.0, Normal),
        (5.1, Offload),
        (10.0, Offload),
        (10.1, EffortDrop),
        (15.0, EffortDrop),
        (15.1, CrossFamilyFailover),
        (80.0, CrossFamilyFailover),
    ] {
        assert_eq!(
            Ladder::default().observe(Claude, 10.0, Some(gap)),
            band,
            "{gap}"
        );
    }
    let mut ladder = Ladder::default();
    assert_eq!(
        ladder.observe(Claude, 72.0, Some(16.0)),
        CrossFamilyFailover
    );
    assert_eq!(
        ladder.observe(Claude, 72.0, Some(12.1)),
        CrossFamilyFailover
    );
    assert_eq!(ladder.observe(Claude, 72.0, Some(12.0)), EffortDrop);
    // An operator's Burn drops the pace signal at once but keeps the used band.
    assert_eq!(
        ladder.observe(Claude, 72.0, Some(16.0)),
        CrossFamilyFailover
    );
    assert_eq!(ladder.observe(Claude, 72.0, None), EffortDrop);
}

#[test]
fn step_down_releases_each_band_three_points_below_its_bound() {
    for (index, &(band, bound)) in USED_BOUNDS_PCT.iter().enumerate() {
        let mut ladder = Ladder::default();
        assert_eq!(used(&mut ladder, bound), band);
        assert_eq!(
            used(&mut ladder, bound - 2.9),
            band,
            "{band:?} released early"
        );
        let below = index
            .checked_sub(1)
            .map_or(Normal, |i| USED_BOUNDS_PCT[i].0);
        assert_eq!(
            used(&mut ladder, bound - 3.0),
            below,
            "{band:?} did not release"
        );
        // Once released, the bound itself must be reached again.
        assert_eq!(
            used(&mut ladder, bound - 0.1),
            below,
            "{band:?} re-entered early"
        );
    }
    let mut ladder = Ladder::default();
    assert_eq!(used(&mut ladder, 90.0), HardHold);
    assert_eq!(
        used(&mut ladder, 2.0),
        Normal,
        "a quota reset releases every band"
    );
    // Providers do not share bands.
    assert_eq!(used(&mut ladder, 90.0), HardHold);
    assert_eq!(ladder.observe(Codex, 83.0, None), ModelDowngrade);
}

#[test]
fn step_down_effort_drops_one_notch_and_stops_at_each_floor() {
    for (effort, floor, want) in [
        (Max, Low, Xhigh),
        (High, Low, Medium),
        (Medium, Low, Low),
        (Low, Low, Low),
        (High, Medium, Medium),
        (Medium, Medium, Medium),
        (Low, Medium, Low),
        (Xhigh, High, High),
        (High, High, High),
        (Medium, High, Medium),
        (Max, Xhigh, Xhigh),
        (Xhigh, Xhigh, Xhigh),
        (High, Xhigh, High),
    ] {
        assert_eq!(
            drop_effort(effort, floor),
            want,
            "{effort:?} floor {floor:?}"
        );
    }
    assert_eq!(work(Light).effort_floor(), Low);
    assert_eq!(work(Standard).effort_floor(), Medium);
    assert_eq!(work(Complex).effort_floor(), High);
    assert_eq!(
        Work {
            critical: true,
            ..work(Light)
        }
        .effort_floor(),
        Xhigh
    );
}

#[test]
fn step_down_normal_band_changes_nothing() {
    let routes = [(Claude, OPUS, High), (Antigravity, HELIUM, High)];
    assert_eq!(stepped(&routes, work(Light), &[]), decision(&routes));
}

#[test]
fn step_down_offload_moves_only_light_work_to_an_unmetered_provider() {
    let routes = [
        (Claude, OPUS, Medium),
        (Codex, SOL, Medium),
        (Bonsai, "bonsai", Low),
    ];
    for tier in [Trivial, Light] {
        let light = stepped(&routes, work(tier), &[(Claude, Offload)]);
        assert_eq!(pick(&light), (Bonsai, "bonsai", Low), "{tier:?}");
        assert_eq!(light.reason, "step_down_offload");
        assert_eq!(light.fallback.as_ref().unwrap().provider, Claude);
    }
    let standard = stepped(&routes, work(Standard), &[(Claude, Offload)]);
    assert_eq!(standard, decision(&routes));
}

#[test]
fn step_down_effort_drop_keeps_the_model_and_never_swaps_helium_for_neon() {
    let routes = [(Antigravity, HELIUM, High), (Claude, OPUS, High)];
    let hot = [(Antigravity, EffortDrop)];
    let out = stepped(&routes, work(Standard), &hot);
    assert_eq!(pick(&out), (Antigravity, HELIUM, Medium));
    assert_eq!(out.reason, "step_down_effort_drop");
    assert_eq!(out.considered_providers[0].effort, Some(Medium));
    assert_eq!(
        out.eligible_fallbacks[0].effort, High,
        "a cool provider keeps its effort"
    );
    assert_eq!(stepped(&routes, work(Complex), &hot), decision(&routes));
    let critical = Work {
        critical: true,
        ..work(Standard)
    };
    assert_eq!(stepped(&routes, critical, &hot), decision(&routes));
    for band in [Offload, EffortDrop, CrossFamilyFailover] {
        let out = stepped(&routes[..1], work(Standard), &[(Antigravity, band)]);
        assert_eq!(out.model.as_deref(), Some(HELIUM), "{band:?}");
    }
    let out = stepped(
        &routes[..1],
        work(Standard),
        &[(Antigravity, ModelDowngrade)],
    );
    assert_ne!(out.model.as_deref(), Some(NEON));
    assert_eq!(out.model.as_deref(), Some(HYDROGEN));
}

#[test]
fn step_down_keeps_medium_only_helium_at_seventy_percent() {
    let mut out = decision(&[(Antigravity, HELIUM, Medium)]);
    let band = Ladder::default().observe_used(Antigravity, 70.0);
    step_down(&mut out, work(Light), &|_, _, e| (e == Medium).then_some(e), |_| band);
    assert_eq!(pick(&out), (Antigravity, HELIUM, Medium));
}

#[test]
fn step_down_downgrade_needs_a_served_model_and_clamps_its_effort() {
    let routes = [(Antigravity, HELIUM, High)];
    let run = |served: ServedEffort| {
        let mut out = decision(&routes);
        step_down(&mut out, work(Standard), served, |_| ModelDowngrade);
        out
    };
    let out = run(&|_, _, _| None);
    assert_eq!(out, decision(&routes));
    let out = run(&|_, model, _| (model == HYDROGEN).then_some(Low));
    assert_eq!(pick(&out), (Antigravity, HYDROGEN, Low));
}

#[test]
fn step_down_lists_each_provider_model_pair_once() {
    let routes = [
        (Antigravity, HELIUM, High),
        (Antigravity, NEON, Medium),
        (Claude, OPUS, High),
    ];
    let out = stepped(&routes, work(Standard), &[(Antigravity, ModelDowngrade)]);
    let all: Vec<_> = std::iter::once(out.model.as_deref().unwrap())
        .chain(out.eligible_fallbacks.iter().map(|r| r.model.as_str()))
        .collect();
    assert_eq!(all, [OPUS, HYDROGEN]);
    // Different models of one provider are separate routes.
    let out = stepped(&routes, work(Standard), &[(Antigravity, EffortDrop)]);
    assert_eq!(out.eligible_fallbacks.len(), 2);
}

#[test]
fn step_down_failover_prefers_cool_helium_and_never_moves_to_neon() {
    let hot = [(Claude, CrossFamilyFailover)];
    let routes = [
        (Claude, OPUS, High),
        (Codex, SOL, High),
        (Antigravity, HELIUM, High),
    ];
    let out = stepped(&routes, work(Complex), &hot);
    assert_eq!(pick(&out), (Antigravity, HELIUM, High));
    assert_eq!(out.reason, "step_down_cross_family_failover");

    let routes = [(Claude, OPUS, High), (Antigravity, NEON, High)];
    assert_eq!(pick(&stepped(&routes, work(Complex), &hot)).0, Claude);

    let routes = [
        (Antigravity, HELIUM, High),
        (Codex, SOL, High),
        (Claude, OPUS, High),
    ];
    let hot_two = [(Antigravity, CrossFamilyFailover), (Codex, ModelDowngrade)];
    assert_eq!(pick(&stepped(&routes, work(Complex), &hot_two)).0, Claude);

    let pinned = Work {
        pinned: true,
        ..work(Standard)
    };
    assert_eq!(
        pick(&stepped(&routes, pinned, &hot_two)),
        (Antigravity, HELIUM, Medium)
    );
}

#[test]
fn step_down_model_downgrade_is_limited_to_unpinned_light_and_standard_work() {
    let routes = [(Claude, OPUS, High)];
    let hot = [(Claude, ModelDowngrade)];
    let cheap = light_model(Claude).unwrap();
    for tier in [Light, Standard] {
        let out = stepped(&routes, work(tier), &hot);
        assert_eq!(pick(&out), (Claude, cheap, Medium));
        assert_eq!(out.reason, "step_down_model_downgrade");
        assert_eq!(out.considered_providers[0].model.as_deref(), Some(cheap));
    }
    for kept in [
        work(Complex),
        Work {
            critical: true,
            ..work(Light)
        },
        Work {
            pinned: true,
            ..work(Light)
        },
        // Light Claude models are not approved for ML work.
        Work {
            ml: true,
            ..work(Light)
        },
    ] {
        assert_eq!(pick(&stepped(&routes, kept, &hot)).1, OPUS, "{kept:?}");
    }
}

#[test]
fn step_down_hard_hold_removes_the_provider_even_for_critical_or_pinned_work() {
    let strict = Work {
        critical: true,
        pinned: true,
        ..work(Complex)
    };
    let routes = [(Claude, OPUS, Xhigh), (Antigravity, NEON, High)];
    let out = stepped(&routes, strict, &[(Claude, HardHold)]);
    assert_eq!(pick(&out), (Antigravity, NEON, High));
    assert!(out.eligible_fallbacks.is_empty() && out.fallback.is_none());
    assert!(!out.considered_providers[0].eligible);
    assert_eq!(out.considered_providers[0].reason, "step_down_hold");

    let out = stepped(&routes[..1], strict, &[(Claude, HardHold)]);
    assert!(!out.allowed && out.provider.is_none() && out.model.is_none() && out.effort.is_none());
    assert_eq!(out.reason, "step_down_hold");
}

fn claude_status(pct: f64) -> Value {
    let now = Utc::now();
    json!({"provider_pacing_modes": {"claude": "normal"}, "meters": {"claude": {
        "ok": true, "stale": false, "as_of": now,
        "five_hour": {"pct": 5.0, "resets_at": now + chrono::Duration::hours(4)},
        "seven_day": {"pct": pct, "resets_at": now + chrono::Duration::hours(4)}
    }}})
}

#[test]
fn step_down_toggle_drives_the_refill_gate_through_hysteresis() {
    use fw_core::slot_refill::ProviderGateDecision::{Allow, Hold};
    let mut toggles = ToggleState::default();
    let gate = |toggles: &ToggleState, pct: f64| {
        let status = claude_status(pct);
        pacing_gate_with_toggles(&status, &status, Some(toggles), "claude")
    };
    assert_eq!((gate(&toggles, 86.0), gate(&toggles, 83.0)), (Hold, Allow));
    // The alias an operator toggled counts too.
    toggles
        .providers
        .entry("anthropic".into())
        .or_default()
        .step_down_enabled = true;
    assert_eq!(gate(&toggles, 83.0), Allow);
    assert_eq!((gate(&toggles, 86.0), gate(&toggles, 83.0)), (Hold, Hold));
    assert_eq!(gate(&toggles, 82.0), Allow);
    // Turning the toggle off clears the held band.
    assert_eq!(gate(&toggles, 86.0), Hold);
    toggles.providers.clear();
    assert_eq!(gate(&toggles, 83.0), Allow);
}

#[test]
fn step_down_toggle_changes_live_dispatch_evaluate_answers() {
    use crate::{
        http::{BearerToken, Snapshot},
        toggles::ToggleStore,
    };
    let dir = crate::storage::tests::TempDir::new("fw-step-down-http");
    let store = ToggleStore::new(dir.path());
    let token = "0123456789abcdef0123456789abcdef";
    let bearer = BearerToken::new(token).unwrap();
    let evaluate = |pct: f64| {
        let status = claude_status(pct);
        let body = r#"{"task_kind":"implementation","risk_level":"low","prompt":"rename a field"}"#;
        let request = format!(
            "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let snap = Snapshot {
            status: &status,
            providers: &Value::Null,
        };
        let response = crate::http::route_with_toggles(
            request.as_bytes(),
            &snap,
            Some(&store),
            Some(&bearer),
            Utc::now(),
        );
        let answer: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(response.status, 200, "{answer}");
        answer["considered_providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["provider"] == "claude")
            .unwrap()
            .clone()
    };
    evaluate(86.0);
    assert_eq!(evaluate(83.0)["eligible"], true, "off by default");
    let patch = json!({"providers": {"claude": {"step_down_enabled": true}}});
    store
        .apply_patch(&serde_json::from_value(patch).unwrap(), 1)
        .unwrap();
    let cheap = light_model(Claude).unwrap();
    let before = evaluate(20.0);
    assert_ne!(before["model"], cheap);
    evaluate(86.0);
    let held = evaluate(83.0);
    assert_eq!(
        (&held["eligible"], &held["reason"]),
        (&json!(false), &json!("step_down_hold"))
    );
    evaluate(50.0);
    assert_eq!(evaluate(83.0)["model"], cheap);
}

/// One process lifetime: a fresh slot that reads the ladder from `path`.
struct Process(store::Slot, std::path::PathBuf);

impl Process {
    fn start(path: &std::path::Path) -> Self {
        Self(store::Slot::default(), path.to_owned())
    }

    fn observe(&mut self, pct: f64, at_ms: i64) -> Band {
        let now = DateTime::from_timestamp_millis(at_ms).unwrap();
        self.0
            .update(Some(self.1.clone()), now, |ladder| used(ladder, pct))
    }
}

#[test]
fn step_down_band_survives_a_restart_until_its_release_point() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-restart");
    let path = dir.path().join(store::FILE_NAME);
    let saved = || -> Value { serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap() };

    let mut first = Process::start(&path);
    assert_eq!(first.observe(50.0, 500), Normal);
    assert!(!path.exists(), "nothing to save at Normal");
    assert_eq!(first.observe(70.0, 1_000), EffortDrop);
    assert_eq!(first.observe(82.0, 2_000), ModelDowngrade);
    let expected = json!({"version": 1, "providers": {"claude": {
        "used": "model_downgrade", "gap": "normal",
        "entered_at_ms": 2_000, "last_transition_ms": 2_000
    }}});
    assert_eq!(saved(), expected);

    // Without the file, 80% would enter only the cross-family band.
    assert_eq!(used(&mut Ladder::default(), 80.0), CrossFamilyFailover);
    let mut second = Process::start(&path);
    assert_eq!(second.observe(80.0, 3_000), ModelDowngrade);
    assert_eq!(saved(), expected, "a steady band keeps its times");
    assert_eq!(second.observe(79.0, 4_000), CrossFamilyFailover);
    assert_eq!(saved()["providers"]["claude"]["entered_at_ms"], 4_000);

    let mut third = Process::start(&path);
    assert_eq!(third.observe(20.0, 5_000), Normal);
    assert_eq!(
        saved()["providers"]["claude"],
        json!({
            "used": "normal", "gap": "normal", "entered_at_ms": 5_000, "last_transition_ms": 5_000
        })
    );
    assert_eq!(Process::start(&path).observe(76.0, 6_000), EffortDrop);
}

#[test]
fn step_down_forgets_a_disabled_provider_across_a_restart() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-forget");
    let path = dir.path().join(store::FILE_NAME);
    let mut first = Process::start(&path);
    assert_eq!(first.observe(86.0, 1), HardHold);
    first
        .0
        .update(Some(path.clone()), Utc::now(), |ladder| ladder.forget(Claude));
    assert_eq!(Process::start(&path).observe(83.0, 2), ModelDowngrade);
}

#[test]
fn step_down_ignores_an_unusable_saved_ladder_and_replaces_it() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-corrupt");
    let path = dir.path().join(store::FILE_NAME);
    let bands = r#"{"used":"hard_hold","gap":"normal","entered_at_ms":1,"last_transition_ms":1}"#;
    let file = |version: u32, name: &str, bands: &str| {
        format!(r#"{{"version":{version},"providers":{{"{name}":{bands}}}}}"#)
    };
    // The valid form of the same file does hold, so the cases below fail for their own reason.
    std::fs::write(&path, file(1, "claude", bands)).unwrap();
    assert_eq!(Process::start(&path).observe(83.0, 1), HardHold);
    for bad in [
        String::new(),
        "{\"version\":1,".into(),
        file(2, "claude", bands),
        file(1, "claude", &bands.replace("hard_hold", "sideways")),
        file(1, "someone-else", bands),
        file(1, "claude", bands) + &" ".repeat(store::MAX_FILE_BYTES),
    ] {
        std::fs::write(&path, &bad).unwrap();
        let mut process = Process::start(&path);
        assert_eq!(process.observe(83.0, 1), ModelDowngrade, "{bad:.60}");
        assert_eq!(Process::start(&path).observe(80.0, 2), ModelDowngrade);
    }
}

#[test]
fn step_down_keeps_bands_in_memory_when_the_save_fails() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-unwritable");
    // A directory at the file's path can be neither read nor replaced.
    let path = dir.path().join(store::FILE_NAME);
    std::fs::create_dir(&path).unwrap();
    let mut process = Process::start(&path);
    assert_eq!(process.observe(82.0, 1), ModelDowngrade);
    assert_eq!(process.observe(80.0, 2), ModelDowngrade);
}

#[test]
fn step_down_daemons_sharing_a_state_directory_keep_each_others_bands() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-shared");
    let path = dir.path().join(store::FILE_NAME);
    let codex = |process: &mut Process, pct: f64, at_ms| {
        let now = DateTime::from_timestamp_millis(at_ms).unwrap();
        process.0.update(Some(path.clone()), now, |ladder| {
            ladder.observe(Codex, pct, None)
        })
    };
    // Both read the directory before either has anything to save.
    let (mut prod, mut staging) = (Process::start(&path), Process::start(&path));
    assert_eq!(prod.observe(50.0, 1), Normal);
    assert_eq!(codex(&mut staging, 50.0, 1), Normal);

    assert_eq!(prod.observe(86.0, 2), HardHold);
    assert_eq!(codex(&mut staging, 86.0, 3), HardHold);
    let mut restarted = Process::start(&path);
    assert_eq!(restarted.observe(83.0, 4), HardHold);
    assert_eq!(codex(&mut restarted, 83.0, 4), HardHold);
    // Each running daemon follows the other's hold, and its release.
    assert_eq!(staging.observe(83.0, 5), HardHold);
    assert_eq!(codex(&mut prod, 83.0, 5), HardHold);
    assert_eq!(staging.observe(20.0, 6), Normal);
    assert_eq!(prod.observe(83.0, 7), ModelDowngrade);
    assert_eq!(codex(&mut Process::start(&path), 83.0, 8), HardHold);
}

#[test]
fn step_down_daemons_saving_at_once_lose_no_provider() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-race");
    let path = dir.path().join(store::FILE_NAME);
    let start = std::sync::Barrier::new(ProviderKind::ALL.len());
    std::thread::scope(|scope| {
        for provider in ProviderKind::ALL {
            let (path, start) = (&path, &start);
            scope.spawn(move || {
                let mut slot = store::Slot::default();
                start.wait();
                for pct in [71.0, 50.0, 86.0] {
                    slot.update(Some(path.clone()), Utc::now(), |ladder| {
                        ladder.observe(provider, pct, None)
                    });
                }
            });
        }
    });
    let mut slot = store::Slot::default();
    for provider in ProviderKind::ALL {
        let band = slot.update(Some(path.clone()), Utc::now(), |ladder| {
            ladder.observe(provider, 83.0, None)
        });
        assert_eq!(band, HardHold, "{provider:?}");
    }
}

#[test]
fn step_down_warns_about_and_keeps_an_unknown_saved_provider() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-unknown");
    let path = dir.path().join(store::FILE_NAME);
    let theirs = json!({
        "used": "hard_hold", "gap": "normal", "entered_at_ms": 1, "last_transition_ms": 1
    });
    let file = json!({"version": 1, "providers": {"someone-else": theirs}});
    std::fs::write(&path, file.to_string()).unwrap();
    let mut process = Process::start(&path);
    assert_eq!(process.observe(71.0, 2), EffortDrop);
    let warning = process.0.warned().unwrap();
    assert!(warning.contains("someone-else"), "{warning}");
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["providers"]["someone-else"], theirs);
    assert_eq!(saved["providers"]["claude"]["used"], "effort_drop");
}

#[test]
fn step_down_transient_read_failure_preserves_peer_band_until_reload() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-read");
    let path = dir.path().join(store::FILE_NAME);
    let mut local = Process::start(&path);
    let mut peer = Process::start(&path);
    assert_eq!(local.observe(70.0, 1), EffortDrop);
    let codex = |process: &mut Process, pct, ms| {
        process.0.update(
            Some(path.clone()),
            DateTime::from_timestamp_millis(ms).unwrap(),
            |ladder| ladder.observe(Codex, pct, None),
        )
    };
    assert_eq!(codex(&mut peer, 86.0, 2), HardHold);
    let before = std::fs::read(&path).unwrap();
    local.0.fail_read = true;
    assert_eq!(local.observe(82.0, 3), ModelDowngrade);
    assert_eq!(local.observe(86.0, 4), HardHold);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    local.0.fail_read = false;
    assert_eq!(local.observe(83.0, 5), HardHold);
    assert_eq!(peer.observe(83.0, 6), HardHold);
    assert_eq!(codex(&mut peer, 83.0, 7), HardHold);
}

#[test]
fn step_down_failed_first_read_cannot_replace_a_peer_hold() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-first-read");
    let path = dir.path().join(store::FILE_NAME);
    let mut peer = Process::start(&path);
    assert_eq!(peer.observe(86.0, 1), HardHold);
    let saved = std::fs::read(&path).unwrap();
    let mut local = Process::start(&path);
    // Bind before injecting the error so path initialization cannot reset the hook.
    local.0.path = Some(path.clone());
    local.0.fail_read = true;
    assert_eq!(local.observe(83.0, 2), ModelDowngrade);
    local.0.fail_read = false;
    assert_eq!(local.observe(83.0, 3), HardHold);
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(peer.observe(83.0, 4), HardHold);
}

#[test]
fn step_down_rebuild_keeps_steady_holds_across_peer_writes() {
    for malformed in [false, true] {
        let dir = crate::storage::tests::TempDir::new("fw-step-down-rebuild");
        let path = dir.path().join(store::FILE_NAME);
        let mut local = Process::start(&path);
        assert_eq!(local.observe(86.0, 1), HardHold);
        if malformed {
            std::fs::write(&path, "{").unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        assert_eq!(local.observe(83.0, 2), HardHold);
        let mut peer = Process::start(&path);
        peer.0.update(Some(path.clone()), Utc::now(), |ladder| {
            ladder.observe(Codex, 86.0, None)
        });
        assert_eq!(local.observe(83.0, 4), HardHold);
        assert_eq!(peer.observe(83.0, 5), HardHold);
    }
}

#[test]
fn step_down_newer_release_beats_an_unsaved_hold() {
    let dir = crate::storage::tests::TempDir::new("fw-step-down-release");
    let path = dir.path().join(store::FILE_NAME);
    let mut local = Process::start(&path);
    let mut peer = Process::start(&path);
    assert_eq!(local.observe(70.0, 1), EffortDrop);
    local.0.fail_read = true;
    assert_eq!(local.observe(86.0, 2), HardHold);
    assert_eq!(peer.observe(86.0, 3), HardHold);
    assert_eq!(peer.observe(20.0, 4), Normal);
    local.0.fail_read = false;
    assert_eq!(local.observe(83.0, 5), ModelDowngrade);
    assert_eq!(peer.observe(83.0, 6), ModelDowngrade);
}

#[path = "step_down_disabled_tests.rs"]
mod disabled;
