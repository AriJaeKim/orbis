use super::*;
use crate::runner::{SessionService, StubAgentRunner};
use crate::storage::tests::TempDir;
use crate::threads::ThreadStore;
use crate::toggles::ToggleStore;
use chrono::Utc;
use std::sync::Arc;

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
        status: &status,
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
    let svc = SessionService::new(store, stub.clone());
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
    let snap = Snapshot { status: &status, providers: &providers };
    let raw = serde_json::to_vec(&json!({
        "parent_thread_id": "main-console",
        "provider": "auto",
        "prompt": "Review Qwen embeddings and vector search"
    }))
    .unwrap();
    let live = crate::http::delegate_guards::healthy();
    // Pass toggles = None to verify route_policy.claude_ml_context_isolation uses svc.ml_isolation_enabled().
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
