use super::*;
use crate::schedules::{DueScheduleRun, ExecutionMode};

#[path = "schedule_blueprint_routes.rs"]
mod blueprint_routes;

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
        (Resource::ScheduleNotepad(id), _) => {
            schedule_notepad_routes::respond_schedule_notepad(id, head, service.store(), now_ms)
        }
        (Resource::ScheduleIncidents | Resource::ScheduleIncident(_), _) => {
            schedule_incident_routes::respond_schedule_incidents(res, head, service.store(), now_ms)
        }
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
        (
            Resource::ScheduleBlueprints
            | Resource::ScheduleBlueprint(_)
            | Resource::ScheduleBlueprintInstantiate(_),
            _,
        ) => blueprint_routes::respond(res, head, service, now_ms),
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
    balancer: Option<Arc<crate::workload_balancer::WorkloadBalancer>>,
    telemetry: Option<Arc<crate::resource_telemetry::ResourceTelemetry>>,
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
    if matches!((response.status, code), (502, "prompt_backend_error") | (503, "quota_exhausted" | "provider_outage") | (504, "prompt_timeout"))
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
            balancer: self.workload_balancer.clone(),
            telemetry: self.resource_telemetry.clone(),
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

pub(crate) fn delegate_can_fail_over(summary: &str) -> bool {
    matches!(summary, "qwen4_unavailable" | "colab_unavailable" | "cli_not_found" | "auth_error" | "authentication")
        || crate::web_host_routes::schedule_can_fail_over(
            &crate::web_host_routes::PromptError::Backend(summary.to_owned()),
        )
}

fn scheduled_prompt(run: &DueScheduleRun, prompt: &str) -> String {
    scheduled_text(&run.name, &run.occurrence_id, prompt)
}

/// The name and prompt repeat on every run of a schedule. The occurrence does not,
/// so it trails them and consecutive runs share their leading bytes.
fn scheduled_text(name: &str, occurrence_id: &str, prompt: &str) -> String {
    let mut text = scheduled_content(name, prompt);
    append_occurrence(&mut text, occurrence_id);
    text
}

fn scheduled_content(name: &str, prompt: &str) -> String {
    format!("[Scheduled: {name}]\n{prompt}")
}

pub(crate) fn append_occurrence(text: &mut String, occurrence_id: &str) {
    text.push_str(&format!("\n\n[Scheduled occurrence: {occurrence_id}]"));
}

/// The limit an explicit target thread sets on work that runs outside that thread,
/// such as a Direct schedule or a queued feature request. No target sets no limit.
/// A target that cannot be read gives read only.
pub(crate) fn target_thread_limit(
    routes: &Routes,
    target: Option<&str>,
) -> crate::runner::PermissionMode {
    crate::web_host_routes::thread_permission_limit(target, routes.get().map(|routes| &routes.web))
}

impl ScheduleRoutes {
    fn ensure_work_thread(&self, run: &DueScheduleRun) -> Result<String, String> {
        let threads = self.sessions.thread_store();
        let store = threads.lock().map_err(|_| "work_thread_unavailable")?;
        crate::threads::ensure_scheduled_work_thread(
            &store,
            &run.schedule_id,
            &run.name,
            run.provider.as_deref(),
            run.model.as_deref(),
            chrono::Utc::now(),
        )
        .map_err(|_| "work_thread_unavailable".to_owned())
    }

    fn redirected_delegate_read_only(&self, run: &DueScheduleRun, thread: &str) -> bool {
        let Some(orig) = run
            .target_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty() && *t != thread)
        else {
            return false;
        };
        let ceiling = self
            .sessions
            .thread_store()
            .lock()
            .ok()
            .and_then(|store| store.permission_ceiling(orig).ok())
            .and_then(|raw| crate::runner::PermissionMode::parse(&raw).ok())
            .unwrap_or(crate::runner::PermissionMode::ReadOnly);
        ceiling == crate::runner::PermissionMode::ReadOnly
    }

    fn target_thread(&self, run: &DueScheduleRun) -> Result<String, String> {
        // Scheduled runs never target main-console so they cannot inject into
        // Main Console's timeline or block interactive user prompts.
        if run.routing.route == crate::schedules::RunRoute::WorkThread {
            return self.ensure_work_thread(run);
        }
        let Some(thread) = run
            .target_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            return self.ensure_work_thread(run);
        };
        if crate::threads::is_main_console_id(thread) {
            return self.ensure_work_thread(run);
        }
        if run.legacy_target
            && matches!(
                self.sessions.get_thread(thread),
                Err(ServiceError::NotFound(_))
            )
        {
            return self.ensure_work_thread(run);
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
        req.prompt = scheduled_content(&run.name, &req.prompt);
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
                let limit = server::web_prompt_limit(self.toggles.as_ref())?;
                let _slot = try_acquire_slot(&self.slots, limit)
                    .ok_or(crate::schedules::CONSOLE_BUSY)?;
                let _shared_slot = self
                    .sessions
                    .thread_store()
                    .lock()
                    .map_err(|_| "threads_unavailable")?
                    .try_lock_console_slot(limit)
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
                configured.schedule_unattended = !run.routing.read_only;
                configured.schedule_target_limit = run
                    .target_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(|orig| {
                        crate::web_host_routes::thread_permission_limit(Some(orig), Some(&self.web))
                    });
                let blind_review = run.compute.is_some_and(|c| c.blind_review);
                let ml_auto_fallback =
                    requested_auto && run.use_schedule_provider && req.provider == "auto" && !computed;
                configured.schedule_auto =
                    requested_auto && (!run.use_schedule_provider || ml_auto_fallback) && !computed;
                configured.schedule_pinned_quota_fallback = allow_pinned_console_quota_fallback(
                    computed,
                    requested_auto,
                    run.use_schedule_provider,
                    blind_review,
                );
                if computed {
                    body["provider"] = json!(req.provider);
                    body["model"] = json!(req.model);
                    configured.scheduled_compute = Some(Arc::new(ScheduledConsole {
                        project: req.project.clone(),
                        prompt,
                        attempts,
                    }));
                } else if ml_auto_fallback
                    || (configured.schedule_auto && crate::threads::is_reserved_scheduled_id(thread))
                {
                    // Scheduler-owned threads store history, not a durable provider pin.
                    body["provider"] = json!("auto");
                } else if run.use_schedule_provider {
                    let provider = run.provider.as_deref()
                        .and_then(crate::schedules::explicit_schedule_provider)
                        .ok_or("schedule_provider_required")?;
                    let ml_isolation = self
                        .toggles
                        .as_ref()
                        .and_then(|store| store.load().ok())
                        .is_none_or(|t| t.safety_guardrails.claude_ml_context_isolation);
                    body["provider"] = json!(provider);
                    body["model"] = json!(pinned_console_model(
                        provider,
                        &req.prompt,
                        run.model.as_deref(),
                        req.model.as_deref(),
                        ml_isolation,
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
                let ml_fallback = should_fallback_ml_auto(
                    computed,
                    run.use_schedule_provider,
                    blind_review,
                    response.status,
                    &response.body,
                );
                if ml_fallback {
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
                let redirected_read_only = self.redirected_delegate_read_only(run, thread);
                let selected = std::cell::RefCell::new(None);
                let attempt = |child: &str, provider: &str, model: Option<&str>, effort, exec, providers: &Value| {
                    selected.replace((provider != "auto").then(|| provider.to_owned()));
                    let mut body = json!({"id":child,"parent_thread_id":thread,"prompt":prompt,
                        "provider":provider,"model":model,"text_only": (child != id).then_some(false)});
                    let auto = run.routing.read_only && run.routing.target_node.as_deref() == Some("auto");
                    if run.routing.read_only {
                        body["permission_mode"] = json!("read_only");
                        body["task_kind"] = json!("research");
                        body["text_only"] = json!(false);
                        body["target_node"] = json!(run.routing.target_node);
                    } else if redirected_read_only {
                        body["permission_mode"] = json!("read_only");
                    }
                    self.delegate(
                        child,
                        body,
                        &Snapshot { status: snap.status, providers },
                        BalanceContext {
                            balancer: self.balancer.as_deref().filter(|_| run.routing.target_node.is_some()),
                            telemetry: self.telemetry.as_deref(),
                            authenticated: run.routing.read_only,
                            portable: auto.then_some(crate::toggles::FleetCapability::Schedules),
                            live: self.live.as_ref(),
                            schedule_loopback: exec,
                            schedule_effort: effort,
                            prepared_project: computed.then_some(req.project.as_deref()),
                            scheduled_selection: Some(&selected),
                            scheduled_request_bytes: Some(run.prompt.len()),
                            inherited_auto: (auto || requested_auto) && provider != "auto",
                            ..Default::default()
                        },
                    )
                };
                let effort = delegate_schedule_effort(
                    computed,
                    requested_auto,
                    &req.provider,
                    req.effort.as_deref(),
                );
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
                let mut result = attempt(&id, &req.provider, req.model.as_deref(), effort, exec, &remaining);
                let mut alternatives = attempts.alternatives.iter();
                for index in 1..=crate::web_host_routes::SCHEDULE_TOOL_CAPABLE_PROVIDERS.len() {
                    let Some(rejected) = delegate_retry_provider(
                        &result, selected.take(), requested_auto, blind_review,
                    ) else { break };
                    if !requested_auto && index == 1 {
                        let managed = crate::managed::load(Some(&self.web))
                            .map_err(|_| crate::managed::UNAVAILABLE)?;
                        remaining = delegate_auto_fallback_providers(snap, managed.as_ref(), &rejected);
                    } else {
                        crate::web_host_routes::disable_provider_in_map(&mut remaining, &rejected);
                    }
                    // Classified schedules may only use their admitted routes.
                    let (provider, model, effort) = if computed {
                        let Some(route) = alternatives.next() else { break };
                        (route.provider.as_str(), Some(route.model.as_str()), Some(route.effort))
                    } else {
                        ("auto", None, None)
                    };
                    let child_id = format!("{id}-cloud-{index}");
                    let next = attempt(&child_id, provider, model, effort, None, &remaining);
                    if matches!(&next, Err(reason) if reason.contains("no_eligible_provider")
                        || reason.contains("no_tool_capable_provider"))
                    {
                        break;
                    }
                    result = next;
                }
                delegate_outcome(result?)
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
        let placement = portable::place(
            &body,
            &self.sessions,
            snap,
            self.toggles.as_ref(),
            self.policy.as_ref(),
            balance,
            Utc::now(),
        );
        let result = match placement {
            // A peer-reported failure is post-launch, even if its summary resembles a local quota error.
            Ok((_, Some(event))) if !event.state.has_reply() => Err("peer worker failed".into()),
            Ok((_, Some(event))) => Ok(event),
            Ok((_, None)) => {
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
    ml_isolation: bool,
) -> Option<&'a str> {
    if ml_isolation
        && crate::runner::targets::ml_work(prompt, &[])
        && let Some(promoted) = req_model
        && crate::runner::targets::ml_target(provider, promoted)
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

fn delegate_retry_provider(
    result: &Result<CompletionEvent, String>,
    selected: Option<String>,
    requested_auto: bool,
    blind_review: bool,
) -> Option<String> {
    if blind_review {
        return None;
    }
    match result {
        Err(err) if is_prelaunch_delegate_quota_exhausted(err) => selected,
        Ok(event) if requested_auto && event.state == crate::threads::DelegateState::Failed
            && event.summary.as_deref().is_some_and(delegate_can_fail_over) =>
        {
            Some(event.provider.clone())
        }
        _ => None,
    }
}

fn is_prelaunch_delegate_quota_exhausted(err: &str) -> bool {
    matches!(
        err,
        "schedule dispatch HTTP 503: quota_exhausted"
            | "schedule dispatch HTTP 503: hard_cap"
            | "schedule dispatch HTTP 503: provider_pacing_denied"
    )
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

fn delegate_schedule_effort(
    computed: bool,
    requested_auto: bool,
    provider: &str,
    effort: Option<&str>,
) -> Option<crate::dispatch_eval::EffortLevel> {
    effort
        .filter(|_| computed || (!requested_auto && provider != "auto"))
        .map(str::trim)
        .and_then(crate::dispatch_eval::EffortLevel::parse)
}

fn allow_pinned_console_quota_fallback(
    computed: bool,
    requested_auto: bool,
    use_schedule_provider: bool,
    blind_review: bool,
) -> bool {
    !computed && !requested_auto && use_schedule_provider && !blind_review
}

#[cfg(test)]
#[path = "schedule_dispatch_tests.rs"]
mod tests;
