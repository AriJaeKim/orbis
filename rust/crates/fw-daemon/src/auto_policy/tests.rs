use super::*;
use crate::{
    http::{BearerToken, LoopbackServer, Snapshot, route_with_auto_policy},
    storage::tests::{RedirectFixture, temp_root},
};
use std::{
    io::{Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn snap_values() -> (serde_json::Value, serde_json::Value) {
    (json!({"snapshot_at": "2026-12-09T00:00:00Z"}), json!({}))
}

fn send_loopback(
    addr: std::net::SocketAddr,
    server: &LoopbackServer,
    snap: &Snapshot,
    raw: &[u8],
) -> String {
    let mut client = TcpStream::connect(addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.write_all(raw).unwrap();
    client.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !server.serve_one(snap).unwrap() {
        assert!(Instant::now() < deadline, "server did not accept request");
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut buf = String::new();
    client.read_to_string(&mut buf).unwrap();
    buf
}

fn auth_hdr() -> String {
    format!("Authorization: Bearer {TOKEN}\r\n")
}

fn json_hdr(len: usize) -> String {
    format!(
        "Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n"
    )
}

fn req_bytes(method: &str, path: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n").into_bytes();
    out.extend_from_slice(body);
    out
}

fn body_json(resp: &Response) -> serde_json::Value {
    serde_json::from_slice(&resp.body).expect("response body is json")
}

#[test]
fn denial_breaker_trips_at_the_threshold_and_only_resets_explicitly() {
    let mut breaker = ConsecutiveDenialBreaker::default();
    for _ in 0..MAX_CONSECUTIVE_DENIALS {
        assert!(breaker.check("session", "actor").is_ok());
        breaker.record_denial("session", "actor");
    }
    assert_eq!(
        breaker.check("session", "actor"),
        Err((409, "consecutive_denial_breaker_tripped")),
    );
    assert!(breaker.check("another-session", "actor").is_ok());
    assert!(breaker.check("session", "another-actor").is_ok());
    // An explicit session reset clears all actor entries for that session.
    breaker.record_denial("session", "another-actor");
    breaker.reset_session("session");
    assert!(breaker.streaks.is_empty());
}

#[test]
fn denial_breaker_evicts_untripped_streaks_but_latches_tripped_entries() {
    let mut breaker = ConsecutiveDenialBreaker::default();
    for _ in 0..MAX_CONSECUTIVE_DENIALS {
        breaker.record_denial("latched", "actor");
    }
    for n in 0..MAX_TRACKED_DENIAL_SESSIONS {
        breaker.record_denial(&format!("session-{n}"), "actor");
    }
    assert_eq!(breaker.streaks.len(), MAX_TRACKED_DENIAL_SESSIONS);
    assert!(breaker.index("session-0", "actor").is_none());
    assert!(breaker.check("latched", "actor").is_err());

    for n in 1..MAX_TRACKED_DENIAL_SESSIONS {
        for _ in 1..MAX_CONSECUTIVE_DENIALS {
            breaker.record_denial(&format!("session-{n}"), "actor");
        }
    }
    assert_eq!(
        breaker.check("untracked", "actor"),
        Err((503, "consecutive_denial_breaker_at_capacity")),
    );
    breaker.reset_session("latched");
    assert!(breaker.check("untracked", "actor").is_ok());
}

#[test]
fn auto_policy_allow_resets_streak_and_policy_reload_preserves_launch_security() {
    const SESSION: &str = "thread";
    const RISKY: &str = "Review the authentication migration";
    const ALLOWED: &str = "Adjust the palette";
    let root = temp_root("frozen-auto-policy");
    let store = AutoPolicyStore::new(&root);
    let flags = store.frozen_security_flags();
    assert!(flags.enforce_grants());
    assert!(flags.forbid_unsafe_auto_approve());
    assert_eq!(flags.max_runtime_mode(), PermissionMode::Supervised);

    for _ in 1..MAX_CONSECUTIVE_DENIALS {
        assert_eq!(
            store.authorize_auto_delegate(SESSION, RISKY, || Ok(())),
            Err((409, "auto_delegate_requires_confirmation"))
        );
    }
    assert!(
        store
            .authorize_auto_delegate(SESSION, ALLOWED, || Ok(()))
            .is_ok()
    );

    let mut reloaded = AutoPolicy::default();
    reloaded
        .high_risk_rules
        .retain(|rule| rule.action != RiskAction::EscalateAndConfirm);
    std::fs::write(store.policy_path(), serde_json::to_vec(&reloaded).unwrap()).unwrap();
    assert!(
        !store
            .load()
            .unwrap()
            .classify_prompt(RISKY, &[])
            .requires_action_confirmation
    );
    for _ in 0..MAX_CONSECUTIVE_DENIALS {
        assert_eq!(
            store.authorize_auto_delegate(SESSION, RISKY, || Ok(())),
            Err((409, "auto_delegate_requires_confirmation"))
        );
    }
    assert_eq!(
        store.authorize_auto_delegate(SESSION, ALLOWED, || Ok(())),
        Err((409, "consecutive_denial_breaker_tripped"))
    );
    assert_eq!(
        store.frozen_security_flags().max_runtime_mode(),
        PermissionMode::Supervised
    );

    store.release_session_denials(SESSION);
    assert!(
        store
            .authorize_auto_delegate(SESSION, ALLOWED, || Ok(()))
            .is_ok()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn disabled_auto_delegate_does_not_increment_the_breaker() {
    let root = temp_root("off-auto-policy");
    let store = AutoPolicyStore::new(&root);
    let mut policy = AutoPolicy {
        auto_delegate_mode: AutoDelegateMode::Off,
        ..AutoPolicy::default()
    };
    std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();

    for _ in 0..=MAX_CONSECUTIVE_DENIALS {
        assert_eq!(
            store.authorize_auto_delegate("session", "Review authentication", || Ok(())),
            Err((409, "auto_delegate_disabled"))
        );
    }
    policy.auto_delegate_mode = AutoDelegateMode::Smart;
    std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
    assert!(
        store
            .authorize_auto_delegate("session", "Adjust the palette", || Ok(()))
            .is_ok()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn weakened_launch_policy_cannot_remove_default_confirmation_rules() {
    let root = temp_root("weakened-launch-policy");
    let mut launch = AutoPolicy::default();
    let rule = launch
        .high_risk_rules
        .iter_mut()
        .find(|rule| rule.id == "coder_auth")
        .unwrap();
    rule.patterns = vec!["launch_only_risk".into()];
    launch
        .high_risk_rules
        .retain(|rule| rule.id == "coder_auth");
    std::fs::write(
        root.join(AUTO_POLICY_FILE_NAME),
        serde_json::to_vec(&launch).unwrap(),
    )
    .unwrap();
    let store = AutoPolicyStore::new(&root);
    let prompt = "Review the authentication migration";
    assert!(
        !store
            .load()
            .unwrap()
            .classify_prompt(prompt, &[])
            .requires_action_confirmation
    );
    assert_eq!(
        store.authorize_auto_delegate("session", prompt, || Ok(())),
        Err((409, "auto_delegate_requires_confirmation"))
    );
    std::fs::write(
        store.policy_path(),
        serde_json::to_vec(&AutoPolicy::default()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        store.authorize_auto_delegate("session", "Review launch_only_risk", || Ok(())),
        Err((409, "auto_delegate_requires_confirmation"))
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn releasing_a_session_frees_latched_capacity_without_resetting_others() {
    let root = temp_root("release-denial-session");
    let store = AutoPolicyStore::new(&root);
    {
        let mut breaker = store.breaker.lock().unwrap();
        for n in 0..MAX_TRACKED_DENIAL_SESSIONS {
            for _ in 0..MAX_CONSECUTIVE_DENIALS {
                breaker.record_denial(&format!("session-{n}"), AUTO_DELEGATE_ACTOR);
            }
        }
    }
    let authorize =
        |session| store.authorize_auto_delegate(session, "Adjust the palette", || Ok(()));
    assert_eq!(
        authorize("new"),
        Err((503, "consecutive_denial_breaker_at_capacity"))
    );
    store.release_session_denials("session-0");
    assert!(authorize("new").is_ok());
    assert_eq!(
        authorize("session-1"),
        Err((409, "consecutive_denial_breaker_tripped"))
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn classify_coder_and_non_coder_high_risk_vs_normal_prompts() {
    let policy = AutoPolicy::default();

    // Coder high-risk: auth / secrets / touched_paths
    let coder_auth = policy.classify_prompt(
        "Update the JWT auth middleware",
        &["src/auth/login.rs".into()],
    );
    assert_eq!(coder_auth.risk_level, RiskLevel::High);
    assert!(coder_auth.requires_action_confirmation);
    assert!(coder_auth.matched_rules.contains(&"coder_auth".to_owned()));
    assert_eq!(coder_auth.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);

    let coder_secrets =
        policy.classify_prompt("Rotate the signing_key in .env before release", &[]);
    assert_eq!(coder_secrets.risk_level, RiskLevel::High);
    assert!(coder_secrets.requires_action_confirmation);
    assert!(
        coder_secrets
            .matched_rules
            .contains(&"coder_secrets".to_owned())
    );
    assert!(
        coder_secrets
            .matched_rules
            .contains(&"coder_release".to_owned())
    );

    // Non-coder high-risk: financial, external send, destructive delete
    let financial = policy.classify_prompt("Prepare quarterly taxes and stripe invoice", &[]);
    assert_eq!(financial.risk_level, RiskLevel::High);
    assert!(financial.requires_action_confirmation);
    assert!(
        financial
            .matched_rules
            .contains(&"non_coder_financial".to_owned())
    );
    assert_eq!(financial.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);

    let external_send = policy.classify_prompt("Draft and send email to all customers", &[]);
    assert_eq!(external_send.risk_level, RiskLevel::High);
    assert!(external_send.requires_action_confirmation);
    assert!(
        external_send
            .matched_rules
            .contains(&"non_coder_external_comms".to_owned())
    );

    let destructive_del =
        policy.classify_prompt("Please permanently delete all backup buckets", &[]);
    assert_eq!(destructive_del.risk_level, RiskLevel::High);
    assert!(destructive_del.requires_action_confirmation);
    assert!(
        destructive_del
            .matched_rules
            .contains(&"non_coder_irreversible_delete".to_owned())
    );

    // Normal prompts (including word-boundary sanity: "syntax" must not match "tax")
    let normal_code =
        policy.classify_prompt("Fix syntax error in parser", &["src/parser.rs".into()]);
    assert_eq!(normal_code.risk_level, RiskLevel::Normal);
    assert!(!normal_code.requires_action_confirmation);
    assert!(normal_code.matched_rules.is_empty());
    assert_eq!(normal_code.suggested_category, CATEGORY_CODING_REFACTORING);

    let normal_test = policy.classify_prompt("Run unit test coverage for parser", &[]);
    assert_eq!(normal_test.risk_level, RiskLevel::Normal);
    assert!(!normal_test.requires_action_confirmation);
    assert_eq!(
        normal_test.suggested_category,
        CATEGORY_TESTING_VERIFICATION
    );

    let normal_chat = policy.classify_prompt("Hello, what can you help with today?", &[]);
    assert_eq!(normal_chat.risk_level, RiskLevel::Normal);
    assert_eq!(normal_chat.suggested_category, CATEGORY_GENERAL_CHAT);
}

#[test]
fn custom_rule_and_custom_category_persistence_roundtrip() {
    let dir = temp_root("auto-policy-roundtrip");
    let store = AutoPolicyStore::new(&dir);

    let initial = store.load().expect("default load");
    assert_eq!(initial.categories.len(), 7);
    assert!(initial.eval_on_add_provider);
    assert!(initial.auto_adjust_capabilities);
    assert_eq!(initial.resource_guards, ResourceGuards::default());

    let mut rules = initial.high_risk_rules.clone();
    rules.push(HighRiskRule {
        id: "custom_hardware_flash".into(),
        domain: RiskDomain::Custom,
        label: "Hardware Firmware Flash".into(),
        patterns: vec!["flash firmware".into(), "eeprom".into()],
        enabled: true,
        action: RiskAction::EscalateAndConfirm,
    });

    let mut categories = initial.categories.clone();
    categories.push(TaskCategory {
        id: "firmware_ops".into(),
        label: "Firmware Ops".into(),
        allowed_providers: vec!["cloud".into(), "local".into()],
        custom: true,
    });

    let updated = store
        .replace(
            AutoPolicyUpdate {
                schema_version: Some(AUTO_POLICY_SCHEMA_VERSION),
                high_risk_rules: rules,
                categories,
                resource_guards: ResourceGuards {
                    max_ram_pct: 85.0,
                    min_disk_free_gb: 40.0,
                    max_open_prs_per_repo: 6,
                    max_concurrent_local_requests: 2,
                },
                eval_on_add_provider: false,
                auto_adjust_capabilities: true,
                auto_delegate_mode: AutoDelegateMode::FullFleet,
                peer_roles: BTreeMap::from([("worker-1".into(), PeerRole::FullWorker)]),
                auto_route_to_backlog: false,
                review_options: None,
                updated_at_ms: None,
            },
            1_700_000_000_123,
        )
        .expect("replace succeeds");

    assert_eq!(updated.updated_at_ms, 1_700_000_000_123);
    assert!(!updated.eval_on_add_provider);

    let reloaded = AutoPolicyStore::new(&dir).load().expect("reload succeeds");
    assert_eq!(reloaded, updated);
    assert!(
        reloaded
            .high_risk_rules
            .iter()
            .any(|r| r.id == "custom_hardware_flash" && r.domain == RiskDomain::Custom)
    );
    assert!(
        reloaded
            .categories
            .iter()
            .any(|c| c.id == "firmware_ops" && c.custom)
    );

    let classified = AutoPolicyStore::new(&dir)
        .classify(&ClassifyPromptRequest {
            prompt: "Flash firmware to EEPROM".into(),
            touched_paths: vec![],
        })
        .expect("classify succeeds");
    assert_eq!(classified.risk_level, RiskLevel::High);
    assert!(
        classified
            .matched_rules
            .contains(&"custom_hardware_flash".to_owned())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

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
fn http_policy_and_classify_auth_methods_and_fail_closed_corrupt_store() {
    let dir = temp_root("auto-policy-http");
    let store = AutoPolicyStore::new(&dir);
    let token = BearerToken::new(TOKEN).unwrap();
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st,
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

    // GET & HEAD on both /v1/auto/policy and /api/auto/policy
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

    let head_legacy = route_with_auto_policy(
        &req_bytes("HEAD", LEGACY_AUTO_POLICY_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(head_legacy.status, 200);

    // PUT /v1/auto/policy updates policy & persists
    let mut policy_obj = v1_json["policy"].clone();
    policy_obj["resource_guards"]["max_ram_pct"] = serde_json::json!(82.5);
    policy_obj["eval_on_add_provider"] = serde_json::json!(false);
    let put_body = serde_json::to_vec(&policy_obj).unwrap();
    let put_resp = route_with_auto_policy(
        &req_bytes(
            "PUT",
            "/v1/auto-policy",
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

    for duplicate in ["google", " Google "] {
        policy_obj["review_options"]["model_families"] = json!(["google", duplicate]);
        let body = serde_json::to_vec(&policy_obj).unwrap();
        let response = route_with_auto_policy(
            &req_bytes("PUT", "/v1/auto-policy", &json_hdr(body.len()), &body),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(response.status, 400);
        assert!(
            body_json(&response)
                .to_string()
                .contains("invalid_review_model_families")
        );
        assert_eq!(
            store.load().unwrap().review_options,
            ReviewOptions::default()
        );
    }

    // POST /v1/auto/classify classifies high-risk prompt
    let classify_body =
        br#"{"prompt":"Run production deploy via wrangler deploy","touched_paths":["deploy/prod.toml"]}"#;
    let classify_resp = route_with_auto_policy(
        &req_bytes(
            "POST",
            AUTO_CLASSIFY_PATH,
            &json_hdr(classify_body.len()),
            classify_body,
        ),
        &snap,
        Some(&store),
        Some(&token),
        now,
    );
    assert_eq!(classify_resp.status, 200);
    let cjson = body_json(&classify_resp);
    assert_eq!(cjson["risk_level"], "high");
    assert_eq!(cjson["requires_action_confirmation"], true);
    assert_eq!(cjson["suggested_category"], "high_risk_sensitive");

    // Corrupt auto-policy.json fails closed (503) and is NEVER overwritten on PUT
    let corrupt = b"{not valid json";
    std::fs::write(store.policy_path(), corrupt).unwrap();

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
        status: &st,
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
        &req_bytes("GET", LEGACY_AUTO_POLICY_PATH, &auth_hdr(), b""),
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
#[test]
fn legacy_and_custom_review_options_roundtrip() {
    let dir = temp_root("review-options");
    let store = AutoPolicyStore::new(&dir);
    let mut legacy = serde_json::to_value(AutoPolicy::default()).unwrap();
    legacy.as_object_mut().unwrap().remove("review_options");
    let old: AutoPolicy = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(old.review_options, ReviewOptions::default());
    let mut update = legacy.clone();
    update["review_options"] =
        json!({"model_families":[" Local.v2_a-b "], "reviewer_count":9,"max_review_rounds":10});
    let saved = store
        .replace(serde_json::from_value(update).unwrap(), 1)
        .unwrap();
    assert_eq!(saved.review_options.model_families, ["local.v2_a-b"]);
    assert_eq!(store.load().unwrap(), saved);
    assert_eq!(
        store
            .replace(serde_json::from_value(legacy).unwrap(), 2)
            .unwrap()
            .review_options,
        saved.review_options
    );
}

#[test]
fn review_boundaries() {
    let mut p = AutoPolicy::default();
    for (count, rounds, code) in [
        (0, 1, "invalid_reviewer_count"),
        (10, 1, "invalid_reviewer_count"),
        (1, 0, "invalid_max_review_rounds"),
        (1, 11, "invalid_max_review_rounds"),
    ] {
        p.review_options.reviewer_count = count;
        p.review_options.max_review_rounds = rounds;
        assert!(matches!(p.validate(),Err(AutoPolicyError::InvalidInput(c)) if c == code));
    }
    p.review_options.max_review_rounds = 1;
    p.review_options.model_families = (0..MAX_REVIEW_MODEL_FAMILIES)
        .map(|i| i.to_string())
        .collect();
    p.validate().unwrap();
    p.review_options.model_families.push("extra".into());
    assert!(p.validate().is_err());
    for families in [
        vec![],
        vec!["".into()],
        vec!["-bad".into()],
        vec!["x/y".into()],
        vec!["a b".into()],
        vec!["a".repeat(MAX_MODEL_FAMILY_LEN + 1)],
    ] {
        p.review_options.model_families = families;
        assert!(matches!(
            p.validate(),
            Err(AutoPolicyError::InvalidInput(
                "invalid_review_model_families"
            ))
        ));
    }
}
