use crate::{
    http::{BearerToken, Snapshot},
    runner::SessionService,
    storage::tests::TempDir,
    threads::ThreadStore,
};
use chrono::Utc;
use serde_json::{Value, json};
use std::fs;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn put_context_policy(svc: &SessionService, payload: &Value) -> (u16, Value) {
    let body = payload.to_string();
    let raw = format!(
        "PUT /v1/context-policy HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let bearer = BearerToken::new(TOKEN).unwrap();
    let response = crate::http::route_with_harness(
        raw.as_bytes(),
        &snap,
        Some(svc),
        None,
        Some(&bearer),
        Utc::now(),
    );
    let parsed: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    (response.status, parsed)
}

#[test]
fn put_context_policy_http_rejects_direct_codex_threshold_conflict() {
    let dir = TempDir::new("http-policy-conflict");
    let state = dir.path().join("daemon");
    let home = dir.path().join("home");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "model_auto_compact_token_limit = 160000\nmodel_context_window = 272000\n",
    )
    .unwrap();
    let store = ThreadStore::open(&state).unwrap();
    let svc = SessionService::without_runner(store).with_policy_host_home(home);

    // Direct conflict: Orbis clear 130K vs Codex native compact 160K (< 40K headroom) -> 400.
    let conflicting = json!({
        "schema_version": 3,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_bookmark_enabled": true,
        "auto_restore_enabled": true,
        "context_window_k_tokens": null,
        "auto_clear_threshold_pct": 60,
        "auto_clear_threshold_tokens": 130000,
        "auto_compact_threshold_tokens": 175000
    });
    let (status, body) = put_context_policy(&svc, &conflicting);
    assert_eq!(status, 400, "{body}");

    // Valid Orbis clear 110K / compact 160K satisfies >= 40K headroom against Codex 160K -> 200.
    let valid = json!({
        "schema_version": 3,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_bookmark_enabled": true,
        "auto_restore_enabled": true,
        "context_window_k_tokens": null,
        "auto_clear_threshold_pct": 60,
        "auto_clear_threshold_tokens": 110000,
        "auto_compact_threshold_tokens": 160000
    });
    let (status_ok, body_ok) = put_context_policy(&svc, &valid);
    assert_eq!(status_ok, 200, "{body_ok}");
    assert_eq!(
        body_ok["context_policy"]["auto_clear_threshold_tokens"],
        110_000
    );
}

#[test]
fn put_context_policy_http_rejects_antigravity_skill_dir_conflict_without_host_home() {
    let dir = TempDir::new("http-policy-agy-conflict");
    let state = dir.path().join("daemon");
    let empty_home = dir.path().join("empty-home");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&empty_home).unwrap();
    fs::write(
        dir.path().join("hooks-config.json"),
        json!({
            "enabled": true,
            "modules": {
                "auto_clear": {
                    "enabled": true,
                    "token_limit": 110_000,
                    "compact_mode": "t3_compact",
                    "compact_token_limit": 160_000,
                    "compact_schedule": { "interval_minutes": 30 }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let store = ThreadStore::open(&state).unwrap();

    // Even with host_home = None, Antigravity hooks-config.json in skill_dir is enforced.
    let conflicting = crate::context_policy::ContextPolicy {
        auto_clear_threshold_tokens: Some(130_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };
    assert!(
        store
            .set_context_policy_checked(conflicting.clone(), None, true)
            .is_err()
    );

    // And via HTTP PUT /v1/context-policy with empty home (only skill_dir has hooks-config.json).
    let svc = SessionService::without_runner(store).with_policy_host_home(empty_home);
    let (status, body) = put_context_policy(&svc, &serde_json::to_value(&conflicting).unwrap());
    assert_eq!(status, 400, "{body}");
}

#[test]
fn put_context_policy_http_checks_skill_config_from_staging_state_dir() {
    let dir = TempDir::new("http-policy-staging");
    let state = dir.path().join("daemon/staging");
    let empty_home = dir.path().join("empty-home");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&empty_home).unwrap();
    fs::write(
        dir.path().join("hooks-config.json"),
        json!({"enabled": true, "modules": {"auto_clear": {
            "enabled": true,
            "token_limit": 110_000,
            "compact_mode": "t3_compact",
            "compact_token_limit": 160_000
        }}})
        .to_string(),
    )
    .unwrap();
    let store = ThreadStore::open(&state).unwrap();
    let svc = SessionService::without_runner(store).with_policy_host_home(empty_home);
    for (clear, expected) in [(130_000, 400), (120_000, 200)] {
        let policy = crate::context_policy::ContextPolicy {
            auto_clear_threshold_tokens: Some(clear),
            auto_compact_threshold_tokens: Some(175_000),
            ..Default::default()
        };
        let (status, body) = put_context_policy(&svc, &serde_json::to_value(&policy).unwrap());
        assert_eq!(status, expected, "clear={clear}: {body}");
    }
}

#[test]
fn toggles_context_policy_sync_preserves_other_fields_and_reloads_runtime_truth() {
    use crate::http::{RouteServices, T3QuotaConfig, route_full};
    use crate::toggles::ToggleStore;

    let dir = TempDir::new("toggles-context-policy");
    let svc = SessionService::without_runner(ThreadStore::open(dir.path()).unwrap());
    let store = ToggleStore::new(dir.path());
    let mut policy = crate::context_policy::ContextPolicy {
        auto_bookmark_enabled: false,
        auto_clear_threshold_pct: Some(55),
        ..Default::default()
    };
    svc.set_context_policy(policy.clone()).unwrap();
    let call = |method: &str, body: &str| {
        let raw = format!(
            "{method} /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let response = route_full(
            raw.as_bytes(),
            &Snapshot { status: &json!({}).into(), providers: &json!({}) },
            RouteServices { sessions: Some(&svc), toggles: Some(&store), ..Default::default() },
            Some(&BearerToken::new(TOKEN).unwrap()),
            &T3QuotaConfig::default(),
            Utc::now(),
        );
        let result: Value = serde_json::from_slice(&response.body).unwrap();
        (response.status, result["toggles"].clone())
    };
    assert_eq!(call("GET", "").1["auto_restore"], true);
    let (status, state) = call("PATCH", r#"{"auto_clear":false}"#);
    assert_eq!(status, 200);
    assert_eq!(state["auto_clear"], false);
    assert_eq!(state["auto_restore"], true);
    policy.auto_clear_enabled = false;
    assert_eq!(svc.context_policy().unwrap(), policy);
    assert_eq!(call("PATCH", r#"{"auto_restore":false}"#).0, 200);
    policy.auto_restore_enabled = false;
    assert_eq!(ThreadStore::open(dir.path()).unwrap().context_policy().unwrap(), policy);

    // A direct policy edit takes precedence over the old toggle projection.
    policy.auto_clear_enabled = true;
    svc.set_context_policy(policy.clone()).unwrap();
    assert_eq!(call("GET", "").1["auto_clear"], true);
    assert_eq!(call("PATCH", r#"{"air_gap_mode":true}"#).1["auto_clear"], true);
    assert_eq!(call("POST", r#"{"auto_restore":true}"#).0, 200);
    policy.auto_restore_enabled = true;
    assert_eq!(svc.context_policy().unwrap(), policy);
    assert_eq!(call("PATCH", r#"{"auto_clear":false,"invalid":true}"#).0, 400);
    assert_eq!(svc.context_policy().unwrap(), policy);

    fs::write(dir.path().join("sessions/context-policy.json"), b"broken").unwrap();
    // Only the two context flags depend on the unreadable policy.
    for (method, body) in [("GET", ""), ("PATCH", r#"{"air_gap_mode":false}"#)] {
        let (status, state) = call(method, body);
        assert_eq!(status, 200, "{method}");
        assert_eq!(state.get("auto_clear"), Some(&Value::Null));
        assert_eq!(state.get("auto_restore"), Some(&Value::Null));
    }
    assert!(!store.load().unwrap().air_gap_mode);
    let before = fs::read(store.path()).unwrap();
    assert_eq!(call("PATCH", r#"{"auto_clear":false}"#).0, 503);
    assert_eq!(fs::read(store.path()).unwrap(), before);
}

#[test]
fn toggles_context_policy_and_pacing_mirrors_commit_together() {
    use crate::toggles::{ToggleStore, respond_toggles};

    let dir = TempDir::new("toggles-context-pacing");
    let svc = SessionService::without_runner(ThreadStore::open(dir.path()).unwrap());
    let store = ToggleStore::new(dir.path());
    let path = dir.path().join("config.json");
    let body = r#"{"auto_restore":false,"provider_pacing":{"codex":{"mode":"burn"}}}"#;
    let raw = format!(
        "PATCH /v1/toggles HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let head = crate::http::parse_head(raw.as_bytes()).unwrap();
    let patch = || respond_toggles(&head, Some(&store), Some(&svc), Utc::now(), Some(dir.path()), &serde_json::Value::Null);
    assert_eq!(patch().status, 503);
    assert!(svc.context_policy().unwrap().auto_restore_enabled);
    assert!(!store.path().exists());

    fs::write(&path, "{}").unwrap();
    assert_eq!(patch().status, 200);
    assert!(!svc.context_policy().unwrap().auto_restore_enabled);
    assert!(!store.load().unwrap().auto_restore);
    let config: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(config["provider_pacing_modes"]["codex"], "burn");
}
