use super::paths::read_git_state;
use super::state::hex_encode_lower;
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn build_snapshot_includes_dispatch_ledger_and_redacts_secrets() {
    let root = temp_dir("fw-hs-build");
    let ledger_path = root.join("dispatch-ledger.json");
    let fake_proj_token = format!("{}{}", "sk-proj-", "abcdefghijklmnopqrstuvwxyz123456");
    let ledger = json!({
        "schema": 1,
        "updated_at": "2026-12-10T10:00:00Z",
        "rows": {
            "pr-10": {
                "id": "pr-10",
                "owner": "neon",
                "task": format!("Ship with {fake_proj_token}"),
                "repo": "AriJaeKim/fleet-watch",
                "pr": 10,
                "state": "awaiting_review"
            },
            "pr-01": {
                "id": "pr-01",
                "owner": "worker",
                "task": "Active task",
                "state": "in_flight"
            },
            "pr-99": {
                "id": "pr-99",
                "owner": "worker",
                "task": "Closed task",
                "state": "done"
            }
        }
    });
    fs::write(&ledger_path, serde_json::to_vec(&ledger).unwrap()).unwrap();

    let mut event = Map::new();
    event.insert("hook_event_name".into(), json!("Stop"));
    event.insert("provider".into(), json!("claude"));
    event.insert("session_id".into(), json!("sess-1"));
    event.insert("cwd".into(), json!(root.to_string_lossy().to_string()));
    event.insert(
        "last_assistant_message".into(),
        json!("Done! Authorization: Bearer secretvalue1234567890abcdef"),
    );

    let options = HandoffSnapshotOptions {
        enabled: true,
        handoff_path: root.join("handoff.md").to_string_lossy().to_string(),
        dispatch_ledger_path: ledger_path.to_string_lossy().to_string(),
        workspace_state: false,
        ..Default::default()
    };
    let bytes = build_snapshot(
        &event,
        &options,
        SnapshotLimits::default(),
        std::slice::from_ref(&root),
        Some("thr-1"),
        1_796_900_000,
    );
    let text = String::from_utf8(bytes).expect("valid utf8");
    assert!(text.starts_with(MARKER));
    assert!(text.contains("## In-flight dispatches"));
    // in_flight (pr-01) must precede awaiting_review (pr-10); closed (pr-99) excluded.
    let pos_01 = text.find("pr-01 [in_flight]").expect("pr-01 present");
    let pos_10 = text.find("pr-10 [awaiting_review]").expect("pr-10 present");
    assert!(pos_01 < pos_10);
    assert!(!text.contains("pr-99"));
    // Secrets must be redacted from both dispatch rows and assistant excerpt.
    assert!(!text.contains("abcdefghijklmnopqrstuvwxyz123456"));
    assert!(!text.contains("secretvalue1234567890"));
    assert!(text.contains("<redacted>"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn manual_handoff_preserve_blocks_overwrite_but_marker_allows_refresh() {
    let root = temp_dir("fw-hs-manual");
    let handoff = root.join("handoff.md");
    fs::write(&handoff, "# Hand-written handoff\nDo not overwrite.\n").unwrap();

    let cfg = HandoffSnapshotConfig {
        global_enabled: true,
        options: HandoffSnapshotOptions {
            enabled: true,
            handoff_path: handoff.to_string_lossy().to_string(),
            manual_handoff: ManualHandoffPolicy::Preserve,
            workspace_state: false,
            ..Default::default()
        },
        limits: SnapshotLimits::default(),
        reference_roots: vec![root.clone()],
        thread_id: None,
        auto_clear: None,
    };
    let mut event = Map::new();
    event.insert("hook_event_name".into(), json!("Stop"));
    event.insert("session_id".into(), json!("sess-2"));

    let wrote = evaluate_event(&event, &cfg).expect("evaluate preserve");
    assert!(!wrote);
    let content = fs::read_to_string(&handoff).unwrap();
    assert!(content.starts_with("# Hand-written handoff"));

    // Overwriting an existing automatic snapshot (starting with MARKER) succeeds.
    fs::write(&handoff, format!("{MARKER}\nold snapshot\n")).unwrap();
    let wrote_auto = evaluate_event(&event, &cfg).expect("evaluate overwrite auto");
    assert!(wrote_auto);
    let refreshed = fs::read_to_string(&handoff).unwrap();
    assert!(refreshed.contains("# Handoff snapshot"));
    assert!(refreshed.contains("- Session: sess-2"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn build_snapshot_respects_max_bytes_and_truncates_utf8_safely() {
    let root = temp_dir("fw-hs-trunc");
    let mut event = Map::new();
    event.insert("hook_event_name".into(), json!("Stop"));
    event.insert("session_id".into(), json!("sess-trunc"));
    event.insert("last_assistant_message".into(), json!("é".repeat(2_000)));

    let options = HandoffSnapshotOptions {
        enabled: true,
        max_bytes: MIN_MAX_BYTES,
        excerpt_chars: 3_000,
        workspace_state: false,
        ..Default::default()
    };
    let bytes = build_snapshot(
        &event,
        &options,
        SnapshotLimits::default(),
        std::slice::from_ref(&root),
        None,
        1_796_900_000,
    );
    assert!(bytes.len() <= MIN_MAX_BYTES);
    let text = String::from_utf8(bytes).expect("valid utf8 after truncation");
    assert!(text.ends_with(TRUNCATED_SUFFIX));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn build_snapshot_reads_git_verification_receipt_and_transcript_tail() {
    let root = temp_dir("fw-hs-full");
    // Set up fake .git directory under root.
    let git_dir = root.join(".git");
    fs::create_dir_all(git_dir.join("refs/heads/feat")).unwrap();
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/feat/test-branch\n").unwrap();
    fs::write(
        git_dir.join("refs/heads/feat/test-branch"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();

    // Set up verification receipt + bound gate sidecar.
    let receipts_dir = root.join("receipts");
    fs::create_dir_all(&receipts_dir).unwrap();
    let receipt_path = receipts_dir.join("core-pass.json");
    let receipt_bytes = serde_json::to_vec(&json!({
        "head": "0123456789abcdef0123456789abcdef01234567",
        "status": "passed",
        "dirty": false,
        "selected_suites": ["core"],
        "suites": { "core": { "ran": 42, "failed": 0, "skipped": 1 } }
    }))
    .unwrap();
    fs::write(&receipt_path, &receipt_bytes).unwrap();
    let receipt_digest = hex_encode_lower(&Sha256::digest(&receipt_bytes));
    let sidecar_path = receipts_dir.join("core-pass.json.gate.json");
    fs::write(
        &sidecar_path,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "receipt_sha256": receipt_digest,
            "pr": 1480,
            "pr_head": "0123456789abcdef0123456789abcdef01234567",
            "tested_merge": "fedcba9876543210fedcba9876543210fedcba98",
            "slot": "slot-1"
        }))
        .unwrap(),
    )
    .unwrap();

    // Set up transcript JSONL with a sidechain entry after the main assistant reply.
    let transcript = root.join("transcript.jsonl");
    let fake_gh_token = format!("{}{}", "ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8");
    let t_lines = [
        json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": format!("Main reply with {fake_gh_token}")}]
            }
        })
        .to_string(),
        json!({
            "type": "assistant",
            "isSidechain": true,
            "message": {"role": "assistant", "content": "Sidechain noise"}
        })
        .to_string(),
    ]
    .join("\n");
    fs::write(&transcript, t_lines).unwrap();

    let mut event = Map::new();
    event.insert("hook_event_name".into(), json!("Stop"));
    event.insert("provider".into(), json!("claude"));
    event.insert("session_id".into(), json!("sess-full"));
    event.insert("cwd".into(), json!(root.to_string_lossy().to_string()));
    event.insert(
        "transcript_path".into(),
        json!(transcript.to_string_lossy().to_string()),
    );

    let options = HandoffSnapshotOptions {
        enabled: true,
        workspace_state: true,
        verification_receipts_dir: receipts_dir.to_string_lossy().to_string(),
        dispatch_ledger_path: std::env::temp_dir()
            .join("outside-root-ledger.json")
            .to_string_lossy()
            .to_string(),
        ..Default::default()
    };
    let bytes = build_snapshot(
        &event,
        &options,
        SnapshotLimits::default(),
        std::slice::from_ref(&root),
        Some("thr-full"),
        1_796_900_000,
    );
    let text = String::from_utf8(bytes).expect("valid utf8");
    assert!(text.contains("- Git: branch feat/test-branch at 0123456789ab"));
    assert!(text.contains("## Last verification"));
    assert!(text.contains("- Receipt: core-pass.json (passed)"));
    assert!(text.contains("- Gate: PR #1480 head 0123456789ab, merge fedcba987654, slot slot-1"));
    assert!(text.contains(DISPATCH_UNAVAILABLE));
    assert!(text.contains("> Main reply with <redacted>"));
    assert!(!text.contains("Sidechain noise"));
    assert!(!text.contains("Z9y8X7w6V5u4T3s2R1q0P9o8"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn session_key_hashes_provider_and_session_to_32_hex_without_cross_provider_collision() {
    let mut ev_claude = Map::new();
    ev_claude.insert("provider".into(), json!("claude_code"));
    ev_claude.insert("session_id".into(), json!("shared-sess-1"));

    let mut ev_codex = Map::new();
    ev_codex.insert("provider".into(), json!("codex"));
    ev_codex.insert("session_id".into(), json!("shared-sess-1"));

    let k_claude = session_key(STATE_PREFIX, &ev_claude).expect("claude key");
    let k_codex = session_key(STATE_PREFIX, &ev_codex).expect("codex key");

    assert!(k_claude.starts_with("snapshot-"));
    assert_eq!(k_claude.len(), "snapshot-".len() + 32);
    assert_eq!(k_codex.len(), "snapshot-".len() + 32);
    assert_ne!(k_claude, k_codex);

    let expected = hex_encode_lower(&Sha256::digest(
        serde_json::to_vec(&json!(["claude_code", "shared-sess-1"])).unwrap(),
    ));
    assert_eq!(k_claude, format!("snapshot-{}", &expected[..32]));

    let p_claude = resolve_handoff_path("/tmp/{session_key}/handoff.md", &ev_claude, None)
        .expect("claude path");
    let p_codex = resolve_handoff_path("/tmp/{session_key}/handoff.md", &ev_codex, None)
        .expect("codex path");
    assert_ne!(p_claude, p_codex);
    assert!(p_claude.to_string_lossy().contains("checkpoint-"));
}

#[test]
fn state_root_rejects_device_paths_and_redirected_directories() {
    assert!(validate_state_root("").is_err());
    assert!(validate_state_root("   ").is_err());
    #[cfg(windows)]
    {
        assert!(validate_state_root(r"\\.\NUL").is_err());
        assert!(validate_state_root(r"C:\Temp\CON").is_err());
        assert!(validate_state_root(r"C:\Temp\state:stream").is_err());
    }

    let base = temp_dir("fw-hs-state-root");
    let target = temp_dir("fw-hs-state-target");
    let link = base.join("redirected-state");

    #[cfg(windows)]
    let linked = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, &link).is_ok();

    if linked {
        assert!(validate_state_root(&link.to_string_lossy()).is_err());
        assert!(validate_state_root(&link.join("nested").to_string_lossy()).is_err());

        // UserPromptSubmit must refuse to write through redirected state_root.
        let cfg = HandoffSnapshotConfig {
            global_enabled: true,
            options: HandoffSnapshotOptions {
                enabled: true,
                handoff_path: base.join("handoff.md").to_string_lossy().to_string(),
                state_root: link.to_string_lossy().to_string(),
                manual_handoff: ManualHandoffPolicy::ReplaceStale,
                workspace_state: false,
                ..Default::default()
            },
            limits: SnapshotLimits::default(),
            reference_roots: vec![base.clone()],
            thread_id: None,
            auto_clear: None,
        };
        let mut prompt_ev = Map::new();
        prompt_ev.insert("hook_event_name".into(), json!("UserPromptSubmit"));
        prompt_ev.insert("provider".into(), json!("codex"));
        prompt_ev.insert("session_id".into(), json!("sess-redir"));
        assert!(!evaluate_event(&prompt_ev, &cfg).unwrap());
        assert!(fs::read_dir(&target).unwrap().next().is_none());
    }

    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&target);
}

#[test]
fn auto_clear_source_binding_and_auto_thread_resolution() {
    let root = temp_dir("fw-hs-auto-clear");
    let raw_cfg = json!({
        "enabled": true,
        "roots": { "references": [root.to_string_lossy().to_string()] },
        "modules": {
            "auto_clear": {
                "reset_mode": "t3_fresh_context",
                "t3_thread_id": "auto",
                "t3_source_conversation_id": ""
            },
            "handoff_snapshot": {
                "enabled": true,
                "handoff_path": root.join("{thread_key}-handoff.md").to_string_lossy().to_string(),
                "workspace_state": false
            }
        }
    });
    let cfg = parse_config(&raw_cfg).expect("parse auto_clear config");
    assert_eq!(
        cfg.auto_clear.as_ref().map(|a| a.t3_thread_id.as_str()),
        Some("auto")
    );

    // Without resolvable thread_id on event, t3_thread_id == "auto" must stay inert.
    let mut ev_unresolved = Map::new();
    ev_unresolved.insert("hook_event_name".into(), json!("Stop"));
    ev_unresolved.insert("provider".into(), json!("codex"));
    ev_unresolved.insert("session_id".into(), json!("sess-auto-1"));
    assert!(!evaluate_event_with_env_hint(&ev_unresolved, &cfg, None)
        .expect("unresolved stays inert"));

    // Disagreeing T3CODE_THREAD_ID env hint must also stay inert.
    let mut ev_resolved = ev_unresolved.clone();
    ev_resolved.insert("t3_thread_id".into(), json!("mcp:launch:abc123"));
    assert!(!evaluate_event_with_env_hint(
        &ev_resolved,
        &cfg,
        Some("mcp:launch:different")
    )
    .expect("disagreeing env hint stays inert"));

    // With explicit t3_thread_id on event (and no disagreeing env hint), "auto" resolves and writes.
    assert!(evaluate_event_with_env_hint(&ev_resolved, &cfg, None)
        .expect("resolved auto writes"));

    // Pinned source binding rejects mismatched provider/conversation and allows exact match.
    let pinned_cfg = parse_config(&json!({
        "enabled": true,
        "roots": { "references": [root.to_string_lossy().to_string()] },
        "modules": {
            "auto_clear": {
                "reset_mode": "t3_fresh_context",
                "t3_thread_id": "mcp:launch:pinned-1",
                "t3_source_conversation_id": "conv-expected"
            },
            "handoff_snapshot": {
                "enabled": true,
                "handoff_path": root.join("pinned-handoff.md").to_string_lossy().to_string(),
                "workspace_state": false
            }
        }
    }))
    .expect("parse pinned config");

    let mut wrong_ev = Map::new();
    wrong_ev.insert("hook_event_name".into(), json!("Stop"));
    wrong_ev.insert("provider".into(), json!("codex"));
    wrong_ev.insert("session_id".into(), json!("conv-expected"));
    wrong_ev.insert("conversation_id".into(), json!("conv-expected"));
    assert!(!evaluate_event(&wrong_ev, &pinned_cfg).expect("wrong provider rejected"));

    let mut right_ev = Map::new();
    right_ev.insert("hook_event_name".into(), json!("Stop"));
    right_ev.insert("provider".into(), json!("antigravity"));
    right_ev.insert("session_id".into(), json!("conv-expected"));
    right_ev.insert("conversation_id".into(), json!("conv-expected"));
    assert!(evaluate_event(&right_ev, &pinned_cfg).expect("matching source allowed"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn manual_kept_applies_two_second_fat_tolerance_and_git_rejects_empty_cwd() {
    let root = temp_dir("fw-hs-fat-tol");
    let handoff = root.join("handoff.md");
    fs::write(&handoff, "# Manual handoff\n").unwrap();
    let mtime = fs::symlink_metadata(&handoff)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();

    // Within 2.0s FAT rounding window: keep the manual handoff.
    assert!(
        manual_kept(
            &handoff,
            ManualHandoffPolicy::ReplaceStale,
            Some(mtime + 1.5),
            std::slice::from_ref(&root),
        )
        .unwrap()
    );
    // Beyond 2.0s window: manual handoff is stale and replaceable.
    assert!(
        !manual_kept(
            &handoff,
            ManualHandoffPolicy::ReplaceStale,
            Some(mtime + 5.0),
            std::slice::from_ref(&root),
        )
        .unwrap()
    );

    // Empty or whitespace-only cwd must return None rather than resolving process CWD.
    assert_eq!(
        read_git_state("", std::slice::from_ref(&root), DEFAULT_REFERENCE_BYTES),
        None
    );
    assert_eq!(
        read_git_state("   ", std::slice::from_ref(&root), DEFAULT_REFERENCE_BYTES),
        None
    );

    let _ = fs::remove_dir_all(&root);
}
