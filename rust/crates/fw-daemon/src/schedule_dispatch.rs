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
                let blind_review = run.compute.is_some_and(|c| c.blind_review);
                let ml_fallback = should_fallback_ml_auto(
                    computed,
                    run.use_schedule_provider,
                    blind_review,
                    response.status,
                    &response.body,
                );
                let quota_fallback = should_fallback_quota_auto(
                    computed,
                    requested_auto,
                    run.use_schedule_provider,
                    blind_review,
                    response.status,
                    &response.body,
                );
                if ml_fallback || quota_fallback {
                    let mut fallback_providers = snap.providers.clone();
                    if quota_fallback
                        && let Some(pinned) = run
                            .provider
                            .as_deref()
                            .and_then(crate::schedules::explicit_schedule_provider)
                    {
                        eprintln!(
                            "[schedule_dispatch] schedule {} console pinned provider '{}' returned quota_exhausted; falling back to auto",
                            run.schedule_id, pinned
                        );
                        crate::web_host_routes::disable_provider_in_map(
                            &mut fallback_providers,
                            pinned,
                        );
                    }
                    let original_response = if quota_fallback {
                        Some(response)
                    } else {
                        None
                    };
                    configured.schedule_auto = true;
                    body["provider"] = json!("auto");
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("model");
                    }
                    let fallback_snap = Snapshot {
                        status: snap.status,
                        providers: &fallback_providers,
                    };
                    let retry_response = crate::web_host_routes::respond_api_prompt_with_stores(
                        None,
                        body.to_string().as_bytes(),
                        &fallback_snap,
                        Some(&configured),
                        self.policy.as_ref(),
                        self.eval.as_ref(),
                        Utc::now(),
                    );
                    response = if retry_response.status != 200
                        && let Some(orig) = original_response
                        && serde_json::from_slice::<Value>(&retry_response.body).is_ok_and(|v| {
                            matches!(
                                v["error"]["code"].as_str(),
                                Some("no_eligible_provider" | "no_eligible_provider_for_task_tier" | "no_tool_capable_provider")
                            )
                        })
                    {
                        orig
                    } else {
                        retry_response
                    };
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
                            scheduled_request_bytes: Some(run.prompt.len()),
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
                let blind_review = run.compute.is_some_and(|c| c.blind_review);
                let mut event = match attempt(&id, &req.provider, req.model.as_deref(), effort, exec, &remaining) {
                    Ok(ev) => ev,
                    Err(err)
                        if !requested_auto
                            && !computed
                            && !blind_review
                            && req.provider != "auto"
                            && is_prelaunch_delegate_quota_exhausted(&err) =>
                    {
                        eprintln!(
                            "[schedule_dispatch] schedule {} delegate pinned provider '{}' returned quota_exhausted; falling back to auto",
                            run.schedule_id, req.provider
                        );
                        let managed = crate::managed::load(Some(&self.web))
                            .map_err(|_| crate::managed::UNAVAILABLE)?;
                        remaining = delegate_auto_fallback_providers(
                            snap,
                            managed.as_ref(),
                            &req.provider,
                        );
                        let fallback_id = format!("{id}-quota-auto");
                        match attempt(&fallback_id, "auto", None, None, None, &remaining) {
                            Ok(next) => next,
                            Err(reason)
                                if reason.contains("no_eligible_provider")
                                    || reason.contains("no_tool_capable_provider") =>
                            {
                                return Err(err);
                            }
                            Err(reason) => return Err(reason),
                        }
                    }
                    Err(err) => return Err(err),
                };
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

fn is_prelaunch_delegate_quota_exhausted(err: &str) -> bool {
    err == "schedule dispatch HTTP 503: quota_exhausted"
}

fn delegate_auto_fallback_providers(
    snap: &Snapshot<'_>,
    managed: Option<&fw_core::managed_policy::ManagedPolicy>,
    pinned_provider: &str,
) -> Value {
    let mut remaining = crate::web_host_routes::schedule_runner::admission::auto_providers(
        snap, None, false, false, managed,
    );
    crate::web_host_routes::disable_provider_in_map(&mut remaining, pinned_provider);
    remaining
}

fn should_fallback_quota_auto(
    computed: bool,
    requested_auto: bool,
    use_schedule_provider: bool,
    blind_review: bool,
    status: u16,
    body: &[u8],
) -> bool {
    !computed
        && !requested_auto
        && status == 503
        && use_schedule_provider
        && !blind_review
        && serde_json::from_slice::<Value>(body).is_ok_and(|v| {
            v["error"]["code"].as_str() == Some("quota_exhausted")
                && crate::web_host_routes::CliExit::from_error(&v["error"]).is_none()
        })
}

#[cfg(test)]
#[path = "schedule_dispatch_tests.rs"]
mod tests;
