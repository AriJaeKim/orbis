use super::super::store::{HTTP_BAD_REQUEST, HTTP_OK};
use super::*;
use crate::http::Head;
use chrono::Utc;
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn policy_json_fail_closed_validation_and_atomic_store() {
    let dir = crate::storage::tests::temp_root("fw-dyn-rag-policy");
    let store = RagPolicyStore::new(&dir);

    // Absent file -> defaults cleanly
    let loaded = store.load().expect("default policy");
    assert_eq!(loaded, RagPolicyConfig::default());

    // Reject unknown fields, > 6144 bytes, > 1500ms timeout, invalid project ID, unknown source ID
    let bad_cases = [
        br#"{"schema_version":1,"unknown_key":true}"#.as_slice(),
        br#"{"schema_version":99}"#.as_slice(),
        br#"{"schema_version":1,"max_inject_bytes":8192}"#.as_slice(),
        br#"{"schema_version":1,"stage_timeout_ms":5000}"#.as_slice(),
        br#"{"schema_version":1,"project_overrides":{"../escape":{"enabled":true}}}"#.as_slice(),
        br#"{"schema_version":1,"project_overrides":{"fleet-watch":{"custom_source_ids":["missing"]}}}"#.as_slice(),
        br#"{"schema_version":1,"custom_sources":[{"id":"bad","label":"Bad","engine":"hybrid","endpoint_url":"https://user:pass@example.com/rag"}]}"#.as_slice(),
    ];
    for raw in bad_cases {
        assert!(
            RagPolicyConfig::from_json_bytes(raw).is_err(),
            "expected fail-closed rejection for {}",
            String::from_utf8_lossy(raw)
        );
    }

    // Valid replace persists atomically and reloads identically
    let saved = store
        .replace(
            RagPolicyUpdate {
                schema_version: Some(DYNAMIC_RAG_POLICY_SCHEMA_VERSION),
                rag_auto_inject: Some(true),
                device_tier: DeviceTier::ThinWearable,
                max_inject_bytes: 2_048,
                stage_timeout_ms: 800,
                federated_peer_available: true,
                mode_defaults: default_mode_defaults(),
                project_overrides: BTreeMap::new(),
                custom_sources: Vec::new(),
                pc_indexing_enabled: None,
                pc_roots: None,
                excluded_paths: None,
                updated_at_ms: Some(1_700_000_000_000),
            },
            1_700_000_000_000,
        )
        .expect("replace valid");
    assert_eq!(store.load().expect("reload"), saved);
    let partial = serde_json::from_value(json!({"stage_timeout_ms":800})).unwrap();
    assert!(store.replace(partial, 1_700_000_000_001).unwrap().rag_auto_inject);
    assert!(!RagPolicyConfig::from_json_bytes(br#"{"schema_version":1}"#).unwrap().rag_auto_inject);

    // Corrupt on-disk store fails closed without overwriting
    std::fs::write(store.policy_path(), b"{corrupt").expect("write corrupt");
    assert_eq!(store.load(), Err(RagPolicyError::StoreUnavailable));
    assert_eq!(
        store.replace(
            RagPolicyUpdate {
                schema_version: None,
                rag_auto_inject: Some(true),
                device_tier: DeviceTier::Desktop,
                max_inject_bytes: MAX_RAG_INJECT_BYTES,
                stage_timeout_ms: RAG_STAGE_TIMEOUT_MS,
                federated_peer_available: false,
                mode_defaults: default_mode_defaults(),
                project_overrides: BTreeMap::new(),
                custom_sources: Vec::new(),
                pc_indexing_enabled: None,
                pc_roots: None,
                excluded_paths: None,
                updated_at_ms: None,
            },
            1_700_000_000_001,
        ),
        Err(RagPolicyError::StoreUnavailable)
    );
}

#[test]
fn http_rag_policy_route_reads_validates_and_persists_fail_closed() {
    let dir = crate::storage::tests::temp_root("fw-dyn-rag-http-policy");
    let store = RagPolicyStore::new(&dir);
    let now = Utc::now();

    let make_head = |method: &'static str, body: &'static [u8]| Head {
        tls_group: "unknown",
        secure_cookie: false,
        host: None,
        origin: None,
        method,
        path: DYNAMIC_RAG_POLICY_PATH,
        query: None,
        range: None, if_range: None, if_match: None,
        if_none_match: None,
        if_modified_since: None,
        authorization: None,
        cookie: None,
        accept: None,
        accept_encoding: None,
        last_event_id: None,
        fw_run_id: None,
        content_type: None,
        content_length: None,
        body_start: 0,
        body,
    };

    let get_head = make_head("GET", &[]);
    let get_resp = respond_rag_policy(&get_head, Some(&store), now);
    assert_eq!(get_resp.status, HTTP_OK);
    let get_json: serde_json::Value = serde_json::from_slice(&get_resp.body).expect("json");
    assert_eq!(get_json["ok"], true);
    assert_eq!(get_json["policy"]["rag_auto_inject"], false);
    assert_eq!(get_json["limits"]["max_inject_bytes"], MAX_RAG_INJECT_BYTES);
    assert_eq!(get_json["limits"]["stage_timeout_ms"], RAG_STAGE_TIMEOUT_MS);

    // Invalid PUT (> MAX_RAG_INJECT_BYTES) rejected fail-closed with 400
    let bad_body = br#"{"rag_auto_inject":true,"max_inject_bytes":99999}"#;
    let bad_put = make_head("PUT", bad_body);
    let bad_resp = respond_rag_policy(&bad_put, Some(&store), now);
    assert_eq!(bad_resp.status, HTTP_BAD_REQUEST);

    // Valid PUT updates and persists atomically
    let ok_body = serde_json::to_vec(&json!({
        "rag_auto_inject": false,
        "device_tier": "thin_wearable",
        "max_inject_bytes": 2048,
        "stage_timeout_ms": 900,
        "federated_peer_available": true,
    }))
    .expect("serialize");
    let ok_put = Head {
        body: &ok_body,
        ..make_head("PUT", &[])
    };
    let ok_resp = respond_rag_policy(&ok_put, Some(&store), now);
    assert_eq!(ok_resp.status, HTTP_OK);
    let reloaded = store.load().expect("reload");
    assert!(!reloaded.rag_auto_inject);
    assert_eq!(reloaded.device_tier, DeviceTier::ThinWearable);
    assert_eq!(reloaded.max_inject_bytes, 2_048);
    assert_eq!(reloaded.stage_timeout_ms, 900);
    assert!(reloaded.federated_peer_available);
    assert!(!reloaded.pc_indexing_enabled);

    let invalid = make_head("PUT", br#"{"pc_roots":["relative/path"]}"#);
    assert_eq!(
        respond_rag_policy(&invalid, Some(&store), now).status,
        HTTP_BAD_REQUEST
    );

    let root = dir.to_str().unwrap();
    let exclusion = dir.join("private");
    let body = serde_json::to_vec(&json!({
        "pc_indexing_enabled": true,
        "pc_roots": [root],
        "excluded_paths": [exclusion],
    }))
    .unwrap();
    let put = Head {
        method: "PUT",
        body: &body,
        ..get_head
    };
    assert_eq!(respond_rag_policy(&put, Some(&store), now).status, HTTP_OK);
    // An older caller omitting the new settings must not reset them.
    assert_eq!(
        respond_rag_policy(&ok_put, Some(&store), now).status,
        HTTP_OK
    );
    let saved = store.load().unwrap();
    assert!(saved.pc_indexing_enabled);
    assert_eq!(saved.pc_roots, [root]);
    assert_eq!(saved.excluded_paths, [exclusion.to_str().unwrap()]);
}

#[test]
fn first_enable_and_repeated_root_edits_keep_bounded_unique_withdrawals() {
    let dir = crate::storage::tests::temp_root("fw-dyn-rag-roots");
    let store = RagPolicyStore::new(&dir);
    let update = |roots: Vec<std::path::PathBuf>| {
        serde_json::from_value::<RagPolicyUpdate>(json!({
            "pc_indexing_enabled": true,
            "pc_roots": roots,
        }))
        .unwrap()
    };
    let app = dir.join("app");
    let first = store
        .replace(update(vec![app.clone(), app.join(".")]), 1)
        .unwrap();
    assert!(first.pc_indexing_enabled);
    assert!(store.load().unwrap().withdrawn_roots.is_empty());
    let max = crate::personal_rag::MAX_PATHS_PER_LIST;
    let roots = (0..max).map(|n| dir.join(format!("other{n}"))).collect();
    let next = store.replace(update(roots), 2).unwrap();
    assert_eq!(next.withdrawn_roots, [app.display().to_string()]);
    assert_eq!(
        store.replace(update(Vec::new()), 3),
        Err(RagPolicyError::InvalidInput("too_many_pc_paths"))
    );
    assert_eq!(store.load().unwrap(), next);
    let restored = store.replace(update(vec![app]), 4).unwrap();
    assert_eq!(restored.withdrawn_roots.len(), max);
}
