use super::*;
use crate::schedules::{DueScheduleRun, ExecutionMode};

pub(super) fn respond_schedules(
    res: Resource<'_>,
    head: &Head<'_>,
    access: Option<&ScheduleAccess>,
    now: DateTime<Utc>,
) -> Response {
    let service = match access {
        None | Some(ScheduleAccess::Disabled) => return error(503, "endpoint_unavailable"),
        Some(ScheduleAccess::StoreUnavailable) => {
            return error(503, "schedules_store_unavailable");
        }
        Some(ScheduleAccess::EditOnly(_)) if matches!(res, Resource::ScheduleRun(_)) => {
            return error(503, "endpoint_unavailable");
        }
        Some(ScheduleAccess::Ready(service) | ScheduleAccess::EditOnly(service)) => service,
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
                    if query.compact {
                        let compact: Vec<_> = schedules
                            .iter()
                            .map(crate::schedules::ScheduleRecord::to_compact)
                            .collect();
                        json_response(
                            200,
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "compact": true,
                                "schedules": compact,
                                "counts": counts,
                                "scheduler": scheduler,
                            }),
                        )
                    } else {
                        json_response(
                            200,
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "schedules": schedules,
                                "counts": counts,
                                "scheduler": scheduler,
                            }),
                        )
                    }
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
            Ok(schedule) => schedule_response(200, "schedule", &schedule),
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
            match service.request_run(id, now_ms) {
                Ok(schedule) => json_response(
                    202,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "schedule": schedule,
                        "queued": true,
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

type LoopbackAttempt = (HarnessPromptExecutor, Option<FallbackRoute>);

#[derive(Clone)]
pub(crate) struct ScheduledConsole {
    pub project: Option<String>,
    pub prompt: String,
    pub loopback: Option<LoopbackAttempt>,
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

fn scheduled_prompt(run: &DueScheduleRun, prompt: &str) -> String {
    format!(
        "[Scheduled: {} | {}]\n{}",
        run.name, run.occurrence_id, prompt
    )
}

impl ScheduleRoutes {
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
        loopback: Option<LoopbackAttempt>,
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
                if computed {
                    body["provider"] = json!(req.provider);
                    body["model"] = json!(req.model);
                    configured.scheduled_compute = Some(Arc::new(ScheduledConsole {
                        project: req.project.clone(),
                        prompt,
                        loopback,
                    }));
                } else if run.use_schedule_provider {
                    let provider = run.provider.as_deref()
                        .and_then(crate::schedules::explicit_schedule_provider)
                        .ok_or("schedule_provider_required")?;
                    body["provider"] = json!(provider);
                    body["model"] = json!(run.model);
                }
                let response = crate::web_host_routes::respond_api_prompt_with_stores(
                    None,
                    body.to_string().as_bytes(),
                    snap,
                    Some(&configured),
                    self.policy.as_ref(),
                    self.eval.as_ref(),
                    Utc::now(),
                );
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
                let (exec, fallback) = match loopback {
                    Some((exec, fallback)) => (Some(exec), fallback),
                    None => (None, None),
                };
                let attempt = |id: &str, provider: &str, model: Option<&str>, effort, exec| {
                    let body = json!({"id":id,"parent_thread_id":thread,"prompt":prompt,
                        "provider":provider,"model":model});
                    self.delegate(
                        id,
                        body,
                        snap,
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
                let mut event = attempt(&id, &req.provider, req.model.as_deref(), effort, exec)?;
                // Only a terminal loopback failure may start a second, independently admitted
                // delegate. Never replay a cancellation, placement refusal or ambiguous timeout.
                if event.state == crate::threads::DelegateState::Failed
                    && matches!(
                        event.summary.as_deref(),
                        Some("qwen4_unavailable" | "colab_unavailable")
                    )
                    && let Some(route) = fallback
                {
                    event = attempt(
                        &format!("{id}-cloud"),
                        route.provider.as_str(),
                        Some(&route.model),
                        Some(route.effort),
                        None,
                    )?;
                }
                if event.state == crate::threads::DelegateState::Cancelled {
                    return Err("delegate_cancelled".into());
                }
                let text = event.summary.unwrap_or_else(|| {
                    format!("delegate {}: {}", event.run_id, event.state.as_str())
                });
                if event.state == crate::threads::DelegateState::Completed {
                    Ok(text)
                } else {
                    Err(text)
                }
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
            Err(response) => Err(failure(response)),
        };
        self.completions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        result
    }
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
        let subscriptions = Completions::default();
        let (tx, rx) = mpsc::channel();
        subscriptions
            .0
            .lock()
            .unwrap()
            .insert("sched-demo".into(), tx);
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
        subscriptions.emit_with_reply(event.clone(), Some(&full));
        assert_eq!(
            rx.try_recv().unwrap().summary.as_deref(),
            Some(full.as_str())
        );
        assert_eq!(event.summary.as_deref(), Some("short"));
        assert!(subscriptions.0.lock().unwrap().is_empty());
    }
}
