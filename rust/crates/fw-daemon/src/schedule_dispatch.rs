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
            let input: CreateScheduleRequest =
                match parse_json_body_with_limit(head.body, MAX_SCHEDULE_WRITE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match service.store().create(input, now_ms) {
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

use crate::runner::{CompletionEvent, CompletionSink};
use crate::web_host_routes::ResolvedPromptRequest;
use std::sync::{OnceLock, mpsc};

pub(crate) type Routes = Arc<OnceLock<ScheduleRoutes>>;

pub(crate) struct ScheduleRoutes {
    sessions: Arc<SessionService>,
    web: WebHostConfig,
    policy: Option<AutoPolicyStore>,
    live: Option<crate::live_routes::LiveServices>,
    eval: Option<ProviderEvalStore>,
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
    let code = error["code"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("request failed");
    let mut summary = format!(
        "schedule dispatch HTTP {}: {}",
        response.status,
        secrets::redact_string(code)
    );
    if let Some(message) = error["message"].as_str().map(str::trim)
        && !message.is_empty()
        && message != code
    {
        summary.push_str(" — ");
        summary.push_str(&secrets::redact_string(message));
    }
    let single_line = summary.replace(char::is_control, " ");
    crate::subprocess_runner::truncate_utf8_str(&single_line, crate::schedules::MAX_OUTCOME_LEN)
        .trim_end()
        .to_owned()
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

impl ScheduleRoutes {
    pub(crate) fn dispatch(
        &self,
        run: &DueScheduleRun,
        req: &ResolvedPromptRequest,
        requested_auto: bool,
        is_orchestrator: bool,
        snap: &Snapshot<'_>,
    ) -> Result<String, String> {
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
        let prompt = format!(
            "[Scheduled: {} | {}]\n{}",
            run.name, run.occurrence_id, req.prompt
        );
        let id = format!(
            "sched-{}",
            hex::encode(&Sha256::digest(run.occurrence_id.as_bytes())[..24])
        );
        match run.execution_mode {
            ExecutionMode::Console => {
                let _slot = try_acquire_slot(&self.slots, MAX_CONCURRENT_WEB_PROMPTS)
                    .ok_or(crate::schedules::CONSOLE_BUSY)?;
                let body = json!({"thread_id":thread,"prompt":prompt,"record_in_thread":true,
                    "provider":req.provider,"model":req.model,
                    "prompt_id":id,"rag_auto_inject":true,"ad_hoc":false,"effort":req.effort});
                let response = crate::web_host_routes::respond_api_prompt_with_stores(
                    None,
                    body.to_string().as_bytes(),
                    snap,
                    Some(&self.web),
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
                let body = json!({"id":id,"parent_thread_id":thread,"prompt":prompt,"provider":req.provider,"model":req.model});
                self.delegate(&id, body, snap, BalanceContext {
                    live: self.live.as_ref(),
                    inherited_auto: requested_auto && req.provider != "auto",
                    is_orchestrator,
                    ..Default::default()
                })
            }
            ExecutionMode::Direct => unreachable!("direct CLI is handled before console routing"),
        }
    }

    fn delegate(&self, id: &str, body: Value, snap: &Snapshot<'_>, balance: BalanceContext<'_>) -> Result<String, String> {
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
                    Ok(event) => {
                        let text = event
                            .summary
                            .unwrap_or_else(|| format!("delegate {id}: {}", event.state.as_str()));
                        if event.state == crate::threads::DelegateState::Completed {
                            Ok(text)
                        } else {
                            Err(text)
                        }
                    }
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
    fn schedule_failure_preserves_safe_detail_and_bounds_the_outcome() {
        let fail = |error: Value| failure(json_response(502, &json!({"error":error})));
        let code = "prompt_backend_error";
        let prefix = "schedule dispatch HTTP 502: prompt_backend_error";
        assert_eq!(
            fail(json!({"code":code,"message":" CLI unavailable "})),
            format!("{prefix} — CLI unavailable")
        );
        for message in [Value::Null, json!(" "), json!(code)] {
            assert_eq!(fail(json!({"code":code,"message":message})), prefix);
        }
        assert_eq!(fail(json!({})), "schedule dispatch HTTP 502: request failed");
        let secret = "1234567890abcdef1234567890abcdef";
        assert!(!fail(json!({"code":code,"message":format!("Bearer {secret}")})).contains(secret));
        let long = fail(json!({"code":code,"message":"a\n界".repeat(128)}));
        assert!(long.starts_with(&format!("{prefix} — a 界")));
        assert!(long.len() <= crate::schedules::MAX_OUTCOME_LEN);
        assert!(!long.contains(char::is_control));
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
