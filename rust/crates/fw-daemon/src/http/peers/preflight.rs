//! The checks a peer task passes before this computer does anything for it.
//!
//! `scope=handoff` runs them before it creates a thread, claim or worker.
//! `scope=handoff_preflight` runs the same checks, plus placement, and stops there.
use super::*;
use fw_contract::onboarding::{HandoffPreflight, ONBOARDING_SCHEMA_VERSION};

pub(in crate::http) const QUERY: &str = "scope=handoff_preflight";

/// The projects this caller may use. Under an onboarding policy the tag is the reviewed
/// repository, and a checkout that changed after review is left out.
pub(super) fn shared_projects(
    dir: &std::path::Path,
    ids: &[String],
    access: &Access,
    roots: Option<&WorkspaceRoots>,
) -> Result<Vec<SharedProject>, Response> {
    if ids.is_empty() || access.denied().is_some() {
        return Ok(Vec::new());
    }
    let rows = projects::read_projects(&dir.join("projects.json"))?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            if row["archived"] == true || !ids.iter().any(|v| v == id) {
                return None;
            }
            let repo = access.project(&row, roots).ok()?;
            let p = SharedProject {
                id: id.into(),
                name: row["name"].as_str()?.into(),
                repo_tag: repo
                    .unwrap_or_else(|| row["repoTag"].as_str().unwrap_or_default().into()),
            };
            p.valid().then_some(p)
        })
        .collect())
}

/// One peer task and the local services that decide whether it may run here.
pub(super) struct PeerTask<'a> {
    pub(super) head: &'a Head<'a>,
    pub(super) project_ids: &'a [String],
    pub(super) b: &'a WorkloadBalancer,
    pub(super) svc: &'a SessionService,
    pub(super) snap: &'a Snapshot<'a>,
    pub(super) toggles: Option<&'a ToggleStore>,
    pub(super) policy: Option<&'a AutoPolicyStore>,
    pub(super) live: Option<&'a LiveServices>,
    pub(super) telemetry: Option<&'a ResourceTelemetry>,
    pub(super) access: Access,
    pub(super) roots: Option<&'a WorkspaceRoots>,
    pub(super) now: DateTime<Utc>,
}

/// Check one peer task without creating, reserving or starting anything.
pub(super) fn admit(task: &PeerTask<'_>) -> Result<CreateDelegateBody, Response> {
    let &PeerTask { head, project_ids, b, svc, snap, ref access, roots, .. } = task;
    let mut input: CreateDelegateBody = parse_json_body(head.body)?;
    let handoff = matches!(head.query, Some("scope=handoff" | QUERY));
    if handoff != input.remote_project_id.is_some() || head.fw_run_id.is_some() {
        return Err(error(403, "peer_task_not_permitted"));
    }
    if let Some(code) = access.denied() {
        return Err(error(403, code));
    }
    if handoff {
        if !shared_projects(b.state_dir(), project_ids, access, roots)?
            .iter()
            .any(|p| Some(&p.id) == input.remote_project_id.as_ref())
        {
            return Err(error(403, "peer_project_not_shared"));
        }
    } else {
        access.job(head.query == Some("scope=schedule")).map_err(|code| error(403, code))?;
    }
    input.provider = provider_key(&input.provider).into();
    // Never attach peer work to an arbitrary existing local project or worktree.
    if input.target_node.as_deref() != Some("local")
        || input.worktree.is_some()
        || input.repo_path.is_some()
        || input.base_branch.is_some()
        || !matches!(input.isolation.as_deref(), None | Some("none"))
        || input.parent_run_id.is_some()
        || input.batch_group_id.is_some()
        || !portable_request(&input)
        || input.task_kind.is_none_or(|k| k.requires_worktree(false))
        || !matches!(input.provider.as_str(), "codex" | "claude" | "agy")
        || !crate::web_host_routes::schedule_runner::admission::available(
            snap.status,
            snap.providers,
            &input.provider,
            false,
        )
        || !b
            .local_capabilities()?
            .contains(&format!("provider:{}", input.provider))
    {
        return Err(error(403, "peer_task_not_permitted"));
    }
    if !access.provider(&input.provider) {
        return Err(error(403, "peer_provider_not_allowed"));
    }
    // An omitted model would let this computer pick one the owner never reviewed.
    if !matches!(access, Access::Legacy)
        && !input.model.as_deref().is_some_and(|m| access.model(&input.provider, m))
    {
        return Err(error(403, "peer_model_not_allowed"));
    }
    let id = input.id.as_deref().ok_or_else(|| error(400, "missing_delegate_id"))?;
    validate_id(id).map_err(|_| error(400, "invalid_delegate_id"))?;
    validate_id(&input.parent_thread_id).map_err(|_| error(400, "invalid_parent_thread_id"))?;
    delegate_schema::refuse_peer(&input)?;
    peer_export::filter(&mut input)?;
    svc.check_estop().map_err(map_service_error)?;
    Ok(input)
}

/// Answer whether a handoff would be accepted right now. It holds nothing for later.
pub(super) fn respond(task: &PeerTask<'_>) -> Result<Response, Response> {
    let _: CreateDelegateBody = parse_json_body(task.head.body)?;
    let checked = admit(task)
        .map_err(|r| ("admission", r))
        .and_then(|input| placeable(&input, task).map_err(|r| ("placement", r)));
    let (stage, blockers) = match checked {
        Ok(_) => (None, Vec::new()),
        Err((stage, refusal)) => (Some(stage.to_owned()), vec![code(&refusal)]),
    };
    Ok(json_response(
        200,
        &json!(HandoffPreflight {
            schema_version: ONBOARDING_SCHEMA_VERSION,
            eligible: blockers.is_empty(),
            launched: false,
            stage,
            blockers,
        }),
    ))
}

/// The placement checks `receive` reaches only after it has created its parent thread.
fn placeable(input: &CreateDelegateBody, task: &PeerTask<'_>) -> Result<(), Response> {
    use crate::{
        threads::project_assignment::{assignment, permits},
        web_host_routes::schedule_runner::admission,
        workload_balancer::{BalanceDecision, DemandInput, PlacementDemand},
    };
    let &PeerTask { b, svc, snap, toggles, policy, live, telemetry, now, .. } = task;
    let provider = input.provider.as_str();
    let model = input.model.as_deref().ok_or_else(|| error(400, "missing_model"))?;
    crate::managed::check(provider).map_err(|(status, code)| error(status, code))?;
    svc.check_delegate_transport(provider).map_err(map_service_error)?;
    let catalog = crate::http::onboarding::facts::probe(Some(b.state_dir()))
        .and_then(|p| p.discover(crate::http::onboarding::desired::catalog_id(provider), false))
        .ok_or_else(|| error(503, "catalog_missing"))?;
    if crate::model_catalog_routes::is_denied_model(model)
        || !catalog.models.iter().any(|m| m.id == model && !m.sundowned)
    {
        return Err(error(409, "model_unavailable"));
    }
    let project = svc
        .thread_store()
        .lock()
        .map_err(|_| error(503, "threads_unavailable"))?
        .project_row(input.remote_project_id.as_deref())
        .map_err(|code| error(503, code))?
        .ok_or_else(|| error(403, "peer_project_not_shared"))?;
    let assigned = assignment(&project).map_err(|code| error(503, code))?;
    if !permits(&assigned, provider) {
        return Err(error(403, "project_provider_not_assigned"));
    }
    if !assigned.is_empty() && !admission::project_available(snap, provider, false, now) {
        return Err(error(503, "project_provider_unavailable"));
    }
    // A local rule can neither be dropped nor shown to the peer.
    if crate::project_rules::mandatory(&project).is_ok_and(|rules| !rules.is_empty())
        || !crate::project_rules::section(&project).is_empty()
    {
        return Err(error(409, "peer_requires_local_policy"));
    }
    if input.id.as_deref().is_some_and(|id| svc.get_delegate(id).is_ok()) {
        return Err(error(409, "delegate_id_already_exists"));
    }
    drop(
        delegate_guards::admit_delegate_launch(
            toggles, svc, live, telemetry, snap.status, snap.providers, provider, provider, true,
            false, now,
        )
        .map_err(delegate_guards::LaunchGateDenial::into_response)?,
    );
    let task_kind = input
        .task_kind
        .unwrap_or(crate::dispatch_eval::TaskKind::Implementation);
    let paths = input.touched_paths.as_deref().unwrap_or_default();
    let category = policy
        .and_then(|s| s.load().ok())
        .unwrap_or_default()
        .classify_prompt(&input.prompt, paths)
        .suggested_category;
    let demand = PlacementDemand::classify(DemandInput {
        read_only: input.permission_mode == Some(crate::runner::PermissionMode::ReadOnly),
        uses_worktree: input.worktree.is_some()
            || input.isolation.as_deref().is_some_and(|mode| mode != "none"),
        task_kind,
        category: &category,
        prompt: &input.prompt,
        prompt_context: input.prompt_context.as_deref(),
        task_packet: input.task_packet.as_ref(),
    });
    let placement = b.snapshot_for(
        live,
        Some(svc),
        telemetry,
        PlacementScope::Local,
        &input.required_capabilities,
        demand,
    )?;
    match placement.decision {
        BalanceDecision::Selected { .. } => Ok(()),
        BalanceDecision::Saturated { .. } => Err(error(503, "delegation_saturated")),
    }
}

/// A refusal's stable code. Never forward free text to another computer.
pub(in crate::http) fn code(refusal: &Response) -> String {
    let body: Value = serde_json::from_slice(&refusal.body).unwrap_or_default();
    safe_code(body["error"]["code"].as_str().or(body["error"].as_str()).unwrap_or_default())
        .unwrap_or("preflight_failed")
        .into()
}

pub(in crate::http) fn safe_code(code: &str) -> Option<&str> {
    let ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    (!code.is_empty() && code.len() <= 64 && code.bytes().all(ok)).then_some(code)
}
