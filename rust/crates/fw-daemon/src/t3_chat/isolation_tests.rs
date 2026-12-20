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
                assert!(options.recheck.unwrap()());
                Ok(json!({"accepted":true}))
            },
            &head,
            target,
            Some(&live),
            Some(dir.path()),
            Some(&profiles),
            |_| Ok(export.as_bytes().to_vec()),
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
    test(dir.path(), &db, &check, &profiles);
}

#[test]
fn restricted_bridge_checks_active_turn_and_refuses_unpinned_starts() {
    with_bridge(|_, db, check, profiles| {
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
        check(thread, json!({"message":"continue"}), "", true);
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
    with_bridge(|dir, db, check, _| {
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
    });
}
