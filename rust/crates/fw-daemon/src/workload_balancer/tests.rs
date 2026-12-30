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
