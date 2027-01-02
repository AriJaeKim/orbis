#[test]
fn workload_balancer_concurrent_write_placements_reserve_before_compilation() {
    check_concurrent_placements(false);
    check_concurrent_placements(true);
}

fn check_concurrent_placements(staggered: bool) {
    let (root, svc, stub) = session_harness();
    if staggered {
        let patch = json!({"engine_settings":{
            "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
            "phone_https_bridge":false, "parallel_streams":null, "prefix_stagger_ms":30000,
            "slot_refill":{"enabled":false,"min_active_streams":1},
            "limits":{"max_concurrent_agents":null,"max_open_prs":null,"max_backlog_items":null}
        }});
        ToggleStore::new(&root)
            .apply_patch(&serde_json::from_value(patch).unwrap(), 123)
            .unwrap();
    }
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    balancer
        .patch_policy(
            serde_json::from_value(json!({
                "local_capabilities":["provider:codex"], "max_heavy_jobs":2
            }))
            .unwrap(),
        )
        .unwrap();
    let telemetry =
        crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32., 17.);
    let live = delegate_guards::healthy();
    let status = live_delegate_status();
    let providers = providers();
    let place = |id: &str, mode: &str| {
        let input = json!({"id":id, "parent_thread_id":"main-console", "provider":"codex",
            "model":"gpt-6.2-sol", "target_node":"local", "permission_mode":mode, "prompt":"Review changes"});
        let result = place_delegate(
            input.to_string().as_bytes(),
            &svc,
            &Snapshot {
                status: &status.clone().into(),
                providers: &providers,
            },
            None,
            None,
            BalanceContext {
                authenticated: true,
                balancer: Some(&balancer),
                live: Some(&live),
                telemetry: Some(&telemetry),
                ..Default::default()
            },
            Utc::now(),
        );
        match result {
            Ok(DelegatePlacement::Local(r)) => r.status,
            Err(r) => {
                assert_eq!(
                    serde_json::from_slice::<Value>(&r.body).unwrap()["error"]["code"],
                    "delegation_saturated"
                );
                r.status
            }
            _ => panic!("unexpected peer"),
        }
    };
    assert_eq!(place("review", "read_only"), 201);
    let barrier = std::sync::Barrier::new(3);
    let mut statuses = std::thread::scope(|s| {
        let barrier = &barrier;
        let place = &place;
        let threads = ["write1", "write2", "write3"].map(|id| {
            s.spawn(move || {
                barrier.wait();
                place(id, "supervised")
            })
        });
        threads.map(|t| t.join().unwrap())
    });
    statuses.sort();
    assert_eq!(statuses, [201, 201, 503]);
    assert_eq!(svc.active_write_count(), Some(2));
    // 0-heavy-slot EF1 admission: read-only review is never starved by the 2 active heavy writes.
    assert_eq!(place("ef1_review_while_writes_full", "read_only"), 201);
    assert_eq!(svc.active_write_count(), Some(2));
    assert_eq!(stub.recorded_runs().len(), if staggered { 1 } else { 4 });
    // Host RAM guard (>= 85%) still blocks concurrent read-only reviews fail-closed.
    telemetry.set_host_sample_for_test(85.0, 17.0);
    assert_eq!(place("ef1_review_ram_gated", "read_only"), 503);
    if staggered {
        for id in ["write1", "write2", "write3", "ef1_review_while_writes_full"] {
            if svc.get_delegate(id).is_ok() {
                svc.cancel_delegate(id, None, Utc::now()).unwrap();
            }
        }
    }
}
