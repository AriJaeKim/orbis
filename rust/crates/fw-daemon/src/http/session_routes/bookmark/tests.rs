use super::*;
use crate::{storage::tests::TempDir, threads::ThreadStore};
use std::path::Path;

fn request(root: &Path, method: &str, id: &str, route: &str, body: &str, status: u16) -> Value {
    let svc = SessionService::with_optional_runner(ThreadStore::open(root).unwrap(), None);
    let token = "b".repeat(32);
    let auth = BearerToken::new(&token).unwrap();
    let raw = format!(
        "{method} /v1/threads/{id}/{route} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let r = route_with_sessions(raw.as_bytes(), &snap, Some(&svc), Some(&auth), Utc::now());
    assert_eq!(
        r.status,
        status,
        "{method} {route} {body}: {}",
        String::from_utf8_lossy(&r.body)
    );
    serde_json::from_slice(&r.body).unwrap()
}

#[test]
fn context_actions_keep_transcript_and_commit_only_fresh_history() {
    let dir = TempDir::new("context-actions");
    let root = dir.path();
    let submit = |action: &str, status| request(root, "POST", "orbis%3Amain-console",
        "context", &json!({"action":action}).to_string(), status);
    request(root, "POST", "main-console", "bookmark", r#"{"summary":"outdated"}"#, 200);
    for (role, content) in [("user", "earlier request"), ("assistant", "latest answer")] {
        request(root, "POST", "main-console", "messages", &json!({"role":role,"content":content}).to_string(), 201);
    }
    let restored = submit("clear_and_restore", 200);
    assert_eq!(restored["thread_key"], "orbis:main-console");
    assert_eq!(restored["action"], "clear_and_restore");
    let bookmark = request(root, "GET", "main-console", "bookmark", "", 200);
    assert!(restored["bookmark_sha256"].is_string());
    assert_eq!(bookmark["restore_state"]["last_restore_sha"], restored["bookmark_sha256"]);
    let store = ThreadStore::open(root).unwrap();
    let thread = store.get_thread("main-console").unwrap();
    let (history, active) = thread.verified_history().unwrap();
    assert!(active);
    assert_eq!(history.len(), 1);
    assert!(history[0].content.contains("latest answer"));
    assert!(!history[0].content.contains("outdated"));
    assert_eq!(bookmark["bookmark"]["summary"], history[0].content);

    let clean = submit("clear_context", 200);
    assert!(clean.get("bookmark_sha256").is_none());
    assert_eq!(clean["action"], "clear_context");
    let thread = store.get_thread("main-console").unwrap();
    assert_eq!(thread.messages[0].content, "earlier request");
    assert_eq!(thread.clear_events.len(), 2);
    assert_eq!(thread.verified_history().unwrap(), (&[][..], false));
    assert_eq!(thread.post_clear_messages(), (&[][..], false));
    let bookmark = request(root, "GET", "main-console", "bookmark", "", 200);
    assert_eq!(bookmark["restore_state"]["needs_restore"], false);
    assert_eq!(submit("clear_and_restore", 409)["error"]["code"], "no_handoff_source");
    request(root, "POST", "main-console", "messages", r#"{"role":"user","content":"next"}"#, 201);
    let thread = store.get_thread("main-console").unwrap();
    assert_eq!(thread.verified_history().unwrap().0.len(), 1);
    assert_eq!(thread.verified_history().unwrap().0[0].content, "next");
}

#[test]
fn context_actions_clear_pending_bookmark_even_without_active_messages() {
    let dir = TempDir::new("empty-pending-bookmark");
    let root = dir.path();
    let id = "main-console";
    let clear = |status| request(root, "POST", id, "context", r#"{"action":"clear_context"}"#, status);
    let store = ThreadStore::open(root).unwrap();
    for after_reset in [false, true] {
        if after_reset {
            request(root, "POST", id, "messages", r#"{"role":"user","content":"old text"}"#, 201);
            clear(200);
        }
        let before = store.get_thread(id).unwrap();
        assert!(before.verified_history().unwrap().0.is_empty());
        assert_eq!(clear(409)["error"]["code"], "context_already_empty");
        request(root, "POST", id, "bookmark", r#"{"summary":"old notes"}"#, 200);
        let bookmark = || request(root, "GET", id, "bookmark", "", 200);
        assert_eq!(bookmark()["restore_state"]["needs_restore"], true);
        assert_eq!(clear(200)["action"], "clear_context");
        let after = bookmark();
        assert_eq!(after["restore_state"]["needs_restore"], false);
        assert_eq!(after["bookmark"]["summary"], crate::threads::ThreadRecord::reset_marker());
        assert_eq!(store.get_thread(id).unwrap(), before);
        assert_eq!(clear(409)["error"]["code"], "context_already_empty");
    }
}

#[test]
fn context_actions_refuse_unfinished_tool_turns_without_reusing_older_replies() {
    let dir = TempDir::new("tool-turn");
    let root = dir.path();
    let id = "main-console";
    let store = ThreadStore::open(root).unwrap();
    let restore = |status| request(root, "POST", id, "context", r#"{"action":"clear_and_restore"}"#, status);
    request(root, "POST", id, "messages", r#"{"role":"assistant","content":"previous"}"#, 201);
    for reason in ["tool_calls", "tool_use", "function_call"] {
        request(root, "POST", id, "messages",
            &json!({"role":"assistant","content":"checking","finish_reason":reason}).to_string(), 201);
        assert_eq!(restore(409)["error"]["code"], "no_handoff_source");
    }
    for status in [Value::Null, json!("ok")] {
        store.append_message_with_metadata(id, crate::threads::NewMessage {
            id: None, role: "assistant".into(), content: "current reply".into(),
            finish_reason: None, partial: false,
        }, Some(json!({"tool_calls":[{"tool_call_id":"check","status":status}]})), Utc::now()).unwrap();
        if status.is_null() {
            assert_eq!(restore(409)["error"]["code"], "no_handoff_source");
            assert!(store.get_thread(id).unwrap().clear_events.is_empty());
        } else {
            assert!(restore(200)["bookmark_sha256"].is_string());
        }
    }
}

#[test]
fn context_actions_require_auth_and_a_safe_handoff_source() {
    let dir = TempDir::new("context-auth");
    let root = dir.path();
    let svc = SessionService::without_runner(ThreadStore::open(root).unwrap());
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
    let body = r#"{"action":"clear_and_restore"}"#;
    for id in ["main-console", "t3%3Amcp%3A1"] {
        let raw = format!("POST /v1/threads/{id}/context HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        assert_eq!(route_with_sessions(raw.as_bytes(), &snap, Some(&svc), None, Utc::now()).status, 401);
    }
    request(root, "POST", "main-console", "messages",
        r#"{"role":"assistant","content":"PRIVATE KEY-----"}"#, 201);
    assert_eq!(request(root, "POST", "main-console", "context", body, 409)["error"]["code"], "no_handoff_source");
    assert!(svc.get_thread("main-console").unwrap().clear_events.is_empty());
    let child = "t3%3Athread%3Adelegated-task%3Ax%253A1";
    assert_eq!(request(root, "POST", child, "context", body, 503)["error"]["code"], "t3_offline");
    let saved = request(root, "POST", child, "bookmark", r#"{"summary":"checkpoint"}"#, 200);
    assert_eq!(saved["thread_key"], "t3:thread:delegated-task:x%3A1");
}

#[test]
fn context_actions_reject_invalid_missing_archived_busy_and_offline_threads() {
    let dir = TempDir::new("context-rejections");
    let root = dir.path();
    let store = ThreadStore::open(root).unwrap();
    let post = |id, status| request(root, "POST", id, "context", r#"{"action":"clear_context"}"#, status);
    request(root, "POST", "main-console", "context", r#"{"action":"unknown"}"#, 400);
    request(root, "POST", "main-console", "context", r#"{"action":"clear_context","force":true}"#, 400);
    post("t3%3A..", 400);
    assert_eq!(post("missing", 404)["error"]["code"], "not_found");
    assert_eq!(post("t3%3Amcp%3A1", 503)["error"]["code"], "t3_offline");
    for lock in [store.try_lock_thread_prompt("main-console"), store.try_lock_thread_restore("main-console")] {
        let _guard = lock.unwrap().unwrap();
        assert_eq!(post("main-console", 409)["error"]["code"], "thread_busy");
    }
    store.create_thread(crate::threads::NewThread {
        id: Some("closed".into()), title: "Closed".into(), provider: "codex".into(),
        model: "m".into(), project_id: None,
    }, Utc::now()).unwrap();
    store.patch_thread("closed", crate::threads::ThreadPatch { archived: Some(true), ..Default::default() }).unwrap();
    assert_eq!(post("closed", 409)["error"]["code"], "thread_archived");
    assert!(store.get_thread("closed").unwrap().clear_events.is_empty());
}

#[test]
fn bookmark_and_restore_http_roundtrip_for_native_and_t3_keys() {
    let external = format!("t3%3amcp%3Alaunch%3A{}", "c".repeat(64));
    let secret = format!("{}{}", "sk-ant-api03-", "q".repeat(36));
    for (id, canonical) in [
        ("main-console", "orbis:main-console"),
        (
            external.as_str(),
            &format!("t3:mcp:launch:{}", "c".repeat(64)),
        ),
    ] {
        let dir = TempDir::new("bookmark-http");
        let root = dir.path();

        // Initial GET returns empty bookmark with restore_state.needs_restore = false.
        let initial = request(root, "GET", id, "bookmark", "", 200);
        assert_eq!(initial["thread_key"], canonical);
        assert!(initial["bookmark"].is_null());
        assert_eq!(initial["restore_state"]["needs_restore"], false);

        // Restore before any bookmark exists -> 404.
        request(root, "POST", id, "restore", "{}", 404);

        // POST /bookmark saves dual .json + .md and returns verified SHA & paths.
        let payload = json!({
            "source": "external_hook",
            "summary": format!("Handoff summary without {secret}"),
            "active_goals": ["Finish Wave 1B"],
            "pending_tasks": ["Check restore endpoint"],
            "open_files": ["rust/crates/fw-daemon/src/threads/bookmark.rs"],
            "key_decisions": ["Fail closed on digest mismatch"],
            "next_step": "Verify profile last_restore_sha"
        });
        let saved = request(root, "POST", id, "bookmark", &payload.to_string(), 200);
        assert_eq!(saved["thread_key"], canonical);
        assert_eq!(saved["bookmark"]["source"], "external_hook");
        assert_eq!(saved["bookmark"]["generation"], 0);
        for source in ["auto_clear", "auto_compact", "pre_failover"] {
            let bad = json!({"source": source, "summary": "test"});
            request(root, "POST", id, "bookmark", &bad.to_string(), 400);
        }
        assert_eq!(saved["bookmark"]["revision"], 1);
        let sha = saved["content_sha256"].as_str().unwrap().to_owned();
        assert_eq!(sha.len(), 64);
        assert!(
            !saved["bookmark"]["summary"]
                .as_str()
                .unwrap()
                .contains(&secret)
        );
        assert!(saved["markdown_preview"].as_str().unwrap().contains(&sha));
        assert!(Path::new(saved["paths"]["json_path"].as_str().unwrap()).is_file());
        assert!(Path::new(saved["paths"]["markdown_path"].as_str().unwrap()).is_file());

        // GET /bookmark reflects saved bookmark and needs_restore = true.
        let fetched = request(root, "GET", id, "bookmark", "", 200);
        assert_eq!(fetched["content_sha256"], sha);
        assert_eq!(fetched["bookmark"], saved["bookmark"]);
        assert_eq!(fetched["restore_state"]["last_bookmark_sha"], sha);
        assert_eq!(fetched["restore_state"]["needs_restore"], true);

        // POST /restore with wrong SHA precondition -> 409.
        let bad_sha = json!({"expected_sha256": "0".repeat(64)});
        request(root, "POST", id, "restore", &bad_sha.to_string(), 409);

        // POST /restore returns verified restore bundle and records last_restore_sha in profile.
        let restored = request(root, "POST", id, "restore", "", 200);
        assert_eq!(restored["thread_key"], canonical);
        assert_eq!(restored["content_sha256"], sha);
        assert_eq!(restored["last_restore_sha"], sha);
        assert!(restored["restore_prompt"].as_str().unwrap().contains(&sha));

        let profile = request(root, "GET", id, "profile", "", 200);
        assert_eq!(profile["runtime"]["last_restore_sha"], sha);
        assert_eq!(profile["runtime"]["restored_bookmark_sha"], sha);
        assert_eq!(profile["runtime"]["last_bookmark_sha"], sha);

        let after = request(root, "GET", id, "bookmark", "", 200);
        assert_eq!(after["restore_state"]["last_restore_sha"], sha);
        assert_eq!(after["restore_state"]["needs_restore"], false);
    }
}

#[test]
fn bookmark_and_restore_http_reject_bad_keys_bodies_and_methods() {
    let dir = TempDir::new("bookmark-http-invalid");
    let root = dir.path();

    for bad in ["orbis%3Abad%3Aid", "t3%3Abad%2Fid", "t3%3Aa%253Ab", "t3%3A"] {
        request(root, "GET", bad, "bookmark", "", 400);
        request(root, "POST", bad, "restore", "{}", 400);
    }
    for bad in [
        r#"{"summary":"   "}"#,
        r#"{"summary":"ok","source":"bogus"}"#,
        r#"{"summary":"ok","generation":999}"#,
        r#"{"summary":"ok","unknown_field":true}"#,
        "{}",
    ] {
        request(root, "POST", "orbis%3Amain-console", "bookmark", bad, 400);
    }
    request(root, "DELETE", "main-console", "bookmark", "", 405);
    request(root, "PATCH", "main-console", "bookmark", "{}", 405);
    request(root, "GET", "main-console", "restore", "", 405);
}

#[test]
fn lifecycle_evaluation_is_read_only_and_respects_native_and_t3_profiles() {
    let dir = TempDir::new("lifecycle-http");
    let root = dir.path();
    let route = "lifecycle/evaluate";
    let observation = json!({"provider":"claudeAgent","model":"claude-opus-5-5",
        "current_tokens":160000,"context_window":200000,"cache_state":"warm","bookmark_unavailable":false});
    for id in ["main-console", "t3%3Athread%3Aone"] {
        let result = request(root, "POST", id, route, &observation.to_string(), 200);
        assert_eq!(result["decision"], "clear_bookmark_restore");
        assert_eq!(result["ideal_trigger_tokens"], 175000);
        assert_eq!(result["hard_clear_tokens"], 120000);
        assert_eq!(result["next_armed"], true);
        assert_eq!(request(root, "GET", id, "profile", "", 200)["revision"], 0);
        request(
            root,
            "PATCH",
            id,
            "profile",
            r#"{"overrides":{"auto_compact_enabled":false,"auto_clear_enabled":false}}"#,
            200,
        );
        assert_eq!(
            request(root, "POST", id, route, &observation.to_string(), 200)["decision"],
            "defer"
        );
        let mut invalid = observation.clone();
        invalid["prior_compactions"] = json!(3);
        request(root, "POST", id, route, &invalid.to_string(), 400);
    }
}

#[test]
fn manual_restore_returns_409_while_restore_lock_held_and_succeeds_after_release() {
    let dir = TempDir::new("bookmark-http-restore-lock");
    let root = dir.path();
    let payload = json!({
        "source": "external_hook",
        "summary": "Lock-guarded manual restore"
    });
    let store = ThreadStore::open(root).unwrap();
    let cases: [(&str, &[&str]); 3] = [
        ("main-console", &["main-console", "orbis%3Amain-console"]),
        ("t3:mcp:1", &["t3%3Amcp%3A1"]),
        (
            "t3:thread:delegated-task:x%3A1",
            &["t3%3Athread%3Adelegated-task%3Ax%253A1"],
        ),
    ];
    for (target, aliases) in cases {
        let id = aliases[0];
        let saved = request(root, "POST", id, "bookmark", &payload.to_string(), 200);
        let sha = saved["content_sha256"].as_str().unwrap();
        let restore_lock = store.try_lock_thread_restore(target).unwrap().unwrap();
        let key = ThreadKey::parse(target).unwrap();
        let staged = target.starts_with("t3:").then(|| {
            store
                .stage_t3_snapshot(&key, "unconfirmed handoff", Utc::now(), |_, _| Some(()))
                .unwrap()
                .unwrap()
                .0
        });
        for alias in aliases {
            let conflict = request(root, "POST", alias, "restore", "", 409);
            assert_eq!(conflict["error"]["code"], "restore_already_in_flight");
        }
        if let Some(tx) = staged {
            store.rollback_t3_snapshot(&key, tx).unwrap();
        }
        let profile_before = request(root, "GET", id, "profile", "", 200);
        assert!(profile_before["runtime"]["last_restore_sha"].is_null());
        drop(restore_lock);

        let restored = request(root, "POST", id, "restore", "", 200);
        assert_eq!(restored["content_sha256"], sha);
        assert_eq!(restored["last_restore_sha"], sha);
        let profile_after = request(root, "GET", id, "profile", "", 200);
        assert_eq!(profile_after["runtime"]["last_restore_sha"], sha);
        assert!(
            store.try_lock_thread_restore(target).unwrap().is_some(),
            "manual restore must release restore lock on completion"
        );
    }
}

#[test]
fn bookmark_restore_returns_promptly_while_delegate_reservation_held() {
    use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind};
    use std::time::{Duration, Instant};

    let dir = TempDir::new("bookmark-http-delegate-reservation");
    let root = dir.path().to_path_buf();
    let id = "main-console";
    let saved = request(&root, "POST", id, "bookmark", r#"{"summary":"Restore during a run"}"#, 200);
    let _delegate = GLOBAL_COORDINATOR.reserve(&root, ReservationKind::Delegate);

    // A restore that waits for the delegate never returns, so it runs on its own thread. The
    // fastest of three keeps one slow disk flush from failing the 100 ms bound.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..3 {
            let started = Instant::now();
            let restored = request(&root, "POST", id, "restore", "", 200);
            let _ = tx.send((started.elapsed(), restored));
        }
    });
    let mut fastest = Duration::MAX;
    for _ in 0..3 {
        let (elapsed, restored) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("restore must not wait for a delegate reservation");
        assert_eq!(restored["content_sha256"], saved["content_sha256"]);
        fastest = fastest.min(elapsed);
    }
    assert!(fastest < Duration::from_millis(100), "restore took {fastest:?}");
}
