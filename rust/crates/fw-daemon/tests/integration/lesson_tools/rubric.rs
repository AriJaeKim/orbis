use super::*;

#[test]
fn rubric_hold_amend_supersede_and_shadow_and_cap_eviction() {
    let dir = TempDir::new("rubric-cap");
    dir.write(
        "config.json",
        &serde_json::to_string(&enabled_config("on", "enforce", true, 1)).unwrap(),
    );

    let mut proposer = server_for(&dir, Some("N"));
    let mut verifier = server_for(&dir, Some("TC"));

    // Propose L000001.
    let p1 = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Check worktree status before running tests.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "10@abcdef1" }]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(p1["id"], "L000001");

    // Enforce mode without rubric holds L000001 in proposed state.
    let held = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": "L000001",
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
    assert_eq!(held["ok"], true);
    assert_eq!(held["held"], true);
    assert_eq!(held["state"], "proposed");

    // Supersede held L000001 with amended L000002.
    let p2 = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Check clean worktree status before running cargo test.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "10@abcdef1" }],
            "supersedes": "L000001"
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(p2["ok"], true);
    assert_eq!(p2["id"], "L000002");
    assert_eq!(p2["supersedes"], "L000001");

    // L000001 is now rejected (superseded).
    let g1 = call_tool(&mut proposer, GET_TOOL, json!({ "id": "L000001" }))["result"]
        ["structuredContent"]["lesson"]
        .clone();
    assert_eq!(g1["state"], "rejected");
    assert_eq!(g1["superseded_by"], "L000002");

    // Activate L000002 with passing rubric.
    let g2 = call_tool(&mut verifier, GET_TOOL, json!({ "id": "L000002" }))["result"]
        ["structuredContent"]["lesson"]
        .clone();
    let v2 = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": "L000002",
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3"
            },
            "rubric": passing_rubric(&g2)
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(v2["state"], "active");

    // Propose & activate L000003 in same category -> active_cap_per_category=1 prunes L000002.
    let p3 = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Pin dependency versions in Cargo.toml before committing.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "11@1234567" }]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(p3["id"], "L000003");
    let g3 = call_tool(&mut verifier, GET_TOOL, json!({ "id": "L000003" }))["result"]
        ["structuredContent"]["lesson"]
        .clone();
    let v3 = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": "L000003",
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3"
            },
            "rubric": passing_rubric(&g3)
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(v3["state"], "active");
    assert_eq!(v3["pruned"], json!(["L000002"]));
}

#[test]
fn rubric_strict_validation_and_descriptor_limits() {
    let dir = TempDir::new("rubric-strict");
    let mut cfg = enabled_config("on", "enforce", true, 20);
    cfg["workflow_rules"]["coach"]["rubric_limits"] = json!({
        "max_bytes": 8192,
        "note_chars": 200,
        "evidence_ids": 4,
        "claims": 2,
        "claim_evidence_ids": 1
    });
    dir.write("config.json", &serde_json::to_string(&cfg).unwrap());

    let mut proposer = server_for(&dir, Some("N"));
    let mut verifier = server_for(&dir, Some("TC"));

    // Descriptors reflect rubric_limits and only expose check-specific optional keys.
    let tools = rpc(&mut verifier, "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    let verify_spec = tools
        .iter()
        .find(|t| t["name"] == VERIFY_TOOL)
        .expect("verify tool spec");
    let checks_schema =
        &verify_spec["inputSchema"]["properties"]["rubric"]["properties"]["checks"]["properties"];
    assert_eq!(
        checks_schema["claim_support"]["properties"]["claims"]["maxItems"],
        2
    );
    assert_eq!(
        checks_schema["claim_support"]["properties"]["claims"]["items"]["properties"]["index"]["maximum"],
        2
    );
    assert_eq!(
        checks_schema["claim_support"]["properties"]["claims"]["items"]["properties"]["evidence_ids"]
            ["maxItems"],
        1
    );
    assert!(checks_schema["origin_identity"]["properties"]["claims"].is_null());
    assert!(checks_schema["claim_support"]["properties"]["boundary"].is_null());
    assert!(checks_schema["generalizability"]["properties"]["scenario"].is_null());

    // Propose a 1-clause lesson with 1 evidence item.
    let p = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Run clippy before opening a draft PR.",
            "category": "engineering",
            "op": "add_check_step",
            "node_ids": ["rust-gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "1481@abcdef1" }]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(p["ok"], true);
    let lesson = call_tool(&mut verifier, GET_TOOL, json!({ "id": "L000001" }))["result"]
        ["structuredContent"]["lesson"]
        .clone();

    let submit_rubric = |verifier: &mut McpServer, rubric: Value| -> Value {
        call_tool(
            verifier,
            VERIFY_TOOL,
            json!({
                "lesson_id": "L000001",
                "verdict": {
                    "supported": true,
                    "generalizable": true,
                    "duplicates": [],
                    "conflicts": [],
                    "class": "L3"
                },
                "rubric": rubric
            }),
        )["result"]
            .clone()
    };

    // 1. Unknown key in rubric root rejected.
    let mut r = passing_rubric(&lesson);
    r.as_object_mut().unwrap().insert("extra".into(), json!(1));
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);

    // 2. Unknown check in rubric.checks rejected.
    let mut r = passing_rubric(&lesson);
    r["checks"]
        .as_object_mut()
        .unwrap()
        .insert("bogus".into(), json!({}));
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);

    // 3. Unknown key in a check object rejected (boundary on claim_support).
    let mut r = passing_rubric(&lesson);
    r["checks"]["claim_support"]
        .as_object_mut()
        .unwrap()
        .insert("boundary".into(), json!("nope"));
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);

    // 4. result: "pass" with fail/unknown reason_code rejected.
    let mut r = passing_rubric(&lesson);
    r["checks"]["origin_identity"]["reason_code"] = json!("missing");
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);
    let mut r = passing_rubric(&lesson);
    r["checks"]["origin_identity"]["reason_code"] = json!("origin_mismatch");
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);

    // 5. Empty evidence_ids on pass rejected; duplicate evidence_ids rejected; out-of-range ev:2 rejected.
    let mut r = passing_rubric(&lesson);
    r["checks"]["claim_support"]["evidence_ids"] = json!([]);
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);
    let mut r = passing_rubric(&lesson);
    r["checks"]["claim_support"]["evidence_ids"] = json!(["ev:1", "ev:1"]);
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);
    let mut r = passing_rubric(&lesson);
    r["checks"]["claim_support"]["evidence_ids"] = json!(["ev:2"]);
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);

    // 6. Missing claim_support.claims on pass rejected; exceeding claim_evidence_ids rejected.
    let mut r = passing_rubric(&lesson);
    r["checks"]["claim_support"]
        .as_object_mut()
        .unwrap()
        .remove("claims");
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);
    let mut r = passing_rubric(&lesson);
    r["checks"]["claim_support"]["claims"] =
        json!([{ "index": 1, "evidence_ids": ["ev:1", "ev:2"] }]);
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);

    // 7. Missing generalizability.boundary on pass rejected.
    let mut r = passing_rubric(&lesson);
    r["checks"]["generalizability"]
        .as_object_mut()
        .unwrap()
        .remove("boundary");
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);

    // 8. counterexamples fail without note rejected; invalid scenario characters rejected.
    let mut r = passing_rubric(&lesson);
    r["checks"]["counterexamples"] = json!({
        "result": "fail",
        "evidence_ids": ["ev:1"],
        "reason_code": "counterexample_found"
    });
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);
    let mut r = passing_rubric(&lesson);
    r["checks"]["counterexamples"]["scenario"] = json!("bad;scenario$name");
    assert_eq!(submit_rubric(&mut verifier, r)["isError"], true);
}

#[test]
fn supersedes_requires_rubric_hold_and_active_event_records_pruned_and_receipt_paths_work() {
    let dir = TempDir::new("supersede-receipt");
    dir.write(
        "config.json",
        &serde_json::to_string(&enabled_config("on", "enforce", true, 1)).unwrap(),
    );

    let mut proposer = server_for(&dir, Some("N"));
    let mut verifier = server_for(&dir, Some("TC"));

    // 1. Valid local Windows and Unix receipt paths are accepted (not false-positived as secrets).
    let p_win = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Check receipt artifacts after running CORE gate.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["rust-gate"],
            "evidence": [
                { "kind": "receipt", "ref": r"C:\Work\fleet-watch\receipts\pr1481-abcdef1-core-123.json" },
                { "kind": "receipt", "ref": "/tmp/pr1481-abcdef1-core-124.json" }
            ]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(p_win["ok"], true, "receipt paths should pass: {p_win}");
    assert_eq!(p_win["id"], "L000001");

    // 2. Receipt path containing an actual token or PEM key is still refused.
    for bad_ref in [
        r"C:\Work\fleet-watch\sk-testsecret1234567890.json",
        "/tmp/token=supersecret123.json",
        "-----BEGIN PRIVATE KEY-----.json",
    ] {
        let bad = call_tool(
            &mut proposer,
            PROPOSE_TOOL,
            json!({
                "claim": "Unique claim for bad receipt test.",
                "category": "engineering",
                "op": "annotate",
                "node_ids": ["rust-gate"],
                "evidence": [{ "kind": "receipt", "ref": bad_ref }]
            }),
        )["result"]
            .clone();
        assert_eq!(bad["isError"], true, "expected refusal for {bad_ref}");
    }

    // 3. Superseding a proposed lesson that is NOT rubric-held is refused.
    let unheld_sup = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Amended claim without prior rubric hold.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["rust-gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "1481@abcdef1" }],
            "supersedes": "L000001"
        }),
    )["result"]
        .clone();
    assert_eq!(unheld_sup["isError"], true);
    assert!(
        unheld_sup["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("not held")
    );

    // 4. Activate L000001, then L000002 (evicting L000001 under cap=1) and verify active event payload has {"pruned": [...]}.
    let g1 = call_tool(&mut verifier, GET_TOOL, json!({ "id": "L000001" }))["result"]
        ["structuredContent"]["lesson"]
        .clone();
    let v1 = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": "L000001",
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3"
            },
            "rubric": passing_rubric(&g1)
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(v1["state"], "active");

    let p2 = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Verify lockfile integrity after updating workspace crates.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["rust-gate"],
            "evidence": [{ "kind": "pr_sha", "ref": "1481@1234567" }]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(p2["id"], "L000002");
    let g2 = call_tool(&mut verifier, GET_TOOL, json!({ "id": "L000002" }))["result"]
        ["structuredContent"]["lesson"]
        .clone();
    let v2 = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": "L000002",
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3"
            },
            "rubric": passing_rubric(&g2)
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(v2["state"], "active");
    assert_eq!(v2["pruned"], json!(["L000001"]));

    // Inspect persisted coach-lessons.json for active event {"pruned": [...]} and sidecar .oslock file.
    let store_path = dir.path.join("daemon").join("coach-lessons.json");
    let lock_path = dir.path.join("daemon").join(".coach-lessons.json.oslock");
    assert!(lock_path.exists(), "expected sidecar .oslock file");
    let store_doc: Value = serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
    let active_events: Vec<&Value> = store_doc["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "active")
        .collect();
    assert_eq!(active_events.len(), 2);
    assert_eq!(active_events[0]["payload"]["pruned"], json!([]));
    assert_eq!(active_events[1]["payload"]["pruned"], json!(["L000001"]));
}
