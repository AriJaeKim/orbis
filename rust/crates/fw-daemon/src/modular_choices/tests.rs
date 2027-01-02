use super::*;
use crate::{
    http::{
        BearerToken, LoopbackServer, Response, SCHEMA_VERSION, Snapshot, route_with_modular_choices,
    },
    storage::tests::{RedirectFixture, temp_root},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn bearer() -> BearerToken {
    BearerToken::new(TOKEN).unwrap()
}

fn snap_values() -> (Value, Value) {
    (json!({"snapshot_at": "2026-12-09T00:00:00Z"}), json!({}))
}

fn at_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn req_bytes(method: &str, target: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut raw =
        format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n").into_bytes();
    raw.extend_from_slice(body);
    raw
}

fn auth_hdr() -> String {
    format!("Authorization: Bearer {TOKEN}\r\n")
}

fn post_hdr(len: usize) -> String {
    format!(
        "{}Content-Type: application/json\r\nContent-Length: {len}\r\n",
        auth_hdr()
    )
}

fn parsed_body(resp: &Response) -> Value {
    serde_json::from_slice(&resp.body).unwrap()
}

#[test]
fn rag_engine_wire_ids_and_choices_match_spec() {
    let choices = rag_engine_choices();
    let ids: Vec<&str> = choices.iter().map(|c| c.id.as_id()).collect();
    assert_eq!(
        ids,
        vec![
            "hybrid_bge_small",
            "binary_compact_1bit",
            "fts5_keyword_only",
            "external_http",
            "tree_index",
            "hybrid",
            "off",
        ]
    );
    for engine in RagEngineType::ALL {
        let serialized = serde_json::to_string(&engine).unwrap();
        assert_eq!(serialized, format!("\"{}\"", engine.as_id()));
        assert_eq!(RagEngineType::from_id(engine.as_id()), Some(engine));
        let roundtrip: RagEngineType = serde_json::from_str(&serialized).unwrap();
        assert_eq!(roundtrip, engine);
    }
    assert_eq!(RagEngineType::from_id("unknown_engine"), None);
    assert!(RagEngineType::Fts5KeywordOnly.option().is_default);
    assert!(RagEngineType::ExternalHttp.option().requires_url);
    assert!(!RagEngineType::BinaryCompact1Bit.option().requires_url);
}

#[test]
fn external_rag_url_validation_accepts_safe_http_https_and_rejects_unsafe() {
    for valid in [
        "http://127.0.0.1:8080/rag",
        "http://localhost:8080",
        "http://[::1]:8080/v1/search",
        "https://rag.example.com/v1/query",
        "https://[2001:db8::1]/rag",
        "http://203.0.113.5:9000/v1/rag_query",
        "https://rag-node.example.invalid:8443/api/v1/search",
    ] {
        assert!(
            validate_external_rag_url(valid),
            "expected valid URL: {valid}"
        );
    }

    let oversized = format!("https://example.com/{}", "a".repeat(MAX_EXTERNAL_URL_LEN));
    for invalid in [
        "",
        "ftp://example.com/rag",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "ws://127.0.0.1:8080/rag",
        "http://",
        "https:///rag",
        "https://user:pass@example.com/rag",
        "https://user@example.com/rag",
        "https://@example.com/rag",
        "https://example.com:0/rag",
        "https://example.com:66000/rag",
        "https://example.com:/rag",
        "https://example.com/../rag",
        "https://example.com/./rag",
        "https://example.com/%2e%2e/rag",
        "https://example.com/rag?token=opaque",
        "https://example.com/rag#frag",
        "https://example.com/rag\nevil",
        "https://example.com/rag with spaces",
        "https://127.0.0.1\\@example.com",
        "https://-badhost.example.com/rag",
        "https://badhost-.example.com/rag",
        "https://[::::]/rag",
        "http://127.1/rag",
        "http://2130706433/rag",
        "http://0x7f000001/rag",
        oversized.as_str(),
    ] {
        assert!(
            !validate_external_rag_url(invalid),
            "expected invalid URL: {invalid}"
        );
    }
}

#[test]
fn cadence_and_provider_validation_enforce_bounds() {
    for valid_cadence in [
        "60s",
        "5m",
        "15m",
        "2h",
        "1d",
        "365d",
        "*/5 * * * *",
        "0 */2 * * *",
        "0 7 * * *",
        "30 1-5 * * 1-5",
    ] {
        assert!(
            validate_cadence(valid_cadence),
            "expected valid cadence: {valid_cadence}"
        );
    }
    for invalid_cadence in [
        "",
        " 5m",
        "5m ",
        "0s",
        "59s",
        "366d",
        "5w",
        "-5m",
        "1.5h",
        "60 * * * *",
        "* * * *",
        "* * * * * *",
        "0 */2 * * *\n",
        "every day",
    ] {
        assert!(
            !validate_cadence(invalid_cadence),
            "expected invalid cadence: {invalid_cadence}"
        );
    }

    for valid_provider in [
        "auto",
        "claude",
        "codex",
        "gemini",
        "local",
        "colab",
        "qwen4-35b",
    ] {
        assert!(
            validate_loop_provider(valid_provider),
            "expected valid provider: {valid_provider}"
        );
    }
    for invalid_provider in [
        "",
        "Claude",
        "bad provider",
        "../etc",
        "a/b",
        &"a".repeat(33),
    ] {
        assert!(
            !validate_loop_provider(invalid_provider),
            "expected invalid provider: {invalid_provider}"
        );
    }
}

#[test]
fn curated_catalog_splits_exact_improvement_and_autopilot_groups() {
    let improvement_ids: Vec<&str> = LOOP_CATALOG
        .iter()
        .filter(|s| s.category == LoopCategory::Improvement)
        .map(|s| s.id)
        .collect();
    let autopilot_ids: Vec<&str> = LOOP_CATALOG
        .iter()
        .filter(|s| s.category == LoopCategory::Autopilot)
        .map(|s| s.id)
        .collect();

    assert_eq!(
        improvement_ids,
        vec![
            "design_cohesiveness_auditor",
            "ui_design_guide",
            "smart_glasses_perf",
            "rag_quality",
            "docs_links_hygiene",
            "oss_privacy_security",
            "competitor_parity",
            OSS_HARVEST_ID,
            POLYMATH_ID,
        ]
    );
    assert_eq!(
        autopilot_ids,
        vec![
            "dispatch_queue_tick",
            "daemon_meter_health",
            "worktree_cleanup",
            "disk_grants_guard",
            "morning_review_digest",
            CALIBRATION_ID,
            "online_research",
        ]
    );

    let unique: BTreeSet<&str> = LOOP_CATALOG.iter().map(|s| s.id).collect();
    assert_eq!(unique.len(), LOOP_CATALOG.len());
    for spec in LOOP_CATALOG {
        assert!(validate_cadence(spec.default_cadence));
        assert!(validate_loop_provider(spec.default_provider));
    }
}

#[test]
fn atomic_persistence_roundtrips_rag_engine_and_loops_config() {
    let dir = temp_root("fw-modular-choices-persist");
    let store = ModularChoicesStore::new(&dir);

    // Defaults before any write.
    let default_rag = store.load_rag_engine().unwrap();
    assert_eq!(default_rag.engine, RagEngineType::Fts5KeywordOnly);
    assert_eq!(default_rag.external_url, None);
    assert!(!store.rag_engine_path().exists());

    // Persist external_http and reload from a fresh store instance.
    let saved_rag = store
        .set_rag_engine(
            &RagEngineUpdate {
                engine: "external_http".into(),
                external_url: Some("https://rag.example.com:8443/v1/query".into()),
                ..Default::default()
            },
            1_765_200_000_000,
        )
        .unwrap();
    assert_eq!(saved_rag.engine, RagEngineType::ExternalHttp);
    assert_eq!(
        saved_rag.external_url.as_deref(),
        Some("https://rag.example.com:8443/v1/query")
    );
    let reloaded_rag = ModularChoicesStore::new(&dir).load_rag_engine().unwrap();
    assert_eq!(reloaded_rag, saved_rag);

    // Switching to binary_compact_1bit clears external_url.
    let compact = store
        .set_rag_engine(
            &RagEngineUpdate {
                engine: "binary_compact_1bit".into(),
                ..Default::default()
            },
            1_765_200_005_000,
        )
        .unwrap();
    assert_eq!(compact.engine, RagEngineType::BinaryCompact1Bit);
    assert_eq!(compact.external_url, None);

    // Persist loop toggle with cadence + provider override and reload.
    let (updated, _) = store
        .toggle_loop(
            &LoopToggleRequest {
                id: "rag_quality".into(),
                enabled: Some(true),
                cadence: Some(Some("30m".into())),
                provider: Some(Some("gemini".into())),
                ..LoopToggleRequest::default()
            },
            1_765_200_010_000,
        )
        .unwrap();
    assert!(updated.enabled);
    assert_eq!(updated.cadence, "30m");
    assert_eq!(updated.provider, "gemini");
    assert!(updated.has_override);

    let fresh_catalog = ModularChoicesStore::new(&dir)
        .resolved_catalog(None)
        .unwrap();
    let found = fresh_catalog
        .groups
        .improvement
        .iter()
        .find(|l| l.id == "rag_quality")
        .unwrap();
    assert_eq!(found, &updated);

    // Clear cadence + provider overrides back to defaults while keeping enabled=true.
    let (reverted, _) = store
        .toggle_loop(
            &LoopToggleRequest {
                id: "rag_quality".into(),
                enabled: None,
                cadence: Some(None),
                provider: Some(Some(String::new())),
                ..LoopToggleRequest::default()
            },
            1_765_200_020_000,
        )
        .unwrap();
    assert!(reverted.enabled);
    assert_eq!(reverted.cadence, reverted.default_cadence);
    assert_eq!(reverted.provider, reverted.default_provider);

    // Atomic writes leave no stray temp files behind.
    let entries: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(entries.iter().any(|n| n == RAG_ENGINE_FILE_NAME));
    assert!(entries.iter().any(|n| n == LOOPS_CONFIG_FILE_NAME));
    assert!(!entries.iter().any(|n| n.starts_with(".fw-")));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_and_redirected_stores_fail_closed_without_overwriting() {
    // Corrupt rag-engine.json
    let dir = temp_root("fw-modular-choices-corrupt");
    let store = ModularChoicesStore::new(&dir);
    fs::write(store.rag_engine_path(), b"{not valid json").unwrap();
    assert_eq!(
        store.load_rag_engine(),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert_eq!(
        store.set_rag_engine(
            &RagEngineUpdate {
                engine: "off".into(),
                ..Default::default()
            },
            100,
        ),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert_eq!(
        fs::read(store.rag_engine_path()).unwrap(),
        b"{not valid json"
    );

    // Corrupt loops-config.json (unknown loop id persisted)
    let bad_loops = br#"{"schema_version":1,"overrides":{"bogus_loop":{"enabled":true}}}"#;
    fs::write(store.loops_config_path(), bad_loops).unwrap();
    assert_eq!(
        store.load_loops_config(),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert_eq!(
        store.toggle_loop(
            &LoopToggleRequest {
                id: "ui_design_guide".into(),
                enabled: Some(true),
                cadence: None,
                provider: None,
                ..LoopToggleRequest::default()
            },
            100,
        ),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert_eq!(fs::read(store.loops_config_path()).unwrap(), bad_loops);
    let _ = fs::remove_dir_all(&dir);

    // Redirected state_dir (junction / symlink) fails closed without touching target.
    let redirect = RedirectFixture::new("fw-modular-choices-redirect");
    let rstore = ModularChoicesStore::new(&redirect.link);
    assert_eq!(
        rstore.load_rag_engine(),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert_eq!(
        rstore.set_rag_engine(
            &RagEngineUpdate {
                engine: "fts5_keyword_only".into(),
                ..Default::default()
            },
            100,
        ),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert_eq!(
        rstore.load_loops_config(),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert_eq!(
        rstore.toggle_loop(
            &LoopToggleRequest {
                id: "dispatch_queue_tick".into(),
                enabled: Some(false),
                cadence: None,
                provider: None,
                ..LoopToggleRequest::default()
            },
            100,
        ),
        Err(ModularChoicesError::StoreUnavailable)
    );
    assert!(fs::read_dir(&redirect.target).unwrap().next().is_none());
}

#[test]
fn http_rag_engine_routes_enforce_auth_validation_and_persistence() {
    let dir = temp_root("fw-modular-choices-http-rag");
    let store = ModularChoicesStore::new(&dir);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();

    // Auth required.
    let unauth = route_with_modular_choices(
        &req_bytes("GET", RAG_ENGINE_PATH, "", b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(unauth.status, 401);

    // Without configured token, protected routes also fail closed (401).
    let no_tok = route_with_modular_choices(
        &req_bytes("GET", RAG_ENGINE_PATH, "", b""),
        &snap,
        Some(&store),
        None,
        at_now(),
    );
    assert_eq!(no_tok.status, 401);

    // 503 when store is not attached.
    let unavailable = route_with_modular_choices(
        &req_bytes("GET", RAG_ENGINE_PATH, &auth_hdr(), b""),
        &snap,
        None,
        Some(&tok),
        at_now(),
    );
    assert_eq!(unavailable.status, 503);
    assert_eq!(
        parsed_body(&unavailable)["error"]["code"],
        "endpoint_unavailable"
    );

    // GET default engine + all 5 choices.
    let get_default = route_with_modular_choices(
        &req_bytes("GET", RAG_ENGINE_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(get_default.status, 200);
    let body = parsed_body(&get_default);
    assert_eq!(body["schema_version"], SCHEMA_VERSION);
    assert_eq!(body["engine"], "fts5_keyword_only");
    assert_eq!(
        body["choices"].as_array().unwrap().len(),
        RagEngineType::ALL.len()
    );

    // HEAD returns 200 with empty body.
    let head_resp = route_with_modular_choices(
        &req_bytes("HEAD", RAG_ENGINE_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(head_resp.status, 200);
    assert!(head_resp.body.is_empty());

    // Method enforcement (DELETE -> 405).
    let bad_method = route_with_modular_choices(
        &req_bytes("DELETE", RAG_ENGINE_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(bad_method.status, 405);

    // Invalid engine rejected.
    let bad_engine_payload = br#"{"engine":"vector_magic"}"#;
    let bad_engine = route_with_modular_choices(
        &req_bytes(
            "POST",
            RAG_ENGINE_PATH,
            &post_hdr(bad_engine_payload.len()),
            bad_engine_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(bad_engine.status, 400);
    assert_eq!(
        parsed_body(&bad_engine)["error"]["code"],
        "invalid_rag_engine"
    );

    // external_http without URL rejected.
    let missing_url_payload = br#"{"engine":"external_http"}"#;
    let missing_url = route_with_modular_choices(
        &req_bytes(
            "POST",
            RAG_ENGINE_PATH,
            &post_hdr(missing_url_payload.len()),
            missing_url_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(missing_url.status, 400);
    assert_eq!(
        parsed_body(&missing_url)["error"]["code"],
        "external_url_required"
    );

    // external_http with unsafe URL rejected.
    let bad_url_payload = br#"{"engine":"external_http","external_url":"ftp://example.com/rag"}"#;
    let bad_url = route_with_modular_choices(
        &req_bytes(
            "POST",
            RAG_ENGINE_PATH,
            &post_hdr(bad_url_payload.len()),
            bad_url_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(bad_url.status, 400);
    assert_eq!(
        parsed_body(&bad_url)["error"]["code"],
        "invalid_external_url"
    );

    // Valid POST external_http persists and is returned via GET.
    let ok_payload = br#"{"engine":"external_http","external_url":"http://127.0.0.1:8088/v1/rag"}"#;
    let ok_resp = route_with_modular_choices(
        &req_bytes(
            "POST",
            RAG_ENGINE_PATH,
            &post_hdr(ok_payload.len()),
            ok_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(ok_resp.status, 200);
    let ok_body = parsed_body(&ok_resp);
    assert_eq!(ok_body["ok"], true);
    assert_eq!(ok_body["engine"], "external_http");
    assert_eq!(ok_body["external_url"], "http://127.0.0.1:8088/v1/rag");

    let persisted_get = route_with_modular_choices(
        &req_bytes("GET", RAG_ENGINE_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(persisted_get.status, 200);
    assert_eq!(parsed_body(&persisted_get)["engine"], "external_http");

    // Oversized POST body rejected at preflight (413).
    let huge = vec![b'x'; MAX_RAG_ENGINE_BODY_BYTES + 1];
    let too_large = route_with_modular_choices(
        &req_bytes("POST", RAG_ENGINE_PATH, &post_hdr(huge.len()), &huge),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(too_large.status, 413);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn http_rag_engine_switching_all_engines_and_config_validation() {
    let dir = temp_root("fw-modular-choices-rag-switch-all");
    let store = ModularChoicesStore::new(&dir);
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let tok = bearer();
    let post = |payload: Value| {
        let bytes = serde_json::to_vec(&payload).unwrap();
        route_with_modular_choices(
            &req_bytes("POST", RAG_ENGINE_PATH, &post_hdr(bytes.len()), &bytes),
            &snap,
            Some(&store),
            Some(&tok),
            at_now(),
        )
    };
    let get = |path: &str| {
        route_with_modular_choices(
            &req_bytes("GET", path, &auth_hdr(), b""),
            &snap,
            Some(&store),
            Some(&tok),
            at_now(),
        )
    };

    // 1. Switch to hybrid_bge_small with optional bge_model_dir and verify live bge_status.
    let bge = post(json!({
        "engine": "hybrid_bge_small",
        "bge_model_dir": "/opt/models/bge-small"
    }));
    assert_eq!(bge.status, 200);
    let bge_body = parsed_body(&bge);
    assert_eq!(bge_body["engine"], "hybrid_bge_small");
    assert_eq!(bge_body["bge_model_dir"], "/opt/models/bge-small");
    assert!(bge_body["bge_status"].is_object());

    // 2. Switch to binary_compact_1bit and confirm persistence on GET.
    let bin = post(json!({ "engine": "binary_compact_1bit" }));
    assert_eq!(bin.status, 200);
    assert_eq!(parsed_body(&get(RAG_ENGINE_PATH))["engine"], "binary_compact_1bit");

    // 3. Reject cloud metadata URL, ambient API key env var, and out-of-range timeout.
    let imds_url = concat!("http://", "169.254.169.254", "/latest/meta-data");
    let gcp_meta_url = concat!("http://metadata.google.", "internal/v1");
    for (payload, expected_code) in [
        (
            json!({"engine": "external_http", "external_url": imds_url}),
            "invalid_external_url",
        ),
        (
            json!({"engine": "external_http", "external_url": gcp_meta_url}),
            "invalid_external_url",
        ),
        (
            json!({"engine": "external_http", "external_url": "http://127.0.0.1:6333", "external_api_key_env": "OPENAI_API_KEY"}),
            "invalid_external_api_key_env",
        ),
        (
            json!({"engine": "external_http", "external_url": "http://127.0.0.1:6333", "external_timeout_ms": 50}),
            "invalid_external_timeout_ms",
        ),
        (
            json!({"engine": "hybrid_bge_small", "bge_model_dir": "\\\\fileserver\\share\\bge"}),
            "invalid_bge_model_dir",
        ),
        (
            json!({"engine": "hybrid_bge_small", "bge_model_dir": "//fileserver/share/bge"}),
            "invalid_bge_model_dir",
        ),
        (
            json!({"engine": "hybrid_bge_small", "bge_model_dir": "\\/fileserver\\share\\bge"}),
            "invalid_bge_model_dir",
        ),
        (
            json!({"engine": "hybrid_bge_small", "bge_model_dir": "/\\fileserver\\share\\bge"}),
            "invalid_bge_model_dir",
        ),
    ] {
        let resp = post(payload);
        assert_eq!(resp.status, 400, "{expected_code}");
        assert_eq!(parsed_body(&resp)["error"]["code"], expected_code);
    }

    // 4. Save valid external_http with Qdrant adapter + dedicated ORBIS_RAG_KEY_ prefix.
    let ext = post(json!({
        "engine": "external_http",
        "external_url": "http://127.0.0.1:6333",
        "external_adapter": "qdrant",
        "external_collection": "orbis_main",
        "external_api_key_env": "ORBIS_RAG_KEY_QDRANT",
        "external_timeout_ms": 2500
    }));
    assert_eq!(ext.status, 200);
    let ext_get = parsed_body(&get(RAG_ENGINE_PATH));
    assert_eq!(ext_get["engine"], "external_http");
    assert_eq!(ext_get["external_adapter"], "qdrant");
    assert_eq!(ext_get["external_collection"], "orbis_main");
    assert_eq!(ext_get["external_api_key_env"], "ORBIS_RAG_KEY_QDRANT");
    assert_eq!(ext_get["external_timeout_ms"], 2500);

    // 5. Switch through remaining engines cleanly.
    for eng in ["fts5_keyword_only", "tree_index", "hybrid", "off"] {
        let r = post(json!({ "engine": eng }));
        assert_eq!(r.status, 200, "{eng}");
        assert_eq!(parsed_body(&get(RAG_ENGINE_PATH))["engine"], eng);
    }
    let _ = fs::remove_dir_all(&dir);
}


mod loops;

#[test]
fn editable_stores_accept_a_single_utf8_bom() {
    let dir = crate::storage::tests::TempDir::new("modular-bom");
    let store = ModularChoicesStore::new(dir.path());
    let rag = RagEngineConfig {
        updated_at_ms: 123,
        ..Default::default()
    };
    let loops = LoopsConfig {
        updated_at_ms: 456,
        ..Default::default()
    };
    fs::write(
        store.rag_engine_path(),
        format!("\u{feff}{}", serde_json::to_string(&rag).unwrap()),
    )
    .unwrap();
    fs::write(
        store.loops_config_path(),
        format!("\u{feff}{}", serde_json::to_string(&loops).unwrap()),
    )
    .unwrap();
    assert_eq!(store.load_rag_engine().unwrap(), rag);
    assert_eq!(store.load_loops_config().unwrap(), loops);
    fs::write(store.loops_config_path(), "\u{feff}\u{feff}{}").unwrap();
    assert!(store.load_loops_config().is_err());
}
