use super::super::probes::{CliAuthEvidence, probe_cli_presence};
use super::super::provider_rag_handlers::provider_script_next_hint;
use super::super::*;
use super::{StubRag, StubServiceProber, StubTester, TOKEN, auth_hdr, http_get, http_post};
use crate::http::{BearerToken, Snapshot, route_with_live_services};
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn probe_cli_presence_reports_cli_oauth_as_connected_without_api_key() {
    let evidence = |installed, oauth_ready, env_set| CliAuthEvidence {
        installed,
        oauth_ready,
        env_set,
    };
    let oauth = probe_cli_presence("claude", evidence(true, true, false), Instant::now());
    assert!(oauth.ok);
    assert_eq!(oauth.status, "connected");
    assert_eq!(oauth.message, "CLI OAuth sign-in detected.");

    let key = probe_cli_presence("codex", evidence(true, false, true), Instant::now());
    assert!(key.ok, "API key env var stays a fallback");
    assert_eq!(key.status, "connected");

    let neither = probe_cli_presence("gemini", evidence(true, false, false), Instant::now());
    assert!(!neither.ok);
    assert_eq!(neither.status, "auth_required");

    let missing = probe_cli_presence("claude", evidence(false, false, true), Instant::now());
    assert!(!missing.ok);
    assert_eq!(missing.status, "not_installed");
}


#[test]
fn live_gzip_revalidates_only_after_authentication() {
    let status = json!({"padding": "x".repeat(4096)});
    let providers = json!({});
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let token = BearerToken::new(TOKEN).unwrap();
    let services = LiveServices::new().with_rag(Arc::new(StubRag));
    let now = Utc::now();
    let poll = |headers: &str| {
        route_with_live_services(
            &http_get(LIVE_PATH, headers), &snap, Some(&services), Some(&token), now,
        )
    };
    let gzip = format!("{}Accept-Encoding: gzip\r\n", auth_hdr());
    let first = poll(&gzip);
    assert_eq!(first.status, 200);
    assert_eq!(first.header("Content-Encoding"), Some("gzip"));
    let tag = first.header("ETag").unwrap();
    assert!(tag.starts_with("W/\""), "{tag}");
    let condition = format!("If-None-Match: {tag}\r\n");
    assert_eq!(poll(&condition).status, 401);
    let hit = poll(&format!("{gzip}{condition}"));
    assert_eq!(hit.status, 304);
    assert!(hit.body.is_empty());
    assert_eq!(hit.header("ETag"), Some(tag));
    assert_eq!(hit.header("Cache-Control"), Some("no-store"));
    assert_eq!(hit.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(hit.header("Content-Encoding"), None);
    // The weak tag names the content, so it also covers the identity coding.
    let identity = format!("{}Accept-Encoding: gzip;q=0\r\n", auth_hdr());
    assert_eq!(poll(&format!("{identity}{condition}")).status, 304);
    let plain = poll(&identity);
    assert_eq!(plain.status, 200);
    assert_eq!(plain.header("Content-Encoding"), None);
    assert_eq!(plain.header("ETag"), Some(tag));
    let mut decoded = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::GzDecoder::new(first.body.as_slice()), &mut decoded,
    ).unwrap();
    assert_eq!(decoded, plain.body);
}

#[test]
fn live_route_validates_refresh_query() {
    let status = json!({"ok": true});
    let providers = json!({"claude": {"weekly_pct": 50}});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let services = LiveServices::new().with_rag(Arc::new(StubRag));

    // Unauthenticated -> 401
    let unauth = route_with_live_services(
        &http_get(LIVE_PATH, ""),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(unauth.status, 401);

    // Default and explicit refresh
    for path in ["/v1/live", "/v1/live?refresh=1"] {
        let resp = route_with_live_services(
            &http_get(path, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200, "path={path}");
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["mode"], "NATIVE_RUST");
        assert_eq!(body["status"]["ok"], true);
        assert_eq!(body["rag_contents"]["available"], true);
        assert_eq!(body["rag_contents"]["total_files"], 12);
    }

    // Invalid query rejected with 400
    let bad = route_with_live_services(
        &http_get("/v1/live?refresh=maybe", &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(bad.status, 400);
}

#[test]
fn providers_test_enforces_allowlist_and_body_bounds() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let dir = crate::storage::tests::TempDir::new("test-provider");
    let services = LiveServices::new().with_provider_tester(Arc::new(StubTester)).with_daemon_dir(dir.path());

    // Allowed provider on the test route
    {
        let path = PROVIDERS_TEST_PATH;
        let resp = route_with_live_services(
            &http_post(path, br#"{"provider":"claude"}"#, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["provider"], "claude");
        assert_eq!(body["status"], "connected");
    }

    // Unknown provider rejected
    let unknown = route_with_live_services(
        &http_post(
            PROVIDERS_TEST_PATH,
            br#"{"provider":"evil-shell"}"#,
            &auth_hdr(),
        ),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(unknown.status, 400);
    let unknown_body: Value = serde_json::from_slice(&unknown.body).unwrap();
    assert_eq!(unknown_body["error"], "unknown_provider");

    // Extra unknown field rejected by deny_unknown_fields
    let extra = route_with_live_services(
        &http_post(
            PROVIDERS_TEST_PATH,
            br#"{"provider":"claude","cmd":"whoami"}"#,
            &auth_hdr(),
        ),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(extra.status, 400);
}

#[test]
fn file_policy_filters_rag_contents() {
    let dir = crate::storage::tests::temp_root("rag-contents-policy");
    // Disclosure now checks physical existence as well as the configured glob.
    struct Files(crate::rag_indexer::Fixture);
    impl RagBackend for Files {
        fn contents(&self, refresh: bool) -> RagContentsReport {
            let mut report = StubRag.contents(refresh);
            report.files = ["hidden.md", "visible.txt", "missing.txt"]
                .map(|name| json!({"path": self.0.0.join(name)})).to_vec();
            report
        }

        fn probe(&self, terms: &[String]) -> RagProbeReport {
            StubRag.probe(terms)
        }
    }
    let fixture = crate::rag_indexer::Fixture::new();
    let visible = fixture.0.join("visible.txt");
    std::fs::write(&visible, "visible").unwrap();
    std::fs::write(fixture.0.join("hidden.md"), "hidden").unwrap();
    let policy = json!({"allowed_roots":[],"blocked_paths":[],"blocked_globs":["*.md"]});
    std::fs::write(dir.join("file-policy.json"), policy.to_string()).unwrap();
    let services = LiveServices::new().with_rag(Arc::new(Files(fixture)));
    let raw = http_get(RAG_CONTENTS_PATH, &auth_hdr());
    let head = crate::http::parse_head(&raw).unwrap_or_else(|_| panic!("invalid request"));
    let response = respond_rag_contents(&head, Some(&services), Some(&dir));
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["files"], json!([{"path": visible}]));
    assert_eq!(body["sources"], json!([]));
    let probe = http_get("/v1/rag/probe?q=rust", &auth_hdr());
    let probe = crate::http::parse_head(&probe).unwrap_or_else(|_| panic!("invalid probe"));
    for (mode, files, hits) in [("specific", 0, 0), ("exclusions", 1, 0), ("full_access", 2, 1)] {
        let mut saved = policy.clone();
        saved["mode"] = json!(mode);
        std::fs::write(dir.join("file-policy.json"), saved.to_string()).unwrap();
        let response = respond_rag_contents(&head, Some(&services), Some(&dir));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["files"].as_array().unwrap().len(), files);
        let response = respond_rag_probe(&probe, Some(&services), Some(&dir));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["hits"].as_array().unwrap().len(), hits);
    }
}

#[test]
fn rag_contents_and_probe_routes_bound_queries_and_fail_closed() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let services = LiveServices::new().with_rag(Arc::new(StubRag));

    // Contents
    let contents = route_with_live_services(
        &http_get(RAG_CONTENTS_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(contents.status, 200);
    let cbody: Value = serde_json::from_slice(&contents.body).unwrap();
    assert_eq!(cbody["available"], true);
    assert_eq!(cbody["total_chunks"], 140);

    // Probe with percent-encoded query
    let probe = route_with_live_services(
        &http_get("/v1/rag/probe?q=http+routing%20fw_daemon", &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(probe.status, 200);
    let pbody: Value = serde_json::from_slice(&probe.body).unwrap();
    assert_eq!(pbody["available"], true);
    assert_eq!(pbody["terms"], json!(["http", "routing", "fw_daemon"]));
    assert_eq!(pbody["hits"].as_array().unwrap().len(), 1);
    assert_eq!(pbody["savings_pct_est"], 90.0);

    let scoped = route_with_live_services(
        &http_get("/v1/rag/probe?q=http&project=unrelated", &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(scoped.status, 200);
    let body: Value = serde_json::from_slice(&scoped.body).unwrap();
    assert_eq!(body["hits"], json!([]));

    // Oversized query -> 400
    let long_q = format!("/v1/rag/probe?q={}", "a".repeat(MAX_RAG_QUERY_BYTES + 10));
    let too_long = route_with_live_services(
        &http_get(&long_q, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(too_long.status, 400);

    // Fail closed when no RAG backend is configured
    let unconfigured = route_with_live_services(
        &http_get(RAG_CONTENTS_PATH, &auth_hdr()),
        &snap,
        None,
        Some(&token),
        Utc::now(),
    );
    assert_eq!(unconfigured.status, 200);
    let ubody: Value = serde_json::from_slice(&unconfigured.body).unwrap();
    assert_eq!(ubody["available"], false);
}

#[test]
fn local_rag_backend_rejects_traversal_and_reads_file_metadata() {
    let trav = LocalRagBackend::new("../escape/symbols.sqlite3");
    assert!(!trav.contents(false).available);

    let dir = std::env::temp_dir().join(format!(
        "fw-live-rag-test-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let db = dir.join("symbols.sqlite3");
    std::fs::write(&db, b"sqlite-fake-bytes").unwrap();
    let backend = LocalRagBackend::new(&db);
    let report = backend.contents(false);
    assert!(report.available);
    assert_eq!(report.size_bytes, Some(17));
    assert_eq!(report.db_bytes, Some(17));
    assert_eq!(report.wal_bytes, None, "missing -wal is unknown, not 0");
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["db_bytes"], 17);
    assert!(json.get("wal_bytes").is_none());
    assert_eq!(report.index_path.as_deref(), Some("symbols.sqlite3"));
    assert!(!backend.probe(&["foo".to_owned()]).available);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn provider_script_next_hint_offers_update_or_install_for_cli_providers() {
    for provider in ["claude", "codex", "gemini"] {
        assert!(provider_script_next_hint(provider, "connected").is_none());
        let hint = provider_script_next_hint(provider, "not_installed").unwrap();
        assert!(hint.starts_with("Update or install"), "{provider}: {hint}");
    }
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    for (provider, package) in [("codex", "@openai/codex"), ("gemini", "@google/gemini-cli")] {
        let hint = provider_script_next_hint(provider, "not_installed").unwrap();
        assert!(hint.contains(&format!("({npm} install -g {package}@latest)")));
    }
    assert!(
        provider_script_next_hint("claude", "auth_required")
            .unwrap()
            .contains("claude update")
    );
}

#[test]
fn provider_script_route_returns_steps_and_validates_provider() {
    let token = BearerToken::new(TOKEN).unwrap();
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let dir = crate::storage::tests::TempDir::new("script-provider");
    let live = LiveServices {
        daemon_dir: Some(dir.path().to_owned()),
        provider_tester: Some(Arc::new(StubTester)),
        ..LiveServices::default()
    };

    // Connected provider via /v1/providers/script -> next is null.
    let ok_resp = route_with_live_services(
        &http_post(
            PROVIDERS_SCRIPT_PATH,
            br#"{"provider":"claude"}"#,
            &auth_hdr(),
        ),
        &snap,
        Some(&live),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(ok_resp.status, 200);
    let ok_body: Value = serde_json::from_slice(&ok_resp.body).unwrap();
    assert_eq!(ok_body["ok"], true);
    assert_eq!(ok_body["provider"], "claude");
    assert_eq!(ok_body["steps"].as_array().unwrap().len(), 1);
    assert!(ok_body["next"].is_null());

    // Unavailable provider via /v1/providers/script -> returns actionable next hint.
    let down_resp = route_with_live_services(
        &http_post(
            PROVIDERS_SCRIPT_PATH,
            br#"{"provider":"bonsai"}"#,
            &auth_hdr(),
        ),
        &snap,
        Some(&live),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(down_resp.status, 200);
    let down_body: Value = serde_json::from_slice(&down_resp.body).unwrap();
    assert_eq!(down_body["ok"], false);
    assert!(
        down_body["next"]
            .as_str()
            .unwrap()
            .contains(&DEFAULT_BONSAI_PORT.to_string())
    );

    // Unknown provider -> 400.
    let bad = route_with_live_services(
        &http_post(
            PROVIDERS_SCRIPT_PATH,
            br#"{"provider":"evil"}"#,
            &auth_hdr(),
        ),
        &snap,
        Some(&live),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(bad.status, 400);

    // Unauthorized -> 401.
    let unauth = route_with_live_services(
        &http_post(PROVIDERS_SCRIPT_PATH, br#"{"provider":"claude"}"#, ""),
        &snap,
        Some(&live),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(unauth.status, 401);
}


#[test]
fn api_live_returns_injected_service_probes_for_up_and_down_states() {
    let status = json!({"ok": true});
    let providers = json!({"claude": {"weekly_pct": 12}});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let services = LiveServices::new().with_service_prober(Arc::new(StubServiceProber));

    {

        let path = LIVE_PATH;
        let resp = route_with_live_services(
            &http_get(path, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["services"]["bonsai"]["up"], true);
        assert_eq!(body["services"]["bonsai"]["port"], DEFAULT_BONSAI_PORT);
        assert_eq!(body["services"]["bonsai"]["latency_ms"], 1.4);
        assert_eq!(body["services"]["qwen4_local"]["up"], false);
        assert_eq!(body["services"]["qwen4_local"]["port"], DEFAULT_LOCAL_LLM_PORT);
        assert!(body["services"]["qwen4_local"]["latency_ms"].is_null());
        assert_eq!(body["services"]["t3_code"]["up"], true);
        assert_eq!(body["services"]["t3_code"]["port"], DEFAULT_T3_CODE_PORT);
        assert_eq!(body["services"]["t3_code"]["latency_ms"], 2.1);
        assert_eq!(body["services"]["ollama"]["up"], false);
        assert_eq!(body["services"]["ollama"]["port"], DEFAULT_OLLAMA_PORT);
        assert!(body["services"]["ollama"]["latency_ms"].is_null());
    }
}

#[test]
fn local_service_prober_probes_real_loopback_up_and_down_ports() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let up_port = listener.local_addr().unwrap().port();
    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let down_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let probed = LocalServiceProber::probe_ports(
        &[("open_svc", up_port), ("closed_svc", down_port)],
        Duration::from_millis(80),
    );
    assert!(probed["open_svc"].up);
    assert_eq!(probed["open_svc"].port, up_port);
    assert!(probed["open_svc"].latency_ms.is_some());

    assert!(!probed["closed_svc"].up);
    assert_eq!(probed["closed_svc"].port, down_port);
    assert_eq!(probed["closed_svc"].latency_ms, None);
}
