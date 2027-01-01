use super::*;

#[test]
fn missing_store_returns_unavailable_with_null_counts_never_fake_zeros() {
    let root = temp_root("fw-coach-missing");
    let daemon = root.join("daemon");
    let skill = root.join("skill");
    fs::create_dir_all(&daemon).unwrap();
    fs::create_dir_all(&skill).unwrap();

    let snap = load_snapshot_for_dirs(&daemon, &skill, None).unwrap();
    assert_eq!(snap, CoachLessonsSnapshot::unavailable());
    assert!(!snap.available);
    assert_eq!(snap.active_count, None);
    assert_eq!(snap.approved_count, None);
    assert_eq!(snap.pending_l2_count, None);
    assert!(snap.lessons.is_empty());
    assert!(snap.pending_l2.is_empty());

    let val = serde_json::to_value(&snap).unwrap();
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["available"], false);
    assert!(val["active_count"].is_null());
    assert!(val["approved_count"].is_null());
    assert!(val["pending_l2_count"].is_null());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn projects_active_approved_l2_pending_filters_and_redacts_secrets() {
    let root = temp_root("fw-coach-project");
    let path = root.join("coach-lessons.json");
    let long_claim = "a".repeat(MAX_CLAIM_CHARS + 100);
    let long_note = "n".repeat(MAX_NOTE_CHARS + 80);
    let payload = json!({
        "lessons": [
            {
                "id": "L000001",
                "title": "Run clippy before PR",
                "claim": "Always run cargo clippy with sk-ant-secret1234567890abcdef and https://alice:hunter2@example.com/hook",
                "category": "engineering",
                "level": "L3",
                "state": "active",
                "node_ids": ["gate-core", "review"],
                "verdict": { "note": "Verified on Bearer my_super_secret_token_xyz" }
            },
            {
                "id": "L000002",
                "claim": long_claim,
                "category": "review",
                "tier": "L2",
                "state": "approved",
                "nodes": ["pr-review"],
                "note": long_note
            },
            {
                "id": "L000003",
                "claim": "Owner review needed for api_key=topsecretvalue123",
                "category": "tool-op",
                "state": "l2_pending",
                "node_ids": ["l2-approval"],
                "reasons": ["protected target node", "manual check"]
            },
            {
                "id": "L000004",
                "claim": "Proposed item waiting on verification",
                "category": "test-hygiene",
                "state": "proposed",
                "node_ids": ["unit-tests"]
            }
        ]
    });
    fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();

    let all = load_snapshot_from_path(&path, None).unwrap();
    assert!(all.available);
    assert_eq!(all.active_count, Some(1));
    assert_eq!(all.approved_count, Some(1));
    assert_eq!(all.pending_l2_count, Some(1));
    assert_eq!(all.lessons.len(), 4);
    assert_eq!(all.pending_l2.len(), 1);
    assert_eq!(all.pending_l2[0].id, "L000003");
    assert_eq!(all.pending_l2[0].tier, "L2");
    assert!(all.pending_l2[0].claim.contains("<redacted>"));
    assert!(!all.pending_l2[0].claim.contains("topsecretvalue123"));
    assert_eq!(
        all.pending_l2[0].note.as_deref(),
        Some("protected target node; manual check")
    );

    // Secret redaction on L000001 claim and note.
    let l1 = &all.lessons[0];
    assert!(!l1.claim.contains("sk-ant-secret1234567890abcdef"));
    assert!(!l1.claim.contains("hunter2"));
    assert!(l1.claim.contains("<redacted>"));
    let l1_note = l1.note.as_deref().unwrap();
    assert!(!l1_note.contains("my_super_secret_token_xyz"));
    assert!(l1_note.contains("<redacted>"));

    // Bounds on claim and note on L000002.
    let l2 = &all.lessons[1];
    assert_eq!(l2.claim.chars().count(), MAX_CLAIM_CHARS);
    assert!(l2.claim.ends_with("..."));
    assert_eq!(l2.note.as_deref().unwrap().chars().count(), MAX_NOTE_CHARS);
    assert!(l2.note.as_deref().unwrap().ends_with("..."));

    // State filters keep store counts intact while filtering `lessons`.
    let active_only = load_snapshot_from_path(&path, Some(LessonStateFilter::Active)).unwrap();
    assert_eq!(active_only.active_count, Some(1));
    assert_eq!(active_only.approved_count, Some(1));
    assert_eq!(active_only.pending_l2_count, Some(1));
    assert_eq!(active_only.lessons.len(), 1);
    assert_eq!(active_only.lessons[0].id, "L000001");

    let approved_only = load_snapshot_from_path(&path, Some(LessonStateFilter::Approved)).unwrap();
    assert_eq!(approved_only.lessons.len(), 1);
    assert_eq!(approved_only.lessons[0].id, "L000002");

    let pending_only = load_snapshot_from_path(&path, Some(LessonStateFilter::L2Pending)).unwrap();
    assert_eq!(pending_only.lessons.len(), 1);
    assert_eq!(pending_only.lessons[0].id, "L000003");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn jsonl_event_log_replay_and_lesson_cap_work_fail_closed() {
    let root = temp_root("fw-coach-jsonl");
    let path = root.join("coach-lessons.jsonl");
    let mut lines = vec![
            json!({
                "id": 1, "lesson_id": "L000001", "seq": 1, "kind": "proposed", "actor": "N",
                "payload": {"claim": "First claim", "category": "engineering", "node_ids": ["n1"], "pinned": true}
            }).to_string(),
            json!({
                "id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "M",
                "payload": {"verdict": {"note": "Looks good"}, "pinned": true}
            }).to_string(),
            json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L3", "reasons": []}}).to_string(),
            json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "active", "actor": "coach", "payload": {"pruned": []}}).to_string(),
            json!({"id": 5, "lesson_id": "L000002", "seq": 1, "kind": "proposed", "actor": "N", "payload": {"claim": "Legacy L2 claim", "category": "review", "node_ids": ["owner"]}}).to_string(),
            json!({"id": 6, "lesson_id": "L000002", "seq": 2, "kind": "verified", "actor": "M", "payload": {"verdict": {"note": "Needs owner"}}}).to_string(),
            json!({"id": 7, "lesson_id": "L000002", "seq": 3, "kind": "l2_pending", "actor": "coach", "payload": {"reasons": ["protected node"]}}).to_string(),
        ];
    fs::write(&path, lines.join("\n")).unwrap();

    let snap = load_snapshot_from_path(&path, None).unwrap();
    assert!(snap.available);
    assert_eq!(snap.active_count, Some(1));
    assert_eq!(snap.approved_count, Some(0));
    assert_eq!(snap.pending_l2_count, Some(1));
    assert_eq!(snap.lessons.len(), 2);
    assert_eq!(snap.lessons[0].state, "active");
    assert_eq!(snap.lessons[0].tier, "L3");
    assert_eq!(snap.lessons[0].note.as_deref(), Some("Looks good"));
    assert_eq!(snap.pending_l2.len(), 1);
    assert_eq!(snap.pending_l2[0].id, "L000002");

    // Corrupt transition fails closed.
    lines.push(
            json!({"id": 8, "lesson_id": "L000002", "seq": 4, "kind": "active", "actor": "coach", "payload": {"pruned": []}}).to_string(),
        );
    fs::write(&path, lines.join("\n")).unwrap();
    assert!(load_snapshot_from_path(&path, None).is_err());

    // Cap enforcement at MAX_LESSONS (200) keeps newest 200 while reporting full counts.
    let capped_path = root.join("capped.json");
    let many: Vec<Value> = (1..=205)
        .map(|i| {
            json!({
                "id": format!("L{i:06}"),
                "claim": format!("Lesson claim {i}"),
                "category": "engineering",
                "state": "active",
                "nodes": ["n1"]
            })
        })
        .collect();
    fs::write(&capped_path, serde_json::to_vec(&many).unwrap()).unwrap();
    let capped = load_snapshot_from_path(&capped_path, None).unwrap();
    assert_eq!(capped.active_count, Some(205));
    assert_eq!(capped.lessons.len(), MAX_LESSONS);
    assert_eq!(capped.lessons.first().unwrap().id, "L000006");
    assert_eq!(capped.lessons.last().unwrap().id, "L000205");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn jsonl_and_json_snapshots_reject_excess_history_without_partial_results() {
    let dir = crate::storage::tests::TempDir::new("coach-history-bounds");
    let path = dir.path().join("coach-lessons.jsonl");
    let mut data = String::new();
    for i in 1..=MAX_STORED_LESSONS {
        data.push_str(&format!(
            "{{\"id\":\"L{i:06}\",\"state\":\"active\",\"claim\":\"ok\"}}\n"
        ));
    }
    fs::write(&path, &data).unwrap();
    assert_eq!(
        load_snapshot_from_path(&path, None).unwrap().active_count,
        Some(MAX_STORED_LESSONS)
    );
    data.push_str("{\"id\":\"new\",\"state\":\"active\",\"claim\":\"extra\"}\n");
    fs::write(&path, data).unwrap();
    assert!(load_snapshot_from_path(&path, None).is_err());
    let err =
        snapshot_from_event_values(&vec![Value::Null; MAX_COACH_EVENTS + 1], None).unwrap_err();
    assert_eq!(err.to_string(), "oversized coach event log");
}

#[test]
fn corrupt_and_reparse_paths_fail_closed() {
    let root = temp_root("fw-coach-fail-closed");
    let daemon = root.join("daemon");
    let skill = root.join("skill");
    fs::create_dir_all(&daemon).unwrap();
    fs::create_dir_all(&skill).unwrap();

    // Corrupt JSON fails closed.
    let json_path = daemon.join("coach-lessons.json");
    fs::write(&json_path, b"{not valid json").unwrap();
    assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());

    // Unknown state fails closed.
    fs::write(
        &json_path,
        br#"{"lessons":[{"id":"L1","claim":"c","state":"bogus"}]}"#,
    )
    .unwrap();
    assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
    fs::remove_file(&json_path).unwrap();

    // Reparse point / directory in place of store file fails closed.
    let target = root.join("target-dir");
    fs::create_dir_all(&target).unwrap();
    let redirect = RedirectGuard::new(daemon.join("coach-lessons.json"), &target);
    assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
    drop(redirect);

    // Redirected daemon directory fails closed.
    let link_daemon = root.join("link-daemon");
    let dir_redirect = RedirectGuard::new(link_daemon.clone(), &target);
    assert!(load_snapshot_for_dirs(&link_daemon, &skill, None).is_err());
    drop(dir_redirect);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn query_parser_rejects_invalid_and_duplicate_parameters() {
    assert_eq!(parse_query(None), Ok(None));
    assert_eq!(parse_query(Some("")), Ok(None));
    assert_eq!(
        parse_query(Some("state=active")),
        Ok(Some(LessonStateFilter::Active))
    );
    assert_eq!(
        parse_query(Some("state=approved")),
        Ok(Some(LessonStateFilter::Approved))
    );
    assert_eq!(
        parse_query(Some("state=l2_pending")),
        Ok(Some(LessonStateFilter::L2Pending))
    );
    assert_eq!(parse_query(Some("state=proposed")), Err("invalid_state"));
    assert_eq!(parse_query(Some("state=")), Err("invalid_state"));
    assert_eq!(
        parse_query(Some("other=active")),
        Err("unknown_query_parameter")
    );
    assert_eq!(
        parse_query(Some("state=active&state=approved")),
        Err("duplicate_query_parameter")
    );
    assert_eq!(parse_query(Some("state")), Err("invalid_query"));
}

#[test]
fn replay_enforces_l3_classification_pinning_actor_provider_supersede_and_migration() {
    let base_propose = |id: i64, lid: &str, actor: &str, extra: Value| {
        let mut p = json!({"claim": "Check tests", "category": "engineering", "node_ids": ["n1"]});
        if let (Some(dst), Some(src)) = (p.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        json!({"id": id, "lesson_id": lid, "seq": 1, "kind": "proposed", "actor": actor, "payload": p})
    };

    // Valid adjacent supersede pair succeeds.
    let valid_sup = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "anthropic"})),
        base_propose(2, "L000002", "N", json!({"pinned": true, "provider": "anthropic", "supersedes": "L000001"})),
        json!({"id": 3, "lesson_id": "L000001", "seq": 2, "kind": "rejected", "actor": "N", "payload": {"reason": "superseded", "by": "L000002"}}),
    ];
    let snap = snapshot_from_event_values(&valid_sup, None).unwrap();
    assert_eq!(snap.lessons.len(), 2);
    assert_eq!(snap.lessons[0].state, "rejected");
    assert_eq!(snap.lessons[1].state, "proposed");

    // Non-adjacent / dangling / unpaired supersede cases fail closed.
    let dangling = vec![
        base_propose(1, "L000001", "N", json!({})),
        base_propose(2, "L000002", "N", json!({"supersedes": "L000001"})),
    ];
    assert!(snapshot_from_event_values(&dangling, None).is_err());

    let non_adjacent = vec![
        base_propose(1, "L000001", "N", json!({})),
        base_propose(2, "L000002", "N", json!({"supersedes": "L000001"})),
        base_propose(3, "L000003", "N", json!({})),
        json!({"id": 4, "lesson_id": "L000001", "seq": 2, "kind": "rejected", "actor": "N", "payload": {"reason": "superseded", "by": "L000002"}}),
    ];
    assert!(snapshot_from_event_values(&non_adjacent, None).is_err());

    let unpaired = vec![
        base_propose(1, "L000001", "N", json!({})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "rejected", "actor": "N", "payload": {"reason": "superseded", "by": "L000002"}}),
    ];
    assert!(snapshot_from_event_values(&unpaired, None).is_err());

    // Self-verification and same-provider verification fail closed.
    let self_ver = vec![
        base_propose(1, "L000001", "AgentA", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "agenta", "payload": {"provider": "openai"}}),
    ];
    assert!(snapshot_from_event_values(&self_ver, None).is_err());

    let same_prov = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "Anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"provider": "anthropic"}}),
    ];
    assert!(snapshot_from_event_values(&same_prov, None).is_err());

    // Bogus classified level, L2 -> active, and unpinned -> active fail closed.
    let bad_level = vec![
        base_propose(1, "L000001", "N", json!({})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L99"}}),
    ];
    assert!(snapshot_from_event_values(&bad_level, None).is_err());

    let l2_active = vec![
        base_propose(1, "L000001", "N", json!({})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L2"}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "active", "actor": "coach", "payload": {"pruned": []}}),
    ];
    assert!(snapshot_from_event_values(&l2_active, None).is_err());

    let unpinned_active = vec![
        base_propose(1, "L000001", "N", json!({"pinned": false, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"pinned": true, "provider": "openai"}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L3"}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "active", "actor": "coach", "payload": {"pruned": []}}),
    ];
    assert!(snapshot_from_event_values(&unpinned_active, None).is_err());

    // Valid migrate-l2 approved -> active with empty pruned succeeds; non-empty pruned or wrong state fails.
    let valid_mig = vec![
        base_propose(1, "L000001", "N", json!({})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "l2_pending", "actor": "coach", "payload": {}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "approved", "actor": "owner", "payload": {}}),
        json!({"id": 5, "lesson_id": "L000001", "seq": 5, "kind": "active", "actor": "coach", "payload": {"migrated_from": "approved", "pruned": []}}),
    ];
    assert_eq!(snapshot_from_event_values(&valid_mig, None).unwrap().active_count, Some(1));

    for (idx, alias) in [(0, "O"), (1, "operator")] {
        let mut bad = valid_mig.clone();
        bad[idx]["actor"] = json!(alias);
        assert!(snapshot_from_event_values(&bad, None).is_err());
    }
    for actor in [json!("N"), json!("TC"), json!("coach"), Value::Null] {
        let mut bad = valid_mig.clone();
        bad[3]["actor"] = actor;
        assert!(snapshot_from_event_values(&bad, None).is_err());
    }
    for payload in [
        json!({}),
        json!({"migrated_from":"approved"}),
        json!({"pruned":[]}),
    ] {
        let mut bad = valid_mig.clone();
        bad[4]["payload"] = payload;
        assert!(snapshot_from_event_values(&bad, None).is_err());
    }

    let bad_mig_pruned = vec![
        base_propose(1, "L000001", "N", json!({})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "l2_pending", "actor": "coach", "payload": {}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "approved", "actor": "owner", "payload": {}}),
        json!({"id": 5, "lesson_id": "L000001", "seq": 5, "kind": "active", "actor": "coach", "payload": {"migrated_from": "approved", "pruned": ["L000002"]}}),
    ];
    assert!(snapshot_from_event_values(&bad_mig_pruned, None).is_err());

    let bad_mig_state = vec![
        base_propose(1, "L000001", "N", json!({})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "active", "actor": "coach", "payload": {"migrated_from": "approved", "pruned": []}}),
    ];
    assert!(snapshot_from_event_values(&bad_mig_state, None).is_err());

    // Non-positive or missing event id fails closed.
    let zero_id = vec![base_propose(0, "L000001", "N", json!({}))];
    assert!(snapshot_from_event_values(&zero_id, None).is_err());
    let missing_id = vec![json!({"lesson_id": "L000001", "seq": 1, "kind": "proposed", "actor": "N", "payload": {"claim": "No id"}})];
    assert!(snapshot_from_event_values(&missing_id, None).is_err());

    // Fail-closed L3 activation, shadow_would_activate, no re-classification, and invisible actor/provider checks.
    let active_without_classified = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"pinned": true, "provider": "openai"}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "active", "actor": "coach", "payload": {"pruned": []}}),
    ];
    assert!(snapshot_from_event_values(&active_without_classified, None).is_err());

    let active_missing_pin = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"provider": "openai"}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L3"}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "active", "actor": "coach", "payload": {"pruned": []}}),
    ];
    assert!(snapshot_from_event_values(&active_missing_pin, None).is_err());

    let shadow_missing_classified = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"pinned": true, "provider": "openai"}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "shadow_would_activate", "actor": "coach", "payload": {}}),
    ];
    assert!(snapshot_from_event_values(&shadow_missing_classified, None).is_err());

    let shadow_missing_pin = vec![
        base_propose(1, "L000001", "N", json!({"provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"pinned": true, "provider": "openai"}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L3"}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "shadow_would_activate", "actor": "coach", "payload": {}}),
    ];
    assert!(snapshot_from_event_values(&shadow_missing_pin, None).is_err());

    let shadow_valid = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"pinned": true, "provider": "openai"}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L3"}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "shadow_would_activate", "actor": "coach", "payload": {}}),
    ];
    assert!(snapshot_from_event_values(&shadow_valid, None).is_ok());

    let reclassified = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"pinned": true, "provider": "openai"}}),
        json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L2"}}),
        json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "classified", "actor": "coach", "payload": {"level": "L3"}}),
    ];
    assert!(snapshot_from_event_values(&reclassified, None).is_err());

    let self_ver_invisible = vec![
        base_propose(1, "L000001", "Agent\u{200B}A", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "agent\u{E0061}a", "payload": {"pinned": true, "provider": "openai"}}),
    ];
    assert!(snapshot_from_event_values(&self_ver_invisible, None).is_err());

    let same_prov_invisible = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "Anthro\u{200B}pic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "TC", "payload": {"pinned": true, "provider": "anthro\u{034F}pic"}}),
    ];
    assert!(snapshot_from_event_values(&same_prov_invisible, None).is_err());

    let empty_verifier_actor = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "anthropic"})),
        json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "\u{200B} ", "payload": {"pinned": true, "provider": "openai"}}),
    ];
    assert!(snapshot_from_event_values(&empty_verifier_actor, None).is_err());

    let invisible_proposer_actor = vec![
        base_propose(1, "L000001", "\u{200B}", json!({"pinned": true, "provider": "anthropic"})),
    ];
    assert!(snapshot_from_event_values(&invisible_proposer_actor, None).is_err());

    let invisible_provider = vec![
        base_propose(1, "L000001", "N", json!({"pinned": true, "provider": "\u{200B} "})),
    ];
    assert!(snapshot_from_event_values(&invisible_provider, None).is_err());
}

#[test]
fn validation_strips_invisible_format_chars_rejects_dot_ids_and_truncates_utf8_safely() {
    use super::super::validation::{sanitize_multiline, sanitize_single_line, validate_id};
    assert!(validate_id(".").is_err());
    assert!(validate_id("..").is_err());
    assert!(validate_id("L..1").is_err());
    assert_eq!(validate_id("L000001").unwrap(), "L000001");

    let spoofed = "check\u{200B} \u{202E}tests\u{FEFF} \u{00AD}now";
    assert_eq!(sanitize_single_line(spoofed, 64), "check tests now");
    assert_eq!(sanitize_multiline(spoofed, 64), "check tests now");

    // Full Unicode Cf coverage including Tag characters, CGJ, Arabic controls, interlinear.
    let extended_cf = "a\u{E0061}b\u{034F}c\u{0600}d\u{0605}e\u{06DD}f\u{070F}g\u{08E2}h\u{FFF9}i\u{FFFB}j";
    assert_eq!(sanitize_single_line(extended_cf, 64), "abcdefghij");
    assert_eq!(sanitize_multiline(extended_cf, 64), "abcdefghij");

    // Secret split with invisible Cf chars is stripped FIRST, then redacted.
    let split_secret = "Use sk\u{200B}-ant-secret1234567890abcdef safely";
    let single = sanitize_single_line(split_secret, 128);
    let multi = sanitize_multiline(split_secret, 128);
    assert!(!single.contains("sk-ant-secret1234567890abcdef"));
    assert!(single.contains("<redacted>"));
    assert!(!multi.contains("sk-ant-secret1234567890abcdef"));
    assert!(multi.contains("<redacted>"));

    let multibyte = "🦀日本語テスト".repeat(120);
    let cut = sanitize_multiline(&multibyte, MAX_CLAIM_CHARS);
    assert_eq!(cut.chars().count(), MAX_CLAIM_CHARS);
    assert!(cut.ends_with("..."));
}
