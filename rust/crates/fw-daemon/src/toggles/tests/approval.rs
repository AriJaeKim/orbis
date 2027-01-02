use super::*;

fn sample_signoff(family: &str, head_sha: &str) -> AdversarialReviewSignOff {
    AdversarialReviewSignOff {
        reviewer_family: family.to_owned(),
        head_sha: head_sha.to_owned(),
        verdict_accept: true,
        adversarial: true,
        flaws_found: 2,
        flaws_fixed: 2,
        unresolved_blocking_flaws: 0,
    }
}

#[test]
fn canonical_agent_family_maps_known_and_rejects_unknown() {
    assert_eq!(canonical_agent_family("claude"), Some("claude"));
    assert_eq!(
        canonical_agent_family("Anthropic/Claude-Opus-5-5"),
        Some("claude")
    );
    assert_eq!(canonical_agent_family("sonnet-4"), Some("claude"));
    assert_eq!(canonical_agent_family("haiku"), Some("claude"));
    assert_eq!(canonical_agent_family("fable"), Some("claude"));

    assert_eq!(canonical_agent_family("codex"), Some("codex"));
    assert_eq!(
        canonical_agent_family("openai/gpt-6.3-astra"),
        Some("codex")
    );
    assert_eq!(canonical_agent_family("o1"), Some("codex"));
    assert_eq!(canonical_agent_family("o3-mini"), Some("codex"));
    assert_eq!(canonical_agent_family("o4-mini"), Some("codex"));

    assert_eq!(canonical_agent_family("gemini-4-neon"), Some("gemini"));
    assert_eq!(canonical_agent_family("antigravity"), Some("gemini"));
    assert_eq!(canonical_agent_family("hydrogen"), Some("gemini"));
    assert_eq!(canonical_agent_family("agy"), Some("gemini"));
    assert_eq!(canonical_agent_family("google"), Some("gemini"));
    assert_eq!(canonical_agent_family("carbon"), Some("gemini"));

    assert_eq!(canonical_agent_family("qwen2.5-coder"), Some("local_open"));
    assert_eq!(canonical_agent_family("ollama:llama3"), Some("local_open"));
    assert_eq!(canonical_agent_family("local_open"), Some("local_open"));
    assert_eq!(canonical_agent_family("colab-bonsai"), Some("local_open"));

    assert_eq!(canonical_agent_family(""), None);
    assert_eq!(canonical_agent_family("   "), None);
    assert_eq!(canonical_agent_family("unknown-model"), None);
    assert_eq!(canonical_agent_family("foo1"), None);
    assert_eq!(canonical_agent_family("claude-gemini"), None);
}

#[test]
fn multi_family_approval_policy_enforces_fail_closed_rules() {
    let sha = "abcdef1234567890";
    let default_cfg = MultiFamilyApprovalConfig::default();
    assert!(!default_cfg.enabled);
    assert_eq!(default_cfg.min_distinct_families, 2);
    assert!(default_cfg.require_adversarial);
    assert!(default_cfg.require_flaws_fixed);

    // 1. Default disabled fails closed.
    let cross_family = vec![
        sample_signoff("claude-opus", sha),
        sample_signoff("gemini-4-neon", sha),
    ];
    let disabled = evaluate_multi_family_approval(&default_cfg, sha, &cross_family);
    assert!(!disabled.approved);
    assert_eq!(disabled.reason, "option_disabled");
    assert!(disabled.distinct_families.is_empty());

    let enabled_cfg = MultiFamilyApprovalConfig {
        enabled: true,
        ..Default::default()
    };

    // 2. Empty head SHA fails closed.
    let missing_sha = evaluate_multi_family_approval(&enabled_cfg, "   ", &cross_family);
    assert!(!missing_sha.approved);
    assert_eq!(missing_sha.reason, "missing_head_sha");

    // 3. Same-family duplicates count as 1 family and fail closed for min_distinct_families=2.
    let same_family = vec![
        sample_signoff("claude-opus", sha),
        sample_signoff("claude-sonnet", sha),
    ];
    let same_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &same_family);
    assert!(!same_decision.approved);
    assert_eq!(same_decision.reason, "insufficient_distinct_families");
    assert_eq!(same_decision.distinct_families, vec!["claude".to_owned()]);

    // 4. Cross-family adversarial reviews with flaws found & fixed -> approved: true.
    let ok = evaluate_multi_family_approval(&enabled_cfg, sha, &cross_family);
    assert!(ok.approved);
    assert_eq!(ok.reason, "approved_multi_family_adversarial");
    assert_eq!(
        ok.distinct_families,
        vec!["claude".to_owned(), "gemini".to_owned()]
    );

    // 5. Non-adversarial review rejected when require_adversarial=true.
    let mut non_adversarial = cross_family.clone();
    non_adversarial[1].adversarial = false;
    let non_adv_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &non_adversarial);
    assert!(!non_adv_decision.approved);
    assert_eq!(non_adv_decision.reason, "insufficient_distinct_families");
    assert_eq!(
        non_adv_decision.distinct_families,
        vec!["claude".to_owned()]
    );

    // 6. Unresolved blocking flaw from ANY reviewer blocks approval even if 2 other families accept.
    let mut blocked = cross_family.clone();
    blocked.push(AdversarialReviewSignOff {
        reviewer_family: "codex".to_owned(),
        head_sha: sha.to_owned(),
        verdict_accept: false,
        adversarial: true,
        flaws_found: 1,
        flaws_fixed: 0,
        unresolved_blocking_flaws: 1,
    });
    let blocked_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &blocked);
    assert!(!blocked_decision.approved);
    assert_eq!(blocked_decision.reason, "unresolved_blocking_flaws");

    // 7. Unfixed non-blocking flaws (flaws_fixed < flaws_found) disqualify that signoff.
    let mut unfixed = cross_family.clone();
    unfixed[0].flaws_found = 3;
    unfixed[0].flaws_fixed = 2;
    let unfixed_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &unfixed);
    assert!(!unfixed_decision.approved);
    assert_eq!(unfixed_decision.reason, "insufficient_distinct_families");

    // 8. Stale/mismatched head_sha rejected.
    let mut stale = cross_family;
    stale[1].head_sha = "0000000000000000".to_owned();
    let stale_decision = evaluate_multi_family_approval(&enabled_cfg, sha, &stale);
    assert!(!stale_decision.approved);
    assert_eq!(stale_decision.reason, "insufficient_distinct_families");
    assert_eq!(stale_decision.distinct_families, vec!["claude".to_owned()]);
}

#[test]
fn multi_family_approval_toggles_http_round_trip_and_validation() {
    let root = temp_root("fw-multi-family-approval");
    let store = ToggleStore::new(&root);
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let bearer = bearer();

    // Backward compatibility: legacy toggles.json without multi_family_approval loads defaults.
    let legacy = br#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{},"updated_at_ms":0}"#;
    fs::write(store.path(), legacy).unwrap();

    let get_req = req_bytes("GET", TOGGLES_PATH, &auth_hdr(), b"");
    let get_resp = route_with_toggles(&get_req, &snap, Some(&store), Some(&bearer), at_now());
    assert_eq!(get_resp.status, 200);
    assert_eq!(
        parsed_body(&get_resp)["toggles"]["multi_family_approval"],
        json!({
            "enabled": false,
            "min_distinct_families": 2,
            "require_adversarial": true,
            "require_flaws_fixed": true
        })
    );

    // PATCH updates config and persists.
    let patch_body = json!({
        "multi_family_approval": {
            "enabled": true,
            "min_distinct_families": 3,
            "require_adversarial": true,
            "require_flaws_fixed": true
        }
    })
    .to_string();
    let headers = format!("{}Content-Length: {}\r\n", auth_hdr(), patch_body.len());
    let patch_req = req_bytes("PATCH", TOGGLES_PATH, &headers, patch_body.as_bytes());
    let patch_resp = route_with_toggles(&patch_req, &snap, Some(&store), Some(&bearer), at_now());
    assert_eq!(patch_resp.status, 200);
    assert_eq!(
        parsed_body(&patch_resp)["toggles"]["multi_family_approval"],
        json!({
            "enabled": true,
            "min_distinct_families": 3,
            "require_adversarial": true,
            "require_flaws_fixed": true
        })
    );

    // Reopen store and verify GET returns persisted config.
    let reopened = ToggleStore::new(&root);
    let get_resp2 = route_with_toggles(&get_req, &snap, Some(&reopened), Some(&bearer), at_now());
    assert_eq!(get_resp2.status, 200);
    assert_eq!(
        parsed_body(&get_resp2)["toggles"]["multi_family_approval"]["min_distinct_families"],
        3
    );
    assert_eq!(
        parsed_body(&get_resp2)["toggles"]["multi_family_approval"]["enabled"],
        true
    );

    // Invalid min_distinct_families (1 or 6) -> HTTP 400.
    for bad_min in [1u8, 6u8] {
        let bad_body = json!({
            "multi_family_approval": {
                "min_distinct_families": bad_min
            }
        })
        .to_string();
        let bad_headers = format!("{}Content-Length: {}\r\n", auth_hdr(), bad_body.len());
        let bad_req = req_bytes("PATCH", TOGGLES_PATH, &bad_headers, bad_body.as_bytes());
        let bad_resp =
            route_with_toggles(&bad_req, &snap, Some(&reopened), Some(&bearer), at_now());
        assert_eq!(bad_resp.status, 400, "min_distinct_families={bad_min}");
        assert_eq!(
            parsed_body(&bad_resp)["error"]["code"],
            "invalid_min_distinct_families"
        );
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn blocking_flaws_and_conflicting_verdicts_always_veto() {
    let cfg = MultiFamilyApprovalConfig {
        enabled: true,
        require_flaws_fixed: false,
        ..Default::default()
    };
    let mut reviews = vec![sample_signoff("codex", "a"), sample_signoff("neon", "a")];
    let approved = |rows: &[AdversarialReviewSignOff]| evaluate_multi_family_approval(&cfg, "a", rows).approved;
    assert!(approved(&reviews));
    reviews.push(sample_signoff("claude", "a"));
    reviews[2].unresolved_blocking_flaws = 1;
    assert!(!approved(&reviews));
    for alias in ["astra", "sol", "terra", "luna"] {
        reviews[2] = sample_signoff(alias, "a");
        reviews[2].verdict_accept = false;
        assert!(!approved(&reviews));
        reviews[2].head_sha = "b".into();
        assert!(approved(&reviews));
    }
}
