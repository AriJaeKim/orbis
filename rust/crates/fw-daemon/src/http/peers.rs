//! The peer wire surface exposes local capacity and bounded worker metadata only.
//! Never forward a local session, or aggregate remote rows into the outbound report.
use super::*;
use crate::live_routes::LiveServices;
use crate::model_catalog_routes::{LocalProbe, ModelCatalogProbe};
use crate::resource_telemetry::ResourceTelemetry;
use crate::workload_balancer::{
    PlacementScope, WorkloadBalancer,
    linked::{Agent, MAX_AGENTS, Report, remote_parent},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "action", rename_all = "snake_case")]
enum Change {
    Link {
        url: String,
        username: String,
        password: String,
    },
    Unlink {
        node_id: String,
    },
}

pub(super) fn change(body: &[u8], b: &WorkloadBalancer) -> Result<Response, Response> {
    let revoked = match parse_json_body_with_limit(body, 8192)? {
        Change::Link {
            url,
            username,
            password,
        } => {
            b.connect(&url, &username, &password)?;
            None
        }
        Change::Unlink { node_id } => Some(b.unlink(&node_id)?),
    };
    Ok(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"peers":b.views(),"revoked":revoked}),
    ))
}

pub(super) fn provider_key(provider: &str) -> &str {
    crate::runner::AgentProvider::parse(provider)
        .map(crate::runner::AgentProvider::as_str)
        .unwrap_or(provider)
}

pub(super) fn portable_request(input: &CreateDelegateBody) -> bool {
    matches!(
        input.permission_mode,
        Some(crate::runner::PermissionMode::ReadOnly)
    ) && !input
        .task_packet
        .as_ref()
        .is_some_and(|p| p.requires_worktree())
        && !input.capability_grant.is_some_and(|grant| grant.edit)
}

fn metadata(run: crate::threads::DelegateRun) -> Agent {
    Agent {
        id: run.id,
        parent_thread_id: run.parent_thread_id,
        provider: run.provider,
        model: run.model,
        state: run.state,
        updated_at: run.updated_at,
    }
}

fn report(
    snap: &Snapshot<'_>,
    b: &WorkloadBalancer,
    svc: &SessionService,
    telemetry: Option<&ResourceTelemetry>,
) -> Result<Response, Response> {
    let mut snapshot = b.snapshot(None, Some(svc), telemetry, PlacementScope::Local, &[])?;
    snapshot.local.capabilities.retain(|c| {
        c.strip_prefix("provider:").is_none_or(|provider| {
            crate::web_host_routes::schedule_runner::admission::available(
                snap.status,
                snap.providers,
                provider,
                false,
            ) && svc.check_delegate_transport(provider).is_ok()
        })
    });
    let mut models = std::collections::BTreeMap::new();
    let probe = LocalProbe::from_env();
    for capability in &snapshot.local.capabilities {
        let Some(provider) = capability.strip_prefix("provider:") else {
            continue;
        };
        let catalog_id = match provider {
            "claude" => "claudeAgent",
            "gemini" | "agy" => "antigravity",
            other => other,
        };
        if !crate::model_catalog_routes::PROVIDERS.contains(&catalog_id) {
            continue;
        }
        if let Some(discovery) = probe.as_ref().and_then(|p| p.discover(catalog_id, false)) {
            models.insert(
                provider.to_owned(),
                discovery
                    .models
                    .into_iter()
                    .map(|m| m.id)
                    .filter(|id| !crate::model_catalog_routes::is_denied_model(id))
                    .take(MAX_AGENTS)
                    .collect(),
            );
        }
    }
    let agents = svc
        .list_delegates(MAX_AGENTS)
        .map_err(map_service_error)?
        .into_iter()
        .filter(|run| run.parent_thread_id.starts_with("peer_"))
        .map(metadata)
        .collect();
    Ok(json_response(
        200,
        &json!(Report {
            schema_version: SCHEMA_VERSION,
            capacity: snapshot.local,
            models,
            agents
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
fn receive(
    body: &[u8],
    b: &WorkloadBalancer,
    svc: &SessionService,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    policy: Option<&AutoPolicyStore>,
    live: Option<&LiveServices>,
    telemetry: Option<&ResourceTelemetry>,
    now: DateTime<Utc>,
) -> Result<Response, Response> {
    let mut input: CreateDelegateBody = parse_json_body(body)?;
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
    let id = input
        .id
        .clone()
        .ok_or_else(|| error(400, "missing_delegate_id"))?;
    validate_id(&id).map_err(|_| error(400, "invalid_delegate_id"))?;
    validate_id(&input.parent_thread_id).map_err(|_| error(400, "invalid_parent_thread_id"))?;
    let original = input.parent_thread_id;
    input.parent_thread_id = remote_parent(&original);
    input.capability_grant = Some(fw_contract::delegation_contract::CapabilityGrant::NONE);
    let title = "Peer workers";
    match svc.get_thread(&input.parent_thread_id) {
        Err(ServiceError::NotFound(_)) => {
            svc.create_thread(
                NewThread {
                    id: Some(input.parent_thread_id.clone()),
                    title: title.into(),
                    provider: input.provider.clone(),
                    model: input
                        .model
                        .clone()
                        .ok_or_else(|| error(400, "missing_model"))?,
                    project_id: None,
                },
                now,
            )
            .map_err(map_service_error)?;
        }
        Ok(t) if t.project_id.is_none() && t.title == title => {}
        _ => return Err(error(409, "peer_parent_conflict")),
    }
    let balance = BalanceContext {
        balancer: Some(b),
        live,
        telemetry,
        authenticated: true,
        ..Default::default()
    };
    let bytes = serde_json::to_vec(&input).map_err(|_| error(400, "bad_delegate"))?;
    let DelegatePlacement::Local(response) =
        place_delegate(&bytes, svc, snap, toggles, policy, balance, now)?
    else {
        return Err(error(403, "peer_relay_denied"));
    };
    if !(200..300).contains(&response.status) {
        return Err(response);
    }
    let mut agent = metadata(svc.get_delegate(&id).map_err(map_service_error)?);
    if agent.parent_thread_id != input.parent_thread_id {
        return Err(error(409, "peer_parent_conflict"));
    }
    agent.parent_thread_id = original;
    Ok(json_response(
        201,
        &json!({"schema_version":SCHEMA_VERSION,"delegate":agent}),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    head: &Head<'_>,
    balancer: Option<&WorkloadBalancer>,
    sessions: Option<&SessionService>,
    telemetry: Option<&ResourceTelemetry>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    policy: Option<&AutoPolicyStore>,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
) -> Response {
    let Some(b) = balancer else {
        return error(503, "balance_unavailable");
    };
    if head.query.is_some() && !crate::toggles::FleetSharingConfig::from_store(toggles).services {
        return error(403, "service_sharing_disabled");
    }
    let handle = || -> Result<Response, Response> {
        match (head.method, head.query) {
            ("GET", None) => Ok(json_response(
                200,
                &json!({"schema_version":SCHEMA_VERSION,"peers":b.views()}),
            )),
            // Direct in-process callers. Socket requests use the bounded worker.
            ("POST", None) => change(head.body, b),
            ("GET", Some("scope=local")) => report(
                snap,
                b,
                sessions.ok_or_else(|| error(503, "sessions_unavailable"))?,
                telemetry,
            ),
            ("POST", Some("scope=delegate")) => receive(
                head.body,
                b,
                sessions.ok_or_else(|| error(503, "sessions_unavailable"))?,
                snap,
                toggles,
                policy,
                live,
                telemetry,
                now,
            ),
            _ => Err(error(400, "invalid_peer_request")),
        }
    };
    handle().unwrap_or_else(|e| e)
}
