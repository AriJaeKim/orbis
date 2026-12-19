//! Record an admitted prompt, attach frozen context and clear superseded holds.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn record_prompt<'a>(
    admission: &prompt_thread_admission::ThreadAdmission<'_>,
    thread_id: Option<&str>,
    raw_prompt: &str,
    resolved: &mut ResolvedPromptRequest,
    mut core: crate::frozen_context::Core,
    has_harness: bool,
    config: Option<&'a WebHostConfig>,
    now: DateTime<Utc>,
    recovery: Option<&HeldPrompt>,
    turn: &mut PromptTurn<'a>,
    explicit: Option<&mut AutoRoutePolicy>,
) -> Result<Option<ThreadMessage>, Response> {
    let frozen_bytes = core.len();
    // Finish assembly inside the pre-write hook, before either log can persist the turn.
    let prepare = |resolved: &mut ResolvedPromptRequest, generation| -> Result<(), Response> {
        if let Some(store) = config.and_then(|cfg|cfg.frozen_context.as_ref()) {
            super::routine::assemble(store, &mut core, resolved, raw_prompt, thread_id)?;
        }
        core.attach(resolved, thread_id, generation, has_harness);
        if let Some(policy) = explicit {
            prompt_dispatch::check_explicit(policy, resolved)?;
        }
        if let Some(journal) = config.and_then(|cfg| cfg.journal.as_ref()) {
            let generated = resolved.prompt_id.is_none().then(crate::storage::nonce).and_then(Result::ok);
            if let Some(id) = resolved.prompt_id.as_deref().or(generated.as_deref()) {
                match journal.start(id, thread_id, resolved, turn.payload_sha256.as_deref()) {
                    Ok(running) => turn.durable = Some(running),
                    // Never launch a second attempt beside a live or completed one.
                    Err(refused) if turn.asynchronous || refused.duplicate => return Err(refused.response),
                    Err(_) => eprintln!("prompt turn journal unavailable"),
                }
            }
        }
        Ok(())
    };
    // Only staged attachments have a daemon-issued saved_path. Persist a
    // portable reference, never the local directory, data URL or supplied name.
    let mut display = raw_prompt.to_owned();
    for attachment in &resolved.attachments {
        if let Some(path) = attachment["saved_path"].as_str()
            && let Some(id) = Path::new(path).file_name().and_then(|s| s.to_str())
            && id.starts_with(UPLOAD_ID_PREFIX)
            && matches!(id.rsplit('.').next(), Some("png" | "jpg" | "jpeg" | "gif" | "webp"))
        {
            display.push_str(&format!("\n\n![Attached image](/v1/uploads/{id})"));
        }
    }
    let user_message = match admission.recording {
        Some((_, id)) => {
            let active = turn
                .active
                .as_ref()
                .expect("recording requires an active thread prompt");
            Some(
                active.record_run(&display, now, &mut turn.mutated, |store| {
                    let Ok(thread) = store.get_thread(id) else {
                        return Err(error(500, "thread_read_failed"));
                    };
                    if let Some(recovery) = recovery
                        && (!recovery.matches_thread(&thread)
                            || !store.allows_limit_recovery(id, now.timestamp_millis()))
                    {
                        return Err(error(409, "recovery_superseded"));
                    }
                    let mut generation = String::new();
                    match crate::harness_api::recorded_history(
                        store,
                        &thread,
                        resolved,
                        raw_prompt,
                        frozen_bytes,
                        &mut generation,
                    ) {
                        Ok(Some(history)) => resolved.history = history,
                        Ok(None) => {}
                        Err(response) => return Err(response),
                    }
                    prepare(resolved, generation)
                })?,
            )
        }
        None => {
            // Only a request that passed validation and owns the thread's
            // prompt slot reaches here, so rejected sends never touch the thread.
            prepare(resolved, String::new())?;
            if admission.log_in_thread {
                turn.log =
                    passive_thread_log::PassiveThreadLog::begin(thread_id, &display, config, now);
                turn.mutated = turn.log.is_some();
            }
            None
        }
    };
    if recovery.is_none()
        && user_message.is_some()
        && let Some((id, held)) = thread_id.zip(config.and_then(|cfg| cfg.held_prompts.as_ref()))
        && let Ok(mut held) = held.lock()
    {
        held.remove(id);
    }
    Ok(user_message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart_continuation::RunStatus;
    use crate::storage::tests::TempDir;
    use std::fs;

    const ID: &str = "admission";

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl PromptExecutor for Recorder {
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
    fn prompt_completion_confirms_model_without_inventing_usage() {
        let (_root, cfg, _) = fixture();
        let snap = Snapshot {
            status: &json!({}),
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
            status: &json!({}),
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
            status: &json!({}),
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
            status: &json!({}),
            providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
        };
        let body = json!({"prompt":"only once", "thread_id":ID, "record_in_thread":true,
            "client_request_id":"interrupt-retry"}).to_string();
        let send = || respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), Utc::now());
        assert_eq!(send().status, 409);
        let retry = send();
        assert_eq!(retry.status, 409);
        assert_eq!(serde_json::from_slice::<Value>(&retry.body).unwrap()["replayed"], true);
        assert_eq!(ThreadStore::open(root.path()).unwrap().get_thread(ID).unwrap().messages.len(), 1);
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
        let snap = Snapshot { status: &json!({}), providers: &json!({}) };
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
        let snap = Snapshot { status: &json!({}), providers: &json!({}) };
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
                .record_run("never sent", Utc::now(), &mut false, |_| Ok(()))
                .unwrap_err()
                .status,
            409
        );
        drop(active);
        assert!(ThreadStore::open(root.path()).unwrap().recorded_run(ID).unwrap().is_none());
        let active = cfg.begin_thread_prompt(ID).unwrap();
        assert_eq!(
            active
                .record_run("", Utc::now(), &mut false, |_| Ok(()))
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
                .record_run("turn", Utc::now(), &mut false, |_| Ok(()))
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
}
