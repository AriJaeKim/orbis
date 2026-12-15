use super::*;
use crate::runner::SessionService;
use crate::storage::tests::temp_root;
use crate::threads::{DelegateState, MAIN_CONSOLE_THREAD_ID, NewDelegate, ThreadStore};

#[test]
fn durable_completion_boundaries_recover_one_parent_message_and_cursor() {
    let dir = temp_root("durable-completion");
    let store = ThreadStore::open(&dir).unwrap();
    let now = Utc::now();
    let run = store
        .create_delegate(
            NewDelegate {
                parent_thread_id: MAIN_CONSOLE_THREAD_ID.into(),
                id: None,
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    store
        .transition_delegate(
            &run.id,
            DelegateState::Completed,
            Some("finished".into()),
            now,
        )
        .unwrap();
    assert!(store.delivery_pending(&run.id).unwrap());
    // Crash after terminal persistence, then after append before outbox ack.
    let path = dir
        .join("sessions/delegates")
        .join(format!("{}.json", run.id));
    let mut future: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    future["future_delivery_field"] = serde_json::json!(true);
    let bytes = serde_json::to_vec(&future).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    assert!(store.delivery_pending(&run.id).unwrap());
    let service = || SessionService::without_runner(ThreadStore::open(&dir).unwrap());
    let first = service();
    let events = first.wake_inbox().events_for(MAIN_CONSOLE_THREAD_ID);
    assert_eq!(events.len(), 1);
    assert!(!store.delivery_pending(&run.id).unwrap());
    drop(first);
    std::fs::write(&path, bytes).unwrap();
    let restarted = service();
    assert_eq!(
        restarted.wake_inbox().events_for(MAIN_CONSOLE_THREAD_ID),
        events
    );
    let thread = store.get_thread(MAIN_CONSOLE_THREAD_ID).unwrap();
    assert_eq!(thread.messages.len(), 1);
    assert_eq!(events[0].payload["message_id"], thread.messages[0].id);
    restarted
        .wake_inbox()
        .mark_applied_to_prompt(&[events[0].sequence].into_iter().collect());
    drop(restarted);
    let again = service();
    assert!(
        again
            .wake_inbox()
            .pending_for_prompt(MAIN_CONSOLE_THREAD_ID)
            .is_empty()
    );
    assert!(
        again
            .wake_inbox()
            .poll(None, events[0].sequence, 1)
            .events
            .is_empty()
    );
}

#[test]
fn durable_prompt_retries_reuse_root_and_reject_conflicts() {
    use crate::web_host_routes::{
        PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest, WebHostConfig,
        respond_api_prompt,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Executor(AtomicUsize);
    impl PromptExecutor for Executor {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert!(req.prompt_id.is_some());
            Ok(PromptExecutionOutput {
                reply: "test private reply".into(),
                provider: req.provider.clone(),
                model: "gpt-example".into(),
                latency_ms: None,
            })
        }
    }
    let dir = temp_root("durable-prompt");
    let executor = Arc::new(Executor(AtomicUsize::new(0)));
    let send = |text: &str, key: &str| {
        let sessions = SessionService::without_runner(ThreadStore::open(&dir).unwrap());
        let config = WebHostConfig::new()
            .with_prompt_threads(sessions.thread_store())
            .with_prompt_executor(executor.clone());
        let empty = serde_json::json!({});
        let snap = crate::http::Snapshot {
            status: &empty,
            providers: &empty,
        };
        let body = serde_json::json!({"provider":"codex","model":"gpt-example","prompt":text,"client_request_id":key});
        respond_api_prompt(
            None,
            body.to_string().as_bytes(),
            &snap,
            Some(&config),
            Utc::now(),
        )
    };
    let first = send("test private prompt", "original");
    assert_eq!(
        first.status,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    let retry = send("test private prompt", "original");
    let json =
        |r: &crate::http::Response| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap();
    assert_eq!(json(&retry)["prompt_id"], json(&first)["prompt_id"]);
    assert_eq!(json(&retry)["replayed"], true);
    assert_eq!(send("different", "original").status, 409);
    assert_eq!(send("test", "bad key").status, 400);
    assert_eq!(executor.0.load(Ordering::SeqCst), 1);
    let raw = std::fs::read_to_string(dir.join(JOURNAL)).unwrap();
    assert!(!raw.contains("private") && !raw.contains("original"));
}

#[test]
fn durable_post_effect_crash_suppresses_replay_and_releases_loop_capacity() {
    let dir = temp_root("durable-unknown");
    let reserve = |id: &str| {
        Ticket::begin_submitted(
            &dir,
            "occurrence",
            id,
            &"private",
            "root",
            Some("loop:test"),
        )
        .unwrap()
    };
    let Admission::New(t) = reserve("tick") else {
        panic!()
    };
    reconcile(&dir).unwrap();
    assert!(matches!(reserve("next"), Admission::Busy));
    mutate(&dir, |rows, _| {
        rows[0].owner.pid = std::process::id();
        rows[0].owner.start_s = Some(1);
        Ok(((), true))
    })
    .unwrap();
    reconcile(&dir).unwrap();
    assert!(matches!(reserve("tick"),Admission::Replay(r) if r.phase==Phase::Submitted));
    assert!(matches!(reserve("next"), Admission::Busy));
    mutate(&dir, |rows, now| {
        assert!(rows[0].orphaned_ms.is_some());
        rows[0].orphaned_ms = Some(now - LOOP_ORPHAN_GRACE_MS);
        Ok(((), true))
    })
    .unwrap();
    reconcile(&dir).unwrap();
    assert!(matches!(reserve("tick"),Admission::Replay(r) if r.phase==Phase::OutcomeUnknown));
    assert!(matches!(reserve("next"), Admission::New(_)));
    assert!(t.confirm(200).is_err());
}

#[test]
fn durable_ttl_scope_and_corrupt_journal_fail_closed() {
    let dir = temp_root("durable-ttl");
    let reserve = |scope: &str| Ticket::begin_submitted(&dir, scope, "key", &"body", "root", None);
    let Admission::New(t) = reserve("one").unwrap() else {
        panic!()
    };
    t.confirm(201).unwrap();
    assert!(matches!(reserve("two").unwrap(), Admission::New(_)));
    mutate(&dir, |rows, now| {
        let r = &mut rows[0];
        r.prepared_ms = now - TTL_MS;
        r.submitted_ms = Some(r.prepared_ms);
        r.finished_ms = r.submitted_ms;
        r.owner.heartbeat_ms = r.prepared_ms;
        Ok(((), true))
    })
    .unwrap();
    assert!(matches!(reserve("one").unwrap(), Admission::New(_)));
    std::fs::write(
        dir.join(JOURNAL),
        br#"{"version":1,"version":1,"entries":[]}"#,
    )
    .unwrap();
    assert!(reserve("one").is_err());
}

#[test]
fn durable_crash_after_effect_leaves_unknown_receipt() {
    const CHILD_DIR: &str = "FW_TEST_EXECUTION_CRASH_DIR";
    const EXIT_AFTER_EFFECT: i32 = 72;
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let dir = PathBuf::from(dir);
        let Admission::New(_ticket) =
            Ticket::begin_submitted(&dir, "test", "crash", &"payload", "root", None).unwrap()
        else {
            panic!()
        };
        std::fs::write(dir.join("effect"), b"once").unwrap();
        std::process::exit(EXIT_AFTER_EFFECT);
    }
    let dir = temp_root("execution-crash");
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "execution_journal::tests::durable_crash_after_effect_leaves_unknown_receipt",
        ])
        .env(CHILD_DIR, &dir)
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(EXIT_AFTER_EFFECT));
    assert_eq!(std::fs::read(dir.join("effect")).unwrap(), b"once");
    reconcile(&dir).unwrap();
    assert!(
        matches!(Ticket::begin_submitted(&dir,"test","crash",&"payload","root",None).unwrap(),
        Admission::Replay(r) if r.phase==Phase::OutcomeUnknown)
    );
}

#[test]
fn durable_capacity_never_evicts_an_active_claim() {
    let dir = temp_root("execution-cap");
    let Admission::New(ticket) =
        Ticket::begin_submitted(&dir, "test", "one", &"payload", "root", None).unwrap()
    else {
        panic!()
    };
    mutate(&dir, |rows, _| {
        let template = rows[0].clone();
        for i in 1..MAX_TRACKED_REQUEST_IDS {
            let mut row = template.clone();
            row.key = digest(&i)?;
            row.root = format!("root_{i}");
            rows.push(row);
        }
        Ok(((), true))
    })
    .unwrap();
    assert!(matches!(
        Ticket::begin_submitted(&dir, "test", "two", &"payload", "root", None).unwrap(),
        Admission::Busy
    ));
    ticket.confirm(200).unwrap();
}
