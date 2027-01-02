#[test]
fn resource_guard_validation_rejects_invalid_values() {
    assert!(ResourceGuards::default().validate().is_ok());

    for bad_ram in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        -10.0,
        100.1,
    ] {
        let guards = ResourceGuards {
            max_ram_pct: bad_ram,
            ..ResourceGuards::default()
        };
        assert_eq!(
            guards.validate(),
            Err(AutoPolicyError::InvalidInput("invalid_max_ram_pct"))
        );
    }

    for bad_disk in [-0.1, -50.0, f64::NAN, f64::INFINITY, 200_000.0] {
        let guards = ResourceGuards {
            min_disk_free_gb: bad_disk,
            ..ResourceGuards::default()
        };
        assert_eq!(
            guards.validate(),
            Err(AutoPolicyError::InvalidInput("invalid_min_disk_free_gb"))
        );
    }

    for bad_prs in [0, 501] {
        let guards = ResourceGuards {
            max_open_prs_per_repo: bad_prs,
            ..ResourceGuards::default()
        };
        assert_eq!(
            guards.validate(),
            Err(AutoPolicyError::InvalidInput(
                "invalid_max_open_prs_per_repo"
            ))
        );
    }

    for bad_local in [0, 33] {
        let guards = ResourceGuards {
            max_concurrent_local_requests: bad_local,
            ..ResourceGuards::default()
        };
        assert_eq!(
            guards.validate(),
            Err(AutoPolicyError::InvalidInput(
                "invalid_max_concurrent_local_requests"
            ))
        );
    }
}

#[test]
fn http_classify_missing_model_reports_heuristic_and_preserves_paths() {
    let dir = TempDir::new("classify-no-weights");
    let store = AutoPolicyStore::new(dir.path());
    #[cfg(feature = "onnx-decision")]
    store
        .model
        .set(crate::decision_model::OnnxGliClassClassifier::load(
            dir.path(),
            None,
            None,
        ))
        .unwrap();
    let payload = br#"{"prompt":"notes","touched_paths":["src/parser.rs"]}"#;
    let response = post_classify(&store, payload);
    assert_eq!(response.status, 200);
    let result = body_json(&response);
    assert_eq!(result, body_json(&post_classify(&store, payload)));
    assert_eq!(result["backend"], "deterministic_heuristic");
    assert_eq!(result.get("confidence"), Some(&serde_json::Value::Null));
    #[cfg(feature = "onnx-decision")]
    assert_eq!(result["fallback_reason"], "model_or_runtime_unavailable");
    #[cfg(not(feature = "onnx-decision"))]
    assert_eq!(result["fallback_reason"], "onnx_feature_disabled");
    assert_eq!(result["suggested_category"], CATEGORY_CODING_REFACTORING);
    let request: ClassifyPromptRequest = serde_json::from_slice(payload).unwrap();
    let route = AutoRoutePolicy::from_stores(
        Some(&store),
        None,
        &request.prompt,
        &request.touched_paths,
        Utc::now(),
    );
    assert_eq!(result["suggested_category"], route.category);
    assert!(!route.is_high_risk);
}

#[test]
fn http_classify_validates_before_inference() {
    let dir = TempDir::new("classify-invalid");
    let store = AutoPolicyStore::new(dir.path());
    for payload in [
        json!({"prompt": "notes", "backend": "local_onnx"}),
        json!({"prompt": "notes", "touched_paths": ["\n"]}),
        json!({"prompt": "x".repeat(MAX_CLASSIFY_PROMPT_LEN + 1)}),
    ] {
        let invalid = post_classify(&store, payload.to_string().as_bytes());
        assert_eq!(invalid.status, 400);
    }
    #[cfg(feature = "onnx-decision")]
    assert!(store.model.get().is_none());
}

#[cfg(feature = "onnx-decision")]
#[test]
fn http_classify_respects_model_byte_limit_before_loading_artifacts() {
    let dir = TempDir::new("classify-model-limit");
    let store = AutoPolicyStore::new(dir.path());
    let prompt = "é".repeat(crate::decision_model::MAX_PROMPT_BYTES / 2 + 1);
    let payload = json!({"prompt": prompt, "touched_paths": ["tests/parser.rs"]});
    let response = post_classify(&store, payload.to_string().as_bytes());
    assert_eq!(response.status, 200);
    let result = body_json(&response);
    assert_eq!(result["suggested_category"], CATEGORY_TESTING_VERIFICATION);
    assert_eq!(result["fallback_reason"], "model_prompt_too_large");
    assert_eq!(result["backend"], "deterministic_heuristic");
    assert_eq!(result.get("confidence"), Some(&serde_json::Value::Null));
    assert!(store.model.get().is_none());
}

#[test]
fn auto_classify_and_routing_keep_touched_path_confirmation_authoritative() {
    let dir = TempDir::new("classify-risk");
    let store = AutoPolicyStore::new(dir.path());
    let request = ClassifyPromptRequest {
        prompt: "notes".into(),
        touched_paths: vec!["src/auth.rs".into()],
    };
    let classified = store.classify_with_backend(&request).unwrap();
    let result = classified.response;
    let route = AutoRoutePolicy::from_stores(
        Some(&store),
        None,
        &request.prompt,
        &request.touched_paths,
        Utc::now(),
    );
    assert_eq!(
        classified.backend,
        crate::decision_model::DecisionBackendKind::Deterministic
    );
    assert_eq!(classified.fallback_reason, Some("high_risk_policy"));
    assert_eq!(classified.confidence, None);
    assert_eq!(result.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);
    assert_eq!(result.suggested_category, route.category);
    assert_eq!(result.matched_rules, ["coder_auth"]);
    assert_eq!(result.matched_rules, route.matched_rules);
    assert!(result.requires_action_confirmation && route.requires_action_confirmation);
    assert!(route.is_high_risk);
    assert_eq!(route.allowed_providers, ["cloud"]);
    #[cfg(feature = "onnx-decision")]
    assert!(
        store.model.get().is_none(),
        "high risk must bypass inference"
    );
}

#[test]
fn http_policy_and_classify_auth_methods_and_fail_closed_corrupt_store() {
    let dir = temp_root("auto-policy-http");
    let store = AutoPolicyStore::new(&dir);
    let token = BearerToken::new(TOKEN).unwrap();
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let now = Utc::now();

    // Unauthenticated requests are rejected with 401
    let unauth_get = route_with_auto_policy(
        &req_bytes("GET", AUTO_POLICY_PATH, "", b""),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(unauth_get.status, 401);

    let unauth_classify = route_with_auto_policy(
        &req_bytes("POST", AUTO_CLASSIFY_PATH, "", b"{\"prompt\":\"hi\"}"),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(unauth_classify.status, 401);

    // Method checks -> 405 with Allow header
    let wrong_method_policy = route_with_auto_policy(
        &req_bytes("DELETE", AUTO_POLICY_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(wrong_method_policy.status, 405);

    let wrong_method_classify = route_with_auto_policy(
        &req_bytes("GET", AUTO_CLASSIFY_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(wrong_method_classify.status, 405);

    // GET & HEAD on /v1/auto/policy
    let get_v1 = route_with_auto_policy(
        &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(get_v1.status, 200);
    let v1_json = body_json(&get_v1);
    assert_eq!(v1_json["policy"]["categories"].as_array().unwrap().len(), 7);
    assert_eq!(v1_json["policy"]["eval_on_add_provider"], true);

    let head_v1 = route_with_auto_policy(
        &req_bytes("HEAD", AUTO_POLICY_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(head_v1.status, 200);

    // PUT /v1/auto/policy updates policy & persists
    let mut policy_obj = v1_json["policy"].clone();
    policy_obj["resource_guards"]["max_ram_pct"] = serde_json::json!(82.5);
    policy_obj["eval_on_add_provider"] = serde_json::json!(false);
    let put_body = serde_json::to_vec(&policy_obj).unwrap();
    let put_resp = route_with_auto_policy(
        &req_bytes(
            "PUT",
            AUTO_POLICY_PATH,
            &json_hdr(put_body.len()),
            &put_body,
        ),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(put_resp.status, 200);
    assert_eq!(
        body_json(&put_resp)["policy"]["resource_guards"]["max_ram_pct"],
        82.5
    );

    // POST /v1/auto/classify classifies high-risk prompt
    let classify_body =
            br#"{"prompt":"Run production deploy via wrangler deploy","touched_paths":["deploy/prod.toml"]}"#;
    let classify_resp = post_classify(&store, classify_body);
    assert_eq!(classify_resp.status, 200);
    let cjson = body_json(&classify_resp);
    assert_eq!(cjson["risk_level"], "high");
    assert_eq!(cjson["backend"], "deterministic_heuristic");
    assert_eq!(cjson["fallback_reason"], "high_risk_policy");
    assert_eq!(cjson.get("confidence"), Some(&serde_json::Value::Null));
    assert_eq!(cjson["requires_action_confirmation"], true);
    assert_eq!(cjson["suggested_category"], "high_risk_sensitive");

    // Corrupt auto-policy.json fails closed (503) and is NEVER overwritten on PUT
    let corrupt = b"{not valid json";
    std::fs::write(store.policy_path(), corrupt).unwrap();
    let failed = post_classify(&store, br#"{"prompt":"notes"}"#);
    assert_eq!(failed.status, 503);
    assert!(body_json(&failed).get("suggested_category").is_none());

    let corrupt_get = route_with_auto_policy(
        &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(corrupt_get.status, 503);

    let corrupt_put = route_with_auto_policy(
        &req_bytes(
            "PUT",
            AUTO_POLICY_PATH,
            &json_hdr(put_body.len()),
            &put_body,
        ),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(corrupt_put.status, 503);
    assert_eq!(std::fs::read(store.policy_path()).unwrap(), corrupt);

    // Redirected/symlinked state dir also fails closed (503)
    let redirect = RedirectFixture::new("auto-policy-redirect");
    let rstore = AutoPolicyStore::new(&redirect.link);
    let r_get = route_with_auto_policy(
        &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
        &snap,
        Some(&rstore),
        Some(&token),
        now,
    );
    assert_eq!(r_get.status, 503);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn loopback_server_serves_auto_policy_and_classify_end_to_end() {
    let dir = temp_root("auto-policy-loopback");
    let skill_dir = dir.join("skills");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let token = BearerToken::new(TOKEN).unwrap();
    let server = LoopbackServer::bind(0, Some(token))
        .expect("bind loopback")
        .with_rw_options(dir.clone(), skill_dir);
    let addr = server.local_addr().unwrap();
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };

    let payload = br#"{"prompt":"Send email to vendor about invoice","touched_paths":[]}"#;
    let raw = req_bytes(
        "POST",
        AUTO_CLASSIFY_PATH,
        &json_hdr(payload.len()),
        payload,
    );
    let buf = send_loopback(addr, &server, &snap, &raw);
    assert!(
        buf.starts_with("HTTP/1.1 200 OK"),
        "unexpected response: {buf}"
    );
    assert!(buf.contains("non_coder_financial"));
    assert!(buf.contains("non_coder_external_comms"));

    let buf2 = send_loopback(
        addr,
        &server,
        &snap,
        &req_bytes("GET", AUTO_POLICY_PATH, &auth_hdr(), b""),
    );
    assert!(
        buf2.starts_with("HTTP/1.1 200 OK"),
        "unexpected response: {buf2}"
    );
    assert!(buf2.contains("high_risk_sensitive"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_auto_policy_without_delegate_mode_or_peer_roles_deserializes_to_defaults() {
    let dir = temp_root("auto-policy-legacy-compat");
    let store = AutoPolicyStore::new(&dir);
    let legacy_json = serde_json::json!({
        "schema_version": 1,
        "high_risk_rules": default_high_risk_rules(),
        "categories": default_task_categories(),
        "resource_guards": {
            "max_ram_pct": 88.0,
            "min_disk_free_gb": 20.0,
            "max_open_prs_per_repo": 8,
            "max_concurrent_local_requests": 2
        },
        "eval_on_add_provider": true,
        "auto_adjust_capabilities": true,
        "updated_at_ms": 12345
    });
    std::fs::write(
        store.policy_path(),
        serde_json::to_vec_pretty(&legacy_json).unwrap(),
    )
    .unwrap();

    let loaded = store
        .load()
        .expect("legacy policy without auto_delegate_mode/peer_roles must load");
    assert_eq!(loaded.auto_delegate_mode, AutoDelegateMode::Smart);
    assert!(loaded.peer_roles.is_empty());
    assert_eq!(loaded.resource_guards.max_concurrent_local_requests, 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peer_roles_validation_enforces_format_and_count_bounds() {
    for bad_id in [
        "",
        "../escape",
        "peer..name",
        ".leadingdot",
        "trailingdot.",
        "bad/slash",
        "bad space",
        "bad\nctrl",
        &"a".repeat(MAX_PEER_ID_LEN + 1),
    ] {
        let mut policy = AutoPolicy::default();
        policy
            .peer_roles
            .insert(bad_id.to_owned(), PeerRole::FullWorker);
        assert_eq!(
            policy.validate(),
            Err(AutoPolicyError::InvalidInput("invalid_peer_id")),
            "expected invalid_peer_id for {bad_id:?}"
        );
    }

    let mut too_many = AutoPolicy::default();
    for idx in 0..=MAX_PEER_ROLES {
        too_many
            .peer_roles
            .insert(format!("peer-{idx}"), PeerRole::TestGateOnly);
    }
    assert_eq!(
        too_many.validate(),
        Err(AutoPolicyError::InvalidInput("too_many_peer_roles"))
    );

    let mut valid = AutoPolicy::default();
    valid
        .peer_roles
        .insert("mac-studio.ts.net".into(), PeerRole::FullWorker);
    valid
        .peer_roles
        .insert("linux_gate-01".into(), PeerRole::TestGateOnly);
    assert!(valid.validate().is_ok());
}
