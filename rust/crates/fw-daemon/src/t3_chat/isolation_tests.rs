use super::*;
use crate::threads::{ThreadKey, ThreadStore};

struct Online;
impl crate::live_routes::ServiceProbeBackend for Online {
    fn probe_services(
        &self,
    ) -> std::collections::BTreeMap<String, crate::live_routes::LocalServiceStatus> {
        [(
            "t3_code".into(),
            crate::live_routes::LocalServiceStatus {
                up: true,
                port: 3773,
                latency_ms: None,
            },
        )]
        .into()
    }
}

fn with_bridge(
    test: impl FnOnce(
        &Path,
        &LiveServices,
        &Connection,
        &dyn Fn(Target, Value, &str, bool),
        &std::sync::Mutex<ThreadStore>,
    ),
) {
    let dir = crate::storage::tests::TempDir::new("bridge-routing");
    let mut live = LiveServices::new().with_service_prober(std::sync::Arc::new(Online));
    live.bridge_userdata = Some(dir.path().into());
    live.daemon_dir = Some(dir.path().into());
    let profiles = std::sync::Mutex::new(ThreadStore::open(dir.path()).unwrap());
    std::fs::write(
        dir.path().join("server-runtime.json"),
        r#"{"port":3773,"origin":"http://127.0.0.1:3773"}"#,
    )
    .unwrap();
    let db = Connection::open(dir.path().join("statev2.sqlite")).unwrap();
    let check = |target: Target<'_>, body: Value, export: &str, allowed: bool| {
        let body = body.to_string();
        let raw = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let head = crate::http::parse_head(raw.as_bytes()).unwrap();
        let response = respond(
            |_, _, _, _, options| {
                assert!(allowed, "restricted content reached transport");
                assert!(options.recheck.unwrap()(true));
                Ok(json!({"accepted":true}))
            },
            &head,
            target,
            Some(&live),
            Some(dir.path()),
            Some(&profiles),
            |source| {
                if export != "stored" {
                    return Ok(project::Export { bytes: export.as_bytes().to_vec(), clean_summary: None });
                }
                let store = profiles.lock().unwrap();
                let thread = store.get_thread(source).unwrap();
                project_export(&thread, crate::toggles::ml_isolation_enabled(dir.path()), || {
                    Ok(crate::portable_handoff::Export::default()
                        .build(&thread, &store.context_policy().unwrap())
                        .unwrap())
                })
            },
        );
        assert_eq!(response.status, if allowed { 200 } else { 409 }, "{body}");
        if !allowed {
            assert!(String::from_utf8_lossy(&response.body).contains("claude_ml_context_excluded"));
        }
    };
    db.execute_batch(r#"
        CREATE TABLE projection_projects(project_id,archived_at,deleted_at);
        INSERT INTO projection_projects VALUES('p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
        CREATE TABLE orchestration_v2_projection_runs(run_id,thread_id,status,ordinal,completed_at,provider,provider_instance_id,payload_json);
        INSERT INTO orchestration_v2_projection_threads VALUES('one','Test','p',0,
            '{"modelSelection":{"instanceId":"codex","model":"gpt-6.3-astra"}}',NULL,NULL);
        INSERT INTO orchestration_v2_projection_runs VALUES('active','one','running',1,NULL,'claudeAgent','claudeAgent',
            '{"modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-5-5"}}');
    "#).unwrap();
    test(dir.path(), &live, &db, &check, &profiles);
}

#[test]
fn project_start_checks_verified_snapshot_without_exempting_spoofs() {
    with_bridge(|_, _, _, check, profiles| {
        for (id, excerpt, allowed) in [
            ("clean", "ready", true), ("marked", "review embeddings", false),
            ("spoof", "ready", false), ("metadata", "ready", false),
        ] {
            {
                let store = profiles.lock().unwrap();
                let now = chrono::Utc::now();
                store.create_thread(crate::threads::NewThread {
                    id: Some(id.into()), title: if id == "metadata" { "embeddings" } else { id }.into(),
                    provider: "bonsai".into(), model: "auto".into(), project_id: None,
                }, now).unwrap();
                let message = |content: &str| crate::threads::NewMessage {
                    id: None, role: "assistant".into(), content: content.into(), finish_reason: None, partial: false,
                };
                let (_, thread) = store.append_message(id, message("ready"), now).unwrap();
                let plan = thread.plan_clear(excerpt, now).unwrap();
                let spoof = plan.summary.clone();
                store.commit_auto_clear(plan).unwrap();
                if id == "spoof" {
                    store.append_message(id, message(&spoof), now).unwrap();
                }
            }
            check(Target::Threads, json!({"project_id":"p","thread_id":id}), "stored", allowed);
        }
    });
}

#[test]
fn restricted_bridge_checks_active_turn_and_refuses_unpinned_starts() {
    with_bridge(|_, _, db, check, profiles| {
        let thread = Target::Thread("one");
        for mode in ["steer", "auto"] {
            check(
                thread,
                json!({"message":"review embeddings","mode":mode}),
                "",
                false,
            );
        }
        db.execute_batch("UPDATE orchestration_v2_projection_runs SET provider='codex',provider_instance_id='codex',payload_json='{}' WHERE thread_id='one'").unwrap();
        check(thread, json!({"message":"review embeddings"}), "", false);
        db.execute_batch("UPDATE orchestration_v2_projection_runs
            SET payload_json=(SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id='one')
            WHERE thread_id='one'").unwrap();
        check(thread, json!({"message":"review embeddings"}), "", true);
        db.execute_batch(r#"UPDATE orchestration_v2_projection_threads
            SET payload_json='{"modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-5-5"}}' WHERE thread_id='one'"#).unwrap();
        check(thread, json!({"message":"review embeddings"}), "", false);
        check(thread, json!({"message":"continue"}), "", false);
        assert_clean_checkpoint_tainted(profiles, db);
        check(
            Target::Threads,
            json!({"project_id":"p","message":"Qwen"}),
            "",
            false,
        );
        let start = json!({"project_id":"p","thread_id":"source"});
        check(Target::Threads, start.clone(), "review embeddings", false);
        check(Target::Threads, start.clone(), "continue", true);
        for key in ["t3:one", "source"] {
            profiles
                .lock()
                .unwrap()
                .patch_thread_profile(
                    &ThreadKey::parse(key).unwrap(),
                    serde_json::from_value(json!({"bindings":{"ml_claude_excluded":true}}))
                        .unwrap(),
                    chrono::Utc::now(),
                )
                .unwrap();
        }
        check(thread, json!({"message":"continue"}), "", false);
        check(Target::Threads, start, "continue", false);
    });
}

#[test]
fn direct_uploads_require_clean_text_or_verified_binding() {
    with_bridge(|dir, _, db, check, profiles| {
        let thread = Target::Thread("one");
        let send = json!({"message":"review this","upload_ids":["att-001.md","att-002.md"]});
        std::fs::write(dir.join("att-001.md"), "release checklist").unwrap();
        let file = dir.join("att-002.md");
        db.execute_batch("UPDATE orchestration_v2_projection_threads SET payload_json=(SELECT payload_json FROM orchestration_v2_projection_runs)").unwrap();
        std::fs::write(&file, "update the changelog").unwrap();
        check(thread, send.clone(), "", true);
        for bytes in [
            b"# Review embeddings".to_vec(),
            vec![0xff, 0xfe],
            b"text\0data".to_vec(),
            vec![b'x'; MAX_BODY + 1],
        ] {
            std::fs::write(&file, bytes).unwrap();
            check(thread, send.clone(), "", false);
            let mut start = send.clone();
            start["project_id"] = json!("p");
            check(Target::Threads, start, "", false);
        }
        db.execute_batch(r#"UPDATE orchestration_v2_projection_threads SET payload_json='{"modelSelection":{"instanceId":"codex","model":"gpt-6.3-astra"}}';
            UPDATE orchestration_v2_projection_runs SET provider='codex',provider_instance_id='codex',
                payload_json=(SELECT payload_json FROM orchestration_v2_projection_threads)"#).unwrap();
        check(thread, send, "", true);
        db.execute_batch(r#"UPDATE orchestration_v2_projection_threads
            SET payload_json='{"modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-5-5"}}'"#).unwrap();
        check(thread, json!({"message":"continue"}), "", false);
        assert_clean_checkpoint_tainted(profiles, db);
    });
}

#[test]
fn mailbox_obeys_local_deletion_while_projection_is_active() {
    with_bridge(|dir, live, _, _, _| {
        // Stop at the last authorization step, before any real transport.
        let reached = std::cell::Cell::new(false);
        let attempt = |key| {
            reached.set(false);
            assert!(!mailbox_send(live, "one", key, b"reply".to_vec(), DeliveryMode::Queue, &|| {
                reached.set(true);
                false
            }));
            reached.get()
        };
        assert!(attempt("mbx:active"));
        let links = dir.join("t3-thread-links.json");
        std::fs::write(&links, r#"{"one":{"deleted":true}}"#).unwrap();
        assert!(!attempt("mbx:deleted"));
        std::fs::write(links, "{").unwrap();
        assert!(!attempt("mbx:unreadable"));
    });
}

fn direct_send_with_change(change: impl FnOnce(&Path, &Connection)) {
    with_bridge(|dir, live, db, _, profiles| {
        let head = crate::http::parse_head(
            b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 19\r\n\r\n{\"message\":\"reply\"}",
        ).unwrap();
        let response = respond(
            |_, verb, id, input, options| {
                assert_eq!(options.mode, DeliveryMode::Auto);
                let check = options.recheck.unwrap();
                assert!(check(false));
                deliver_with(verb, id, input, options, |_| {
                    change(dir, db);
                    assert!(!check(true), "MCP must stop before tools/call");
                    Err(DeliveryError::Runtime)
                }, || Ok(()), |(), _| panic!("CLI must recheck before sending"))
            },
            &head,
            Target::Thread("one"),
            Some(live),
            None,
            Some(profiles),
            |_| panic!(),
        );
        assert_eq!(response.status, 409);
        assert!(String::from_utf8_lossy(&response.body).contains("t3_thread_not_sendable"));
    });
}

#[test]
fn direct_send_stops_when_drain_begins_during_initialization() {
    direct_send_with_change(|dir, _| crate::t3_handoff::tests::start_drain(dir, "one"));
}

#[test]
fn auto_fallback_never_answers_a_new_question() {
    direct_send_with_change(|_, db| {
        db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='waiting'").unwrap();
    });
}

fn assert_clean_checkpoint_tainted(profiles: &std::sync::Mutex<ThreadStore>, db: &Connection) {
    use crate::worktrees::tests::{TempGitFixture, run_test_git};
    let git = TempGitFixture::new("direct-checkpoint");
    run_test_git(&git.repo, &["remote", "add", "origin", "git@git.example:team/demo.git"]);
    let root = profiles.lock().unwrap().state_dir().to_owned();
    db.execute_batch(r#"
        ALTER TABLE projection_projects ADD COLUMN workspace_root;
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
        INSERT INTO orchestration_v2_projection_messages VALUES (1,'one','assistant',1,'{"text":"Tests passed"}');
    "#).unwrap();
    db.execute("UPDATE projection_projects SET workspace_root=?1", [git.repo.to_str().unwrap()]).unwrap();
    let checkpoint = transfer::checkpoint(&root, &root, "node.tailnet.example", "one").unwrap();
    assert_eq!(checkpoint.handoff_summary, "Tests passed");
    assert!(checkpoint.ml_tainted);
}

#[test]
fn restricted_direct_send_requires_writable_profile_before_transport() {
    with_bridge(|dir, live, db, _, profiles| {
        db.execute_batch("UPDATE orchestration_v2_projection_runs SET provider='codex',provider_instance_id='codex',
            payload_json=(SELECT payload_json FROM orchestration_v2_projection_threads)").unwrap();
        std::fs::write(dir.join("sessions/profiles"), b"block profile writer").unwrap();
        let body = json!({"message":"review embeddings"}).to_string();
        let raw = format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let head = crate::http::parse_head(raw.as_bytes()).unwrap();
        for store in [None, Some(profiles)] {
            let response = respond(
                |_, verb, id, input, options| {
                    assert!(!options.recheck.unwrap()(true), "unpersisted exclusion must fail recheck");
                    deliver_with(
                        verb, id, input, options,
                        |_| Err(DeliveryError::Runtime),
                        || Ok(()),
                        |(), _| panic!("unpersisted exclusion reached transport"),
                    )
                },
                &head, Target::Thread("one"), Some(live), Some(dir), store, |_| panic!(),
            );
            assert_eq!(response.status, 409);
        }
    });
}

#[test]
fn receipt_only_lookup_never_restricts_the_thread() {
    with_bridge(|dir, live, db, check, profiles| {
        db.execute_batch("UPDATE orchestration_v2_projection_runs SET provider='codex',provider_instance_id='codex',
            payload_json=(SELECT payload_json FROM orchestration_v2_projection_threads)").unwrap();
        check(Target::Thread("one"), json!({"message":"hello","client_request_id":"prior"}), "", true);
        for (id, code) in [("absent", "t3_receipt_missing"), ("prior", "t3_request_conflict")] {
            let body = json!({"message":"review embeddings","client_request_id":id,"retry_only":true}).to_string();
            let raw = format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let head = crate::http::parse_head(raw.as_bytes()).unwrap();
            let response = respond(
                |_, _, _, _, _| panic!("receipt lookup attempted delivery"),
                &head, Target::Thread("one"), Some(live), Some(dir), Some(profiles), |_| panic!(),
            );
            assert_eq!(response.status, 409);
            assert!(String::from_utf8_lossy(&response.body).contains(code));
            let key = ThreadKey::parse("t3:one").unwrap();
            let profile = profiles.lock().unwrap().thread_profile(&key).unwrap();
            assert_ne!(profile.bindings.ml_claude_excluded, Some(true));
        }
    });
}

#[test]
fn t3_push_honors_claude_ml_context_isolation_toggle() {
    use crate::toggles::{TOGGLES_FILE_NAME, ToggleStore};

    with_bridge(|dir, _, _, check, profiles| {
        let thread = Target::Thread("one");
        // Default (true): active run is Claude Opus, so ML message is refused with 409.
        check(thread, json!({"message":"review embeddings"}), "", false);

        // Disabled (false): ML message succeeds even on Claude-bound T3 thread and records taint.
        let toggles = ToggleStore::new(dir);
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": false}
                }))
                .unwrap(),
                1,
            )
            .unwrap();
        check(thread, json!({"message":"review embeddings"}), "", true);
        let key = ThreadKey::parse("t3:one").unwrap();
        assert_eq!(
            profiles
                .lock()
                .unwrap()
                .thread_profile(&key)
                .unwrap()
                .bindings
                .ml_claude_excluded,
            Some(true)
        );

        // Re-enabled (true) and corrupt toggles.json both fail closed with 409.
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": true}
                }))
                .unwrap(),
                2,
            )
            .unwrap();
        check(thread, json!({"message":"review embeddings"}), "", false);
        check(thread, json!({"message":"continue"}), "", false);

        std::fs::write(dir.join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        check(thread, json!({"message":"review embeddings"}), "", false);
        check(thread, json!({"message":"continue"}), "", false);
    });
}

#[test]
fn blocked_recheck_and_delivery_never_persist_ml_claude_excluded() {
    with_bridge(|dir, live, db, _, profiles| {
        let key = ThreadKey::parse("t3:one").unwrap();
        let text = json!({"message":"review embeddings"}).to_string();
        let raw = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{text}",
            text.len()
        );
        let head = crate::http::parse_head(raw.as_bytes()).unwrap();

        // 1. Blocked initial admission on Claude-bound thread does not persist exclusion.
        let blocked = respond(
            |_, _, _, _, _| panic!("blocked send reached transport"),
            &head,
            Target::Thread("one"),
            Some(live),
            Some(dir),
            Some(profiles),
            |_| panic!(),
        );
        assert_eq!(blocked.status, 409);
        assert_ne!(
            profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded,
            Some(true)
        );

        // 2. Eligible Codex thread passes admission, then rebinds to Claude before recheck:
        //    failed recheck must NOT persist ml_claude_excluded.
        db.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET provider='codex',provider_instance_id='codex',
             payload_json=(SELECT payload_json FROM orchestration_v2_projection_threads)",
        )
        .unwrap();
        let response = respond(
            |_, _, _, _, options| {
                db.execute_batch(
                    r#"UPDATE orchestration_v2_projection_runs
                       SET provider='claudeAgent',provider_instance_id='claudeAgent',
                           payload_json='{"modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-5-5"}}'"#,
                )
                .unwrap();
                assert!(!options.recheck.unwrap()(true), "rebound Claude target must fail recheck");
                Err(DeliveryError::NotSendable)
            },
            &head,
            Target::Thread("one"),
            Some(live),
            Some(dir),
            Some(profiles),
            |_| panic!(),
        );
        assert_eq!(response.status, 409);
        assert_ne!(
            profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded,
            Some(true),
            "blocked recheck must not persist ml_claude_excluded=true"
        );

        // 3. Eligible Codex thread entering waiting state before recheck also must not mutate profile.
        db.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='running',provider='codex',provider_instance_id='codex',
             payload_json=(SELECT payload_json FROM orchestration_v2_projection_threads)",
        )
        .unwrap();
        let response = respond(
            |_, _, _, _, options| {
                db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='waiting'")
                    .unwrap();
                assert!(!options.recheck.unwrap()(true), "waiting thread must fail recheck");
                Err(DeliveryError::NotSendable)
            },
            &head,
            Target::Thread("one"),
            Some(live),
            Some(dir),
            Some(profiles),
            |_| panic!(),
        );
        assert_eq!(response.status, 409);
        assert_ne!(
            profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded,
            Some(true),
            "waiting recheck must not persist ml_claude_excluded=true"
        );

        // 4. Waiting thread with DeliveryMode::Steer rejects with 409 before transport and leaves profile unchanged.
        let steer_text = json!({"message":"review embeddings","mode":"steer"}).to_string();
        let steer_raw = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{steer_text}",
            steer_text.len()
        );
        let steer_head = crate::http::parse_head(steer_raw.as_bytes()).unwrap();
        let steer_blocked = respond(
            |_, _, _, _, _| panic!("waiting steer must be rejected before transport"),
            &steer_head,
            Target::Thread("one"),
            Some(live),
            Some(dir),
            Some(profiles),
            |_| panic!(),
        );
        assert_eq!(steer_blocked.status, 409);
        assert!(String::from_utf8_lossy(&steer_blocked.body).contains("t3_thread_not_sendable"));
        assert_ne!(
            profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded,
            Some(true),
            "waiting steer rejection must not persist ml_claude_excluded=true"
        );

        // 5. Pre-delivery failure before recheck (e.g. MCP transport unavailable) leaves profile unchanged.
        db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='running'").unwrap();
        let unavailable = respond(
            |_, _, _, _, _| Err(DeliveryError::Unavailable),
            &head,
            Target::Thread("one"),
            Some(live),
            Some(dir),
            Some(profiles),
            |_| panic!(),
        );
        assert_eq!(unavailable.status, 503);
        assert_ne!(
            profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded,
            Some(true),
            "pre-delivery failure before recheck must not persist ml_claude_excluded=true"
        );

        // 6. Thread becoming non-sendable (drain starts before recheck) rejects with 409 and leaves profile unchanged.
        let drained = respond(
            |_, _, _, _, options| {
                crate::t3_handoff::tests::start_drain(dir, "one");
                assert!(!options.recheck.unwrap()(true), "drained thread must fail recheck");
                Err(DeliveryError::NotSendable)
            },
            &head,
            Target::Thread("one"),
            Some(live),
            Some(dir),
            Some(profiles),
            |_| panic!(),
        );
        assert_eq!(drained.status, 409);
        assert!(String::from_utf8_lossy(&drained.body).contains("t3_thread_not_sendable"));
        assert_ne!(
            profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded,
            Some(true),
            "non-sendable drain failure must not persist ml_claude_excluded=true"
        );
    });
}

#[test]
fn project_start_thread_export_honors_ml_isolation_toggle_and_keeps_integrity() {
    use crate::toggles::{TOGGLES_FILE_NAME, ToggleStore};

    with_bridge(|dir, _, _, check, profiles| {
        {
            let store = profiles.lock().unwrap();
            let now = chrono::Utc::now();
            let msg = |content: &str| crate::threads::NewMessage {
                id: None,
                role: "assistant".into(),
                content: content.into(),
                finish_reason: None,
                partial: false,
            };
            // Thread with ML message history.
            store
                .create_thread(
                    crate::threads::NewThread {
                        id: Some("ml-msg".into()),
                        title: "ml-msg".into(),
                        provider: "codex".into(),
                        model: "gpt-6.3-astra".into(),
                        project_id: None,
                    },
                    now,
                )
                .unwrap();
            store.append_message("ml-msg", msg("review Qwen embeddings"), now).unwrap();

            // Thread with ML audited snapshot summary.
            store
                .create_thread(
                    crate::threads::NewThread {
                        id: Some("ml-snap".into()),
                        title: "ml-snap".into(),
                        provider: "codex".into(),
                        model: "gpt-6.3-astra".into(),
                        project_id: None,
                    },
                    now,
                )
                .unwrap();
            let (_, thread) = store.append_message("ml-snap", msg("ready"), now).unwrap();
            let plan = thread.plan_clear("review Qwen embeddings", now).unwrap();
            store.commit_auto_clear(plan).unwrap();
        }

        // Default (true): both ML threads rejected with 409.
        for id in ["ml-msg", "ml-snap"] {
            check(Target::Threads, json!({"project_id":"p","thread_id":id}), "stored", false);
        }

        // Disabled (false): both ML threads allowed.
        let toggles = ToggleStore::new(dir);
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": false}
                }))
                .unwrap(),
                1,
            )
            .unwrap();
        for id in ["ml-msg", "ml-snap"] {
            check(Target::Threads, json!({"project_id":"p","thread_id":id}), "stored", true);
        }

        // Snapshot integrity checks remain enforced even when ml_isolation is false.
        let snap_thread = profiles.lock().unwrap().get_thread("ml-snap").unwrap();
        let bad_json = project_export(&snap_thread, false, || Ok(b"{not-json".to_vec()));
        assert_eq!(bad_json.err().map(|r| r.status), Some(409));
        let missing_summary = project_export(&snap_thread, false, || Ok(br#"{"ok":true}"#.to_vec()));
        assert_eq!(missing_summary.err().map(|r| r.status), Some(409));

        // Re-enabled (true) and corrupt toggles.json both fail closed with 409.
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": true}
                }))
                .unwrap(),
                2,
            )
            .unwrap();
        for id in ["ml-msg", "ml-snap"] {
            check(Target::Threads, json!({"project_id":"p","thread_id":id}), "stored", false);
        }
        std::fs::write(dir.join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        for id in ["ml-msg", "ml-snap"] {
            check(Target::Threads, json!({"project_id":"p","thread_id":id}), "stored", false);
        }
    });
}

fn read_mcp_request(stream: &std::net::TcpStream) -> (String, Option<Value>) {
    use std::io::{BufRead, BufReader, Read};
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let method = first.split_whitespace().next().unwrap().to_owned();
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" { break; }
        if let Some(v) = line.strip_prefix("Content-Length: ") { len = v.trim().parse().unwrap(); }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    (method, (!body.is_empty()).then(|| serde_json::from_slice(&body).unwrap()))
}

fn spawn_mcp_loopback(
    mode: &'static str, db_path: std::path::PathBuf, on_notify_sql: Option<&'static str>,
) -> (u16, std::thread::JoinHandle<()>) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut s = listener.accept().unwrap().0;
        let (m, req) = read_mcp_request(&s);
        assert_eq!((m.as_str(), req.unwrap()["method"].as_str()), ("POST", Some("initialize")));
        if mode == "init_fail" {
            write!(s, "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n").unwrap();
            return;
        }
        let init = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}).to_string();
        write!(s, "HTTP/1.1 200 OK\r\nMcp-Session-Id: s1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init}", init.len()).unwrap();
        let mut s = listener.accept().unwrap().0;
        let (m, req) = read_mcp_request(&s);
        assert_eq!((m.as_str(), req.unwrap()["method"].as_str()), ("POST", Some("notifications/initialized")));
        if let Some(sql) = on_notify_sql {
            let db = Connection::open(&db_path).unwrap();
            db.busy_timeout(Duration::from_secs(2)).unwrap();
            db.execute_batch(sql).unwrap();
        }
        write!(s, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
        if mode == "succeed" {
            let mut s = listener.accept().unwrap().0;
            let (m, req) = read_mcp_request(&s);
            assert_eq!((m.as_str(), req.unwrap()["method"].as_str()), ("POST", Some("tools/call")));
            let reply = json!({"jsonrpc":"2.0","id":2,"result":{"structuredContent":{
                "threadId":"one","messageId":"m1","runId":"r1","delivery":"queued","status":"queued"
            }}}).to_string();
            write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
        let mut s = listener.accept().unwrap().0;
        assert_eq!(read_mcp_request(&s).0, "DELETE", "expected MCP session cleanup without extra tools/call");
        write!(s, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    (port, handle)
}

#[test]
fn wire_boundary_persistence_only_commits_immediately_before_mcp_or_cli_send() {
    struct PortProbe(u16);
    impl crate::live_routes::ServiceProbeBackend for PortProbe {
        fn probe_services(&self) -> std::collections::BTreeMap<String, crate::live_routes::LocalServiceStatus> {
            [("t3_code".into(), crate::live_routes::LocalServiceStatus { up: true, port: self.0, latency_ms: None })].into()
        }
    }
    let make_env = |port: u16| {
        let dir = crate::storage::tests::TempDir::new("wire-boundary");
        let mut live = LiveServices::new().with_service_prober(std::sync::Arc::new(PortProbe(port)));
        live.bridge_userdata = Some(dir.path().into());
        live.daemon_dir = Some(dir.path().into());
        let profiles = std::sync::Mutex::new(ThreadStore::open(dir.path()).unwrap());
        std::fs::write(dir.path().join("server-runtime.json"), json!({"port":port,"origin":format!("http://127.0.0.1:{port}")}).to_string()).unwrap();
        let db = Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch(r#"
            CREATE TABLE projection_projects(project_id,archived_at,deleted_at);
            INSERT INTO projection_projects VALUES('p',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_threads(
                thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
            CREATE TABLE orchestration_v2_projection_runs(
                run_id,thread_id,status,ordinal,completed_at,provider,provider_instance_id,payload_json);
            INSERT INTO orchestration_v2_projection_threads VALUES('one','Test','p',0,
                '{"modelSelection":{"instanceId":"codex","model":"gpt-6.3-astra"}}',NULL,NULL);
            INSERT INTO orchestration_v2_projection_runs VALUES('active','one','running',1,NULL,
                'codex','codex','{"modelSelection":{"instanceId":"codex","model":"gpt-6.3-astra"}}');
        "#).unwrap();
        (dir, live, profiles)
    };
    let excluded = |profiles: &std::sync::Mutex<ThreadStore>| {
        let key = ThreadKey::parse("t3:one").unwrap();
        profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded
    };
    let post = |body: Value| {
        let s = body.to_string();
        format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{s}", s.len())
            .into_bytes()
    };
    let token = crate::native_harness::SecretValue::new("fixture-only").unwrap();
    let rebind_sql = concat!(
        "UPDATE orchestration_v2_projection_threads SET payload_json=",
        r#"'{"modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-5-5"}}'"#,
    );
    // (a) MCP init failure, (b) mid-handshake rebind/waiting, and (d1) successful MCP wire send.
    for (mode, sql, status, code, persisted) in [
        ("init_fail", None, 503, "t3_send_unavailable", false),
        ("abort", Some(rebind_sql), 409, "t3_thread_not_sendable", false),
        ("abort", Some("UPDATE orchestration_v2_projection_runs SET status='waiting'"), 409, "t3_thread_not_sendable", false),
        ("succeed", None, 200, "queued", true),
    ] {
        let (dir, mut live, profiles) = make_env(0);
        let (port, handle) = spawn_mcp_loopback(mode, dir.path().join("statev2.sqlite"), sql);
        live = live.with_service_prober(std::sync::Arc::new(PortProbe(port)));
        std::fs::write(dir.path().join("server-runtime.json"), json!({"port":port,"origin":format!("http://127.0.0.1:{port}")}).to_string()).unwrap();
        let raw = post(json!({"message":"review embeddings","mode":"queue","client_request_id":"mcp-1"}));
        let res = respond(|_, verb, id, input, options| {
            deliver_with(verb, id, input, options, |msg| {
                if options.recheck.is_some_and(|c| !c(false)) { return Err(DeliveryError::NotSendable); }
                mcp::send_on_port(id, msg, options, &token)
            }, || panic!("no CLI fallback"), |(), _| panic!())
        }, &crate::http::parse_head(&raw).unwrap(), Target::Thread("one"), Some(&live), Some(dir.path()), Some(&profiles), |_| panic!());
        handle.join().unwrap();
        assert_eq!(res.status, status);
        assert!(String::from_utf8_lossy(&res.body).contains(code));
        assert_eq!(excluded(&profiles) == Some(true), persisted, "MCP mode={mode}");
    }
    // (c) CLI pre-spawn local_runtime and client(dir) failures do not persist; (d2) CLI send does persist.
    let (dir, live, profiles) = make_env(3773);
    for (fail_runtime, expected_code) in [(true, "t3_local_runtime_unavailable"), (false, "t3_send_unavailable")] {
        std::fs::write(dir.path().join("server-runtime.json"), r#"{"port":3773,"origin":"http://127.0.0.1:3773"}"#).unwrap();
        let raw = post(json!({"message":"review embeddings"}));
        let res = respond(|d, verb, id, input, options| {
            deliver_with(verb, id, input, options, |_| Err(DeliveryError::Unavailable), || {
                if fail_runtime {
                    std::fs::write(d.join("server-runtime.json"), r#"{"port":9999,"origin":"http://127.0.0.1:9999"}"#).unwrap();
                }
                if !local_runtime(d, options.port) { return Err(DeliveryError::RuntimeChanged); }
                client(Path::new("")).map_err(|_| DeliveryError::Unavailable)
            }, |_, _| panic!("pre-spawn failure must not run CLI"))
        }, &crate::http::parse_head(&raw).unwrap(), Target::Thread("one"), Some(&live), Some(dir.path()), Some(&profiles), |_| panic!());
        assert_eq!(res.status, 503);
        assert!(String::from_utf8_lossy(&res.body).contains(expected_code));
        assert_ne!(excluded(&profiles), Some(true));
    }
    std::fs::write(dir.path().join("server-runtime.json"), r#"{"port":3773,"origin":"http://127.0.0.1:3773"}"#).unwrap();
    let raw = post(json!({"message":"review embeddings"}));
    let res = respond(|d, verb, id, input, options| {
        deliver_with(verb, id, input, options, |_| Err(DeliveryError::Unavailable), || {
            if !local_runtime(d, options.port) { return Err(DeliveryError::RuntimeChanged); }
            Ok(())
        }, |(), _| Ok(json!({"threadId":"one","runId":"r1","messageId":"m1","delivery":"queued","status":"queued"}).to_string().into_bytes()))
    }, &crate::http::parse_head(&raw).unwrap(), Target::Thread("one"), Some(&live), Some(dir.path()), Some(&profiles), |_| panic!());
    assert_eq!(res.status, 200);
    assert_eq!(excluded(&profiles), Some(true));
}
