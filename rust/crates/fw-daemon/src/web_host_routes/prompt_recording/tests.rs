use super::*;
use crate::restart_continuation::RunStatus;
use crate::storage::tests::TempDir;
use std::fs;

mod images;
mod lifecycle;

const ID: &str = "admission";

#[test]
fn identical_wake_crashes_halt_on_fourth_restart() {
    use crate::x_watch::{AccountWatchDrainer, DrainContext, DrainOutcome};
    let (root, cfg, executor) = fixture();
    let inbox = Arc::new(crate::wake_inbox::WakeInbox::open(root.path()).unwrap());
    assert!(inbox.push_account_batch(&crate::storage::nonce().unwrap(), ID, &Utc::now().to_rfc3339(), vec![json!({
        "source": "x_watch", "account": "news", "source_kind": "x_post",
        "id": "one", "title": "item", "url": "https://x.com/news/status/1",
    })]));
    let cfg = cfg.with_prompt_wake_inbox(inbox.clone());
    let seq = inbox.pending_account_watch_for_thread_fresh(ID).unwrap()[0].sequence;
    let prompt = &format!("[Account watch wake] Triage 1 queued update(s) from watched accounts (sequences {seq}..={seq}).");
    let mut ids = std::collections::HashSet::new();
    for crash in 1..=4 {
        let guard = cfg.begin_thread_prompt(ID).unwrap();
        let (user, _) = guard.record_run(true, prompt, &[], Utc::now(), &mut false, |store| {
            Ok((None, wake_retry(&store.get_thread(ID).unwrap(), prompt)))
        }).unwrap();
        assert!(ids.insert(user.id.clone()));
        // Simulate process loss before the guard can settle the running lineage.
        guard.clear_recorded();
        drop(guard);
        let store = cfg.prompt_threads.as_ref().unwrap().lock().unwrap();
        store.reconcile_interrupted_runs(Utc::now()).unwrap();
        let record = store.recorded_run(ID).unwrap().unwrap();
        assert_eq!(record.runs.len(), crash);
        assert_eq!(record.runs.last().unwrap().id, user.id);
        assert_eq!(record.continuation.is_some(), crash < 4);
        if crash == 4 {
            assert_eq!(record.halt_reason.as_deref(), Some("crash_loop_halted"));
        }
    }
    let threads = cfg.prompt_threads.as_ref().unwrap();
    let before = threads.lock().unwrap().get_thread(ID).unwrap().messages.len();
    let ctx = DrainContext {
        delegation: None,
        web: cfg.clone().for_schedule(),
        fw_dir: None,
        auto_policy: None,
        provider_eval: None,
        status: json!({"meters":{"claude":{"enabled":true,"available":true,"auth_ok":true}}}).into(),
        providers: json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
        now: Utc::now(),
    };
    let outcome = AccountWatchDrainer::new().drain_thread_sync(
        ID, threads, &inbox, &ctx, std::time::Instant::now(),
    );
    assert_eq!(outcome, DrainOutcome::Blocked("crash_loop_halted".into()));
    assert!(executor.0.lock().unwrap().is_empty());
    assert_eq!(inbox.pending_account_watch_for_thread_fresh(ID).unwrap()[0].sequence, seq);
    {
        let store = threads.lock().unwrap();
        assert_eq!(store.get_thread(ID).unwrap().messages.len(), before);
        let record = store.recorded_run(ID).unwrap().unwrap();
        assert_eq!(record.runs.len(), 4);
        assert_eq!(record.halt_reason.as_deref(), Some("crash_loop_halted"));
    }
    let snap = Snapshot { status: &ctx.status, providers: &ctx.providers };
    let body = json!({"prompt":"resume","thread_id":ID,"record_in_thread":true});
    let response = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), Utc::now());
    assert_eq!(response.status, 200);
    assert_eq!(executor.0.lock().unwrap().len(), 1);
    assert!(threads.lock().unwrap().recorded_run(ID).unwrap().unwrap().halt_reason.is_none());
}

#[test]
fn urgent_mailbox_signal_only_steers_the_bound_active_turn() {
    let cfg = WebHostConfig::new();
    let now = Utc::now();
    let guard = cfg.begin_thread_prompt(ID).unwrap();
    cfg.signal_mailbox(ID, now);
    assert!(cfg.prompt_steer_queue.list(ID).is_empty());
    guard.bind_request(None, Some("active".into()));
    cfg.signal_mailbox("unrelated", now);
    assert!(cfg.prompt_steer_queue.list("unrelated").is_empty());
    cfg.signal_mailbox(ID, now);
    drop(guard);
    cfg.signal_mailbox(ID, now);
    assert_eq!(cfg.prompt_steer_queue.list(ID).len(), 1);
}

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl PromptExecutor for Recorder {
    fn uses_cli_arguments(&self, _: &ResolvedPromptRequest, _: bool) -> bool {
        true
    }

    fn execute(
        &self,
        req: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.0.lock().unwrap().push(req.prompt.clone());
        Ok(PromptExecutionOutput {
            provider: req.provider.clone(),
            model: req.model.clone().unwrap(),
            reply: "stored".into(),
            latency_ms: None,
        })
    }
}

fn fixture() -> (TempDir, WebHostConfig, Arc<Recorder>) {
    let root = TempDir::new("prompt-admission");
    let store = ThreadStore::open(root.path()).unwrap();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some(ID.into()),
                title: ID.into(),
                provider: "claude".into(),
                model: "claude-sonnet-4-5".into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap();
    let executor = Arc::new(Recorder::default());
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(executor.clone())
        .with_uploads_dir(root.path().join("uploads"));
    (root, cfg, executor)
}

#[test]
fn recorded_dispatch_binds_the_persisted_thread_to_loopback() {
    #[derive(Default)]
    struct Windows(Mutex<Vec<Option<String>>>);
    impl PromptExecutor for Windows {
        fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            let endpoint = &default_loopback_prompt_endpoints()[0];
            let (packet, _) = loopback_text::packet(req, endpoint)?;
            self.0.lock().unwrap().push(packet.prompt_window);
            Recorder::default().execute(req)
        }
    }
    let (_root, cfg, _) = fixture();
    let windows = Arc::new(Windows::default());
    let cfg = cfg.with_prompt_executor(windows.clone());
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let threads = cfg.prompt_threads.as_ref().unwrap();
    threads.lock().unwrap().create_thread(crate::threads::NewThread {
        id: Some("second".into()), title: "second".into(), provider: "claude".into(),
        model: "claude-sonnet-4-5".into(), project_id: None,
    }, Utc::now()).unwrap();
    for (id, prompt) in [(ID, "same"), ("second", "same"), (ID, "later")] {
        let body = json!({"prompt":prompt, "thread_id":id, "record_in_thread":true}).to_string();
        let response = respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), Utc::now());
        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
    }
    let keys = windows.0.lock().unwrap();
    assert_eq!(keys.len(), 3);
    assert_ne!(keys[0], keys[1]);
    assert_eq!(keys[0], keys[2]);
}

#[test]
fn prompt_completion_confirms_model_without_inventing_usage() {
    let (_root, cfg, _) = fixture();
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let body = json!({"prompt":"hello","thread_id":ID,"record_in_thread":true});
    let response = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&cfg), Utc::now());
    assert_eq!(response.status, 200);
    let rows = cfg.prompt_threads.unwrap().lock().unwrap().registry.list().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider_id, "claudeAgent");
    assert_eq!(rows[0].probe_status, crate::model_registry::Status::Observed);
    assert_eq!(rows[0].efficiency_profile.sample_count, 0);
}

#[test]
fn only_authenticated_raw_user_field_is_captured() {
    let (root, mut cfg, _) = fixture();
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let store=crate::project_memory::Store::new(root.path());
    for (verified,text) in [(false,"I prefer tables"),(true,"summarize"),(true,"I prefer bullet points")] {
        cfg.authenticated_user=verified;
        let body=json!({"prompt":text,"thread_id":ID,"record_in_thread":true,
            "attachments":[{"name":"I prefer tabs"}],
            "history":[{"role":"assistant","content":"I prefer spaces"}]}).to_string();
        let response=respond_api_prompt(None,body.as_bytes(),&snap,Some(&cfg),Utc::now());
        assert_eq!(response.status,200,"{}",String::from_utf8_lossy(&response.body));
    }
    let rows=store.routines(None,None,true,"").unwrap();
    assert_eq!(rows.len(),1);
    assert_eq!(rows[0]["preference"],"bullet points");
}

fn run_record(root: &Path) -> Value {
    let record = ThreadStore::open(root).unwrap().recorded_run(ID).unwrap().unwrap();
    serde_json::to_value(&record.runs[0]).unwrap()
}

#[test]
fn failed_run_write_preserves_steers_history_and_existing_upload_then_retries_once() {
    let (root, cfg, executor) = fixture();
    let now = Utc::now();
    let dir = root.path().join("uploads");
    let url = "data:text/plain;base64,dGVzdA==";
    let old = save_attachment(&dir, url, now).unwrap();
    let steer = cfg
        .prompt_steer_queue
        .enqueue(ID, "keep this", now)
        .unwrap()
        .0;
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let body = json!({
        "prompt":"do it","thread_id":ID,"record_in_thread":true,"prompt_id":"p1",
        "client_request_id":"retry-recording",
        "attachments":[{"upload_id":old.file_name().unwrap().to_str().unwrap()}, {"data_url":url}]
    }).to_string();
    let send = || respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), now);
    let blocked = root.path().join("sessions/restart-runs");
    fs::write(&blocked, b"fixture").unwrap();
    let failed = send();
    assert_eq!(
        failed.status,
        500,
        "{}",
        String::from_utf8_lossy(&failed.body)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&failed.body).unwrap()["error"]["code"],
        "thread_run_save_failed"
    );
    assert!(executor.0.lock().unwrap().is_empty());
    assert_eq!(cfg.prompt_steer_queue.list(ID), vec![steer]);
    assert!(
        cfg.prompt_trace_store
            .snapshot("p1", None)
            .events
            .iter()
            .all(|event| !event.title.starts_with("Applied "))
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(fs::read(&old).unwrap(), b"test");
    let history = || {
        ThreadStore::open(root.path())
            .unwrap()
            .get_thread(ID)
            .unwrap()
            .messages
    };
    assert!(history().is_empty());

    fs::remove_file(blocked).unwrap();
    let retried = send();
    assert_eq!(
        retried.status,
        200,
        "{}",
        String::from_utf8_lossy(&retried.body)
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    let calls = executor.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].matches("keep this").count(), 1);
    assert!(cfg.prompt_steer_queue.list(ID).is_empty());
    let messages = history();
    assert_eq!(messages.len(), 2);
    assert!(messages[0].metadata.is_none());
    assert_eq!(run_record(root.path())["id"], messages[0].id);
    assert_eq!(run_record(root.path())["status"], "Completed");
}

#[test]
fn interrupted_after_recording_replays_without_duplicate_history() {
    struct InterruptBeforeSubmission;
    impl PromptExecutor for InterruptBeforeSubmission {
        fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            unreachable!()
        }

        fn execute_with_handoff(
            &self,
            _: &ResolvedPromptRequest,
            _: Option<&PromptTraceStore>,
            _: Option<&AutoRoutePolicy>,
            _: &mut dyn FnMut(),
        ) -> Result<PromptExecutionOutput, PromptError> {
            PROMPT_INTERRUPT.with_borrow(|signal| {
                signal.as_ref().unwrap().store(PROMPT_INTERRUPTED, Ordering::Release);
            });
            Err(PromptError::InvalidInput("prompt_interrupted".into()))
        }
    }
    let (root, cfg, _) = fixture();
    let cfg = cfg.with_prompt_executor(Arc::new(InterruptBeforeSubmission));
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    let dir = root.path().join("uploads");
    let photo = save_attachment(&dir, images::PNG, Utc::now()).unwrap();
    let upload = photo.file_name().unwrap().to_str().unwrap();
    let body = json!({"prompt":"only once", "thread_id":ID, "record_in_thread":true,
        "attachments":[{"upload_id":upload}],
        "client_request_id":"interrupt-retry"}).to_string();
    let send = || respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), Utc::now());
    assert_eq!(send().status, 409);
    let retry = send();
    assert_eq!(retry.status, 409);
    assert_eq!(serde_json::from_slice::<Value>(&retry.body).unwrap()["replayed"], true);
    let messages = ThreadStore::open(root.path()).unwrap().get_thread(ID).unwrap().messages;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].metadata, Some(json!({"upload_ids":[upload]})));
    assert!(photo.is_file());
}

#[test]
fn refused_loopback_restores_steer_and_staged_upload_for_retry() {
    let (root, cfg, _) = fixture();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let exec = HarnessPromptExecutor::unavailable().with_loopback_endpoints(vec![
        LoopbackPromptEndpoint::new("qwen4", base, DEFAULT_QWEN4_LOCAL_MODEL),
    ]);
    let cfg = cfg.with_prompt_executor(Arc::new(exec));
    let now = Utc::now();
    let steer = cfg.prompt_steer_queue.enqueue(ID, "keep this", now).unwrap().0;
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let body = json!({"prompt":"go", "thread_id":ID, "provider":"qwen4",
        "client_request_id":"refused", "attachments":[{"data_url":"data:text/plain;base64,dGVzdA=="}]
    }).to_string();
    for _ in 0..2 {
        let response = respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), now);
        let data = serde_json::from_slice::<Value>(&response.body).unwrap();
        // Closed loopback ports can time out on Windows before refusal is reported.
        assert!(matches!(response.status, 503 | 504), "{data}");
        assert_eq!(cfg.prompt_steer_queue.list(ID), vec![steer.clone()]);
        assert_eq!(fs::read_dir(root.path().join("uploads")).unwrap().count(), 0);
    }
}

#[test]
fn admission_rejection_restores_steers_and_discards_only_staged_uploads() {
    let (root, cfg, _) = fixture();
    let cfg = cfg.with_prompt_executor(Arc::new(HarnessPromptExecutor::unavailable()));
    let now = Utc::now();
    let dir = root.path().join("uploads");
    let url = "data:text/plain;base64,dGVzdA==";
    let old = save_attachment(&dir, url, now).unwrap();
    let queue = &cfg.prompt_steer_queue;
    let expected: Vec<_> = (0..MAX_QUEUED_STEERS).map(|_| {
        queue.enqueue(ID, &"x".repeat(MAX_STEER_MESSAGE_BYTES), now).unwrap().0
    }).collect();
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let body = json!({"prompt":"go", "thread_id":ID, "provider":"claude",
        "client_request_id":"oversized", "attachments":[{"data_url":url}]}).to_string();
    let send = || respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), now);
    let response = send();
    assert_eq!(response.status, 400, "{}", String::from_utf8_lossy(&response.body));
    assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"], "invalid_request");
    assert_eq!(queue.list(ID), expected);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(fs::read(&old).unwrap(), b"test");
    assert_eq!(queue.drain(ID), expected);
    // A 5xx before submission must also release the key for the next attempt.
    for _ in 0..2 {
        let response = send();
        assert_eq!(response.status, 503);
        assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"], "prompt_executor_unavailable");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
}

#[test]
fn interrupted_admission_and_rejected_append_leave_history_unchanged() {
    let (root, cfg, _) = fixture();
    let active = cfg.begin_thread_prompt(ID).unwrap();
    assert_eq!(cfg.interrupt_thread_prompt(ID, None).status, 202);
    assert_eq!(
        active
            .record_run(false, "never sent", &[], Utc::now(), &mut false, |_| Ok((None, None)))
            .unwrap_err()
            .status,
        409
    );
    drop(active);
    assert!(ThreadStore::open(root.path()).unwrap().recorded_run(ID).unwrap().is_none());
    let active = cfg.begin_thread_prompt(ID).unwrap();
    assert_eq!(
        active
            .record_run(false, "", &[], Utc::now(), &mut false, |_| Ok((None, None)))
            .unwrap_err()
            .status,
        500
    );
    drop(active);
    assert_eq!(run_record(root.path())["status"], "Failed");
    let reopened = ThreadStore::open(root.path()).unwrap();
    reopened.reconcile_interrupted_runs(Utc::now()).unwrap();
    assert!(reopened.get_thread(ID).unwrap().messages.is_empty());
}

#[test]
fn saved_reply_retries_only_completed_and_never_drops_to_failed() {
    for permanent in [false, true] {
        let (root, cfg, _) = fixture();
        let active = cfg.begin_thread_prompt(ID).unwrap();
        active
            .record_run(false, "turn", &[], Utc::now(), &mut false, |_| Ok((None, None)))
            .unwrap();
        assert!(active.finish());
        let store = cfg.prompt_threads.as_ref().unwrap();
        append_thread_prompt_message(
            &store.lock().unwrap(),
            ID,
            "assistant",
            "saved",
            Utc::now(),
        )
        .unwrap();
        let mut writes = Vec::new();
        let settled = prompt_execution_response::settle_reply(&active, |status| {
            writes.push(status);
            if permanent || writes.len() == 1 {
                return Err(io::Error::other("injected write failure").into());
            }
            cfg.finish_recorded_prompt(ID, status)
        });
        drop(active);
        assert_eq!(settled, !permanent);
        assert_eq!(writes, [RunStatus::Completed; 2]);
        assert_eq!(
            run_record(root.path())["status"],
            if permanent { "Running" } else { "Completed" }
        );
        let reopened = ThreadStore::open(root.path()).unwrap();
        reopened.reconcile_interrupted_runs(Utc::now()).unwrap();
        assert_eq!(reopened.get_thread(ID).unwrap().messages.len(), 2);
    }
}
