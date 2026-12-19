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
            active_heavy_jobs: policy.max_heavy_jobs,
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
