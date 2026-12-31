use super::policy::intersect_providers;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn auto_category_predictions_cannot_expand_provider_access() {
    let base = ["codex".into(), "local".into()];
    let selected = ["cloud".into(), "qwen4".into(), "colab".into()];
    assert_eq!(intersect_providers(&base, &selected), ["qwen4", "codex"]);
    assert_eq!(intersect_providers(&selected, &base), ["codex", "qwen4"]);
    assert!(intersect_providers(&base, &["claude".into()]).is_empty());
    assert!(!intersect_providers(&["gemini".into()], &["antigravity".into()]).is_empty());
}

struct MockProbe {
    healthy_urls: Vec<String>,
    calls: AtomicUsize,
}

impl MockProbe {
    fn new(healthy_urls: Vec<&str>) -> Self {
        Self {
            healthy_urls: healthy_urls.into_iter().map(str::to_owned).collect(),
            calls: AtomicUsize::new(0),
        }
    }
}

impl LoopbackHealthProbe for MockProbe {
    fn is_healthy(&self, base_url: &str, _timeout: Duration) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.healthy_urls.iter().any(|u| u == base_url)
    }
}

struct MockColab(bool);
impl ColabAvailabilityChecker for MockColab {
    fn is_colab_available(&self) -> bool {
        self.0
    }
}

struct MockCloud(Result<(String, Option<String>), &'static str>);
impl CloudAutoSelector for MockCloud {
    fn select_cloud(&self) -> Result<(String, Option<String>), &'static str> {
        self.0.clone()
    }
}

fn sample_endpoints() -> Vec<AutoRouteEndpoint> {
    vec![
        AutoRouteEndpoint {
            provider: "qwen4".into(),
            base_url: "http://127.0.0.1:8096".into(),
            model: "qwen4-35b".into(),
        },
        AutoRouteEndpoint {
            provider: "bonsai".into(),
            base_url: "http://127.0.0.1:8089".into(),
            model: "bonsai-27b".into(),
        },
        AutoRouteEndpoint {
            provider: "colab".into(),
            base_url: "http://127.0.0.1:8099".into(),
            model: "qwen4-colab".into(),
        },
    ]
}

#[test]
fn auto_delegate_reservations_are_atomic_across_endpoints() {
    let tracker = Arc::new(LocalConcurrencyTracker::new(2));
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let workers = ["a", "b"].map(|endpoint| {
        let tracker = tracker.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            tracker.reserve_local_delegate(endpoint, 1)
        })
    });
    let permits = workers.map(|worker| worker.join().unwrap());
    assert_eq!(permits.iter().flatten().count(), 1);
    assert_eq!(tracker.local_in_flight_total(), 1);
    drop(permits);
    assert!(tracker.reserve_local_delegate("c", 1).is_some());
}

#[test]
fn auto_prefers_healthy_local_when_idle() {
    let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
        "http://127.0.0.1:8096",
        "http://127.0.0.1:8089",
        "http://127.0.0.1:8099",
    ])));
    let concurrency = Arc::new(LocalConcurrencyTracker::default());
    let target = resolve_auto_route_with_policy(
        &sample_endpoints(),
        &probe,
        &concurrency,
        &MockColab(true),
        &MockCloud(Ok(("gemini".into(), None))),
        &AutoRoutePolicy::default(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        target,
        AutoRouteTarget::Local {
            provider: "qwen4".into(),
            base_url: "http://127.0.0.1:8096".into(),
            model: "qwen4-35b".into(),
        }
    );
}

#[test]
fn auto_overflows_to_colab_when_local_saturated_or_offline() {
    let endpoints = sample_endpoints();
    let concurrency = Arc::new(LocalConcurrencyTracker::default());
    let _p1 = concurrency.try_acquire("http://127.0.0.1:8096").unwrap();
    let _p2 = concurrency.try_acquire("http://127.0.0.1:8089").unwrap();
    assert!(concurrency.try_acquire("http://127.0.0.1:8096").is_none());

    let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
        "http://127.0.0.1:8096",
        "http://127.0.0.1:8089",
        "http://127.0.0.1:8099",
    ])));
    let target = resolve_auto_route_with_policy(
        &endpoints,
        &probe,
        &concurrency,
        &MockColab(true),
        &MockCloud(Ok(("gemini".into(), None))),
        &AutoRoutePolicy::default(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        target,
        AutoRouteTarget::Colab {
            base_url: "http://127.0.0.1:8099".into(),
            model: "qwen4-colab".into(),
        }
    );

    // Also overflows to Colab when local endpoints are offline.
    let offline_probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(
        vec!["http://127.0.0.1:8099"],
    )));
    let idle = Arc::new(LocalConcurrencyTracker::default());
    let target2 = resolve_auto_route_with_policy(
        &endpoints,
        &offline_probe,
        &idle,
        &MockColab(true),
        &MockCloud(Ok(("gemini".into(), None))),
        &AutoRoutePolicy::default(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        target2,
        AutoRouteTarget::Colab {
            base_url: "http://127.0.0.1:8099".into(),
            model: "qwen4-colab".into(),
        }
    );
}

#[test]
fn auto_falls_back_to_cloud_when_local_and_colab_unavailable() {
    let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![])));
    let concurrency = Arc::new(LocalConcurrencyTracker::default());
    let target = resolve_auto_route_with_policy(
        &sample_endpoints(),
        &probe,
        &concurrency,
        &MockColab(false),
        &MockCloud(Ok(("gemini".into(), Some("gemini-4-neon".into())))),
        &AutoRoutePolicy::default(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        target,
        AutoRouteTarget::Cloud {
            provider: "gemini".into(),
            model: Some("gemini-4-neon".into()),
        }
    );
}

#[test]
fn probe_cache_respects_ttl() {
    let mock = Arc::new(MockProbe::new(vec!["http://127.0.0.1:8096"]));
    let probe = CachedLoopbackHealthProbe::with_defaults(Arc::clone(&mock) as Arc<dyn LoopbackHealthProbe>);
    let t0 = Instant::now();
    assert!(probe.is_healthy_at("http://127.0.0.1:8096", t0));
    let after_first = Instant::now();
    assert!(probe.is_healthy_at("http://127.0.0.1:8096", t0 + Duration::from_secs(5)));
    assert_eq!(mock.calls.load(Ordering::SeqCst), 1);

    assert!(probe.is_healthy_at(
        "http://127.0.0.1:8096",
        after_first + Duration::from_secs(LOCAL_PROBE_TTL_SECS)
    ));
    assert_eq!(mock.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn probe_cache_single_flight_deduplicates_misses_and_records_completion_timestamp() {
    struct SlowProbe {
        calls: AtomicUsize,
        delay: Duration,
        panic_once: std::sync::atomic::AtomicBool,
    }
    impl LoopbackHealthProbe for SlowProbe {
        fn is_healthy(&self, _base_url: &str, _timeout: Duration) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.panic_once.swap(false, Ordering::SeqCst) {
                panic!("simulated probe panic");
            }
            std::thread::sleep(self.delay);
            true
        }
    }

    // 1. Concurrent misses coalesce into one probe call, and TTL runs from completion time.
    let slow = Arc::new(SlowProbe {
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(60),
        panic_once: std::sync::atomic::AtomicBool::new(false),
    });
    let probe = Arc::new(CachedLoopbackHealthProbe::new(
        Arc::clone(&slow) as Arc<dyn LoopbackHealthProbe>,
        Duration::from_millis(LOCAL_PROBE_TIMEOUT_MS),
        Duration::from_millis(120),
    ));
    let t0 = Instant::now();
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let probe = Arc::clone(&probe);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                probe.is_healthy_at("http://127.0.0.1:8096", t0)
            })
        })
        .collect();
    for handle in handles {
        assert!(handle.join().unwrap());
    }
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);

    // At t0 + 130ms (> TTL from pre-probe t0, but only ~70ms < 120ms from completion),
    // the entry MUST still be fresh because completion timestamp was recorded.
    assert!(probe.is_healthy_at("http://127.0.0.1:8096", t0 + Duration::from_millis(130)));
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);

    // After TTL from completion, the entry expires and probes again.
    let after = Instant::now();
    assert!(probe.is_healthy_at("http://127.0.0.1:8096", after + Duration::from_millis(150)));
    assert_eq!(slow.calls.load(Ordering::SeqCst), 2);

    // 2. A panicking probe must clear in_flight and wake waiters so subsequent probes succeed.
    let panicker = Arc::new(SlowProbe {
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(5),
        panic_once: std::sync::atomic::AtomicBool::new(true),
    });
    let probe2 = CachedLoopbackHealthProbe::with_defaults(
        Arc::clone(&panicker) as Arc<dyn LoopbackHealthProbe>,
    );
    let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        probe2.is_healthy("http://127.0.0.1:8089")
    }));
    assert!(panic_res.is_err());
    assert!(probe2.is_healthy("http://127.0.0.1:8089"));
    assert_eq!(panicker.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn panicking_probe_does_not_cause_waiter_to_accept_expired_cached_result() {
    use std::sync::mpsc;

    struct StagedProbe {
        calls: AtomicUsize,
        panic_started: Mutex<Option<mpsc::Sender<()>>>,
        panic_release: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl LoopbackHealthProbe for StagedProbe {
        fn is_healthy(&self, _base_url: &str, _timeout: Duration) -> bool {
            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => true,
                1 => {
                    if let Some(tx) = self.panic_started.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = self.panic_release.lock().unwrap().take() {
                        let _ = rx.recv_timeout(Duration::from_secs(3));
                    }
                    panic!("simulated refresh probe panic");
                }
                _ => false,
            }
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let staged = Arc::new(StagedProbe {
        calls: AtomicUsize::new(0),
        panic_started: Mutex::new(Some(started_tx)),
        panic_release: Mutex::new(Some(release_rx)),
    });
    let ttl = Duration::from_millis(50);
    let probe = Arc::new(CachedLoopbackHealthProbe::new(
        Arc::clone(&staged) as Arc<dyn LoopbackHealthProbe>,
        Duration::from_millis(LOCAL_PROBE_TIMEOUT_MS),
        ttl,
    ));

    // Populate initial cached result `true` at t0.
    let t0 = Instant::now();
    assert!(probe.is_healthy_at("http://127.0.0.1:8096", t0));
    assert_eq!(staged.calls.load(Ordering::SeqCst), 1);

    // At t1 (past TTL), Thread 1 starts a refresh probe that will panic.
    let t1 = Instant::now() + ttl + Duration::from_millis(10);
    let probe_panicker = Arc::clone(&probe);
    let panicker_handle = std::thread::spawn(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            probe_panicker.is_healthy_at("http://127.0.0.1:8096", t1)
        }))
    });
    started_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("panicking probe should start");

    // Thread 2 arrives while Thread 1 is in flight and waits on the condvar.
    let probe_waiter = Arc::clone(&probe);
    let waiter_handle =
        std::thread::spawn(move || probe_waiter.is_healthy_at("http://127.0.0.1:8096", t1));

    // Give Thread 2 a brief moment to enter `cv.wait`, then release Thread 1 to panic.
    std::thread::sleep(Duration::from_millis(25));
    release_tx.send(()).unwrap();

    assert!(panicker_handle.join().unwrap().is_err());
    // Waiter MUST NOT accept the expired `true`; it must run a fresh probe and observe `false`.
    assert!(!waiter_handle.join().unwrap());
    assert_eq!(staged.calls.load(Ordering::SeqCst), 3);
}

#[test]
fn resolve_auto_route_with_policy_enforces_risk_tiers_concurrency_and_capability() {
    let endpoints = sample_endpoints();
    let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
        "http://127.0.0.1:8096",
        "http://127.0.0.1:8089",
        "http://127.0.0.1:8099",
    ])));
    let cloud = MockCloud(Ok(("claude".into(), Some("claude-opus-5-5".into()))));

    // 1. High-risk prompt escalates directly to Cloud even when local & Colab are healthy.
    let high_risk = AutoRoutePolicy::from_policy_and_prompt(
        &AutoPolicy::default(),
        "Rotate production api_key in .env",
        &[],
        None,
    );
    assert!(high_risk.is_high_risk);
    assert!(high_risk.requires_action_confirmation);
    let t_high = resolve_auto_route_with_policy(
        &endpoints,
        &probe,
        &LocalConcurrencyTracker::default(),
        &MockColab(true),
        &cloud,
        &high_risk,
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        t_high,
        AutoRouteTarget::Cloud {
            provider: "claude".into(),
            model: Some("claude-opus-5-5".into()),
        }
    );

    // 2. Category allowed_tiers skips disallowed local tier (research_analysis -> ["colab", "cloud"]).
    let research = AutoRoutePolicy::from_policy_and_prompt(
        &AutoPolicy::default(),
        "Analyze and compare distributed tracing architectures",
        &[],
        None,
    );
    assert!(!research.is_high_risk);
    assert!(!research.allows_tier(AutoRouteTier::Local));
    assert!(research.allows_tier(AutoRouteTier::Colab));
    let t_research = resolve_auto_route_with_policy(
        &endpoints,
        &probe,
        &LocalConcurrencyTracker::default(),
        &MockColab(true),
        &cloud,
        &research,
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        t_research,
        AutoRouteTarget::Colab {
            base_url: "http://127.0.0.1:8099".into(),
            model: "qwen4-colab".into(),
        }
    );

    // 3. Configurable max_concurrent_local_requests = 2 allows 2 local permits and overflows 3rd.
    let tracker = Arc::new(LocalConcurrencyTracker::default());
    let p1 = tracker
        .try_acquire_with_limit("http://127.0.0.1:8096", 2)
        .expect("1st permit");
    let p2 = tracker
        .try_acquire_with_limit("http://127.0.0.1:8096", 2)
        .expect("2nd permit");
    assert!(
        tracker
            .try_acquire_with_limit("http://127.0.0.1:8096", 2)
            .is_none(),
        "3rd permit must be rejected at limit 2"
    );
    drop(p2);

    let mut policy_cfg = AutoPolicy::default();
    policy_cfg.resource_guards.max_concurrent_local_requests = 2;
    let conc_policy = AutoRoutePolicy::from_policy_and_prompt(
        &policy_cfg,
        "Implement helper function",
        &[],
        None,
    );
    // With 1 permit held and limit=2, qwen4 is still available.
    let t_under_cap = resolve_auto_route_with_policy(
        &endpoints,
        &probe,
        &tracker,
        &MockColab(true),
        &cloud,
        &conc_policy,
        Instant::now(),
    )
    .unwrap();
    assert!(matches!(t_under_cap, AutoRouteTarget::Local { ref provider, .. } if provider == "qwen4"));

    // Hold 2nd permit -> qwen4 is saturated at 2, falls through to bonsai.
    let _p2b = tracker
        .try_acquire_with_limit("http://127.0.0.1:8096", 2)
        .expect("re-acquire 2nd permit");
    let t_at_cap = resolve_auto_route_with_policy(
        &endpoints,
        &probe,
        &tracker,
        &MockColab(true),
        &cloud,
        &conc_policy,
        Instant::now(),
    )
    .unwrap();
    assert!(matches!(t_at_cap, AutoRouteTarget::Local { ref provider, .. } if provider == "bonsai"));
    drop(p1);

    // 4. Capability-aware filtering skips < MIN_AUTO_CAPABILITY_SCORE and prefers higher score.
    let mut cap_policy = AutoRoutePolicy::from_policy_and_prompt(
        &AutoPolicy::default(),
        "Implement parser module",
        &[],
        None,
    );
    cap_policy
        .capability_scores
        .insert(("qwen4".into(), "qwen4-35b".into()), 0.25);
    cap_policy
        .capability_scores
        .insert(("bonsai".into(), "bonsai-27b".into()), 0.82);
    let t_cap = resolve_auto_route_with_policy(
        &endpoints,
        &probe,
        &LocalConcurrencyTracker::default(),
        &MockColab(true),
        &cloud,
        &cap_policy,
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        t_cap,
        AutoRouteTarget::Local {
            provider: "bonsai".into(),
            base_url: "http://127.0.0.1:8089".into(),
            model: "bonsai-27b".into(),
        }
    );

    // Higher-scoring candidate within a tier wins even if listed second.
    cap_policy
        .capability_scores
        .insert(("qwen4".into(), "qwen4-35b".into()), 0.45);
    let t_pref = resolve_auto_route_with_policy(
        &endpoints,
        &probe,
        &LocalConcurrencyTracker::default(),
        &MockColab(true),
        &cloud,
        &cap_policy,
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        t_pref,
        AutoRouteTarget::Local {
            provider: "bonsai".into(),
            base_url: "http://127.0.0.1:8089".into(),
            model: "bonsai-27b".into(),
        }
    );
}

#[test]
fn evaluate_auto_delegate_covers_off_smart_guards_and_full_fleet_roles() {
    let mut policy = AutoPolicy::default();
    let healthy = AutoDelegateResources {
        ram_pct: Some(55.0),
        disk_free_gb: Some(120.0),
        open_prs_in_repo: Some(2),
    };
    let normal_code = policy.classify_prompt("Implement helper struct", &[]);
    let normal_test = policy.classify_prompt("Run cargo test verification", &[]);
    let high_risk = policy.classify_prompt("Rotate signing_key in .env", &[]);
    let peers = vec![
        AutoDelegatePeer {
            peer_id: "self-node".into(),
            online: true,
            is_self: true,
        },
        AutoDelegatePeer {
            peer_id: "gate-runner".into(),
            online: true,
            is_self: false,
        },
        AutoDelegatePeer {
            peer_id: "worker-box".into(),
            online: true,
            is_self: false,
        },
        AutoDelegatePeer {
            peer_id: "offline-worker".into(),
            online: false,
            is_self: false,
        },
    ];

    // 1. Off mode
    policy.auto_delegate_mode = AutoDelegateMode::Off;
    let off = evaluate_auto_delegate(&policy, &healthy, &normal_code, &peers);
    assert!(!off.allow_delegate);
    assert_eq!(off.reason, "auto_delegate_off");

    // 2. Smart mode pass + all resource guard fail-closed cases
    policy.auto_delegate_mode = AutoDelegateMode::Smart;
    let smart_ok = evaluate_auto_delegate(&policy, &healthy, &normal_code, &peers);
    assert!(smart_ok.allow_delegate);
    assert!(smart_ok.target_local_host);
    assert!(smart_ok.eligible_peers.is_empty());

    let ram_high = AutoDelegateResources {
        ram_pct: Some(90.0),
        ..healthy
    };
    let d_ram = evaluate_auto_delegate(&policy, &ram_high, &normal_code, &peers);
    assert!(!d_ram.allow_delegate);
    assert_eq!(d_ram.reason, "ram_limit_exceeded");

    let disk_low = AutoDelegateResources {
        disk_free_gb: Some(10.0),
        ..healthy
    };
    let d_disk = evaluate_auto_delegate(&policy, &disk_low, &normal_code, &peers);
    assert!(!d_disk.allow_delegate);
    assert_eq!(d_disk.reason, "disk_space_low");

    let pr_cap = AutoDelegateResources {
        open_prs_in_repo: Some(30),
        ..healthy
    };
    let d_pr = evaluate_auto_delegate(&policy, &pr_cap, &normal_code, &peers);
    assert!(!d_pr.allow_delegate);
    assert_eq!(d_pr.reason, "open_prs_limit_reached");
    assert!(evaluate_delegate_resources(&policy, &pr_cap, &normal_code, &peers, true).allow_delegate);
    assert!(!evaluate_delegate_resources(&policy, &ram_high, &normal_code, &peers, true).allow_delegate);

    for unknown_ram in [None, Some(f64::NAN), Some(f64::INFINITY)] {
        let res = AutoDelegateResources {
            ram_pct: unknown_ram,
            ..healthy
        };
        let d = evaluate_auto_delegate(&policy, &res, &normal_code, &peers);
        assert!(!d.allow_delegate);
        assert_eq!(d.reason, "ram_telemetry_unavailable");
    }
    for unknown_disk in [None, Some(f64::NAN), Some(-1.0)] {
        let res = AutoDelegateResources {
            disk_free_gb: unknown_disk,
            ..healthy
        };
        let d = evaluate_auto_delegate(&policy, &res, &normal_code, &peers);
        assert!(!d.allow_delegate);
        assert_eq!(d.reason, "disk_telemetry_unavailable");
    }
    let unknown_prs = AutoDelegateResources {
        open_prs_in_repo: None,
        ..healthy
    };
    let d_uprs = evaluate_auto_delegate(&policy, &unknown_prs, &normal_code, &peers);
    assert!(!d_uprs.allow_delegate);
    assert_eq!(d_uprs.reason, "open_prs_unavailable");

    // 3. FullFleet mode peer filtering (TestGateOnly default vs FullWorker)
    policy.auto_delegate_mode = AutoDelegateMode::FullFleet;
    policy
        .peer_roles
        .insert("gate-runner".into(), PeerRole::TestGateOnly);
    policy
        .peer_roles
        .insert("worker-box".into(), PeerRole::FullWorker);
    policy
        .peer_roles
        .insert("offline-worker".into(), PeerRole::FullWorker);

    let fleet_code = evaluate_auto_delegate(&policy, &healthy, &normal_code, &peers);
    assert!(fleet_code.allow_delegate);
    assert!(fleet_code.target_local_host);
    assert_eq!(fleet_code.eligible_peers, vec!["worker-box".to_owned()]);

    let fleet_test = evaluate_auto_delegate(&policy, &healthy, &normal_test, &peers);
    assert!(fleet_test.allow_delegate);
    assert_eq!(
        fleet_test.eligible_peers,
        vec!["gate-runner".to_owned(), "worker-box".to_owned()]
    );

    // Non-verification custom categories containing substrings like "gate" or "test"
    // must NOT route to TestGateOnly peers.
    for non_verif_cat in ["delegate_review", "investigate", "latest_news"] {
        let custom_non_verif = ClassifyPromptResponse {
            suggested_category: non_verif_cat.into(),
            ..normal_code.clone()
        };
        let fleet_custom =
            evaluate_auto_delegate(&policy, &healthy, &custom_non_verif, &peers);
        assert!(fleet_custom.allow_delegate);
        assert_eq!(fleet_custom.eligible_peers, vec!["worker-box".to_owned()]);
    }

    // 4. High-risk workloads never delegate without confirmation
    let fleet_high = evaluate_auto_delegate(&policy, &healthy, &high_risk, &peers);
    assert!(!fleet_high.allow_delegate);
    assert!(!fleet_high.target_local_host);
    assert!(fleet_high.eligible_peers.is_empty());
    assert!(fleet_high.requires_action_confirmation);
    assert_eq!(fleet_high.reason, "high_risk_requires_confirmation");
}

#[test]
fn colab_single_slot_enforcement_auto_skip_and_raii_panic_release() {
    assert_eq!(MAX_CONCURRENT_LOCAL_REQUESTS, 1);
    assert_eq!(MAX_CONCURRENT_COLAB_REQUESTS, 1);

    let tracker = Arc::new(LocalConcurrencyTracker::default());
    assert_eq!(
        tracker.snapshot(),
        ProviderSlotSnapshot {
            local_in_flight: 0,
            colab_in_flight: 0,
            max_concurrent: 1,
            max_concurrent_local: 1,
            max_concurrent_colab: 1,
        }
    );

    let colab_permit = tracker.try_acquire_colab().expect("first colab slot");
    assert!(tracker.try_acquire_colab().is_none(), "2nd colab slot must fail fast");
    assert!(!tracker.is_colab_available());
    assert_eq!(tracker.colab_in_flight_count(), 1);
    assert_eq!(tracker.snapshot().colab_in_flight, 1);

    // When local is saturated AND Colab slot is occupied, Auto skips Colab and routes to Cloud.
    let p_qwen = tracker.try_acquire("http://127.0.0.1:8096").unwrap();
    let p_bonsai = tracker.try_acquire("http://127.0.0.1:8089").unwrap();
    assert_eq!(tracker.snapshot().local_in_flight, 2);

    let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
        "http://127.0.0.1:8096",
        "http://127.0.0.1:8089",
        "http://127.0.0.1:8099",
    ])));
    let target = resolve_auto_route_with_policy(
        &sample_endpoints(),
        &probe,
        &tracker,
        &MockColab(true),
        &MockCloud(Ok(("gemini".into(), Some("gemini-2.5-pro".into())))),
        &AutoRoutePolicy::default(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        target,
        AutoRouteTarget::Cloud {
            provider: "gemini".into(),
            model: Some("gemini-2.5-pro".into()),
        }
    );

    drop((p_qwen, p_bonsai, colab_permit));
    assert_eq!(tracker.snapshot().local_in_flight, 0);
    assert_eq!(tracker.snapshot().colab_in_flight, 0);
    assert!(tracker.is_colab_available());

    // Verify RAII release even on panic unwind.
    let tracker_for_panic = Arc::clone(&tracker);
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _local = tracker_for_panic
            .try_acquire("http://127.0.0.1:8096")
            .unwrap();
        let _colab = tracker_for_panic.try_acquire_colab().unwrap();
        assert_eq!(tracker_for_panic.snapshot().local_in_flight, 1);
        assert_eq!(tracker_for_panic.snapshot().colab_in_flight, 1);
        panic!("simulated worker panic");
    }));
    assert!(unwind.is_err());
    assert_eq!(tracker.snapshot().local_in_flight, 0);
    assert_eq!(tracker.snapshot().colab_in_flight, 0);
    assert!(tracker.try_acquire("http://127.0.0.1:8096").is_some());
    assert!(tracker.try_acquire_colab().is_some());
}

#[test]
fn sync_ml_isolation_fails_closed_when_toggle_state_unavailable() {
    let mut policy = AutoRoutePolicy::default();
    assert!(policy.claude_ml_context_isolation);

    let mut disabled = crate::toggles::ToggleState::default();
    disabled.safety_guardrails.claude_ml_context_isolation = false;
    policy.sync_ml_isolation(Some(&disabled));
    assert!(!policy.claude_ml_context_isolation);

    // Unavailable / unreadable toggles (None) must fail closed back to true.
    policy.sync_ml_isolation(None);
    assert!(policy.claude_ml_context_isolation);

    policy.sync_ml_isolation(Some(&disabled));
    assert!(!policy.claude_ml_context_isolation);
    let enabled = crate::toggles::ToggleState::default();
    policy.sync_ml_isolation(Some(&enabled));
    assert!(policy.claude_ml_context_isolation);
}
