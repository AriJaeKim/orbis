use super::*;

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
fn dynamic_effective_heavy_jobs_scales_up_steady_steps_down_and_fails_closed() {
    let policy = BalancePolicy {
        max_ram_pct: 90.0,
        max_cpu_pct: 85.0,
        max_heavy_jobs: 3,
        ..BalancePolicy::default()
    };

    // Low load (RAM 55.8%, CPU 25%): scales base 3 -> 4 (+1 headroom bonus)
    let low = policy.effective_max_heavy_jobs(Some(55.8), Some(25.0), true, true);
    assert!(!low.gated);
    assert_eq!(low.effective_slots, 4);
    assert_eq!(low.headroom_bonus_slots, 1);
    let scaled_node = NodeCapacitySample {
        ram_pct: Some(55.8),
        cpu_pct: Some(25.0),
        active_heavy_jobs: 3,
        ..node("scaled")
    };
    assert!(matches!(
        select_balanced_node(&policy, &[scaled_node], &[]),
        BalanceDecision::Selected { node_id, .. } if node_id == "scaled"
    ));

    // Mid load (RAM 72%, CPU 68%): steady at configured base 3
    let steady = policy.effective_max_heavy_jobs(Some(72.0), Some(68.0), true, true);
    assert_eq!(steady.effective_slots, 3);
    assert_eq!(steady.headroom_bonus_slots, 0);

    // High load (RAM 86% vs 90%): steps down base 3 -> 1 and rejects at 1 active heavy job
    let pressured = NodeCapacitySample {
        ram_pct: Some(86.0),
        cpu_pct: Some(20.0),
        active_heavy_jobs: 1,
        ..node("pressured")
    };
    assert_eq!(
        policy
            .effective_max_heavy_jobs(Some(86.0), Some(20.0), true, true)
            .effective_slots,
        1
    );
    assert!(matches!(
        select_balanced_node(&policy, &[pressured], &[]),
        BalanceDecision::Saturated { .. }
    ));

    // Unknown telemetry fails closed (no scale-up when CPU optional; gated when required)
    let opt_cpu = policy.effective_max_heavy_jobs(Some(20.0), None, true, false);
    assert!(!opt_cpu.gated);
    assert_eq!(opt_cpu.effective_slots, 3);
    assert_eq!(opt_cpu.headroom_bonus_slots, 0);
    assert!(policy.effective_max_heavy_jobs(Some(20.0), None, true, true).gated);
    assert!(policy.effective_max_heavy_jobs(None, Some(20.0), true, true).gated);

    // Scale-up stops at 16, and a base above 16 never scales past itself.
    for (base, expected) in [(12, 16), (16, 16), (20, 20)] {
        let policy = BalancePolicy { max_heavy_jobs: base, ..policy.clone() };
        let scaled = policy.effective_max_heavy_jobs(Some(5.0), Some(5.0), true, true);
        assert_eq!(scaled.effective_slots, expected, "base {base}");
    }

    // Hard cap MAX_HEAVY_JOBS_PER_NODE is never exceeded
    let huge = BalancePolicy {
        max_heavy_jobs: MAX_HEAVY_JOBS_PER_NODE,
        ..policy
    };
    assert_eq!(
        huge.effective_max_heavy_jobs(Some(10.0), Some(10.0), true, true)
            .effective_slots,
        MAX_HEAVY_JOBS_PER_NODE
    );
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
        let runner = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
        let sessions = SessionService::new(crate::threads::ThreadStore::open(&root).unwrap(), runner);
        let telemetry = ResourceTelemetry::with_host_sample_for_test(20.0, cpu);
        WorkloadBalancer::new(root)
            .allows_implicit_local("codex", &sessions, Some(&telemetry), None)
            .unwrap_or_else(|_| panic!("the balance policy is readable"))
    };
    let guard = json!([{"host":"local","max_cpu_pct":90}]);
    assert!(allowed(json!([]), None));
    assert!(!allowed(guard.clone(), None));
    assert!(allowed(guard.clone(), Some(89.0)));
    assert!(!allowed(guard, Some(90.0)));
    // Only a CPU limit needs a CPU reading.
    assert!(allowed(json!([{"host":"local","max_ram_pct":80}]), None));
}
