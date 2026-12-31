use super::*;

#[test]
fn lesson_prompt_inject_shim_matches_live_lessons_and_handles_broken_pipe() {
    let dir = TempDir::new("lpi-shim");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    fs::write(
        daemon.join("coach-lessons.json"),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "available": true,
            "lessons": [
                {
                    "id": "L000001",
                    "claim": "Fix the failing unit test and run targeted cargo clippy checks before opening a PR",
                    "category": "engineering",
                    "op": "add_check_step",
                    "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
                    "nodes": ["clippy-gate"]
                },
                {
                    "id": "L000002",
                    "claim": "Proposed draft clippy reminder should never be injected",
                    "category": "engineering",
                    "state": "proposed",
                    "nodes": ["clippy-gate"]
                },
                {
                    "id": "L000003",
                    "claim": "Refresh the deployment manifest and validate staging artifacts",
                    "category": "engineering",
                    "op": "add_check_step",
                    "state": "active", "tier":"L3", "proposer_pinned":true, "verifier_pinned":true,
                    "nodes": ["deployment"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let hooks_cfg = skill.join("hooks-config.json");
    fs::write(
        &hooks_cfg,
        serde_json::to_vec(&json!({
            "enabled": true,
            "modules": {
                "lesson_prompt_inject": {
                    "enabled": true,
                    "skill_dir": skill.to_string_lossy()
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let prompt_event = serde_json::to_vec(&json!({
        "hook_event_name": "UserPromptSubmit",
        "prompt": "Run cargo clippy checks on this engineering PR"
    }))
    .unwrap();

    // 1) --module lesson_prompt_inject --skill-dir DIR emits compact JSON + newline.
    let (code, out, err) = run_shim(
        &[
            "--module",
            "lesson_prompt_inject",
            "--skill-dir",
            skill.to_str().unwrap(),
        ],
        &prompt_event,
    );
    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
    assert!(out.ends_with(b"\n"));
    let doc: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    let ctx = doc["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(ctx.contains("L000001"));
    assert!(!ctx.contains("L000002"));

    let args = ["--module", "lesson_prompt_inject", "--skill-dir", skill.to_str().unwrap()];
    let mut agy = crate::antigravity_prompt();
    let (code, out, _) = run_shim(&args, agy.to_string().as_bytes());
    assert_eq!(code, 0);
    let doc: Value = serde_json::from_slice(&out).unwrap();
    assert!(doc.get("hookSpecificOutput").is_none());
    let text = doc["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert!(text.contains("L000001") && !text.contains("L000002"));
    assert!(!text.contains("L000003"));
    agy["invocationNum"] = json!(4);
    let (_, repeat, _) = run_shim(&args, agy.to_string().as_bytes());
    assert_eq!(serde_json::from_slice::<Value>(&repeat).unwrap(), json!({}));
    agy["lastUserInput"] = json!("Refresh the deployment manifest and validate staging artifacts");
    let (_, next, _) = run_shim(&args, agy.to_string().as_bytes());
    let doc: Value = serde_json::from_slice(&next).unwrap();
    let text = doc["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert!(text.contains("L000003") && !text.contains("L000001"));

    // 2) --module lesson_prompt_inject --config PATH also dispatches cleanly.
    let (cfg_code, cfg_out, cfg_err) = run_shim(
        &[
            "--module",
            "lesson_prompt_inject",
            "--config",
            hooks_cfg.to_str().unwrap(),
        ],
        &prompt_event,
    );
    assert_eq!(cfg_code, 0, "stderr: {}", String::from_utf8_lossy(&cfg_err));
    let cfg_doc: Value = serde_json::from_slice(&cfg_out).unwrap();
    assert!(cfg_doc["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("L000001"));

    // 3) Invalid JSON stdin fails closed with exit 0 and zero bytes on stdout.
    let (bad_code, bad_out, _) = run_shim(
        &[
            "--module",
            "lesson_prompt_inject",
            "--skill-dir",
            skill.to_str().unwrap(),
        ],
        b"{invalid json",
    );
    assert_eq!(bad_code, 0);
    assert!(bad_out.is_empty());

    // 4) Missing --config and --skill-dir fails CLI validation with exit 2.
    let (usage_code, _, _) = run_shim(&["--module", "lesson_prompt_inject"], &prompt_event);
    assert_eq!(usage_code, 2);

    // 5) Broken stdout pipe must exit 0 without panic.
    let mut child = Command::new(shim_bin())
        .args([
            "--module",
            "lesson_prompt_inject",
            "--skill-dir",
            skill.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fw-hook-shim");
    drop(child.stdout.take());
    {
        use std::io::Write;
        let mut s = child.stdin.take().unwrap();
        let _ = s.write_all(&prompt_event);
    }
    let broken_out = child.wait_with_output().expect("wait fw-hook-shim");
    assert_eq!(
        broken_out.status.code(),
        Some(0),
        "broken stdout pipe must exit 0, stderr: {}",
        String::from_utf8_lossy(&broken_out.stderr)
    );
}

#[test]
fn antigravity_prompt_claims_are_independent_across_injectors_and_conversations() {
    let dir = TempDir::new("agy-prompts");
    let skill = dir.path();
    let config = json!({"enabled":true,"modules":{
        "lesson_prompt_inject":{"enabled":true}, "rag_inject":{"enabled":true},
        "polymath_research":{"enabled":true}
    }});
    fs::write(skill.join("hooks-config.json"), config.to_string()).unwrap();
    let invoke = |module: &str, input: &Value| {
        let args = ["--module", module, "--skill-dir", skill.to_str().unwrap()];
        let (code, out, _) = run_shim(&args, input.to_string().as_bytes());
        assert_eq!(code, 0);
        out
    };
    let prompt = crate::antigravity_prompt();
    let mut other = prompt.clone();
    other["conversationId"] = json!("another-conversation");
    for module in ["lesson_prompt_inject", "rag_inject", "polymath_research"] {
        // A lookup without context is not a delivery, even on a retry.
        for event in [&prompt, &other] {
            assert!(invoke(module, event).is_empty());
            assert!(invoke(module, event).is_empty());
        }
    }
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    fs::write(
        daemon.join("coach-lessons.json"),
        json!({"schema_version":1, "available":true, "lessons":[{
            "id":"L000001", "claim":"Fix the failing unit test and run targeted checks",
            "category":"engineering", "op":"add_check_step", "state":"active", "tier":"L3",
            "proposer_pinned":true, "verifier_pinned":true, "nodes":["clippy-gate"]
        }]}).to_string(),
    ).unwrap();
    for event in [&prompt, &other] {
        let delivered = invoke("lesson_prompt_inject", event);
        assert!(String::from_utf8(delivered).unwrap().contains("L000001"));
        assert_eq!(invoke("lesson_prompt_inject", event), b"{}
");
        assert!(invoke("rag_inject", event).is_empty());
        assert!(invoke("polymath_research", event).is_empty());
    }
}
