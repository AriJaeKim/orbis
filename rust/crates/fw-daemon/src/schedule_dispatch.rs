use super::*;
use crate::read_view::ReadView;
use crate::runner::PermissionModeExt;
use crate::schedules::{DueScheduleRun, ExecutionMode};

#[test]
fn schedule_detail_views_preserve_full_and_reject_invalid_queries() {
    let dir = crate::storage::tests::TempDir::new("schedule-detail-views");
    let access = ScheduleAccess::open(dir.path());
    let service = access.service().unwrap();
    let now = Utc::now();
    let record = service.store().create(serde_json::from_value(json!({
        "name":"example", "prompt":"long prompt ".repeat(100),
        "cadence":{"kind":"interval","interval_secs":60}
    })).unwrap(), now.timestamp_millis()).unwrap();
    let get = |suffix: &str| {
        let raw = format!("GET /v1/schedules/{}{suffix} HTTP/1.1\r\nHost: localhost\r\n\r\n", record.id);
        let head = parse_head(raw.as_bytes()).unwrap();
        respond_schedules(Resource::Schedule(&record.id), &head, &[], Some(&access), now)
    };
    let full = get("");
    let mut expected = service.store().detail(&record.id).unwrap();
    service.annotate_run(&mut expected);
    assert_eq!(full.body, schedule_response(200, "schedule", &expected).body);
    for query in ["?compact=1", "?summary=1", "?fields=id,name"] {
        let res = get(query);
        assert_eq!(res.status, 200);
        assert!(res.body.len() < full.body.len());
        let body: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(body["schedule"]["id"], record.id);
        assert!(body["schedule"].get("prompt").is_none());
    }
    for query in ["?compact=2", "?fields=prompt", "?summary=1&compact=1"] {
        assert_eq!(get(query).status, 400);
    }
}

#[test]
fn dashboard_views_keep_peer_scopes_separate() {
    let dir = crate::storage::tests::TempDir::new("dashboard-views");
    let balancer = crate::workload_balancer::WorkloadBalancer::new(dir.path().to_owned());
    const TOKEN: &str = "dashboard-view-test-token-0123456789abcdef";
    let token = BearerToken::new(TOKEN).unwrap();
    let get = |suffix: &str| {
        let raw = format!(
            "GET /v1/peers{suffix} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        );
        route_full(
            raw.as_bytes(),
            &Snapshot { status: &json!({}).into(), providers: &json!({}) },
            RouteServices { workload_balancer: Some(&balancer), ..Default::default() },
            Some(&token), &T3QuotaConfig::default(), Utc::now(),
        )
    };
    let full = get("");
    assert_eq!(full.status, 200);
    for suffix in ["?compact=1", "?summary=1", "?fields=local_node"] {
        let response = get(suffix);
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body.get("t3"), Some(&Value::Null));
    }
    assert_eq!(get("?fields=bad").status, 400);
    assert_eq!(get("?summary=1&scope=local").status, 400);
    assert_eq!(get("?scope=local").status, 403);
}

#[path = "schedule_blueprint_routes.rs"]
mod blueprint_routes;

pub(super) fn respond_schedules(
    res: Resource<'_>,
    head: &Head<'_>,
    headers: &[u8],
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
                    let rows = schedules
                        .iter()
                        .map(|record| {
                            let mut row = if query.compact {
                                json!(record.to_compact())
                            } else {
                                json!(record)
                            };
                            annotate(&mut row);
                            row
                        })
                        .collect::<Vec<_>>();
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
        (Resource::Schedule(id), "GET" | "HEAD") => {
            const FIELDS: &[&str] = &[
                "id", "name", "status", "category", "cadence", "provider", "model", "run_count",
                "created_at_ms", "last_run_at_ms", "next_run_at_ms", "last_outcome", "target_thread_id",
            ];
            let view = match ReadView::parse(head.query, FIELDS) {
                Ok(view) => view,
                Err(response) => return response,
            };
            // Projected views never read stored output files or attach run history.
            let result = if matches!(view, ReadView::Full) {
                service.store().detail(id)
            } else {
                service.store().get(id).and_then(|record| {
                    record.map(|r| json!(r.to_compact()))
                        .ok_or_else(|| crate::schedules::ScheduleError::NotFound(id.into()))
                })
            };
            match result {
                Ok(mut schedule) => {
                    service.annotate_run(&mut schedule);
                    view.project(&mut schedule, FIELDS, &["id", "name", "status", "next_run_at_ms"]);
                    schedule_response(200, "schedule", &schedule)
                }
                Err(err) => map_schedule_error(err),
            }
        }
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
        (Resource::Schedule(id), "DELETE") => {
            let corr = crate::operator_outcomes::new_correlation_id();
            let audit_dir = service.store().state_dir();
            match service.store().delete(id) {
                Ok(removed) => {
                    let audit_error = audit_dir.and_then(|dir| {
                        crate::operator_outcomes::record_or_warn(
                            dir,
                            crate::operator_outcomes::build_record(
                                now,
                                "schedule.delete",
                                crate::operator_outcomes::ACTOR_OWNER,
                                &removed.id,
                                &corr,
                                "ok",
                                true,
                                None,
                                None,
                                None,
                            ),
                        )
                    });
                    let mut body = json!({
                        "schema_version": SCHEMA_VERSION,
                        "deleted": true,
                        "id": removed.id,
                    });
                    if let Some(code) = audit_error {
                        body["audit_error"] = json!(code);
                    }
                    json_response(200, &body)
                }
                Err(err) => {
                    let (outcome, err_code) = match &err {
                        crate::schedules::ScheduleError::NotFound(_) => ("not_found", "not_found"),
                        _ => ("error", "schedule_delete_failed"),
                    };
                    if let Some(dir) = audit_dir {
                        let _ = crate::operator_outcomes::record_or_warn(
                            dir,
                            crate::operator_outcomes::build_record(
                                now,
                                "schedule.delete",
                                crate::operator_outcomes::ACTOR_OWNER,
                                id,
                                &corr,
                                outcome,
                                false,
                                Some(err_code),
                                None,
                                None,
                            ),
                        );
                    }
                    map_schedule_error(err)
                }
            }
        }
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
            let Some(delivery) = crate::webhooks::admit_run(id, headers, head.body, now_ms) else {
                return error(403, "webhook_verification_failed");
            };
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
                Err(err) => {
                    // Only Io can follow a saved run. Its ID stays blocked so a retry cannot run twice.
                    if !matches!(err, crate::schedules::ScheduleError::Io(_)) {
                        delivery.release();
                    }
                    map_schedule_error(err)
                }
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
use crate::schedules::Handoff;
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
    let text = event
        .summary
        .unwrap_or_else(|| format!("delegate {}: {}", event.run_id, event.state.as_str()));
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
    if matches!(
        (response.status, code),
        (502, "prompt_backend_error")
            | (503, "quota_exhausted" | "provider_outage")
            | (504, "prompt_timeout")
    ) && let Some(exit) = crate::web_host_routes::CliExit::from_error(error)
    {
        return format!("{summary} {}", exit.summary());
    }
    if response.status == 502
        && code == "prompt_backend_error"
        && let Some(reason) = error["reason"]
            .as_str()
            .filter(|reason| crate::web_host_routes::is_backend_failure_reason(reason))
    {
        summary.push_str(&format!(" ({reason})"));
        if reason == "cli_failed"
            && let Some(detail) = error["detail"]
                .as_str()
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
    matches!(
        summary,
        "qwen4_unavailable"
            | "colab_unavailable"
            | "cli_not_found"
            | "auth_error"
            | "authentication"
    ) || crate::web_host_routes::schedule_can_fail_over(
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

#[cfg(test)]
#[path = "schedule_dispatch_tests.rs"]
mod tests;

include!("schedule_dispatch/execution.rs");

#[cfg(test)]
#[path = "schedule_dispatch/prompt_thread_admission_tests.rs"]
mod prompt_thread_admission_tests;

#[cfg(test)]
#[path = "schedule_dispatch/webhook_retry_tests.rs"]
mod webhook_retry_tests;
