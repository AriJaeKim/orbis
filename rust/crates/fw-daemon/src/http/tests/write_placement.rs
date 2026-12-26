#[test]
fn workload_balancer_concurrent_write_placements_reserve_before_compilation() {
    let (root, svc, stub) = session_harness();
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root.clone());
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
    let status = live_delegate_status();
    let providers = providers();
    let place = |id: &str, mode: &str| {
        let input = json!({"id":id, "parent_thread_id":"main-console", "provider":"codex",
            "model":"gpt-6.2-sol", "target_node":"local", "permission_mode":mode, "prompt":"Review changes"});
        let result = place_delegate(
            input.to_string().as_bytes(),
            &svc,
            &Snapshot {
                status: &status,
                providers: &providers,
            },
            None,
            None,
            BalanceContext {
                authenticated: true,
                balancer: Some(&balancer),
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
    assert_eq!(stub.recorded_runs().len(), 3);
}
