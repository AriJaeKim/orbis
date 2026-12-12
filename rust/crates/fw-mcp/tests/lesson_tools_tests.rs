use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS};
use fw_mcp::tools::lesson_tools::{
    GET_TOOL, LIST_TOOL, MATCH_TOOL, PROPOSE_TOOL, SEARCH_TOOL, STATUS_TOOL, TOOL_NAMES,
    VERIFY_TOOL,
};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("fw-mcp-lessons-{label}-{pid}-{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let target = self.path.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&target, content).expect("write fixture file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rpc(server: &mut McpServer, method: &str, params: Value) -> Value {
    server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        }))
        .expect("rpc response")
}

fn call_tool(server: &mut McpServer, name: &str, arguments: Value) -> Value {
    rpc(
        server,
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

fn tool_names(server: &mut McpServer) -> Vec<String> {
    rpc(server, "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

fn enabled_config(mode: &str, rubric_mode: &str, match_enabled: bool, active_cap: usize) -> Value {
    json!({
        "workflow_rules": {
            "coach": {
                "mode": mode,
                "mcp_tools_enabled": true,
                "rubric_mode": rubric_mode,
                "active_cap_per_category": active_cap,
                "verifiers": ["TC"],
                "providers": {
                    "N": "gemini",
                    "TC": "openai",
                    "G2": "gemini"
                },
                "lesson_match": {
                    "enabled": match_enabled,
                    "limit": 5,
                    "max_chars": 2000,
                    "near_duplicates": 3,
                    "near_duplicate_similarity": 0.5
                }
            }
        }
    })
}

fn server_for(dir: &TempDir, pinned: Option<&str>) -> McpServer {
    let mut cfg = ServerConfig::new(dir.path.clone());
    cfg.pinned_agent = pinned.map(ToOwned::to_owned);
    cfg.fixed_now = Some(1_760_000_000.0);
    McpServer::new(cfg)
}

fn passing_rubric(lesson: &Value) -> Value {
    let clause_count = lesson["claim_clauses"]
        .as_array()
        .map_or(1, |a| a.len().max(1));
    let claims: Vec<Value> = (1..=clause_count)
        .map(|idx| json!({ "index": idx, "evidence_ids": ["ev:1"] }))
        .collect();
    json!({
        "schema_version": 1,
        "proposal_id": lesson["id"],
        "proposal_origin_sha256": lesson["proposal_origin_sha256"],
        "expected_proposal_seq": lesson["events"],
        "checks": {
            "origin_identity": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "origin_matches",
                "note": "verified"
            },
            "claim_support": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "claims_supported",
                "note": "supported",
                "claims": claims
            },
            "policy_scope": {
                "result": "pass",
                "evidence_ids": ["srv:policy"],
                "reason_code": "within_scope",
                "note": "in scope"
            },
            "generalizability": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "boundary_supported",
                "boundary": "Rust workspace crates"
            },
            "counterexamples": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "none_found",
                "scenario": "core",
                "note": "Before: failed lint\nAfter: clippy passed"
            }
        }
    })
}

#[test]
fn tools_list_gates_lesson_tools_by_config_and_pin() {
    let dir = TempDir::new("gating");

    // 1. No coach config -> 0 lesson tools advertised, call rejected as unknown tool.
    let mut s = server_for(&dir, Some("TC"));
    let names = tool_names(&mut s);
    assert!(TOOL_NAMES.iter().all(|t| !names.iter().any(|n| n == t)));
    let err = call_tool(&mut s, STATUS_TOOL, json!({}));
    assert_eq!(err["error"]["code"], ERR_INVALID_PARAMS);

    // 2. Enabled, unpinned -> 5 read tools only.
    dir.write(
        "config.json",
        &serde_json::to_string(&enabled_config("on", "enforce", true, 20)).unwrap(),
    );
    let mut unpinned = server_for(&dir, None);
    let names_unpinned = tool_names(&mut unpinned);
    for read_tool in [STATUS_TOOL, LIST_TOOL, GET_TOOL, SEARCH_TOOL, MATCH_TOOL] {
        assert!(names_unpinned.iter().any(|n| n == read_tool));
    }
    assert!(!names_unpinned.iter().any(|n| n == PROPOSE_TOOL));
    assert!(!names_unpinned.iter().any(|n| n == VERIFY_TOOL));

    // 3. Pinned non-verifier (N) -> 5 read tools + lesson_propose.
    let mut proposer = server_for(&dir, Some("N"));
    let names_proposer = tool_names(&mut proposer);
    assert!(names_proposer.iter().any(|n| n == PROPOSE_TOOL));
    assert!(!names_proposer.iter().any(|n| n == VERIFY_TOOL));

    // 4. Pinned verifier (TC) -> all 7 tools.
    let mut verifier = server_for(&dir, Some("TC"));
    let names_verifier = tool_names(&mut verifier);
    for t in TOOL_NAMES {
        assert!(names_verifier.iter().any(|n| n == t), "missing {t}");
    }
}

#[test]
fn full_lifecycle_across_all_seven_lesson_tools() {
    lifecycle(false);
}

#[test]
fn sqlite_lifecycle_reaches_daemon_and_prompt_hook() {
    lifecycle(true);
}

fn lifecycle(sqlite: bool) {
    let dir = TempDir::new("lifecycle");
    let mut config = enabled_config("on", "enforce", true, 20);
    if sqlite {
        config["workflow_rules"]["coach"]["store_file"] = json!("lessons.sqlite3");
    }
    dir.write("config.json", &serde_json::to_string(&config).unwrap());

    let mut proposer = server_for(&dir, Some("N"));
    let mut verifier = server_for(&dir, Some("TC"));

    // 1. lesson_status on empty store.
    let st0 = call_tool(&mut proposer, STATUS_TOOL, json!({}))["result"]["structuredContent"]
        .clone();
    assert_eq!(st0["ok"], true);
    assert_eq!(st0["mode"], "on");
    assert_eq!(st0["lessons"], 0);
    assert_eq!(st0["log_head"]["events"], 0);

    // 2. lesson_propose creates L000001.
    let prop = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Run cargo clippy with warnings denied before opening a draft PR.",
            "category": "engineering",
            "op": "add_check_step",
            "node_ids": ["rust-gate"],
            "evidence": [
                { "kind": "pr_sha", "ref": "1473@01c0939" }
            ]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(prop["ok"], true);
    assert_eq!(prop["id"], "L000001");
    assert_eq!(prop["state"], "proposed");
    assert_eq!(prop["proposer"], "N");

    // Duplicate proposal is refused with existing id.
    let dup = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Run cargo clippy with warnings denied before opening a draft PR.",
            "category": "engineering",
            "op": "add_check_step",
            "node_ids": ["rust-gate"],
            "evidence": [
                { "kind": "collab", "ref": "42" }
            ]
        }),
    )["result"]
        .clone();
    assert_eq!(dup["isError"], true);
    assert_eq!(dup["structuredContent"]["existing"], "L000001");

    // 3. lesson_list & lesson_get.
    let listed = call_tool(&mut proposer, LIST_TOOL, json!({ "state": "proposed" }))["result"]
        ["structuredContent"]
        .clone();
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["lessons"].as_array().unwrap().len(), 1);

    let got = call_tool(&mut verifier, GET_TOOL, json!({ "id": "L000001" }))["result"]
        ["structuredContent"]
        .clone();
    assert_eq!(got["ok"], true);
    let lesson = &got["lesson"];
    assert_eq!(lesson["id"], "L000001");
    assert!(lesson["proposal_origin_sha256"].as_str().unwrap().len() == 64);
    assert!(!lesson["claim_clauses"].as_array().unwrap().is_empty());

    // 4. lesson_verify activates L000001 to active (L3) when rubric passes.
    let ver = call_tool(
        &mut verifier,
        VERIFY_TOOL,
        json!({
            "lesson_id": "L000001",
            "verdict": {
                "supported": true,
                "generalizable": true,
                "duplicates": [],
                "conflicts": [],
                "class": "L3",
                "note": "Verified against clippy gate."
            },
            "rubric": passing_rubric(lesson)
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(ver["ok"], true);
    assert_eq!(ver["state"], "active");
    assert_eq!(ver["level"], "L3");
    assert_eq!(ver["rubric"]["decision"], "passed");

    // 5. Propose a second lesson linked via relates_to for edge testing.
    let prop2 = call_tool(
        &mut proposer,
        PROPOSE_TOOL,
        json!({
            "claim": "Run focused cargo test targets after clippy succeeds.",
            "category": "engineering",
            "op": "annotate",
            "node_ids": ["rust-gate"],
            "evidence": [{ "kind": "collab", "ref": "99" }],
            "relates_to": ["L000001"]
        }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(prop2["ok"], true);
    assert_eq!(prop2["id"], "L000002");

    // 6. lesson_search returns ranked results with typed edges.
    let search = call_tool(
        &mut proposer,
        SEARCH_TOOL,
        json!({ "query": "cargo clippy warnings", "limit": 5 }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(search["ok"], true);
    let results = search["results"].as_array().unwrap();
    assert!(!results.is_empty());
    assert_eq!(results[0]["id"], "L000001");
    let edges = results[0]["edges"].as_array().unwrap();
    assert!(edges
        .iter()
        .any(|e| e["src"] == "L000002" && e["kind"] == "relates_to" && e["dst"] == "L000001"));

    // 7. lesson_match matches only live lessons and builds bounded injection block.
    let matched = call_tool(
        &mut proposer,
        MATCH_TOOL,
        json!({ "text": "Need to run cargo clippy before opening PR", "max_chars": 500 }),
    )["result"]["structuredContent"]
        .clone();
    assert_eq!(matched["ok"], true);
    assert_eq!(matched["enabled"], true);
    assert_eq!(matched["matches"].as_array().unwrap().len(), 1);
    assert_eq!(matched["matches"][0]["id"], "L000001");
    let inj = matched["injection"].as_str().unwrap();
    assert!(inj.starts_with("## Coach lessons\n"));
    assert!(inj.contains("L000001"));
    assert!(inj.chars().count() <= 500);

    // Status reflects 1 active + 1 proposed.
    let st1 = call_tool(&mut proposer, STATUS_TOOL, json!({}))["result"]["structuredContent"]
        .clone();
    assert_eq!(st1["lessons"], 2);
    assert_eq!(st1["states"]["active"], 1);
    assert_eq!(st1["states"]["proposed"], 1);
    if sqlite {
        use fw_hooks::lesson_prompt_inject::{evaluate_event, LessonInjectConfig};
        let path = dir.path.join("lessons/lessons.sqlite3");
        let snap = fw_daemon::coach_lessons::load_snapshot_from_path(&path, None).unwrap();
        assert_eq!(snap.active_count, Some(1));
        assert_eq!(snap.pending_l2_count, Some(0));
        let mut cfg = LessonInjectConfig {
            enabled: true,
            skill_dir: Some(dir.path.clone()),
            ..Default::default()
        };
        let event = json!({"hook_event_name":"UserPromptSubmit","prompt":"cargo clippy warnings"});
        assert!(evaluate_event(&event, &cfg)
            .unwrap()
            .to_string()
            .contains("L000001"));
        cfg.enabled = false;
        assert!(evaluate_event(&event, &cfg).is_none());
        assert!(!dir.path.join("daemon/coach-lessons.json").exists());

        // Replay historical owner decisions without enabling new L2 approvals.
        let db = rusqlite::Connection::open(&path).unwrap();
        let append = |id: &str, kind: &str| {
            assert_eq!(db.execute(
                "INSERT INTO events(lesson_id,seq,kind,actor,payload,created_at)
                 SELECT ?1,MAX(seq)+1,?2,'owner','{}',MAX(created_at)+1 FROM events WHERE lesson_id=?1",
                [id, kind],
            ).unwrap(), 1);
        };
        append("L000001", "rolled_back");
        cfg.enabled = true;
        assert!(evaluate_event(&event, &cfg).is_none());
        append("L000002", "verified");
        append("L000002", "l2_pending");
        let snapshot = || fw_daemon::coach_lessons::load_snapshot_from_path(&path, None).unwrap();
        let pending = snapshot();
        assert_eq!(pending.active_count, Some(0));
        assert_eq!(pending.pending_l2_count, Some(1));
        assert!(fw_hooks::lesson_prompt_inject::load_live_lessons(&cfg).unwrap().is_empty());
        append("L000002", "approved");
        let approved = snapshot();
        assert_eq!(approved.pending_l2_count, Some(0));
        assert_eq!(approved.approved_count, Some(1));
        assert_eq!(fw_hooks::lesson_prompt_inject::load_live_lessons(&cfg).unwrap().len(), 1);
        assert_eq!(db.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
    }
}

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
    assert!(secret_prop["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("secret"));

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
    assert!(tool_names(&mut proposer)
        .iter()
        .all(|n| !TOOL_NAMES.contains(&n.as_str())));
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
    let checks_schema = &verify_spec["inputSchema"]["properties"]["rubric"]["properties"]["checks"]
        ["properties"];
    assert_eq!(
        checks_schema["claim_support"]["properties"]["claims"]["maxItems"],
        2
    );
    assert_eq!(
        checks_schema["claim_support"]["properties"]["claims"]["items"]["properties"]["index"]
            ["maximum"],
        2
    );
    assert_eq!(
        checks_schema["claim_support"]["properties"]["claims"]["items"]["properties"]
            ["evidence_ids"]["maxItems"],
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
    assert!(unheld_sup["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("not held"));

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
    let store_doc: Value =
        serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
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

#[test]
fn concurrent_propose_uses_oslock_without_lost_events_or_id_collisions() {
    let dir = TempDir::new("oslock-concurrent");
    dir.write(
        "config.json",
        &serde_json::to_string(&enabled_config("on", "off", true, 20)).unwrap(),
    );

    let root = dir.path.clone();
    let mut handles = Vec::new();
    for worker in 0..4usize {
        let root_c = root.clone();
        handles.push(std::thread::spawn(move || {
            let mut cfg = ServerConfig::new(root_c);
            cfg.pinned_agent = Some("N".to_owned());
            cfg.fixed_now = Some(1_760_000_000.0);
            let mut srv = McpServer::new(cfg);
            let mut ids = Vec::new();
            for i in 0..4usize {
                let res = call_tool(
                    &mut srv,
                    PROPOSE_TOOL,
                    json!({
                        "claim": format!("Concurrent worker {worker} step {i} runs clippy cleanly."),
                        "category": "engineering",
                        "op": "annotate",
                        "node_ids": ["rust-gate"],
                        "evidence": [{ "kind": "collab", "ref": format!("{}", worker * 10 + i + 1) }]
                    }),
                )["result"]["structuredContent"]
                    .clone();
                assert_eq!(res["ok"], true, "worker {worker} step {i} failed: {res}");
                ids.push(res["id"].as_str().unwrap().to_owned());
            }
            ids
        }));
    }

    let mut all_ids = std::collections::HashSet::new();
    for h in handles {
        for id in h.join().expect("worker panicked") {
            assert!(all_ids.insert(id), "duplicate lesson id under concurrency");
        }
    }
    assert_eq!(all_ids.len(), 16);

    let mut reader = server_for(&dir, None);
    let st = call_tool(&mut reader, STATUS_TOOL, json!({}))["result"]["structuredContent"].clone();
    assert_eq!(st["lessons"], 16);
    assert_eq!(st["log_head"]["events"], 16);
}
