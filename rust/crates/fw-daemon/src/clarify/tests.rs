use super::*;
use crate::http::{BearerToken, Snapshot, route_at, route_with_clarify_backend};
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::Arc;

struct StubBackend {
    dir: Option<std::path::PathBuf>,
    reply: String,
    provider: String,
    model: String,
}

impl ClarifyBackend for StubBackend {
    fn state_dir(&self) -> Option<&std::path::Path> {
        self.dir.as_deref()
    }

    fn run_clarify(
        &self,
        _req: &ClarifyRequest,
        _meta_prompt: &str,
    ) -> Result<(String, String, String), String> {
        Ok((
            self.reply.clone(),
            self.provider.clone(),
            self.model.clone(),
        ))
    }
}

fn post_req(path: &str, token: Option<&str>, body: &str) -> Vec<u8> {
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
}

#[test]
fn mode_steering_differs_across_default_vibe_and_power() {
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let token = BearerToken::new("clarify-secret-token-1234567890abcdef").unwrap();

    for (mode, expected_bucket, expected_phrase) in [
        ("default", "default", "plain, jargon-free English"),
        ("vibe", "vibe", "visual look-and-feel"),
        ("engineer", "power", "system architecture"),
        ("complex", "power", "API/data contracts"),
    ] {
        let body = json!({
            "prompt": "Improve the mobile attachments flow",
            "mode": mode,
            "depth": "quick"
        })
        .to_string();
        let resp = route_at(
            &post_req(
                CLARIFY_PATH,
                Some("clarify-secret-token-1234567890abcdef"),
                &body,
            ),
            &snap,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200, "mode={mode}");
        let v: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["mode"], mode);
        assert_eq!(v["mode_bucket"], expected_bucket);
        assert_eq!(v["depth"], "quick");
        assert_eq!(v["source"], "deterministic_fallback");
        assert_eq!(v["question_count"], 3);
        assert!(
            v["meta_prompt"].as_str().unwrap().contains(expected_phrase),
            "meta_prompt missing {expected_phrase} for mode {mode}"
        );
    }
}

#[test]
fn enforces_auth_method_query_and_strict_json_validation() {
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let token = BearerToken::new("clarify-secret-token-1234567890abcdef").unwrap();

    let unauth = route_at(
        &post_req(CLARIFY_PATH, None, r#"{"prompt":"hi"}"#),
        &snap,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(unauth.status, 401);

    let get_req = b"GET /v1/clarify HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer clarify-secret-token-1234567890abcdef\r\n\r\n";
    let wrong_method = route_at(get_req, &snap, Some(&token), Utc::now());
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.header("allow"), Some("POST"));

    let bad_query = route_at(
        &post_req(
            "/v1/clarify?extra=1",
            Some("clarify-secret-token-1234567890abcdef"),
            r#"{"prompt":"hi"}"#,
        ),
        &snap,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(bad_query.status, 400);

    let bad_mode = route_at(
        &post_req(
            CLARIFY_PATH,
            Some("clarify-secret-token-1234567890abcdef"),
            r#"{"prompt":"hi","mode":"unknown_mode"}"#,
        ),
        &snap,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(bad_mode.status, 400);

    let bad_count = route_at(
        &post_req(
            CLARIFY_PATH,
            Some("clarify-secret-token-1234567890abcdef"),
            r#"{"prompt":"hi","depth":"custom","count":99}"#,
        ),
        &snap,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(bad_count.status, 400);

    let dup_keys = route_at(
        &post_req(
            CLARIFY_PATH,
            Some("clarify-secret-token-1234567890abcdef"),
            r#"{"prompt":"a","prompt":"b"}"#,
        ),
        &snap,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(dup_keys.status, 400);
}

#[test]
fn live_backend_parses_numbered_questions_redacts_secrets_and_supports_legacy_alias() {
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let token = BearerToken::new("clarify-secret-token-1234567890abcdef").unwrap();
    let state = crate::storage::tests::TempDir::new("clarify-estop");
    let backend: Arc<dyn ClarifyBackend> = Arc::new(StubBackend {
        dir: Some(state.path().to_owned()),
        reply: "1. Which endpoint should reject sk-ant-secretvalue1234567890 tokens?\n\
                    2) Should mobile Safari and Android WebView share the same picker?\n\
                    - What regression tests must pass before merge?\n\
                    4. Extra fourth question beyond custom cap"
            .to_string(),
        provider: "anthropic".to_string(),
        model: "claude-haiku-5-5".to_string(),
    });

    let body = json!({
        "prompt": "Audit auth with key sk-ant-secretvalue1234567890",
        "mode": "engineer",
        "depth": "custom",
        "count": 3
    })
    .to_string();

    let request = post_req(
        CLARIFY_PATH,
        Some("clarify-secret-token-1234567890abcdef"),
        &body,
    );
    let unconfigured: Arc<dyn ClarifyBackend> = Arc::new(StubBackend {
        dir: None,
        reply: String::new(),
        provider: String::new(),
        model: String::new(),
    });
    let unavailable = route_with_clarify_backend(
        &request,
        &snap,
        Some(&unconfigured),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(unavailable.status, 503);
    assert_eq!(
        serde_json::from_slice::<Value>(&unavailable.body).unwrap()["error"]["code"],
        "estop_unavailable",
    );
    crate::estop::engage(state.path(), None, Utc::now()).unwrap();
    let paused =
        route_with_clarify_backend(&request, &snap, Some(&backend), Some(&token), Utc::now());
    assert_eq!(paused.status, 503);
    assert_eq!(
        serde_json::from_slice::<Value>(&paused.body).unwrap()["error"]["code"],
        crate::estop::BLOCKED
    );
    crate::estop::clear(state.path()).unwrap();
    let resp =
        route_with_clarify_backend(&request, &snap, Some(&backend), Some(&token), Utc::now());
    assert_eq!(resp.status, 200);
    let raw_text = String::from_utf8(resp.body.clone()).unwrap();
    assert!(!raw_text.contains("sk-ant-secretvalue1234567890"));
    let v: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(v["source"], "live_harness");
    assert_eq!(v["provider"], "anthropic");
    assert_eq!(v["model"], "claude-haiku-5-5");
    assert_eq!(v["question_count"], 3);
    assert_eq!(v["questions"].as_array().unwrap().len(), 3);
}

#[test]
fn clarify_defaults_provider_to_auto_and_honors_explicit_override() {
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let token = BearerToken::new("clarify-secret-token-1234567890abcdef").unwrap();

    let omitted_resp = route_at(
        &post_req(
            CLARIFY_PATH,
            Some("clarify-secret-token-1234567890abcdef"),
            r#"{"prompt":"Generate questions for design"}"#,
        ),
        &snap,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(omitted_resp.status, 200);
    let omitted_json: Value = serde_json::from_slice(&omitted_resp.body).unwrap();
    assert_eq!(omitted_json["provider"], "auto");

    let explicit_resp = route_at(
        &post_req(
            CLARIFY_PATH,
            Some("clarify-secret-token-1234567890abcdef"),
            r#"{"prompt":"Generate questions for design","provider":"codex"}"#,
        ),
        &snap,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(explicit_resp.status, 200);
    let explicit_json: Value = serde_json::from_slice(&explicit_resp.body).unwrap();
    assert_eq!(explicit_json["provider"], "codex");
}
