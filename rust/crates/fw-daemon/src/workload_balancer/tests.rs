use super::*;

impl WorkloadBalancer {
    pub(crate) fn with_locked_peer_cache(&self, run: impl FnOnce() -> bool) -> bool {
        let _cache = self.peers.lock().unwrap();
        run()
    }

    pub(crate) fn recent_for_test(&self) -> std::sync::MutexGuard<'_, VecDeque<(Instant, String)>> {
        self.recent.lock().unwrap()
    }

    pub(crate) fn simulated_completion(&self, id: &str, parent: &str) {
        self.simulated_link();
        let mut cache = self.peers.lock().unwrap();
        let node = "linked.example.org";
        let owner = cache.links[node].session.as_ref().unwrap().raw_token();
        let remote = linked::remote_parent(owner, id, parent);
        let report = cache.reports.get_mut(node).unwrap();
        report.results = false;
        let agent = &mut report.agents[0];
        agent.id = id.into();
        agent.parent_thread_id = remote;
        agent.state = crate::threads::DelegateState::Completed;
    }
}

fn node(id: &str) -> NodeCapacitySample {
    NodeCapacitySample {
        node_id: id.into(),
        reachable: true,
        ram_pct: Some(20.0),
        cpu_pct: Some(20.0),
        active_heavy_jobs: 0,
        capabilities: vec!["provider:codex".into()],
        weight: 1.0,
        recent_dispatches: 0,
    }
}

#[test]
fn spreads_consecutive_dispatches_across_equal_nodes() {
    let policy = BalancePolicy::default();
    let mut nodes = [node("a"), node("b"), node("c")];
    for expected in ["a", "b", "c", "a"] {
        let BalanceDecision::Selected { node_id, .. } =
            select_balanced_node(&policy, &nodes, &[])
        else {
            panic!("expected an eligible node");
        };
        assert_eq!(node_id, expected);
        nodes
            .iter_mut()
            .find(|node| node.node_id == node_id)
            .unwrap()
            .recent_dispatches += 1;
    }
}

#[test]
fn rejects_saturated_unreachable_incompatible_and_unknown_nodes() {
    let policy = BalancePolicy::default();
    let mut nodes = [
        NodeCapacitySample {
            ram_pct: Some(policy.max_ram_pct),
            ..node("ram")
        },
        NodeCapacitySample {
            cpu_pct: Some(policy.max_cpu_pct),
            ..node("cpu")
        },
        NodeCapacitySample {
            active_heavy_jobs: policy
                .effective_max_heavy_jobs(Some(20.0), Some(20.0), true, true)
                .effective_slots,
            ..node("jobs")
        },
        NodeCapacitySample {
            reachable: false,
            ..node("offline")
        },
        NodeCapacitySample {
            capabilities: vec!["provider:claude".into()],
            ..node("other")
        },
        NodeCapacitySample {
            ram_pct: None,
            ..node("unknown-ram")
        },
        NodeCapacitySample {
            cpu_pct: None,
            ..node("unknown-cpu")
        },
        NodeCapacitySample {
            cpu_pct: Some(f64::NAN),
            ..node("invalid-cpu")
        },
        node("healthy"),
    ];
    let required = ["provider:codex".into()];
    assert!(matches!(select_balanced_node(&policy, &nodes, &required),
        BalanceDecision::Selected { node_id, .. } if node_id == "healthy"));
    nodes.last_mut().unwrap().reachable = false;
    assert!(matches!(select_balanced_node(&policy, &nodes, &required),
        BalanceDecision::Saturated { candidates_checked, .. } if candidates_checked == nodes.len()));
}

#[test]
fn recent_claim_survives_restart_and_refuses_a_different_target() {
    let root = crate::storage::tests::temp_root("fw-balance-claims");
    let now = Utc::now();
    let first = WorkloadBalancer::new(root.clone());
    first
        .check_remote_claim("delegate-1", Some("first.net.ts.net"), now)
        .unwrap();
    let restarted = WorkloadBalancer::new(root.clone());
    let duplicate = restarted
        .check_remote_claim("delegate-1", Some("second.net.ts.net"), now)
        .unwrap_err();
    assert_eq!(duplicate.status, 409);
    let body: serde_json::Value = serde_json::from_slice(&duplicate.body).unwrap();
    assert_eq!(body["target_node"], "first.net.ts.net");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn policy_patch_preserves_disabled_peer_sharing_on_ram_edit() {
    let root = crate::storage::tests::temp_root("fw-balance-policy-patch");
    let balancer = WorkloadBalancer::new(root.clone());
    let initial = BalancePolicy {
        max_ram_pct: 80.0,
        local_capabilities: vec!["os:linux".into(), "provider:codex".into()],
        ..BalancePolicy::default()
    };
    balancer.replace_policy_for_test(&initial).unwrap();

    // Disable provider:codex sharing via partial patch.
    let after_disable = balancer
        .patch_policy(BalancePolicyPatch {
            local_capabilities: Some(vec!["os:linux".into()]),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(after_disable.local_capabilities, vec!["os:linux"]);
    assert_eq!(after_disable.max_ram_pct, 80.0);

    // Edit RAM 80 -> 79 via partial patch; provider:codex must remain disabled.
    let after_ram_edit = balancer
        .patch_policy(BalancePolicyPatch {
            max_ram_pct: Some(79.0),
            max_cpu_pct: Some(85.0),
            max_heavy_jobs: Some(2),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(after_ram_edit.max_ram_pct, 79.0);
    assert_eq!(after_ram_edit.local_capabilities, vec!["os:linux"]);
    assert!(!after_ram_edit.local_capabilities.contains(&"provider:codex".to_string()));
    let persisted = balancer.policy().unwrap();
    assert_eq!(persisted.max_ram_pct, 79.0);
    assert_eq!(persisted.local_capabilities, vec!["os:linux"]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn heavy_slots_are_bounded_even_with_large_legacy_values_and_dynamic_scaling() {
    for base in [1, 2, 7, MAX_HEAVY_JOBS_PER_NODE] {
        let policy = BalancePolicy { max_heavy_jobs: base, max_ram_pct: 90.0, ..Default::default() };
        for scale in [false, true] {
            let slots = |ram, cpu| policy.effective_max_heavy_jobs(ram, cpu, scale, true);
            let low = slots(Some(10.0), Some(10.0));
            assert_eq!(low.effective_slots, if scale { 2 } else { base.min(2) });
            assert_eq!(low.headroom_bonus_slots, low.effective_slots.saturating_sub(base));
            assert_eq!(slots(Some(81.0), Some(20.0)).effective_slots, 1);
            assert!(slots(Some(86.0), Some(20.0)).gated);
            assert!(slots(None, Some(20.0)).gated);
            assert!(slots(Some(20.0), None).gated);
        }
        let busy = NodeCapacitySample { active_heavy_jobs: 2, ..node("busy") };
        assert!(matches!(select_balanced_node(&policy, &[busy], &[]), BalanceDecision::Saturated { .. }));
    }
}

#[test]
fn implicit_local_needs_a_cpu_reading_when_a_cpu_guard_is_set() {
    let allowed = |guards: serde_json::Value, cpu: Option<f64>| {
        let root = crate::storage::tests::temp_root("implicit-local-guard");
        let patch = serde_json::from_value(json!({"engine_settings":{
            "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
            "parallel_streams":null,"limits":{},
            "slot_refill":{"enabled":false,"min_active_streams":1,"host_guards":guards}
        }})).unwrap();
        crate::toggles::ToggleStore::new(&root).apply_patch(&patch, 1).unwrap();
        let balancer = WorkloadBalancer::new(root);
        let capacity = Capacity { ram_pct: Some(20.0), cpu_pct: cpu, active_heavy_jobs: Some(0), capabilities: vec![] };
        balancer.local_allowed("codex", &balancer.policy().unwrap(), &capacity, None)
    };
    let guard = json!([{"host":"local","max_cpu_pct":90}]);
    assert!(allowed(json!([]), None));
    assert!(!allowed(guard.clone(), None));
    assert!(allowed(guard.clone(), Some(89.0)));
    assert!(!allowed(guard, Some(90.0)));
    // Only a CPU limit needs a CPU reading.
    assert!(allowed(json!([{"host":"local","max_ram_pct":80}]), None));
}

#[test]
fn peer_refresh_throttles_are_independent() {
    let mut cache = PeerCache::default();
    cache.refresh_state(true).running = true;
    cache.refresh_state(true).last = Some(Instant::now());
    assert!(!cache.refresh_state(false).running);
    assert!(cache.refresh_state(false).last.is_none());
}

#[test]
fn conditional_peer_report_reuses_only_matching_history_and_refreshes_capacity() {
    let root = crate::storage::tests::TempDir::new("peer-history");
    let balancer = WorkloadBalancer::new(root.path().into());
    balancer.simulated_link();
    let mut cache = balancer.peers.lock().unwrap();
    let peer = cache.links["linked.example.org"].clone();
    let history = cache.agent_history(&peer).unwrap();
    let tag = history.tag.clone();
    let mut report = json!(cache.reports[&peer.name]);
    let agents = report["agents"].take();
    report["agents"] = json!([]);
    report["capacity"]["ram_pct"] = json!(83.0);
    report["projects"] = json!([]);
    report["agents_unchanged"] = json!(tag);
    let compact = |data: &serde_json::Value| Some((200, serde_json::to_vec(data).unwrap()));
    cache.observe_report(peer.clone(), compact(&report), Some(history));
    let refreshed = cache.fresh(&peer.name).unwrap();
    assert_eq!(json!(refreshed.agents), agents);
    assert_eq!(refreshed.capacity.ram_pct, Some(83.0));
    assert!(refreshed.projects.is_empty());
    assert_eq!(cache.agent_history(&peer).unwrap().tag, tag);

    let mut replacement = peer.clone();
    replacement.session = Some(Arc::new(crate::http::BearerToken::new(&"b".repeat(48)).unwrap()));
    assert!(cache.agent_history(&replacement).is_none());
    let old_history = cache.agent_history(&peer);
    cache.links.insert(peer.name.clone(), replacement.clone());
    cache.observe_report(peer.clone(), compact(&report), old_history);
    assert!(cache.observations[&peer.name].endpoint == peer);
    cache.observe(replacement.clone(), compact(&report));
    assert!(cache.fresh(&peer.name).is_none());

    report["agents"] = agents;
    report.as_object_mut().unwrap().remove("agents_unchanged");
    cache.observe(replacement.clone(), compact(&report));
    assert!(cache.fresh(&peer.name).is_some());
    report["agents"] = json!([]);
    report["agents_unchanged"] = json!("wrong");
    let history = cache.agent_history(&replacement);
    cache.observe_report(replacement.clone(), compact(&report), history);
    assert!(cache.agent_history(&replacement).is_none());
    assert!(cache.fresh(&peer.name).is_none());
}

#[test]
fn conditional_report_survives_fleet_sample_expiry_in_flight() {
    let root = crate::storage::tests::TempDir::new("peer-history-expiry");
    let balancer = WorkloadBalancer::new(root.path().into());
    balancer.simulated_link();
    let mut cache = balancer.peers.lock().unwrap();
    let peer = cache.links["linked.example.org"].clone();
    let history = cache.agent_history(&peer).unwrap();
    let mut reply = json!(cache.reports[&peer.name]);
    let agents = reply["agents"].take();
    reply["agents"] = json!([]);
    reply["agents_unchanged"] = json!(history.tag);
    reply["capacity"]["ram_pct"] = json!(42.0);

    // The independent fleet sampler prunes the observation after If-None-Match.
    cache.observations.get_mut(&peer.name).unwrap().at = Instant::now() - MAX_PEER_SAMPLE_AGE;
    assert!(cache.agent_history(&peer).is_none());
    cache.observations.retain(|_, sample| sample.at.elapsed() < MAX_PEER_SAMPLE_AGE);
    assert!(!cache.observations.contains_key(&peer.name));

    let compact = Some((200, serde_json::to_vec(&reply).unwrap()));
    cache.observe_report(peer.clone(), compact, Some(history));
    let refreshed = cache.fresh(&peer.name).unwrap();
    assert_eq!(json!(refreshed.agents), agents);
    assert_eq!(refreshed.capacity.ram_pct, Some(42.0));
}

#[test]
fn w24_placement_distinct_fresh_readings_on_each_axis() {
    let t = ResourceTelemetry::with_host_sample_for_test(85., 85.);
    let held = || t.pressure.placement((85., 85.)).1;
    let at = Instant::now();
    for _ in 0..3 {
        t.sample_at_for_test(Some(82.), Some(82.), at);
        assert!(held());
    }
    t.set_host_sample_for_test(82., 82.1);
    assert!(held(), "CPU broke its streak");
    t.set_host_sample_for_test(20., 82.);
    t.sample_at_for_test(Some(20.), Some(20.), at - Duration::from_secs(16));
    t.set_host_sample_for_test(20., 82.);
    assert!(held(), "expired data cannot recover CPU");
    t.set_host_sample_for_test(20., None);
    t.set_host_sample_for_test(20., 82.);
    t.set_host_sample_for_test(20., f64::NAN);
    t.set_host_sample_for_test(20., 82.);
    assert!(held());
    t.set_host_sample_for_test(20., 82.);
    assert!(!held());
}

#[test]
fn w24_placement_binding_and_policy_changes_use_clamped_limits() {
    let root = crate::storage::tests::TempDir::new("pressure-policy");
    let b = WorkloadBalancer::new(root.path().into());
    let t = ResourceTelemetry::with_host_sample_for_test(74., 20.);
    b.patch_policy(BalancePolicyPatch {
        max_ram_pct: Some(74.),
        ..Default::default()
    })
    .unwrap();
    b.bind_pressure(t.pressure.clone());
    t.set_host_sample_for_test(71., 20.);
    let held = || {
        matches!(
            b.snapshot(None, None, Some(&t), PlacementScope::Local, &[])
                .unwrap()
                .decision,
            BalanceDecision::Saturated { .. }
        )
    };
    assert!(held());
    b.patch_policy(BalancePolicyPatch {
        max_cpu_pct: Some(100.),
        ..Default::default()
    })
    .unwrap();
    t.set_host_sample_for_test(71., 20.);
    assert!(held(), "changed policy must reset partial recovery");
    t.set_host_sample_for_test(71., 20.);
    assert!(!held());
    b.patch_policy(BalancePolicyPatch {
        max_ram_pct: Some(100.),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(b.policy().unwrap().local_limits(), (85., 95.));
    t.set_host_sample_for_test(20., 95.);
    t.set_host_sample_for_test(20., 94.);
    assert!(held());
    b.patch_policy(BalancePolicyPatch {
        max_ram_pct: Some(20.),
        ..Default::default()
    })
    .unwrap();
    t.set_host_sample_for_test(19., 10.);
    t.set_host_sample_for_test(19., 10.);
    assert!(held(), "fresh RAM was re-evaluated when the limit fell");
}

#[test]
fn w24_placement_held_local_is_omitted_without_changing_peer_load() {
    let root = crate::storage::tests::TempDir::new("pressure-peers");
    let b = WorkloadBalancer::new(root.path().into());
    let live = b.simulated_peer();
    let t = ResourceTelemetry::with_host_sample_for_test(85., 10.);
    t.set_host_sample_for_test(25., 10.);
    let p = b
        .snapshot(Some(&live), None, Some(&t), PlacementScope::Fleet, &[])
        .unwrap();
    assert!(
        matches!(p.decision, BalanceDecision::Selected {node_id, ..} if node_id == "first.net.ts.net")
    );
    assert!(p.alternatives.is_empty());
    assert_eq!(
        (p.effective_max_heavy_jobs, p.resource_headroom_slots),
        (Some(0), Some(0))
    );
    assert_eq!(p.views[0]["ram_pct"], 25.);
    assert_eq!(p.views[0]["effective_max_heavy_jobs"], 0);
    assert_eq!(p.views[0]["resource_headroom_slots"], 0);
    assert_eq!(p.views[1]["ram_pct"], 20.);
    assert_eq!(p.views[1]["effective_max_heavy_jobs"], 2);
}

#[test]
fn w24_placement_reservation_and_implicit_admission_precede_missing_ram_fallback() {
    let root = crate::storage::tests::TempDir::new("pressure-write");
    let b = WorkloadBalancer::new(root.path().into());
    let svc = SessionService::new(
        crate::threads::ThreadStore::open(root.path()).unwrap(),
        Arc::new(crate::runner::StubAgentRunner::new()),
    );
    let t = ResourceTelemetry::with_host_sample_for_test(85., 10.);
    t.sample_at_for_test(None, Some(10.), Instant::now());
    let allowed = || b.implicit_local(&svc, Some(&t), Some(10.)).unwrap()("codex");
    assert!(!allowed());
    assert_eq!(b.reserve_write(&svc, Some(&t)).unwrap_err().status, 503);
    t.set_host_sample_for_test(82., 10.);
    assert!(!allowed());
    t.set_host_sample_for_test(82., 10.);
    assert!(allowed());
    assert!(b.reserve_write(&svc, Some(&t)).is_ok());
}

#[test]
fn drfh_chebyshev_avoids_single_axis_ram_and_disk_bottlenecks() {
    let policy = BalancePolicy::default();
    // ram-hot has lower arithmetic mean ((81 + 5 + 0)/3 = 28.7) than balanced ((46 + 46 + 0)/3 = 30.7),
    // but Chebyshev bottleneck avoids the near-limit 81/85 RAM node.
    let ram_hot = NodeCapacitySample { ram_pct: Some(81.0), cpu_pct: Some(5.0), ..node("a-ram-hot") };
    let balanced = NodeCapacitySample { ram_pct: Some(46.0), cpu_pct: Some(46.0), ..node("b-balanced") };
    assert!(matches!(
        select_balanced_node(&policy, &[ram_hot, balanced], &[]),
        BalanceDecision::Selected { node_id, .. } if node_id == "b-balanced"
    ));

    // Low local disk headroom (below engine_settings.disk_free_gb floor) steers placement to healthy peer.
    let root = crate::storage::tests::TempDir::new("drfh-disk-headroom");
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb": 50, "tailscale_enabled": false, "tailscale_hosts": "",
        "phone_https_bridge": false, "parallel_streams": null,
        "slot_refill": {"enabled": false, "min_active_streams": 1}, "limits": {}
    }}))
    .unwrap();
    crate::toggles::ToggleStore::new(root.path()).apply_patch(&patch, 1).unwrap();
    struct LowDisk;
    impl crate::live_routes::HardwareProbeBackend for LowDisk {
        fn probe_hardware(&self) -> crate::live_routes::HardwareReport {
            let mut report = crate::live_routes::HardwareReport::default();
            report.ram.used_pct = Some(10.0);
            report.disk_c.free_gb = Some(20.0);
            report
        }
    }
    let b = WorkloadBalancer::new(root.path().into());
    let low_disk = b.simulated_peer().with_hardware_prober(Arc::new(LowDisk));
    let t = ResourceTelemetry::with_host_sample_for_test(10.0, 10.0);
    let snap = b.snapshot(Some(&low_disk), None, Some(&t), PlacementScope::Fleet, &[]).unwrap();
    assert!(matches!(
        snap.decision,
        BalanceDecision::Selected { node_id, .. } if node_id == "first.net.ts.net"
    ));
}

#[test]
fn ef1_zero_heavy_reviews_admit_under_full_build_slots_and_honor_host_guards() {
    let mut policy = BalancePolicy {
        max_ram_pct: 90.0,
        max_cpu_pct: 95.0,
        host_guards: vec![
            fw_core::host_guards::HostGuard {
                host: "primary.net.ts.net".into(),
                max_cpu_pct: Some(95),
                max_ram_pct: Some(85),
            },
            fw_core::host_guards::HostGuard {
                host: "secondary.net.ts.net".into(),
                max_cpu_pct: Some(90),
                max_ram_pct: Some(85),
            },
        ],
        ..Default::default()
    };
    policy.peers.insert("primary.net.ts.net".into(), PeerConfig { port: 8444 });
    policy.peers.insert("secondary.net.ts.net".into(), PeerConfig { port: 8444 });

    // Both nodes have 2/2 heavy build slots full: HeavyBuild is saturated, ZeroHeavyReview succeeds via EF1.
    let full_primary = NodeCapacitySample {
        ram_pct: Some(70.0),
        cpu_pct: Some(92.0),
        active_heavy_jobs: 2,
        ..node("primary.net.ts.net")
    };
    let full_secondary = NodeCapacitySample {
        ram_pct: Some(60.0),
        cpu_pct: Some(89.0),
        active_heavy_jobs: 2,
        ..node("secondary.net.ts.net")
    };
    let candidates = [full_primary.clone(), full_secondary.clone()];
    assert!(matches!(
        select_balanced_node_for_demand(&policy, &candidates, &[], PlacementDemand::HeavyBuild),
        BalanceDecision::Saturated { .. }
    ));
    // Secondary (89/90 CPU, 60/85 RAM) and Primary (92/95 CPU, 70/85 RAM) are both EF1-admitted;
    // primary fails if moved to secondary's 90% CPU guard, proving 90% vs 95% host guards apply.
    assert!(matches!(
        select_balanced_node_for_demand(&policy, &[full_primary], &[], PlacementDemand::ZeroHeavyReview),
        BalanceDecision::Selected { node_id, .. } if node_id == "primary.net.ts.net"
    ));
    let over_90_secondary = NodeCapacitySample { cpu_pct: Some(90.0), ..full_secondary.clone() };
    assert!(matches!(
        select_balanced_node_for_demand(&policy, &[over_90_secondary], &[], PlacementDemand::ZeroHeavyReview),
        BalanceDecision::Saturated { .. }
    ));
    let over_85_ram = NodeCapacitySample { ram_pct: Some(85.1), ..full_secondary };
    assert!(matches!(
        select_balanced_node_for_demand(&policy, &[over_85_ram], &[], PlacementDemand::ZeroHeavyReview),
        BalanceDecision::Saturated { .. }
    ));
}

#[test]
fn unknown_cpu_and_disk_fail_closed_when_guarded_and_never_boost_unknown_disk_peers() {
    let policy = BalancePolicy::default();
    // 1. Unknown CPU (`None`) fails closed on explicit EF1 admission (`admits_ef1_node`,
    // `select_balanced_node_for_demand(..., ZeroHeavyReview)`, and `local_allowed_for` at full slots).
    assert!(!policy.admits_ef1_node(
        "local",
        Some(30.0),
        None,
        2,
        2,
        host_limits::NodeDiskTelemetry::Unknown,
    ));
    let unknown_cpu = NodeCapacitySample {
        ram_pct: Some(30.0),
        cpu_pct: None,
        active_heavy_jobs: 2,
        ..node("local")
    };
    assert!(matches!(
        select_balanced_node_for_demand(&policy, &[unknown_cpu], &[], PlacementDemand::ZeroHeavyReview),
        BalanceDecision::Saturated { .. }
    ));

    let root = crate::storage::tests::TempDir::new("ef1-unknown-cpu-disk");
    let balancer = WorkloadBalancer::new(root.path().into());
    let full_unknown_cpu = Capacity {
        ram_pct: Some(30.0),
        cpu_pct: None,
        active_heavy_jobs: Some(2),
        capabilities: vec![],
    };
    assert!(!balancer.local_allowed_for(
        balancer.local_disk_telemetry(None),
        "codex",
        &balancer.policy().unwrap(),
        &full_unknown_cpu,
        None,
        PlacementDemand::ZeroHeavyReview,
    ));

    // 2. When a disk guard (`engine_settings.disk_free_gb`) is configured and disk telemetry is
    // unknown (`None`), local placement fails closed instead of fabricating 150 GB free disk.
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb": 50, "tailscale_enabled": false, "tailscale_hosts": "",
        "phone_https_bridge": false, "parallel_streams": null,
        "slot_refill": {"enabled": false, "min_active_streams": 1}, "limits": {}
    }}))
    .unwrap();
    crate::toggles::ToggleStore::new(root.path()).apply_patch(&patch, 1).unwrap();

    struct UnknownDisk;
    impl crate::live_routes::HardwareProbeBackend for UnknownDisk {
        fn probe_hardware(&self) -> crate::live_routes::HardwareReport {
            let mut report = crate::live_routes::HardwareReport::default();
            report.ram.used_pct = Some(20.0);
            report.disk_c.free_gb = None;
            report
        }
    }
    let t = ResourceTelemetry::with_host_sample_for_test(20.0, 20.0);
    let unknown_live = LiveServices::new().with_hardware_prober(Arc::new(UnknownDisk));
    assert!(matches!(
        balancer.snapshot(None, None, Some(&t), PlacementScope::Local, &[]).unwrap().decision,
        BalanceDecision::Saturated { .. }
    ));
    assert!(matches!(
        balancer
            .snapshot_for(
                Some(&unknown_live),
                None,
                Some(&t),
                PlacementScope::Local,
                &[],
                PlacementDemand::ZeroHeavyReview,
            )
            .unwrap()
            .decision,
        BalanceDecision::Saturated { .. }
    ));

    // 3. A probed local host passing its disk floor (60 GB >= 50 GB floor, i.e. 10 GB usable headroom)
    // is NEVER outranked by a busier or tied unknown-disk peer (`first.net.ts.net` at 20% CPU/RAM).
    struct TightValidDisk;
    impl crate::live_routes::HardwareProbeBackend for TightValidDisk {
        fn probe_hardware(&self) -> crate::live_routes::HardwareReport {
            let mut report = crate::live_routes::HardwareReport::default();
            report.ram.used_pct = Some(20.0);
            report.disk_c.free_gb = Some(60.0);
            report
        }
    }
    let peer_live = balancer
        .simulated_peer()
        .with_hardware_prober(Arc::new(TightValidDisk));
    // Equal 20% CPU / 20% RAM (and `"first.net.ts.net"` sorts alphabetically before `"local"`!):
    // probed local host wins over unknown-disk peer instead of losing to fabricated 150 GB free disk.
    let fleet_snap = balancer
        .snapshot(Some(&peer_live), None, Some(&t), PlacementScope::Fleet, &[])
        .unwrap();
    assert!(matches!(
        fleet_snap.decision,
        BalanceDecision::Selected { ref node_id, .. } if node_id == "local"
    ), "unexpected decision: {:?}", fleet_snap.decision);
}

#[test]
fn implicit_local_enforces_disk_floor_fail_closed_on_unknown_and_low_disk() {
    struct DiskProbe(Option<f64>, std::sync::atomic::AtomicUsize);
    impl crate::live_routes::HardwareProbeBackend for DiskProbe {
        fn probe_hardware(&self) -> crate::live_routes::HardwareReport {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut report = crate::live_routes::HardwareReport::default();
            report.ram.used_pct = Some(20.0);
            report.disk_c.free_gb = self.0;
            report
        }
    }

    let root = crate::storage::tests::TempDir::new("implicit-local-disk-floor");
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb": 50, "tailscale_enabled": false, "tailscale_hosts": "",
        "phone_https_bridge": false, "parallel_streams": null,
        "slot_refill": {"enabled": false, "min_active_streams": 1}, "limits": {}
    }}))
    .unwrap();
    crate::toggles::ToggleStore::new(root.path()).apply_patch(&patch, 1).unwrap();
    let balancer = WorkloadBalancer::new(root.path().into());
    let svc = SessionService::new(
        crate::threads::ThreadStore::open(root.path()).unwrap(),
        Arc::new(crate::runner::StubAgentRunner::new()),
    );
    let telemetry = ResourceTelemetry::with_host_sample_for_test(20.0, 20.0);

    let unknown_live = LiveServices::new().with_hardware_prober(Arc::new(DiskProbe(None, 0.into())));
    let low_live = LiveServices::new().with_hardware_prober(Arc::new(DiskProbe(Some(20.0), 0.into())));
    let healthy_probe = Arc::new(DiskProbe(Some(80.0), 0.into()));
    let healthy_live = LiveServices::new().with_hardware_prober(healthy_probe.clone());

    for demand in [PlacementDemand::HeavyBuild, PlacementDemand::ZeroHeavyReview] {
        // Missing prober, unknown free disk, and below-floor free disk must all gate fail-closed.
        assert!(
            !balancer
                .implicit_local_for(None, &svc, Some(&telemetry), Some(20.0), demand)
                .unwrap()("codex"),
            "missing live prober must gate {demand:?}"
        );
        assert!(
            !balancer
                .implicit_local_for(Some(&unknown_live), &svc, Some(&telemetry), Some(20.0), demand)
                .unwrap()("codex"),
            "unknown disk telemetry must gate {demand:?}"
        );
        assert!(
            !balancer
                .implicit_local_for(Some(&low_live), &svc, Some(&telemetry), Some(20.0), demand)
                .unwrap()("codex"),
            "below-floor disk must gate {demand:?}"
        );
        let before = healthy_probe.1.load(std::sync::atomic::Ordering::Relaxed);
        let allowed = balancer
            .implicit_local_for(Some(&healthy_live), &svc, Some(&telemetry), Some(20.0), demand)
            .unwrap();
        for provider in ["codex", "claude", "gemini", "antigravity"] {
            assert!(allowed(provider), "probed disk above floor must admit {demand:?} ({provider})");
        }
        assert_eq!(
            healthy_probe.1.load(std::sync::atomic::Ordering::Relaxed) - before,
            1,
            "implicit_local_for must probe hardware once across multiple provider checks ({demand:?})"
        );
    }
}
