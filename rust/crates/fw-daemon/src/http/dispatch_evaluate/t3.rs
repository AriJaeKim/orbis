//! The authenticated T3 host launches the worker. The daemon owns idempotency and routing.
use super::*;
use crate::execution_journal::{
    Admission, Receipt, Ticket,
    worker::{self, Assignment, Binding},
};
use crate::http::bodies::valid_client_request_id as valid_key;
use crate::model_registry::WorkerOutcome;
use std::path::Path;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Prepare {
        client_request_id: String,
        #[serde(default)]
        can_isolate: bool,
        #[serde(default)]
        recovery_probe: bool,
        evaluation: Evaluation,
    },
    NotStarted {
        client_request_id: String,
        run_id: String,
    },
    Started {
        client_request_id: String,
        binding: Binding,
    },
    Complete {
        client_request_id: String,
        binding: Binding,
        outcome: WorkerOutcome,
    },
}

fn unavailable(_: std::io::Error) -> Response {
    error(503, "execution_journal_unavailable")
}

fn receipt(row: &Receipt) -> Response {
    let worker = row.worker.as_deref();
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION, "launch": false, "run_id":row.root,
            "not_started":worker.is_none() && row.status == Some(204),
            "phase":row.phase, "status":row.status, "worker_id":worker.and_then(|w| w.worker_id.as_ref()),
            "provider":worker.map(|w| w.provider), "model":worker.map(|w| &w.model),
            "worktree":worker.map(|w| w.worktree)
        }),
    )
}

pub(super) fn respond(
    body: &[u8],
    dir: &Path,
    evaluate: impl FnOnce(Evaluation) -> Result<DispatchPlan, Response>,
    reserve: impl FnOnce(&str) -> Result<Option<std::sync::MutexGuard<'static, ()>>, Response>,
) -> Result<Response, Response> {
    let request: Request = parse_json_body_with_limit(body, MAX_DISPATCH_EVAL_BODY_BYTES)?;
    let (id, binding, outcome) = match request {
        Request::Prepare {
            client_request_id,
            can_isolate,
            recovery_probe,
            evaluation,
        } => {
            if !valid_key(&client_request_id) || evaluation.prompt.trim().is_empty() {
                return Err(error(400, "invalid_request"));
            }
            let kind = evaluation.task.task_kind;
            let run_id =
                crate::threads::generate_id("t3").map_err(|_| error(503, "id_unavailable"))?;
            let ticket = match Ticket::begin_submitted(
                dir,
                worker::SCOPE,
                &client_request_id,
                &(&evaluation, can_isolate, recovery_probe),
                &run_id,
                None,
            )
            .map_err(unavailable)?
            {
                Admission::Replay(row) => return Ok(receipt(&row)),
                Admission::Conflict => return Err(error(409, "client_request_id_conflict")),
                Admission::Busy => return Err(error(503, "execution_journal_full")),
                Admission::New(ticket) => ticket,
            };
            // Replay, not_started, started and complete settle existing tickets.
            // Never leave a new journal entry behind for a paused launch.
            if crate::estop::active(dir) {
                ticket.release().map_err(unavailable)?;
                return Err(error(503, crate::estop::BLOCKED));
            }
            let mut plan = match evaluate(evaluation) {
                Ok(plan) => plan,
                Err(response) => {
                    ticket.release().map_err(unavailable)?;
                    return Err(response);
                }
            };
            let worktree = plan.isolation == "worktree";
            if matches!(plan.action, Action::Delegate) {
                if worktree && !can_isolate {
                    plan.hold("worktree_required");
                } else if plan.loopback_endpoint.is_some() {
                    plan.hold("loopback_requires_daemon");
                }
            }
            let mut route = plan
                .decision
                .provider
                .zip(plan.model_id.clone())
                .zip(plan.decision.effort);
            if recovery_probe && matches!(plan.action, Action::Delegate) {
                // The candidate passed routing checks. Reserve its actual provider below.
                if !worktree
                    && kind.is_review_class()
                    && let Some(probe) = plan
                        .decision
                        .shadow
                        .as_ref()
                        .and_then(|s| s.recovery_probe.as_ref())
                {
                    route = Some(((probe.provider, probe.model.clone()), probe.effort));
                } else {
                    plan.hold("recovery_probe_unavailable");
                }
            }
            if matches!(plan.action, Action::Delegate)
                && let Some(((provider, model), effort)) = route
            {
                let assignment = Assignment {
                    provider,
                    model: model.clone(),
                    task_kind: kind,
                    worktree,
                    probe: recovery_probe,
                    worker_id: None,
                    outcome: None,
                    projected: false,
                };
                let assigned = match reserve(provider.as_str()) {
                    Ok(_reservation) => ticket.assign(assignment).map_err(unavailable)?,
                    Err(denial) => {
                        plan.hold_for(&denial);
                        false
                    }
                };
                if assigned {
                    let (driver, option) = match provider {
                        ProviderKind::Claude => ("claudeAgent", "effort"),
                        ProviderKind::Codex => ("codex", "reasoningEffort"),
                        ProviderKind::Antigravity => ("antigravity", "thought_level"),
                        _ => unreachable!("cloud worker"),
                    };
                    let role = match kind {
                        TaskKind::Review | TaskKind::BlindReview => "review",
                        TaskKind::Research => "research",
                        TaskKind::Verification => "test",
                        TaskKind::Implementation | TaskKind::Fix => "implementation",
                        TaskKind::Mechanical => "general",
                    };
                    let mut launch = json!({
                            "schema_version":SCHEMA_VERSION, "run_id": run_id, "launch":true,
                            "provider":provider, "model":model, "worktree":worktree, "recovery_probe":recovery_probe,
                            "transport":{"clientRequestId":run_id,"role":role,
                                "isolation":if worktree {"worktree"} else {"shared"},
                                "target":{"driverKind":driver,"model":model,"options":{(option):effort}}},
                            "policy_revision":plan.policy_revision
                        });
                    if model == "gemini-pro-orchestrator-neon" {
                        launch["transport"]["target"]["options"] = json!({});
                    }
                    if let Some(check) = plan.oss_reuse_check {
                        launch["oss_reuse_check"] = check;
                    }
                    return Ok(json_response(200, &launch));
                }
                if matches!(plan.action, Action::Delegate) {
                    plan.hold("recovery_probe_in_flight");
                }
            }
            ticket.release().map_err(unavailable)?;
            return Ok(json_response(
                200,
                &json!({"schema_version":SCHEMA_VERSION,"launch":false,"plan":plan}),
            ));
        }
        Request::NotStarted { client_request_id, run_id } => {
            if !valid_key(&client_request_id) || crate::threads::validate_id(&run_id).is_err() {
                return Err(error(400, "invalid_request"));
            }
            let row = worker::not_started(dir, &client_request_id, &run_id)
                .map_err(unavailable)?
                .ok_or_else(|| error(409, "worker_receipt_conflict"))?;
            return Ok(receipt(&row));
        }
        Request::Started {
            client_request_id,
            binding,
        } => (client_request_id, binding, None),
        Request::Complete {
            client_request_id,
            binding,
            outcome,
        } => (client_request_id, binding, Some(outcome)),
    };
    if !valid_key(&id) || !worker::valid_worker_id(&binding.worker_id) {
        return Err(error(400, "invalid_request"));
    }
    let row = worker::report(dir, &id, binding, outcome)
        .map_err(unavailable)?
        .ok_or_else(|| error(409, "worker_receipt_conflict"))?;
    Ok(receipt(&row))
}
