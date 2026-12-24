//! Finish the turn, persist the result and build the prompt response.

use super::*;

use super::held_prompt::FailedTurn;
use super::prompt_preparation::PromptAugmentation;

#[cfg(test)]
mod tool_call_tests;
pub(super) mod tool_calls;

pub(super) struct PromptExecution {
    pub result: Result<PromptExecutionOutput, PromptError>,
    pub attempts: Vec<PromptAttemptRecord>,
    pub resolved: ResolvedPromptRequest,
    pub augmentation: Option<PromptAugmentation>,
    pub auto_route_policy: Option<AutoRoutePolicy>,
    pub started: Instant,
    pub evidence: bool,
    pub has_image: bool,
    pub user_message: Option<ThreadMessage>,
    /// `None` for a delegated turn, whose worker assembles its own prompt.
    pub sent: Option<SentPrompt>,
}

pub(super) fn execution_response(
    execution: PromptExecution,
    options: &PromptOptions,
    services: PromptServices<'_>,
    snap: &Snapshot<'_>,
    recording: Option<(&Mutex<ThreadStore>, &str)>,
    recovery: Option<&HeldPrompt>,
    turn: &mut PromptTurn<'_>,
) -> Response {
    let PromptServices { config, now, .. } = services;
    let PromptExecution {
        result: exec_result,
        attempts: exec_attempts,
        resolved,
        augmentation,
        auto_route_policy,
        started,
        evidence,
        has_image,
        user_message,
        sent,
    } = execution;
    let (applied_steers, applied_wakes, rag_trace, rag_trace_payload) = augmentation
        .map(|a| {
            let (trace, payload) = a.rag.unzip();
            (a.applied_steers, a.applied_wakes, trace, payload)
        })
        .unwrap_or_default();
    let prompt_id = &options.prompt_id;
    let thread_id = &options.thread_id;
    let trace_store = config.map(|cfg| cfg.prompt_trace_store.as_ref());
    // The trace is bounded and in memory. Keep the turn's tool-call ids with every outcome.
    let tool_calls = trace_store
        .zip(prompt_id.as_deref())
        .and_then(|(store, id)| tool_calls::collect(store, id));
    if let Some(running) = turn.durable.as_mut() {
        running.tool_calls = tool_calls.as_ref().map(Value::to_string);
    }
    turn.note_marks(trace_store, prompt_id.as_deref());
    if let Some(log) = turn.log.as_mut() {
        log.tool_calls.clone_from(&tool_calls);
    }
    // Steers posted against this prompt_id mid-turn were never read by the CLI. Never drop them:
    // carry them to the thread queue (applied by the next turn, on every outcome) or, without a
    // thread, return them as `drained_steers` on success and otherwise leave them queued for
    // `GET /v1/prompt/steer?id=<prompt_id>&drain=1`.
    let carried_steers = match (prompt_id.as_deref(), thread_id.as_deref(), config) {
        (Some(pid), Some(tid), Some(cfg)) => {
            turn.steer_carry_over = Some((
                Arc::clone(&cfg.prompt_steer_queue),
                pid.to_owned(),
                tid.to_owned(),
            ));
            let carried = cfg.prompt_steer_queue.carry_over(pid, tid);
            if carried > 0 {
                cfg.prompt_trace_store.push_event(
                    pid,
                    PromptTraceEvent::new(
                        "status",
                        &format!("Carried {carried} steer(s) to the next turn"),
                        "",
                        "running",
                        elapsed_millis_u64(started),
                    ),
                );
            }
            carried
        }
        _ => 0,
    };
    if turn.active.as_ref().is_some_and(|prompt| !prompt.finish()) {
        if let (Some(pid), Some(store)) = (prompt_id.as_deref(), trace_store) {
            store.push_event(
                pid,
                PromptTraceEvent::new(
                    "error",
                    "Interrupted",
                    "prompt_interrupted",
                    "error",
                    elapsed_millis_u64(started),
                ),
            );
        }
        return error(409, "prompt_interrupted");
    }
    let response = match exec_result {
        Ok(out) if evidence && !crate::cores::verified(&out.reply) => {
            error(422, "core_evidence_missing")
        }
        Ok(out) => {
            if is_forbidden_model(&out.model) {
                return error(502, "forbidden_model");
            }
            let mut execution = trace_store.zip(prompt_id.as_deref())
                .map(|(store, id)| store.execution(id, &out.provider)).unwrap_or_default();
            execution.insert("provider".into(), json!(out.provider));
            execution.entry("model").or_insert_with(|| json!(out.model));
            if let Some((store, sent)) = trace_store.zip(sent) {
                store.record_accounting(
                    prompt_id.as_deref(),
                    &CompletedPrompt {
                        thread_id: thread_id.as_deref(),
                        request: &resolved,
                        provider: &out.provider,
                        model: execution["model"].as_str().unwrap_or(&out.model),
                        sent,
                    },
                );
            }
            let mut persisted_metadata = execution.clone();
            if !applied_wakes.is_empty() {
                let mut wake_seqs: Vec<u64> = applied_wakes.iter().copied().collect();
                wake_seqs.sort_unstable();
                persisted_metadata.insert(APPLIED_WAKE_SEQUENCES_META_KEY.into(), json!(wake_seqs));
            }
            crate::threads::attach_tool_calls(&mut persisted_metadata, tool_calls.as_ref());
            let mut settlement_pending = false;
            let thread_reply_truncated = match recording {
                Some((store_handle, id)) => {
                    let Ok(store) = store_handle.lock() else {
                        return error(500, "thread_reply_save_failed");
                    };
                    let Ok(message) = super::prompt_inputs::append_prompt_with_metadata(
                        &store,
                        id,
                        "assistant",
                        &out.reply,
                        Some(Value::Object(persisted_metadata)),
                        Utc::now(),
                    ) else {
                        return error(500, "thread_reply_save_failed");
                    };
                    drop(store);
                    if let Some(sha) = turn.deferred_restore.take() {
                        crate::http::confirm_restore(store_handle, id, &sha, now);
                    }
                    turn.restore_reservation = None;
                    if let Some(active) = turn.active.as_ref() {
                        // finish() has already excluded interrupts. A durable reply must
                        // never fall through to the guard's Failed settlement.
                        settlement_pending = !settle_reply(active, |status| {
                            active.config.finish_recorded_prompt(id, status)
                        });
                    }
                    if let Some(running) = turn.durable.as_mut() {
                        running.reply_id = Some(message.id);
                    }
                    message.partial
                }
                None => false,
            };
            if let Some(cfg) = config
                && !applied_wakes.is_empty()
            {
                // Wake ack and dependency consumption are separate facts.
                let pending = PendingWakeConsumption {
                    journal: cfg.journal.clone(),
                    inbox: Arc::clone(&cfg.prompt_wake_inbox),
                    thread_id: thread_id.clone(),
                    applied_wakes,
                };
                if recording.is_none() && turn.log.is_some() {
                    turn.pending_wakes = Some(pending);
                } else {
                    pending.consume();
                }
            }
            if let Some(registry) = recording.map(|(store, _)| store)
                .or_else(|| config.and_then(|cfg| cfg.prompt_threads.as_deref()))
                .and_then(|store| store.lock().ok().map(|s| s.registry.clone()))
            {
                let _ = registry.record_completion(
                    &out.provider, execution["model"].as_str().unwrap_or(&out.model),
                    execution.get("usage"), now,
                );
            }
            if let Some(outages) = config.and_then(|cfg| cfg.outages.as_ref()) {
                let route = resolved.model.as_deref().filter(|_| out.provider == resolved.provider)
                    .map(|model| crate::provider_outage::route_key(&resolved.provider, model));
                outages.succeeded(
                    route.as_deref(),
                    recording.map(|(_, id)| crate::provider_outage::Owner::Thread(id)),
                );
            }
            let latency_ms = out.latency_ms.unwrap_or_else(|| {
                u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
            });
            if let Some(history_path) = config.and_then(|cfg| cfg.prompt_history_path.as_deref()) {
                let entry = PromptHistoryItem {
                    ts: now.to_rfc3339(),
                    prompt: bound_redacted_text(&resolved.prompt, MAX_PROMPT_HISTORY_TEXT_CHARS),
                    reply: bound_redacted_text(&out.reply, MAX_PROMPT_HISTORY_TEXT_CHARS),
                    provider: out.provider.clone(),
                    model: execution["model"].as_str().unwrap_or(&out.model).to_owned(),
                    project: resolved.project.clone(),
                    effort: execution.get("effort").and_then(Value::as_str).map(str::to_owned),
                    usage: execution.get("usage").cloned(),
                    latency_ms: Some(latency_ms),
                    rag_trace: rag_trace_payload.clone(),
                };
                let _ = append_prompt_history(history_path, entry);
            }
            let routed_tier = AutoRouteTier::from_provider(&out.provider).as_str();
            let mut body_obj = execution;
            body_obj.insert("ok".to_owned(), Value::Bool(true));
            body_obj.insert("reply".to_owned(), Value::String(out.reply));
            if let Some((_, id)) = recording {
                body_obj.insert("thread_id".to_owned(), json!(id));
                if settlement_pending {
                    body_obj.insert("thread_run_settlement_pending".to_owned(), json!(true));
                }
                body_obj.insert(
                    "thread_reply_truncated".to_owned(),
                    json!(thread_reply_truncated),
                );
            }
            body_obj.insert("latency_ms".to_owned(), Value::Number(latency_ms.into()));
            if let Some(pid) = prompt_id.as_deref() {
                body_obj.insert("prompt_id".to_owned(), Value::String(pid.to_owned()));
            }
            if !exec_attempts.is_empty()
                && let Ok(val) = serde_json::to_value(&exec_attempts)
            {
                body_obj.insert("attempts".to_owned(), val);
            }
            if !applied_steers.is_empty()
                && let Ok(val) = serde_json::to_value(&applied_steers)
            {
                body_obj.insert("applied_steers".to_owned(), val);
            }
            let drained_prompt_steers = match (prompt_id.as_deref(), thread_id.as_deref(), config) {
                (Some(pid), None, Some(cfg)) => cfg.prompt_steer_queue.claim(pid),
                _ => Vec::new(),
            };
            if !drained_prompt_steers.is_empty()
                && let Ok(val) = serde_json::to_value(&drained_prompt_steers)
            {
                body_obj.insert("ack_required".to_owned(), json!(true));
                body_obj.insert("drained_steers".to_owned(), val);
            }
            if turn.report_delivery {
                body_obj.insert("delivered_mode".to_owned(), json!(prompt_delivery::STARTED));
            }
            if carried_steers > 0 {
                body_obj.insert("carried_steers".to_owned(), json!(carried_steers));
            }
            if let (Some(tid), Some(cfg)) = (thread_id.as_deref(), config) {
                let pending = cfg.prompt_steer_queue.list(tid).len();
                if pending > 0 {
                    body_obj.insert("pending_steers".to_owned(), json!(pending));
                }
            }
            if let Some(ref policy) = auto_route_policy {
                body_obj.insert(
                    "auto_classification".to_owned(),
                    json!({
                        "category": policy.category,
                        "is_high_risk": policy.is_high_risk,
                        "requires_action_confirmation": policy.requires_action_confirmation,
                        "matched_rules": policy.matched_rules,
                        "routed_tier": routed_tier,
                    }),
                );
            }
            if let Some(trace) = rag_trace && let Ok(rag_val) = serde_json::to_value(trace) {
                body_obj.insert("rag".to_owned(), rag_val);
            }
            if let Some(trace) = &rag_trace_payload && let Ok(rag_trace_val) = serde_json::to_value(trace) {
                body_obj.insert("rag_trace".to_owned(), rag_trace_val);
            }
            if let Some(preview) = rag_trace_payload.and_then(|trace| trace.retrieved_context) {
                body_obj.insert(
                    "rag_context_preview".to_owned(),
                    Value::String(preview.clone()),
                );
            }
            json_response(200, &Value::Object(body_obj))
        }
        Err(PromptError::InvalidInput(code)) if code == "protected_context_too_large" => {
            error(413, "protected_context_too_large")
        }
        Err(PromptError::InvalidInput(code))
            if code == crate::custom_harnesses::CUSTOM_HARNESS_PERMISSION_ERROR =>
        {
            json_response(
                403,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "error": {
                        "code": crate::custom_harnesses::CUSTOM_HARNESS_PERMISSION_ERROR,
                        "message": "Custom harnesses cannot enforce permission limits below full_access or plan mode."
                    }
                }),
            )
        }
        Err(PromptError::InvalidInput(_)) => error(400, "invalid_request"),
        Err(PromptError::ForbiddenModel(_)) => error(400, "forbidden_model"),
        Err(PromptError::QuotaExhausted(raw)) => {
            let failed_at = now + chrono::Duration::from_std(started.elapsed()).unwrap_or_default();
            let mut body = json!({"code":"quota_exhausted"});
            if recovery.is_none()
                && let Some(cfg) = config.filter(|cfg| !cfg.scheduled_turn && cfg.held_prompts.is_some())
                && let Some((_, id)) = recording
                && let Some(message) = user_message
                && let Some(due_ms) = crate::dispatch_eval::exhausted_reset_ms(
                    snap.status,
                    &resolved.provider,
                    failed_at,
                )
                && let Some(prompt) = HeldPrompt::arm(
                    FailedTurn {
                        class: crate::usage_limit_recovery::USAGE_LIMIT_ERROR_CLASS,
                        thread_id: id,
                        message_id: message.id,
                        failed_ms: failed_at.timestamp_millis(),
                        due_ms,
                        outage_scope: None,
                    },
                    resolved,
                    options,
                )
                && let Err(code) = cfg.restore_held_prompt(prompt)
            {
                body["recovery_error"] = json!(code);
            }
            cli_error_response(503, body, &raw)
        }
        Err(PromptError::ProviderOutage(raw)) => {
            let failed_at = now + chrono::Duration::from_std(started.elapsed()).unwrap_or_default();
            let mut body = json!({"code":"provider_outage","next_retry_at_ms":null});
            // An earlier attempt on another route may have done work, so only a turn with a
            // single attempt can be replayed.
            if exec_attempts.len() <= 1
                && let Some(exit) = CliExit::parse(&raw).filter(CliExit::replay_safe_outage)
                && let Some(cfg) = config.filter(|cfg| !cfg.scheduled_turn && cfg.held_prompts.is_some())
                && let Some((_, id)) = recording
                && let Some(message) = user_message
            {
                let failed = FailedTurn {
                    class: crate::usage_limit_recovery::PROVIDER_OUTAGE_ERROR_CLASS,
                    thread_id: id,
                    message_id: message.id,
                    failed_ms: failed_at.timestamp_millis(),
                    due_ms: 0,
                    outage_scope: recovery.and_then(|held| held.outage_scope.clone()),
                };
                match cfg.hold_outage(failed, exit.retry_after_ms, resolved, options) {
                    Ok(next) => body["next_retry_at_ms"] = json!(next),
                    Err(code) => body["recovery_error"] = json!(code),
                }
            }
            cli_error_response(503, body, &raw)
        }
        Err(PromptError::Busy(msg)) => {
            let safe_msg = if msg == LOCAL_PROVIDER_BUSY_MESSAGE {
                LOCAL_PROVIDER_BUSY_MESSAGE
            } else if msg == COLAB_PROVIDER_BUSY_MESSAGE {
                COLAB_PROVIDER_BUSY_MESSAGE
            } else {
                GENERIC_PROVIDER_BUSY_MESSAGE
            };
            error_with_retry_after(
                429,
                PROVIDER_BUSY_ERROR_CODE,
                safe_msg,
                PROVIDER_BUSY_RETRY_AFTER_SECS,
            )
        }
        Err(ref err @ PromptError::Unavailable(_)) if has_image => vision_error_response(err),
        Err(PromptError::Unavailable(_)) => error(503, "prompt_executor_unavailable"),
        Err(PromptError::Timeout(raw)) => cli_error_response(504, json!({"code":"prompt_timeout"}), &raw),
        Err(PromptError::Backend(raw)) => prompt_backend_error_response(&raw),
    };
    with_attempts(response, &exec_attempts)
}

pub(super) fn with_attempts(mut response: Response, attempts: &[PromptAttemptRecord]) -> Response {
    if response.status >= 400 && !attempts.is_empty()
        && let Ok(Value::Object(mut body)) = serde_json::from_slice(&response.body)
    {
        body.insert("attempts".into(), json!(attempts));
        response.body = Value::Object(body).to_string().into_bytes();
    }
    response
}

/// Retry only the terminal write. The reply is durable and execution must not be repeated.
pub(super) fn settle_reply(
    active: &ActiveThreadPrompt<'_>,
    mut finish: impl FnMut(crate::restart_continuation::RunStatus) -> Result<(), StoreError>,
) -> bool {
    use crate::restart_continuation::RunStatus;
    active.clear_recorded();
    if let Err(error) = finish(RunStatus::Completed).or_else(|_| finish(RunStatus::Completed)) {
        eprintln!("warning: failed to settle completed prompt: {error}");
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{NewThread, ThreadPatch, ThreadStore};
    use crate::wake_inbox::WakeInbox;

    struct ArchiveMidTurn {
        store: Arc<Mutex<ThreadStore>>,
        thread_id: &'static str,
        archive: bool,
    }

    impl PromptExecutor for ArchiveMidTurn {
        fn execute(
            &self,
            request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            if self.archive {
                self.store
                    .lock()
                    .unwrap()
                    .patch_thread(
                        self.thread_id,
                        ThreadPatch { archived: Some(true), ..Default::default() },
                    )
                    .unwrap();
            }
            Ok(PromptExecutionOutput {
                reply: "saved reply".into(),
                provider: request.provider.clone(),
                model: request.model.clone().unwrap_or_default(),
                latency_ms: Some(1),
            })
        }
    }

    #[test]
    fn passive_log_failure_defers_and_skips_wake_consumption() {
        let now = DateTime::parse_from_rfc3339("2026-12-14T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let status = json!({});
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot { status: &status, providers: &providers };

        for (label, archive, expect_remaining) in [
            ("failed-persist", true, 1usize),
            ("succeeded-persist", false, 0usize),
        ] {
            let dir = crate::storage::tests::temp_root(&format!("passive-wake-{label}"));
            let store = Arc::new(Mutex::new(ThreadStore::open(&dir).unwrap()));
            store
                .lock()
                .unwrap()
                .create_thread(
                    NewThread {
                        id: Some("thr_passive".into()),
                        title: "Passive".into(),
                        provider: "claude".into(),
                        model: "claude-sonnet-4-5".into(),
                        project_id: None,
                    },
                    now,
                )
                .unwrap();
            let inbox = Arc::new(WakeInbox::new());
            inbox.push(
                "thr_passive",
                "delegate_completed",
                json!({"task_id": "child_1", "status": "completed"}),
                now.to_rfc3339(),
            );
            let config = WebHostConfig::new()
                .with_prompt_threads(Arc::clone(&store))
                .with_prompt_wake_inbox(Arc::clone(&inbox))
                .with_prompt_executor(Arc::new(ArchiveMidTurn {
                    store: Arc::clone(&store),
                    thread_id: "thr_passive",
                    archive,
                }));
            let body = serde_json::to_vec(&json!({
                "prompt": "hello",
                "thread_id": "thr_passive",
                "log_in_thread": true,
                "provider": "claude"
            }))
            .unwrap();
            let response = respond_api_prompt_with_all_stores(
                None,
                &body,
                &snap,
                Some(&config),
                None,
                None,
                None,
                None,
                now,
            );
            assert_eq!(response.status, 200, "{label}");
            assert_eq!(
                inbox.pending_for_prompt("thr_passive").len(),
                expect_remaining,
                "{label}"
            );
        }
    }

    #[test]
    fn recorded_restore_stays_pending_on_validation_or_save_failure_until_retry_succeeds() {
        use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};
        let now = DateTime::parse_from_rfc3339("2026-12-14T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let status = json!({});
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot { status: &status, providers: &providers };

        struct EvidenceThenPass(Mutex<usize>);
        impl PromptExecutor for EvidenceThenPass {
            fn execute(
                &self,
                req: &ResolvedPromptRequest,
            ) -> Result<PromptExecutionOutput, PromptError> {
                assert!(req.history.iter().any(|m| {
                    m.verified_handoff && m.content.contains("pending review note")
                }));
                let mut n = self.0.lock().unwrap();
                *n += 1;
                let reply = if *n == 1 {
                    "missing proof".into()
                } else {
                    "checked\nEvidence: all tests green".into()
                };
                Ok(PromptExecutionOutput {
                    reply,
                    provider: req.provider.clone(),
                    model: req.model.clone().unwrap_or_else(|| "claude-sonnet-4-5".into()),
                    latency_ms: Some(1),
                })
            }
        }

        let dir = crate::storage::tests::temp_root("restore-evidence-422");
        let core = json!({
            "id": "user-audit",
            "name": "Audit",
            "description": "Review changes",
            "instructions": "Cite evidence.",
            "model": "",
            "provider": "",
            "harness": "",
            "trigger": "",
            "profile": "inherit",
            "verification": "evidence",
            "enabled": true
        });
        std::fs::write(dir.join("custom-cores.json"), json!([core]).to_string()).unwrap();
        let store = Arc::new(Mutex::new(ThreadStore::open(&dir).unwrap()));
        store
            .lock()
            .unwrap()
            .create_thread(
                NewThread {
                    id: Some("thr_restore".into()),
                    title: "Restore".into(),
                    provider: "claude".into(),
                    model: "claude-sonnet-4-5".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let key = ThreadKey::parse("thr_restore").unwrap();
        let save: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":"pending review note"})).unwrap();
        let saved = store.lock().unwrap().save_bookmark(&key, save.into(), now).unwrap();
        let mut cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::clone(&store))
            .with_prompt_executor(Arc::new(EvidenceThenPass(Mutex::new(0))));
        cfg.core_dir = Some(dir.clone());
        let body = serde_json::to_vec(&json!({
            "prompt": "verify",
            "thread_id": "thr_restore",
            "record_in_thread": true,
            "provider": "claude",
            "core_id": "user-audit"
        }))
        .unwrap();

        let first = respond_api_prompt_with_all_stores(
            None, &body, &snap, Some(&cfg), None, None, None, None, now,
        );
        assert_eq!(first.status, 422, "{}", String::from_utf8_lossy(&first.body));
        assert!(String::from_utf8_lossy(&first.body).contains("core_evidence_missing"));
        let runtime = store.lock().unwrap().thread_profile(&key).unwrap().runtime;
        assert!(runtime.restored_bookmark_sha.is_none());
        assert!(runtime.last_restore_sha.is_none());
        assert!(store.lock().unwrap().get_thread("thr_restore").unwrap().messages.iter().all(|m| m.role != "assistant"));

        let second = respond_api_prompt_with_all_stores(
            None, &body, &snap, Some(&cfg), None, None, None, None, now,
        );
        assert_eq!(second.status, 200, "{}", String::from_utf8_lossy(&second.body));
        let runtime = store.lock().unwrap().thread_profile(&key).unwrap().runtime;
        assert_eq!(runtime.restored_bookmark_sha.as_deref(), Some(saved.bookmark.content_sha256.as_str()));
    }
}
