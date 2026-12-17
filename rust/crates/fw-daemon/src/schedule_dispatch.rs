use super::*;
use crate::schedules::{DueScheduleRun, ExecutionMode};

pub(super) fn respond_schedules(
    res: Resource<'_>,
    head: &Head<'_>,
    access: Option<&ScheduleAccess>,
    now: DateTime<Utc>,
) -> Response {
    let (service, edit_only) = match access {
        None | Some(ScheduleAccess::Disabled) => return error(503, "endpoint_unavailable"),
        Some(ScheduleAccess::StoreUnavailable) => {
            return error(503, "schedules_store_unavailable");
        }
        Some(ScheduleAccess::EditOnly(service))
            if matches!(res, Resource::ScheduleRun(_)) && !service.dispatcher_executes() =>
        {
            return error(503, "endpoint_unavailable");
        }
        Some(ScheduleAccess::Ready(service)) => (service, false),
        Some(ScheduleAccess::EditOnly(service)) => (service, true),
    };
    let now_ms = now.timestamp_millis();
    let scheduler = access.map_or_else(
        crate::schedules::SchedulerStatus::unavailable,
        ScheduleAccess::scheduler_status,
    );
    match (res, head.method) {
        (Resource::Schedules, "GET" | "HEAD") => {
            let query = match schedules_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            match service.store().list_filtered(query.category) {
                Ok(schedules) => {
                    let with_status =
                        |status| schedules.iter().filter(|s| s.status == status).count();
                    let counts = json!({
                        "total": schedules.len(),
                        "active": with_status(ScheduleStatus::Active),
                        "paused": with_status(ScheduleStatus::Paused),
                        "completed": with_status(ScheduleStatus::Completed),
                    });
                    let annotate = service.run_annotator();
                    let rows = schedules.iter().map(|record| {
                        let mut row = if query.compact { json!(record.to_compact()) } else { json!(record) };
                        annotate(&mut row);
                        row
                    }).collect::<Vec<_>>();
                    let mut body = json!({
                        "schema_version": SCHEMA_VERSION, "counts": counts, "scheduler": scheduler,
                    });
                    body["schedules"] = Value::Array(rows);
                    if query.compact {
                        body["compact"] = json!(true);
                    }
                    json_response(200, &body)
                }
                Err(err) => map_schedule_error(err),
            }
        }
        (Resource::Schedules, "POST") => {
            let input: crate::schedules::CreateScheduleBody =
                match parse_json_body_with_limit(head.body, MAX_SCHEDULE_WRITE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match service.store().submit(input, now_ms) {
                Ok(schedule) => schedule_response(201, "schedule", &schedule),
                Err(err) => map_schedule_error(err),
            }
        }
        (Resource::Schedule(id), "GET" | "HEAD") => match service.store().detail(id) {
            Ok(mut schedule) => {
                service.annotate_run(&mut schedule);
                schedule_response(200, "schedule", &schedule)
            }
            Err(err) => map_schedule_error(err),
        },
        (Resource::ScheduleArtifact(id, number), "GET" | "HEAD") => {
            match service.store().run_artifact(id, number) {
                Ok(artifact) => json_response(200, &artifact),
                Err(err) => map_schedule_error(err),
            }
        }
        (Resource::Schedule(id), "PATCH") => {
            let patch: UpdateScheduleRequest =
                match parse_json_body_with_limit(head.body, MAX_SCHEDULE_WRITE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match service.store().update(id, patch, now_ms) {
                Ok(schedule) => schedule_response(200, "schedule", &schedule),
                Err(err) => map_schedule_error(err),
            }
        }
        (Resource::Schedule(id), "DELETE") => match service.store().delete(id) {
            Ok(removed) => json_response(
                200,
                &json!({"schema_version": SCHEMA_VERSION, "deleted": true, "id": removed.id}),
            ),
            Err(err) => map_schedule_error(err),
        },
        (Resource::ScheduleRun(id), "POST") => {
            if let Err(r) = require_empty_run_body(head.body) {
                return r;
            }
            let queued = if edit_only {
                service.request_manual_run(id, now_ms)
            } else {
                service.request_run(id, now_ms)
            };
            match queued {
                Ok(schedule) => json_response(
                    202,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "schedule": schedule,
                        "queued": true,
                        "run_status": "queued",
                        "occurrence_id": schedule.run_history.last().map(|row| &row.occurrence_id),
                    }),
                ),
                Err(err) => map_schedule_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

use crate::dispatch_eval::FallbackRoute;
use crate::runner::{CompletionEvent, CompletionSink};
use crate::web_host_routes::{HarnessPromptExecutor, ResolvedPromptRequest};

#[derive(Clone, Default)]
pub(crate) struct ComputeAttempts {
    pub local: Option<HarnessPromptExecutor>,
    pub alternatives: Vec<FallbackRoute>,
}

#[derive(Clone)]
pub(crate) struct ScheduledConsole {
    pub project: Option<String>,
    pub prompt: String,
    pub attempts: ComputeAttempts,
}

use std::sync::{OnceLock, mpsc};

pub(crate) type Routes = Arc<OnceLock<ScheduleRoutes>>;

pub(crate) struct ScheduleRoutes {
    sessions: Arc<SessionService>,
    web: WebHostConfig,
    pub(crate) policy: Option<AutoPolicyStore>,
    live: Option<crate::live_routes::LiveServices>,
    pub(crate) eval: Option<ProviderEvalStore>,
    toggles: Option<ToggleStore>,
    slots: Arc<AtomicUsize>,
    completions: Arc<Completions>,
}

#[derive(Default)]
struct Completions(Mutex<std::collections::HashMap<String, mpsc::Sender<CompletionEvent>>>);

impl CompletionSink for Completions {
    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn emit_with_reply(&self, mut event: CompletionEvent, reply: Option<&str>) {
        if let Some(tx) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&event.run_id)
        {
            if let Some(reply) = reply.filter(|s| !s.is_empty()) {
                event.summary = Some(reply.to_owned());
            }
            let _ = tx.send(event);
        }
    }
}

fn delegate_outcome(event: CompletionEvent) -> Result<String, String> {
    if event.state == crate::threads::DelegateState::Cancelled {
        return Err("delegate_cancelled".into());
    }
    let text = event.summary.unwrap_or_else(|| {
        format!("delegate {}: {}", event.run_id, event.state.as_str())
    });
    // Dispatch measures delivery. A BLOCKED report remains unsuccessful in the delegate wake.
    if event.state.has_reply() {
        Ok(text)
    } else {
        Err(text)
    }
}

fn failure(response: Response) -> String {
    let body = serde_json::from_slice::<Value>(&response.body).unwrap_or_default();
    let error = &body["error"];
    let code = error["code"].as_str().unwrap_or("request failed");
    let mut summary = format!("schedule dispatch HTTP {}: {code}", response.status);
    if matches!((response.status, code), (502, "prompt_backend_error") | (503, "quota_exhausted") | (504, "prompt_timeout"))
        && let Some(exit) = crate::web_host_routes::CliExit::from_error(error)
    {
        return format!("{summary} {}", exit.summary());
    }
    if response.status == 502
        && code == "prompt_backend_error"
        && let Some(reason) = error["reason"].as_str()
            .filter(|reason| crate::web_host_routes::is_backend_failure_reason(reason))
    {
        summary.push_str(&format!(" ({reason})"));
        if reason == "cli_failed"
            && let Some(detail) = error["detail"].as_str()
                .filter(|detail| crate::web_host_routes::is_cli_failure_detail(detail))
        {
            summary.push_str(&format!(" ({detail})"));
        }
    }
    summary
}

impl LoopbackServer {
    // Bind only in-process services. Never copy a bearer token into a task or log.
    pub(crate) fn attach_schedule_routes(
        &self,
        routes: &Routes,
        svc: Arc<SessionService>,
        private_web: Option<WebHostConfig>,
    ) {
        if self.token.is_none() {
            return;
        }
        let completions = Arc::new(Completions::default());
        svc.subscribe(completions.clone());
        let mut web = private_web
            .unwrap_or_else(|| self.web_host.clone())
            .for_schedule()
            .with_prompt_threads(svc.thread_store())
            .with_prompt_wake_inbox(svc.wake_inbox());
        web.t3_quota = self.t3_quota.clone();
        let _ = routes.set(ScheduleRoutes {
            web,
            sessions: svc,
            policy: self.auto_policy.clone(),
            live: self.live_services.clone(),
            eval: self.provider_eval.clone(),
            toggles: self.toggles.clone(),
            slots: self.active_web_prompts.clone(),
            completions,
        });
    }
}

fn delegate_can_fail_over(summary: &str) -> bool {
    matches!(summary, "qwen4_unavailable" | "colab_unavailable" | "cli_not_found" | "auth_error" | "authentication")
        || crate::web_host_routes::schedule_can_fail_over(
            &crate::web_host_routes::PromptError::Backend(summary.to_owned()),
        )
}

fn scheduled_prompt(run: &DueScheduleRun, prompt: &str) -> String {
    format!(
        "[Scheduled: {} | {}]\n{}",
        run.name, run.occurrence_id, prompt
    )
}

impl ScheduleRoutes {
    pub(crate) fn active_heavy_jobs(&self) -> Option<usize> {
        self.sessions.active_delegate_count()
    }
    fn target_thread(&self, run: &DueScheduleRun) -> Result<String, String> {
        if run.routing.route == crate::schedules::RunRoute::WorkThread {
            // A work-thread schedule owns its thread; it never borrows main-console.
            let threads = self.sessions.thread_store();
            let store = threads.lock().map_err(|_| "work_thread_unavailable")?;
            return crate::threads::ensure_scheduled_work_thread(
                &store,
                &run.schedule_id,
                &run.name,
                run.provider.as_deref(),
                run.model.as_deref(),
                chrono::Utc::now(),
            )
            .map_err(|_| "work_thread_unavailable".to_owned());
        }
        let mut thread = run
            .target_thread_id
            .as_deref()
            .filter(|t| !t.is_empty())
            .unwrap_or(crate::threads::MAIN_CONSOLE_THREAD_ID);
        if run.legacy_target
            && matches!(
                self.sessions.get_thread(thread),
                Err(ServiceError::NotFound(_))
            )
        {
            thread = crate::threads::MAIN_CONSOLE_THREAD_ID;
        }
        crate::threads::validate_id(thread).map_err(|_| "invalid_target_thread")?;
        Ok(thread.to_owned())
    }

    /// Freeze the actual project rules before choosing a tier or probing a provider.
    pub(crate) fn prepare_compute(
        &self,
        run: &DueScheduleRun,
        req: &mut ResolvedPromptRequest,
    ) -> Result<Vec<String>, String> {
        let thread = self.target_thread(run)?;
        let thread = thread.as_str();
        req.project = self
            .sessions
            .get_thread(thread)
            .map_err(|_| "thread_read_failed")?
            .project_id;
        crate::web_host_routes::normalize_request_project(&mut req.project);
        let assigned = self
            .sessions
            .thread_store()
            .lock()
            .map_err(|_| "threads_unavailable")?
            .project_assignment(req.project.as_deref())?
            .unwrap_or_default();
        req.prompt = scheduled_prompt(run, &req.prompt);
        match run.execution_mode {
            ExecutionMode::Console => {
                if let Some(exec) = &self.web.prompt_executor {
                    exec.append_project_rules(req.project.as_deref(), &mut req.prompt);
                }
            }
            ExecutionMode::Delegate => self
                .sessions
                .prepare_delegate_prompt(thread, None, None, &mut req.prompt)
                .map_err(|_| "delegate_prompt_unavailable")?,
            ExecutionMode::Direct => unreachable!(),
        }
        Ok(assigned)
    }

    pub(crate) fn dispatch(
        &self,
        run: &DueScheduleRun,
        req: &ResolvedPromptRequest,
        requested_auto: bool,
        is_orchestrator: bool,
        attempts: ComputeAttempts,
        snap: &Snapshot<'_>,
    ) -> Result<String, String> {
        let computed = requested_auto && run.compute.is_some() && req.provider != "auto";
        let thread = self.target_thread(run)?;
        let thread = thread.as_str();
        let prompt = if computed {
            req.prompt.clone()
        } else {
            scheduled_prompt(run, &req.prompt)
        };
        let id = crate::execution_journal::schedule_root(&run.occurrence_id);
        match run.execution_mode {
            ExecutionMode::Console => {
                let _slot = try_acquire_slot(&self.slots, MAX_CONCURRENT_WEB_PROMPTS)
                    .ok_or(crate::schedules::CONSOLE_BUSY)?;
                let _shared_slot = self
                    .sessions
                    .thread_store()
                    .lock()
                    .map_err(|_| "threads_unavailable")?
                    .try_lock_console_slot(MAX_CONCURRENT_WEB_PROMPTS)
                    .map_err(|_| "threads_unavailable")?
                    .ok_or(crate::schedules::CONSOLE_BUSY)?;
                // Record the user's text only. The executor receives the classified rule snapshot.
                let raw = if computed {
                    scheduled_prompt(run, &run.prompt)
                } else {
                    prompt.clone()
                };
                let mut body = json!({"thread_id":thread,"prompt":raw,"record_in_thread":true,
                    "prompt_id":id,"rag_auto_inject":true,"ad_hoc":false,"effort":req.effort});
                let mut configured = self.web.clone();
                configured.schedule_orchestrator = is_orchestrator;
                let ml_auto_fallback =
                    requested_auto && run.use_schedule_provider && req.provider == "auto" && !computed;
                configured.schedule_auto =
                    requested_auto && (!run.use_schedule_provider || ml_auto_fallback) && !computed;
                if computed {
                    body["provider"] = json!(req.provider);
                    body["model"] = json!(req.model);
                    configured.scheduled_compute = Some(Arc::new(ScheduledConsole {
                        project: req.project.clone(),
                        prompt,
                        attempts,
                    }));
                } else if ml_auto_fallback {
                    body["provider"] = json!("auto");
                } else if run.use_schedule_provider {
                    let provider = run.provider.as_deref()
                        .and_then(crate::schedules::explicit_schedule_provider)
                        .ok_or("schedule_provider_required")?;
                    body["provider"] = json!(provider);
                    body["model"] = json!(pinned_console_model(
                        provider,
                        &req.prompt,
                        run.model.as_deref(),
                        req.model.as_deref(),
                    ));
                }
                let mut response = crate::web_host_routes::respond_api_prompt_with_stores(
                    None,
                    body.to_string().as_bytes(),
                    snap,
                    Some(&configured),
                    self.policy.as_ref(),
                    self.eval.as_ref(),
                    Utc::now(),
                );
                if should_fallback_ml_auto(
                    computed,
                    run.use_schedule_provider,
                    run.compute.is_some_and(|c| c.blind_review),
                    response.status,
                    &response.body,
                ) {
                    configured.schedule_auto = true;
                    body["provider"] = json!("auto");
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("model");
                    }
                    response = crate::web_host_routes::respond_api_prompt_with_stores(
                        None,
                        body.to_string().as_bytes(),
                        snap,
                        Some(&configured),
                        self.policy.as_ref(),
                        self.eval.as_ref(),
                        Utc::now(),
                    );
                }
                if response.status != 200 {
                    if response.status == 409
                        && serde_json::from_slice::<Value>(&response.body)
                            .is_ok_and(|v| v["error"]["code"] == "thread_prompt_already_running")
                    {
                        return Err(crate::schedules::CONSOLE_BUSY.into());
                    }
                    return Err(failure(response));
                }
                let value = serde_json::from_slice::<Value>(&response.body)
                    .map_err(|_| "invalid_console_response")?;
                value["reply"]
                    .as_str()
                    .map(String::from)
                    .ok_or_else(|| "missing_console_reply".into())
            }
            ExecutionMode::Delegate => {
                let exec = attempts.local;
                let attempt = |child: &str, provider: &str, model: Option<&str>, effort, exec, providers: &Value| {
                    let body = json!({"id":child,"parent_thread_id":thread,"prompt":prompt,
                        "provider":provider,"model":model,"text_only": (child != id).then_some(false)});
                    self.delegate(
                        child,
                        body,
                        &Snapshot { status: snap.status, providers },
                        BalanceContext {
                            live: self.live.as_ref(),
                            schedule_loopback: exec,
                            schedule_effort: effort,
                            prepared_project: computed.then_some(req.project.as_deref()),
                            inherited_auto: requested_auto && provider != "auto",
                            // The child is a new worker run: use its role, not the
                            // requester's (see engine_limits_gate::admit_agent).
                            is_orchestrator: false,
                            ..Default::default()
                        },
                    )
                };
                let effort = req
                    .effort
                    .as_deref()
                    .filter(|_| computed)
                    .and_then(crate::dispatch_eval::EffortLevel::parse);
                let mut remaining = if requested_auto && !computed {
                    let managed = crate::managed::load(Some(&self.web))
                        .map_err(|_| crate::managed::UNAVAILABLE)?;
                    crate::web_host_routes::schedule_runner::admission::auto_providers(
                        snap, None, false, false, managed.as_ref(),
                    )
                } else {
                    snap.providers.clone()
                };
                let mut event = attempt(&id, &req.provider, req.model.as_deref(), effort, exec, &remaining)?;
                let mut alternatives = attempts.alternatives.iter();
                // Re-enter placement for each child. Classified runs can only use their
                // admitted alternatives. An Astra-only decision has none.
                for index in 1..=crate::web_host_routes::SCHEDULE_TOOL_CAPABLE_PROVIDERS.len() {
                    if !requested_auto || event.state != crate::threads::DelegateState::Failed
                        || !event.summary.as_deref().is_some_and(delegate_can_fail_over)
                    {
                        break;
                    }
                    crate::web_host_routes::disable_provider_in_map(&mut remaining, &event.provider);
                    let (provider, model, effort) = if computed {
                        let Some(route) = alternatives.next() else { break };
                        (route.provider.as_str(), Some(route.model.as_str()), Some(route.effort))
                    } else {
                        ("auto", None, None)
                    };
                    let child_id = format!("{id}-cloud-{index}");
                    match attempt(&child_id, provider, model, effort, None, &remaining) {
                        Ok(next) => event = next,
                        // Preserve the last provider receipt when Auto has no route left.
                        Err(reason) if reason.ends_with(": no_eligible_provider_for_task_tier") => break,
                        Err(reason) => return Err(reason),
                    }
                }
                delegate_outcome(event)
            }
            ExecutionMode::Direct => unreachable!("direct CLI is handled before console routing"),
        }
    }

    fn delegate(
        &self,
        id: &str,
        body: Value,
        snap: &Snapshot<'_>,
        balance: BalanceContext<'_>,
    ) -> Result<CompletionEvent, String> {
        // Register before placement because a runner may complete synchronously.
        let (tx, rx) = mpsc::channel();
        self.completions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), tx);
        let placement = place_delegate(
            body.to_string().as_bytes(),
            &self.sessions,
            snap,
            self.toggles.as_ref(),
            self.policy.as_ref(),
            balance,
            Utc::now(),
        );
        let result = match placement {
            Ok(DelegatePlacement::Local(_)) => {
                match rx.recv_timeout(crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT) {
                    Ok(event) => Ok(event),
                    Err(_) => {
                        let _ = self.sessions.cancel_delegate(
                            id,
                            Some("scheduled run timeout".into()),
                            Utc::now(),
                        );
                        Err(format!("delegate {id} completion timeout"))
                    }
                }
            }
            Ok(DelegatePlacement::Remote { .. }) => {
                Err("remote schedule placement unavailable".into())
            }
            // A missing executable emits a failure synchronously before placement returns.
            // Generic runner errors may follow a launch and must never be replayed.
            Err(response) => match rx.try_recv() {
                Ok(event) if event.summary.as_deref() == Some("cli_not_found") => Ok(event),
                _ => Err(failure(response)),
            },
        };
        self.completions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        result
    }
}

fn pinned_console_model<'a>(
    provider: &str,
    prompt: &str,
    run_model: Option<&'a str>,
    req_model: Option<&'a str>,
) -> Option<&'a str> {
    if crate::runner::targets::ml_work(prompt, &[])
        && let Some(promoted) = req_model
        && crate::runner::targets::ml_model(provider) == Some(promoted)
    {
        return Some(promoted);
    }
    run_model
}

fn should_fallback_ml_auto(
    computed: bool,
    use_schedule_provider: bool,
    blind_review: bool,
    status: u16,
    body: &[u8],
) -> bool {
    !computed
        && status == 409
        && use_schedule_provider
        && !blind_review
        && serde_json::from_slice::<Value>(body).is_ok_and(|v| {
            matches!(
                v["error"]["code"].as_str(),
                Some("ml_provider_excluded" | "claude_ml_context_excluded")
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_failure_keeps_only_allowlisted_backend_diagnostics() {
        let response = |detail| json_response(502, &json!({"error": {
            "code": "prompt_backend_error", "reason": "cli_failed", "detail": detail,
            "message": "SENSITIVE_PROVIDER_STDERR"
        }}));
        assert_eq!(
            failure(response("authentication")),
            "schedule dispatch HTTP 502: prompt_backend_error (cli_failed) (authentication)"
        );
        assert_eq!(
            failure(response("SENSITIVE_PROVIDER_STDERR")),
            "schedule dispatch HTTP 502: prompt_backend_error (cli_failed)"
        );
    }

    #[test]
    fn schedule_delegate_routes_captured_reply_beyond_event_summary() {
        use crate::threads::DelegateState::*;
        let subscriptions = Completions::default();
        let full = "測試\n".repeat(6_000);
        let event = CompletionEvent {
            run_id: "sched-demo".into(),
            parent_thread_id: "main-console".into(),
            provider: "codex".into(),
            model: "stub".into(),
            state: crate::threads::DelegateState::Completed,
            summary: Some("short".into()),
            emitted_at: Utc::now().to_rfc3339(),
        };
        for state in [Completed, NoChange, Blocked] {
            let (tx, rx) = mpsc::channel();
            subscriptions.0.lock().unwrap().insert(event.run_id.clone(), tx);
            let reply = format!("{}: {full}", state.as_str().to_uppercase());
            subscriptions.emit_with_reply(CompletionEvent { state, ..event.clone() }, Some(&reply));
            let delivered = rx.try_recv().unwrap();
            assert_eq!(delivered.state, state);
            assert_eq!(delegate_outcome(delivered), Ok(reply));
        }
        for (state, reason) in [(Failed, "short"), (Cancelled, "delegate_cancelled")] {
            let failed = CompletionEvent { state, ..event.clone() };
            assert_eq!(delegate_outcome(failed), Err(reason.into()));
        }
        assert_eq!(event.summary.as_deref(), Some("short"));
        assert!(subscriptions.0.lock().unwrap().is_empty());
    }

    #[test]
    fn edit_only_run_now_executes_when_wired_and_fails_closed_when_record_only() {
        use crate::schedules::{ScheduleDispatcher, SchedulerWorker};
        use std::sync::Mutex as StdMutex;
        use std::time::{Duration, Instant};

        #[derive(Default)]
        struct Capture(StdMutex<Vec<String>>);
        impl ScheduleDispatcher for Capture {
            fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
                self.0.lock().unwrap().push(run.schedule_id.clone());
                Ok("manual-ok".into())
            }
        }

        let dir = crate::storage::tests::temp_root("sched-editonly-http");
        let now = Utc::now();
        // Primary holds schedules.worker.lock concurrently, as PROD does alongside DEV.
        let primary = ScheduleAccess::open(&dir);
        let _ = primary.service().unwrap().tick(now.timestamp_millis());

        let capture = Arc::new(Capture::default());
        let wired = ScheduleAccess::open_with_dispatcher(&dir, Box::new(Arc::clone(&capture)))
            .into_edit_only();
        let manual_svc = wired.manual_run_service().expect("wired edit-only service");
        let mut worker = SchedulerWorker::spawn_manual(Arc::clone(manual_svc)).unwrap();

        let send = |access: &ScheduleAccess, method: &str, path: &str, body: &[u8]| {
            const TOKEN: &str = "edit-only-test-token-0123456789abcdef";
            let token = BearerToken::new(TOKEN).unwrap();
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let mut bytes = raw.into_bytes();
            bytes.extend_from_slice(body);
            let status_json = json!({});
            let providers_json = json!({});
            route_full(
                &bytes,
                &Snapshot {
                    status: &status_json,
                    providers: &providers_json,
                },
                RouteServices {
                    schedules: Some(access),
                    ..RouteServices::default()
                },
                Some(&token),
                &T3QuotaConfig::default(),
                now,
            )
        };

        // Seed an overdue cadence schedule directly to prove background ticks stay disabled.
        let overdue_id = manual_svc
            .store()
            .create(
                serde_json::from_value(json!({
                    "name": "overdue-cron",
                    "prompt": "background",
                    "cadence": {"kind": "interval", "interval_secs": 60}
                }))
                .unwrap(),
                now.timestamp_millis() - 120_000,
            )
            .unwrap()
            .id;

        let created = send(
            &wired,
            "POST",
            "/v1/schedules",
            br#"{"name":"manual-job","prompt":"run now","cadence":{"kind":"interval","interval_secs":3600}}"#,
        );
        assert_eq!(created.status, 201);
        let created_json: Value = serde_json::from_slice(&created.body).unwrap();
        let id = created_json["schedule"]["id"].as_str().unwrap().to_owned();

        // Wired EditOnly accepts explicit POST /v1/schedules/:id/run and executes it.
        let run_path = format!("/v1/schedules/{id}/run");
        let ran = send(&wired, "POST", &run_path, b"");
        assert_eq!(ran.status, 202);
        let ran_json: Value = serde_json::from_slice(&ran.body).unwrap();
        assert_eq!(ran_json["queued"], true);
        assert_eq!(ran_json["run_status"], "queued");
        assert!(ran_json["occurrence_id"].as_str().is_some());

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if manual_svc
                .store()
                .get(&id)
                .unwrap()
                .unwrap()
                .last_outcome
                .as_deref()
                == Some("manual-ok")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let finished = manual_svc.store().get(&id).unwrap().unwrap();
        assert_eq!(finished.last_outcome.as_deref(), Some("manual-ok"));
        assert_eq!(finished.run_count, 1);
        assert_eq!(*capture.0.lock().unwrap(), vec![id.clone()]);
        assert_eq!(
            manual_svc.store().get(&overdue_id).unwrap().unwrap().run_count,
            0,
            "overdue cadence schedule must not fire in EditOnly mode"
        );

        let listed = send(&wired, "GET", "/v1/schedules", b"");
        assert_eq!(listed.status, 200);
        let listed_json: Value = serde_json::from_slice(&listed.body).unwrap();
        assert_eq!(listed_json["scheduler"]["mode"], "edit_only");
        assert_eq!(listed_json["scheduler"]["executes"], false);
        assert!(listed_json["scheduler"]["last_tick"].is_null());

        worker.shutdown();

        // Record-only EditOnly (no prompt executor wired) still fails closed with 503.
        let record_only = ScheduleAccess::edit_only(&dir);
        let refused = send(&record_only, "POST", &run_path, b"");
        assert_eq!(refused.status, 503);
        let refused_json: Value = serde_json::from_slice(&refused.body).unwrap();
        assert_eq!(refused_json["error"]["code"], "endpoint_unavailable");
        assert_eq!(
            manual_svc.store().get(&id).unwrap().unwrap().run_count,
            1,
            "refused 503 must not increment run_count"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schedule_ml_auto_fallback_guard_checks_exclusion_codes_and_blind_review() {
        let ml_excluded = br#"{"error":{"code":"ml_provider_excluded"}}"#;
        let claude_ml = br#"{"error":{"code":"claude_ml_context_excluded"}}"#;
        let unrelated = br#"{"error":{"code":"thread_prompt_already_running"}}"#;
        let malformed = b"{not-json";

        assert!(should_fallback_ml_auto(false, true, false, 409, ml_excluded));
        assert!(should_fallback_ml_auto(false, true, false, 409, claude_ml));
        assert!(!should_fallback_ml_auto(false, true, true, 409, ml_excluded));
        assert!(!should_fallback_ml_auto(false, true, true, 409, claude_ml));
        assert!(!should_fallback_ml_auto(true, true, false, 409, ml_excluded));
        assert!(!should_fallback_ml_auto(false, false, false, 409, ml_excluded));
        assert!(!should_fallback_ml_auto(false, true, false, 409, unrelated));
        assert!(!should_fallback_ml_auto(false, true, false, 409, malformed));
        assert!(!should_fallback_ml_auto(false, true, false, 503, ml_excluded));
    }

    #[test]
    fn pinned_console_model_only_forwards_compatible_promoted_models() {
        let ml = "Tune Qwen RAG embeddings";
        let plain = "Summarize recent UI fixes";
        // Codex pinned schedule must never inherit a Claude global default model.
        assert_eq!(
            pinned_console_model("codex", ml, None, Some("claude-sonnet-5-5")),
            None
        );
        // Non-ML pinned schedule with blank model never overrides its provider default.
        assert_eq!(
            pinned_console_model("codex", plain, None, Some(crate::dispatch_eval::ASTRA_MODEL)),
            None
        );
        assert_eq!(
            pinned_console_model("agy", plain, None, Some("gemini-4-neon")),
            None
        );
        // Compatible ML-promoted model for Codex overrides None or non-ML explicit model.
        assert_eq!(
            pinned_console_model("codex", ml, None, Some(crate::dispatch_eval::ASTRA_MODEL)),
            Some(crate::dispatch_eval::ASTRA_MODEL)
        );
        assert_eq!(
            pinned_console_model(
                "codex",
                ml,
                Some("gpt-6.2-sol"),
                Some(crate::dispatch_eval::ASTRA_MODEL)
            ),
            Some(crate::dispatch_eval::ASTRA_MODEL)
        );
        // Non-promoted req.model preserves schedule's explicit run.model.
        assert_eq!(
            pinned_console_model("codex", ml, Some("gpt-6.2-sol"), Some("claude-sonnet-5-5")),
            Some("gpt-6.2-sol")
        );
        // Antigravity promoted ML model is forwarded for agy, but never for claude or codex.
        assert_eq!(
            pinned_console_model("agy", ml, None, Some("gemini-4-neon")),
            Some("gemini-4-neon")
        );
        assert_eq!(
            pinned_console_model("codex", ml, None, Some("gemini-4-neon")),
            None
        );
        assert_eq!(
            pinned_console_model("claude", ml, None, Some(crate::dispatch_eval::ASTRA_MODEL)),
            None
        );
    }
}
