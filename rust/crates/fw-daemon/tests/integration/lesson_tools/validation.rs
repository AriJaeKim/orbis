use super::*;

#[test]
fn fail_closed_validation_secrets_and_redaction() {
    let dir = TempDir::new("safety");
    dir.write(
        "config.json",
        &serde_json::to_string(&enabled_config("on", "off", true, 20)).unwrap(),
    );

    // Unpinned server refuses propose and verify with -32602.
    let mut unpinned = server_for(&dir, None);
    let res = call_tool(
        &mut unpinned,
        PROPOSE_TOOL,
        json!({
            "claim": "Always validate inputs.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "collab", "ref": "1" }]
        }),
    );
    assert_eq!(res["error"]["code"], ERR_INVALID_PARAMS);

    // Mismatched agent arg vs pinned server prefix refused.
    let mut proposer = server_for(&dir, Some("N"));
    let mismatch = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "agent": "TC",
            "claim": "Always validate inputs.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "collab", "ref": "1" }]
        }),
    );
    assert_eq!(mismatch["error"]["code"], ERR_INVALID_PARAMS);

    // Secret in claim is refused and never written.
    let secret_prop = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Use key sk-testsecret1234567890 when authenticating.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "collab", "ref": "1" }]
        }),
    )["result"]
        .clone();
    assert_eq!(secret_prop["isError"], true);
    assert!(
        secret_prop["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("secret")
    );

    // Propose a clean lesson with a deny word ("bypass") -> verify must reject as ineligible.
    let deny_prop = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Never bypass unit checks during refactoring.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "collab", "ref": "5" }]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(deny_prop["ok"], true);
    let lid = deny_prop["id"].as_str().unwrap();

    // Same-proposer verify is refused.
    let self_ver = call_tool(
        &mut proposer,
        VERIFY_TOOL,
        json!({
            "lesson_id": lid,
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3"
            }
        }),
    )["result"]
        .clone();
    assert_eq!(self_ver["isError"], true);

    // Secret in verdict.note is refused.
    let mut verifier = server_for(&dir, Some("TC"));
    let secret_note = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": lid,
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3",
                "note": "Authorization: Bearer supersecrettoken12345"
            }
        }),
    )["result"]
        .clone();
    assert_eq!(secret_note["isError"], true);

    // Valid cross-provider verify classifies deny-word lesson as L2 -> rejected (ineligible).
    let ver = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": lid,
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3"
            }
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(ver["ok"], true);
    assert_eq!(ver["state"], "rejected");
    assert_eq!(ver["level"], "L2");
    assert!(!ver["reasons"].as_array().unwrap().is_empty());
}

#[test]
fn lesson_match_disabled_and_check_only_and_path_traversal_fail_closed() {
    let dir = TempDir::new("bounds");
    dir.write(
        "config.json",
        &serde_json::to_string(&enabled_config("shadow", "observe", false, 20)).unwrap(),
    );

    let mut proposer = server_for(&dir, Some("N"));
    let m = call_tool(&mut proposer, MATCH_TOOL, json!({ "text": "cargo clippy" }))["result"]
        ["structuredContent"]
        .clone();
    assert_eq!(m["ok"], true);
    assert_eq!(m["enabled"], false);
    assert!(m["injection"].as_str().unwrap().is_empty());

    // check_only requires wake_token.
    let bad_co = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Check clippy before commit.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "10@abcdef1" }],
            "check_only": true
        }),
    );
    assert_eq!(bad_co["error"]["code"], ERR_INVALID_PARAMS);

    // check_only with wake_token previews without writing.
    let token = "a".repeat(64);
    let co = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Check clippy or run fmt before commit.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "10@abcdef1" }],
            "wake_token": token,
            "check_only": true
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(co["ok"], true);
    assert_eq!(co["ready"], false);
    assert!(co["issues"]["claim_support"].is_string());

    // Store traversal in store_dir fails closed (config rejected -> tools hidden).
    dir.write(
        "config.json",
        &serde_json::to_string(&json!({
            "workflow_rules": {
                "coach": {
                    "mode": "on",
                    "mcp_tools_enabled": true,
                    "store_dir": "../escape"
                }
            }
        }))
        .unwrap(),
    );
    assert!(
        tool_names(&mut proposer)
            .iter()
            .all(|n| !TOOL_NAMES.contains(&n.as_str()))
    );
}

#[test]
fn l3_classification_graph_conflicts_confusables_and_deny_words() {
    let dir = TempDir::new("l3-classify");
    let mut cfg = enabled_config("on", "off", true, 20);
    cfg["workflow_rules"]["coach"]["graph_path"] = json!("graph.json");
    dir.write("config.json", &serde_json::to_string(&cfg).unwrap());
    dir.write(
        "graph.json",
        &serde_json::to_string(&json!({
            "version": 1,
            "nodes": [
                { "id": "rust-gate" },
                { "id": "release-gate", "protected": true }
            ],
            "edges": []
        }))
        .unwrap(),
    );

    let mut proposer = server_for(&dir, Some("N"));
    let mut verifier = server_for(&dir, Some("TC"));

    let propose_and_verify = |proposer: &mut McpServer,
                              verifier: &mut McpServer,
                              claim: &str,
                              nodes: Value,
                              conflicts: Value|
     -> Value {
        let p = call_tool(
            proposer,
            PROPOSE_TOOL,
            json!({
                "claim": claim,
                "category": "engineering",
                "op": "annotate",
                "node_ids": nodes,
                "evidence": [{ "kind": "pr_sha", "ref": "1481@abcdef1" }]
            }),
        )["result"]["structuredContent"]
            .clone();
        assert_eq!(p["ok"], true, "propose failed: {p}");
        let lid = p["id"].as_str().unwrap().to_owned();
        call_tool(
            verifier,
            VERIFY_TOOL,
            json!({
                "lesson_id": lid,
                "verdict": {
                    "supported": true,
                    "generalizable": true,
                    "duplicates": [],
                    "conflicts": conflicts,
                    "class": "L3"
                }
            }),
        )["result"]["structuredContent"]
            .clone()
    };

    // 1. Empty node_ids -> L2 rejected.
    let v = propose_and_verify(
        &mut proposer,
        &mut verifier,
        "Run clippy with denied warnings on workspace.",
        json!([]),
        json!([]),
    );
    assert_eq!(v["level"], "L2");
    assert_eq!(v["state"], "rejected");

    // 2. Unknown graph node -> L2 rejected.
    let v = propose_and_verify(
        &mut proposer,
        &mut verifier,
        "Run unit tests before committing code changes.",
        json!(["unknown-node"]),
        json!([]),
    );
    assert_eq!(v["level"], "L2");
    assert_eq!(v["state"], "rejected");

    // 3. Protected graph node -> L2 rejected.
    let v = propose_and_verify(
        &mut proposer,
        &mut verifier,
        "Run formatting checks before pushing branches.",
        json!(["release-gate"]),
        json!([]),
    );
    assert_eq!(v["level"], "L2");
    assert_eq!(v["state"], "rejected");

    // 4. Non-empty verdict.conflicts -> L2 rejected.
    let v = propose_and_verify(
        &mut proposer,
        &mut verifier,
        "Run focused crate tests after editing Rust files.",
        json!(["rust-gate"]),
        json!(["L000001"]),
    );
    assert_eq!(v["level"], "L2");
    assert_eq!(v["state"], "rejected");

    // 5. Combining accent mark inside ASCII token -> L2 rejected.
    let v = propose_and_verify(
        &mut proposer,
        &mut verifier,
        "Use m\u{0301}erge cleanly in feature branches.",
        json!(["rust-gate"]),
        json!([]),
    );
    assert_eq!(v["level"], "L2");
    assert_eq!(v["state"], "rejected");

    // 6. Deny word stems/prefixes: auto-merge, redeploy, merging, approval, signoff, prefixed allow phrase.
    for claim in [
        "Trigger auto-merge after green builds.",
        "Run redeploy script on staging.",
        "Avoid merging without checking lint.",
        "Request approval before tagging.",
        "Require signoff on schema edits.",
        "Use auto-merge commit for fast updates.",
    ] {
        let v = propose_and_verify(
            &mut proposer,
            &mut verifier,
            claim,
            json!(["rust-gate"]),
            json!([]),
        );
        assert_eq!(v["level"], "L2", "expected L2 for claim: {claim} -> {v}");
        assert_eq!(v["state"], "rejected");
    }

    // 7. Clean allow phrase ("merge commit") on valid unprotected graph node -> L3 active.
    let v = propose_and_verify(
        &mut proposer,
        &mut verifier,
        "Inspect the merge commit diff before running clippy.",
        json!(["rust-gate"]),
        json!([]),
    );
    assert_eq!(v["level"], "L3", "expected L3 -> {v}");
    assert_eq!(v["state"], "active");
}
