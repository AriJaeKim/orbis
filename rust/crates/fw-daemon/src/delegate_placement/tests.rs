use super::*;
use crate::runner::{SessionService, StubAgentRunner};
use crate::storage::tests::TempDir;
use crate::threads::ThreadStore;
use crate::toggles::ToggleStore;
use chrono::Utc;
use std::sync::Arc;

fn place_with_saved_pacing(provider: &str, pacing: Value, now: DateTime<Utc>) -> (u16, Value) {
    let dir = TempDir::new("delegate-saved-pacing");
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(dir.path()).unwrap(), stub.clone());
    let toggles = ToggleStore::new(dir.path());
    if pacing.is_null() {
        std::fs::write(dir.path().join("toggles.json"), b"{broken").unwrap();
    } else {
        toggles.apply_patch(&serde_json::from_value(json!({
            "provider_pacing": {"claude": pacing}
        })).unwrap(), 1).unwrap();
    }
    let status = crate::dispatch_eval::usage::catch_up_burn_tests::raw_snapshot(now, 49.0);
    let mut input = json!({
        "parent_thread_id": "main-console", "provider": provider, "prompt": "Adjust the palette"
    });
    if provider != "auto" {
        input["model"] = json!("claude-sonnet-5-6");
    }
    let response = match place_delegate(
        &serde_json::to_vec(&input).unwrap(),
        &svc,
        &Snapshot { status: &status.into(), providers: &json!({}) },
        Some(&toggles),
        Some(&AutoPolicyStore::new(dir.path())),
        BalanceContext { live: Some(&delegate_guards::healthy()), ..Default::default() },
        now,
    ) {
        Ok(DelegatePlacement::Local(response)) | Err(response) => response,
        Ok(DelegatePlacement::Remote { .. }) => panic!("unexpected peer"),
    };
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    if let Some(id) = body["delegate"]["id"].as_str() {
        stub.finish_success(id, "done").unwrap();
    }
    (response.status, body)
}

#[test]
fn catch_up_burn_live_delegate_denies_sixty_percent_at_saved_fifty_percent_cap() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let (status, body) = place_with_saved_pacing("claude", json!({"hard_cap_pct":50}), now);
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "hard_cap");
    let (status, body) = place_with_saved_pacing("claude", json!({"hard_cap_pct":61}), now);
    assert_eq!(status, 201, "{body}");
}

#[test]
fn catch_up_burn_live_delegate_fails_closed_on_unreadable_settings() {
    for (provider, code) in [
        ("claude", "engine_settings_unavailable"),
        ("auto", "auto_routing_unavailable"),
    ] {
        let (status, body) = place_with_saved_pacing(provider, Value::Null, Utc::now());
        assert_eq!(status, 503, "{body}");
        assert_eq!(body["error"]["code"], code);
    }
}

#[test]
fn catch_up_burn_auto_delegate_preserves_settled_latch() {
    use crate::dispatch_eval::usage::catch_up_burn_tests::{active, snapshot};
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    assert!(!active(&snapshot(now, 50.0), None, now));
    let (status, body) = place_with_saved_pacing("auto", json!({"mode":"catch_up"}), now);
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["delegate"]["provider"], "codex");
    assert!(!active(&snapshot(now, 49.0), None, now));
}

#[test]
fn delegate_placement_allows_gemini_helium_and_honors_ml_isolation_toggle() {
    let dir = TempDir::new("delegate-ml-toggle");
    let store = ThreadStore::open(dir.path()).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, stub.clone());
    let toggles = ToggleStore::new(dir.path());
    let now = Utc::now();
    let ts = now.to_rfc3339();
    let status = json!({
        "snapshot_at": ts,
        "meters": {
            "claude": { "ok": true, "stale": false, "as_of": ts, "five_hour": { "pct": 5.0 }, "seven_day": { "pct": 10.0 } },
            "codex": { "ok": true, "stale": false, "as_of": ts, "five_hour": { "pct": 10.0, "window_min": 300 }, "weekly": { "pct": 15.0, "window_min": 10080 } },
            "gemini": { "ok": true, "stale": false, "as_of": ts, "primary": { "pct": 10.0, "window_min": 300 }, "secondary": { "pct": 15.0, "window_min": 10080 } }
        }
    });
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": true},
        "antigravity": {"enabled": true}
    });
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    let submit = |provider: &str, model: &str| {
        let raw = serde_json::to_vec(&json!({
            "parent_thread_id": "main-console",
            "provider": provider,
            "model": model,
            "prompt": "Review Qwen embeddings and vector search"
        }))
        .unwrap();
        match place_delegate(
            &raw,
            &svc,
            &snap,
            Some(&toggles),
            None,
            BalanceContext::default(),
            now,
        ) {
            Ok(DelegatePlacement::Local(resp)) => {
                let body: Value = serde_json::from_slice(&resp.body).unwrap();
                if let Some(id) = body["delegate"]["id"].as_str() {
                    let _ = stub.finish_success(id, "ok");
                }
                (resp.status, body)
            }
            Ok(DelegatePlacement::Remote { .. }) => panic!("unexpected remote placement"),
            Err(resp) => (resp.status, serde_json::from_slice(&resp.body).unwrap()),
        }
    };

    // Default (claude_ml_context_isolation = true):
    // Gemini Helium on agy succeeds; non-ML models and Claude are rejected.
    let (status_code, body) = submit("agy", "gemini-helium");
    assert_eq!(status_code, 201, "{body}");

    for (provider, model) in [
        ("agy", "gemini-4-carbon"),
        ("agy", "claude-opus-5-5"),
        ("codex", "gpt-6.2-sol"),
    ] {
        let (status_code, body) = submit(provider, model);
        assert_eq!(status_code, 400, "{provider}/{model}: {body}");
        assert_eq!(body["error"]["code"], "ml_provider_excluded", "{provider}/{model}: {body}");
    }
    let (status_code, body) = submit("claude", "claude-opus-5-5");
    assert_eq!(status_code, 409, "{body}");
    assert_eq!(body["error"]["code"], "claude_ml_context_excluded", "{body}");

    // Disabling safety_guardrails.claude_ml_context_isolation skips ml_provider_excluded
    // and claude_ml_context_excluded for explicit delegate targets.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    for (provider, model) in [
        ("agy", "gemini-4-carbon"),
        ("codex", "gpt-6.2-sol"),
        ("claude", "claude-opus-5-5"),
    ] {
        let (status_code, body) = submit(provider, model);
        assert_eq!(status_code, 201, "{provider}/{model}: {body}");
    }

    // Re-enabling restores strict Claude and non-ML model rejection.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": true}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    let (status_code, body) = submit("claude", "claude-opus-5-5");
    assert_eq!(status_code, 409, "{body}");
    assert_eq!(body["error"]["code"], "claude_ml_context_excluded", "{body}");
    let (status_code, body) = submit("agy", "claude-opus-5-5");
    assert_eq!(status_code, 400, "{body}");
    assert_eq!(body["error"]["code"], "ml_provider_excluded", "{body}");
}

#[test]
fn auto_delegate_placement_honors_disabled_ml_isolation_even_without_toggle_arg() {
    let dir = TempDir::new("delegate-auto-ml-off");
    let store = ThreadStore::open(dir.path()).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, stub);
    let toggles = ToggleStore::new(dir.path());
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    let policy = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::Smart,
        ..Default::default()
    };
    std::fs::write(
        dir.path().join(crate::auto_policy::AUTO_POLICY_FILE_NAME),
        serde_json::to_vec(&policy).unwrap(),
    )
    .unwrap();
    let auto_policy = crate::auto_policy::AutoPolicyStore::new(dir.path());
    let now = Utc::now();
    let ts = now.to_rfc3339();
    let status = json!({
        "snapshot_at": ts,
        "meters": {
            "claude": { "ok": true, "stale": false, "as_of": ts, "five_hour": { "pct": 5.0 }, "seven_day": { "pct": 10.0 } }
        }
    });
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": false},
        "antigravity": {"enabled": false}
    });
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let raw = serde_json::to_vec(&json!({
        "parent_thread_id": "main-console",
        "provider": "auto",
        "prompt": "Review Qwen embeddings and vector search"
    }))
    .unwrap();
    let live = crate::http::delegate_guards::healthy();
    // Without an injected store, placement reads settings from the session directory.
    let placed = place_delegate(
        &raw,
        &svc,
        &snap,
        None,
        Some(&auto_policy),
        BalanceContext {
            live: Some(&live),
            ..Default::default()
        },
        now,
    )
    .expect("auto delegate should admit claude when persisted isolation is false");
    let DelegatePlacement::Local(resp) = placed else {
        panic!("expected local placement");
    };
    assert_eq!(resp.status, 201, "{}", String::from_utf8_lossy(&resp.body));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["delegate"]["provider"], "claude");
}

#[test]
fn inferred_build_and_test_read_only_tasks_use_heavy_build_demand() {
    let dir = TempDir::new("delegate-inferred-build-demand");
    let store = ThreadStore::open(dir.path()).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, stub);
    let toggles = ToggleStore::new(dir.path());
    let policy = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::Smart,
        auto_adjust_capabilities: false,
        ..Default::default()
    };
    std::fs::write(
        dir.path().join(crate::auto_policy::AUTO_POLICY_FILE_NAME),
        serde_json::to_vec(&policy).unwrap(),
    )
    .unwrap();
    let auto_policy = AutoPolicyStore::new(dir.path());
    let balancer = crate::workload_balancer::WorkloadBalancer::new(dir.path().to_path_buf());
    balancer
        .patch_policy(
            serde_json::from_value(json!({
                "local_capabilities": ["provider:codex"],
                "max_heavy_jobs": 1
            }))
            .unwrap(),
        )
        .unwrap();
    let telemetry =
        crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(30.0, 20.0);
    let live = crate::http::delegate_guards::healthy();
    let now = Utc::now();
    let ts = now.to_rfc3339();
    let status = json!({
        "snapshot_at": ts,
        "meters": {
            "codex": {
                "ok": true, "stale": false, "as_of": ts,
                "five_hour": { "pct": 10.0, "window_min": 300 },
                "weekly": { "pct": 15.0, "window_min": 10080 }
            }
        }
    });
    let providers = json!({"codex": {"enabled": true}});
    let snap = Snapshot { status: &status.into(), providers: &providers };

    let place = |payload: Value| {
        let raw = serde_json::to_vec(&payload).unwrap();
        match place_delegate(
            &raw,
            &svc,
            &snap,
            Some(&toggles),
            Some(&auto_policy),
            BalanceContext {
                authenticated: true,
                balancer: Some(&balancer),
                live: Some(&live),
                telemetry: Some(&telemetry),
                ..Default::default()
            },
            now,
        ) {
            Ok(DelegatePlacement::Local(resp)) | Err(resp) => {
                (resp.status, serde_json::from_slice::<Value>(&resp.body).unwrap())
            }
            Ok(DelegatePlacement::Remote { .. }) => panic!("unexpected remote placement"),
        }
    };

    // Saturate the single heavy build slot (`1/1`) with an active supervised write worker.
    let (w_status, w_body) = place(json!({
        "id": "active-heavy-write",
        "parent_thread_id": "main-console",
        "provider": "codex",
        "model": "gpt-6.2-sol",
        "target_node": "local",
        "permission_mode": "supervised",
        "prompt": "Implement feature"
    }));
    assert_eq!(w_status, 201, "{w_body}");
    assert_eq!(svc.active_write_count(), Some(1));

    // Genuine read-only review (both inferred and explicit) qualifies for ZeroHeavyReview (EF1 -> 201).
    let (rev_status, rev_body) = place(json!({
        "id": "inferred-ro-review",
        "parent_thread_id": "main-console",
        "provider": "auto",
        "target_node": "local",
        "permission_mode": "read_only",
        "prompt": "Review the recent palette diff for layout regressions"
    }));
    assert_eq!(rev_status, 201, "{rev_body}");

    // Inferred build, inferred test, and mechanical tasks in read_only mode MUST use HeavyBuild (503).
    for (idx, expected_code, payload) in [
        (
            "auto-inferred-build",
            "delegate_provider_unavailable",
            json!({
                "id": "auto-inferred-build",
                "parent_thread_id": "main-console",
                "provider": "auto",
                "target_node": "local",
                "permission_mode": "read_only",
                "prompt": "Implement and compile the Rust parser module"
            }),
        ),
        (
            "auto-general-build",
            "delegate_provider_unavailable",
            json!({
                "id": "auto-general-build",
                "parent_thread_id": "main-console",
                "provider": "auto",
                "target_node": "local",
                "permission_mode": "read_only",
                "prompt": "Please build the demo workspace artifact"
            }),
        ),
        (
            "auto-inferred-test",
            "delegate_provider_unavailable",
            json!({
                "id": "auto-inferred-test",
                "parent_thread_id": "main-console",
                "provider": "auto",
                "target_node": "local",
                "permission_mode": "read_only",
                "prompt": "Run cargo test across the daemon crate"
            }),
        ),
        (
            "explicit-inferred-build",
            "delegation_saturated",
            json!({
                "id": "explicit-inferred-build",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "prompt": "Compile and refactor the HTTP router endpoint"
            }),
        ),
        (
            "explicit-inferred-test",
            "delegation_saturated",
            json!({
                "id": "explicit-inferred-test",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "prompt": "Run cargo test across the daemon crate"
            }),
        ),
        (
            "explicit-mechanical-ro",
            "delegation_saturated",
            json!({
                "id": "explicit-mechanical-ro",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "mechanical",
                "prompt": "Inspect formatting"
            }),
        ),
    ] {
        let (st, body) = place(payload);
        assert_eq!(st, 503, "case {idx} should saturate HeavyBuild: {body}");
        assert_eq!(body["error"]["code"], expected_code, "case {idx}: {body}");
    }

    // Explicit `Verification` / `Review` without build/test keywords gets ZeroHeavyReview (201),
    // while explicit `Verification` / `Review` with `cargo test`, `cargo clippy`, `builds`,
    // `compiling`, or `rebuild` MUST use HeavyBuild (503) on both local and peer-receive paths.
    let (ok_st, ok_body) = place(json!({
        "id": "explicit-verification-pure-ro",
        "parent_thread_id": "main-console",
        "provider": "codex",
        "model": "gpt-6.2-sol",
        "target_node": "local",
        "permission_mode": "read_only",
        "task_kind": "verification",
        "prompt": "Verify the OpenAPI schema matches documented fields"
    }));
    assert_eq!(ok_st, 201, "{ok_body}");

    for (idx, expected_code, payload) in [
        (
            "auto-explicit-verification-test",
            "delegate_provider_unavailable",
            json!({
                "id": "auto-explicit-verification-test",
                "parent_thread_id": "main-console",
                "provider": "auto",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "verification",
                "prompt": "Run cargo test across the daemon crate"
            }),
        ),
        (
            "auto-explicit-verification-clippy",
            "delegate_provider_unavailable",
            json!({
                "id": "auto-explicit-verification-clippy",
                "parent_thread_id": "main-console",
                "provider": "auto",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "verification",
                "prompt": "Run cargo clippy across the daemon crate"
            }),
        ),
        (
            "explicit-verification-test",
            "delegation_saturated",
            json!({
                "id": "explicit-verification-test",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "verification",
                "prompt": "Run cargo test across the daemon crate"
            }),
        ),
        (
            "explicit-verification-clippy",
            "delegation_saturated",
            json!({
                "id": "explicit-verification-clippy",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "verification",
                "prompt": "Run cargo clippy across the daemon crate"
            }),
        ),
        (
            "explicit-review-builds",
            "delegation_saturated",
            json!({
                "id": "explicit-review-builds",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "review",
                "prompt": "Verify release builds succeed cleanly"
            }),
        ),
        (
            "explicit-verification-compiling",
            "delegation_saturated",
            json!({
                "id": "explicit-verification-compiling",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "verification",
                "prompt": "Check compiling of all workspace targets"
            }),
        ),
        (
            "explicit-verification-rebuild",
            "delegation_saturated",
            json!({
                "id": "explicit-verification-rebuild",
                "parent_thread_id": "main-console",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "target_node": "local",
                "permission_mode": "read_only",
                "task_kind": "verification",
                "prompt": "Rebuild the workspace artifacts cleanly"
            }),
        ),
    ] {
        let (st, body) = place(payload);
        assert_eq!(st, 503, "case {idx} should saturate HeavyBuild: {body}");
        assert_eq!(body["error"]["code"], expected_code, "case {idx}: {body}");
    }

    // Peer-receive context (`prepared_project: Some(...)`, explicit `task_kind: Some(link_kind)`):
    let peer_receive = |id: &str, prompt: &str| {
        let raw = serde_json::to_vec(&json!({
            "id": id,
            "parent_thread_id": "main-console",
            "provider": "codex",
            "model": "gpt-6.2-sol",
            "target_node": "local",
            "permission_mode": "read_only",
            "task_kind": "verification",
            "prompt": prompt
        }))
        .unwrap();
        match place_delegate(
            &raw,
            &svc,
            &snap,
            Some(&toggles),
            Some(&auto_policy),
            BalanceContext {
                prepared_project: Some(None),
                authenticated: true,
                balancer: Some(&balancer),
                live: Some(&live),
                telemetry: Some(&telemetry),
                ..Default::default()
            },
            now,
        ) {
            Ok(DelegatePlacement::Local(resp)) | Err(resp) => {
                (resp.status, serde_json::from_slice::<Value>(&resp.body).unwrap())
            }
            Ok(DelegatePlacement::Remote { .. }) => panic!("unexpected remote placement"),
        }
    };
    let (peer_ok_st, peer_ok_body) = peer_receive(
        "peer-recv-pure-verify",
        "Verify the OpenAPI schema matches documented fields",
    );
    assert_eq!(peer_ok_st, 201, "{peer_ok_body}");
    for (id, prompt) in [
        ("peer-recv-cargo-test", "Run cargo test across the daemon crate"),
        ("peer-recv-cargo-clippy", "Run cargo clippy across the daemon crate"),
    ] {
        let (st, body) = peer_receive(id, prompt);
        assert_eq!(st, 503, "{id} should saturate HeavyBuild on peer-receive: {body}");
        assert_eq!(body["error"]["code"], "delegation_saturated", "{id}: {body}");
    }
}
