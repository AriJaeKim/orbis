//! Only export this session’s workers and explicitly shared local projects.
//! Never forward a local session, or aggregate remote rows into the outbound report.
use super::*;
pub(super) mod backlog_claim;
mod thread_proxy;
#[path = "peer_reconciliation.rs"]
pub(crate) mod reconciliation;
use crate::live_routes::LiveServices;
use crate::model_catalog_routes::{LocalProbe, ModelCatalogProbe};
use crate::resource_telemetry::ResourceTelemetry;
use crate::workload_balancer::{
    PlacementScope, WorkloadBalancer,
    linked::{Agent, MAX_AGENTS, Report, SharedProject, WorkerResult, owned, remote_parent},
};

pub(super) fn remote_result(b: &WorkloadBalancer, id: &str) -> Response {
    let Some((node, remote)) = id.split_once(':') else {
        return error(400, "invalid_id");
    };
    if !crate::workload_balancer::linked::valid_host(node) || validate_id(remote).is_err() {
        return error(400, "invalid_id");
    }
    match b.remote_status(node, remote) {
        Ok(delegate) => json_response(
            200,
            &json!({"schema_version": SCHEMA_VERSION, "delegate":delegate}),
        ),
        Err(e) => e,
    }
}

fn result_id(query: &str) -> Option<&str> {
    query
        .strip_prefix("scope=result&id=")
        .filter(|id| validate_id(id).is_ok())
}

pub(super) fn local_transfer(head: &Head<'_>) -> bool {
    match (head.method, head.query) {
        ("GET", Some(q)) => matches!(q.split(['=', '&']).next(), Some("compact" | "summary" | "fields")),
        ("POST", Some("scope=thread_proxy" | "scope=t3_mirror" | "scope=t3_resume"
            | "scope=t3_auto" | "scope=t3_drain" | "scope=t3_forget")) => true,
        _ => false,
    }
}

pub(super) fn transfer(head: &Head<'_>, b: &WorkloadBalancer, live: Option<&LiveServices>) -> Response {
    if head.query == Some("scope=thread_proxy") {
        return thread_proxy::forward(head.body, b).unwrap_or_else(|e| e);
    }
    let Some(live) = live else { return error(503, "t3_unavailable"); };
    let body = match parse_json_body_with_limit(head.body, 2048) {
        Ok(a) => a,
        Err(e) => return e,
    };
    match crate::t3_handoff::action(live, b, head.query.unwrap_or_default(), body) {
        Ok(result) => json_response(200, &json!({"schema_version":SCHEMA_VERSION,"result":result})),
        Err(code) => transfer_error(code),
    }
}

fn transfer_error(code: &'static str) -> Response {
    let status = match code {
        "t3_runtime_restricted" => 403,
        crate::estop::BLOCKED => 503,
        _ => 409,
    };
    error(status, code)
}

#[test]
fn transfer_runtime_ceiling_is_forbidden() {
    assert_eq!(transfer_error(crate::estop::BLOCKED).status, 503);
    let response = transfer_error("t3_runtime_restricted");
    assert_eq!(response.status, 403);
    assert!(String::from_utf8_lossy(&response.body).contains("t3_runtime_restricted"));
    assert_eq!(transfer_error("t3_resume_fenced").status, 409);
}

pub(super) fn peer_scope(head: &Head<'_>) -> bool {
    match (head.method, head.query) {
        ("GET", Some("scope=local" | "scope=projects" | "scope=lease" | "scope=config_sync"))
        | ("POST", Some("scope=delegate" | "scope=schedule" | "scope=handoff" | "scope=lease_handoff" | "scope=t3_checkpoints" | "scope=config_sync"
            | "scope=backlog_claim" | "scope=thread_inspect" | "scope=thread_send" | "scope=reconcile")) => true,
        ("GET", Some(query)) => result_id(query).is_some() || crate::config_sync::ref_prefix(query).is_some(),
        _ => false,
    }
}

fn shared_projects(
    store: Option<&ToggleStore>,
    ids: &[String],
) -> Result<Vec<SharedProject>, Response> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let dir = store
        .ok_or_else(|| error(503, "projects_unavailable"))?
        .state_dir();
    let rows = projects::read_projects(&dir.join("projects.json"))?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            if row["archived"] == true || !ids.iter().any(|v| v == id) {
                return None;
            }
            let p = SharedProject {
                id: id.into(),
                name: row["name"].as_str()?.into(),
                repo_tag: row["repoTag"].as_str().unwrap_or_default().into(),
            };
            p.valid().then_some(p)
        })
        .collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "action", rename_all = "snake_case")]
enum Change {
    Estop { node_id: String, reason: Option<String> },
    YieldLease,
    Link {
        url: String,
        username: Option<String>,
        password: Option<String>,
        pairing_code: Option<String>,
    },
    Unlink {
        node_id: String,
    },
    /// Without `node_id`, change this computer's role.
    SetRole {
        node_id: Option<String>,
        role: fw_core::config_sync::PeerRole,
    },
    SyncConfig,
    Reconcile { node_id: String, project: String },
}

pub(super) fn change(body: &[u8], b: &WorkloadBalancer) -> Result<Response, Response> {
    let mut role_error = None;
    let revoked = match parse_json_body_with_limit(body, 8192)? {
        Change::Estop { node_id, reason } => {
            let endpoint = b.sync_links().ok_or_else(|| error(503, "peer_store_unavailable"))?
                .remove(&node_id).ok_or_else(|| error(404, "unknown_peer"))?;
            let store = ToggleStore::new(b.state_dir());
            let receipt = crate::tailnet_dispatch::estop(&store, &endpoint, reason)?;
            return Ok(json_response(200, &json!({
                "schema_version": SCHEMA_VERSION, "node_id": node_id, "receipt": receipt
            })));
        }
        Change::YieldLease => {
            let notified = b.yield_lease().ok_or_else(|| error(409, "lease_fenced"))?;
            return Ok(json_response(200, &json!({
                "schema_version": SCHEMA_VERSION, "draining": true, "notified": notified
            })));
        }
        Change::Link {
            url,
            username,
            password,
            pairing_code,
        } => {
            let credentials = match (username, password, pairing_code) {
                (Some(user), Some(password), None) =>
                    json!({"scope":"peer","username":user,"password":password}),
                (None, None, Some(code)) if code.len() == 32 && code.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    json!({"scope":"peer","pairing_code":code}),
                _ => return Err(error(400, "invalid_peer_credentials")),
            };
            b.connect(&url, &credentials)?;
            None
        }
        Change::Unlink { node_id } => {
            // Clear the role first. A damaged role file must not stop the owner from
            // revoking access, so that failure is reported with the result.
            role_error = b.forget_sync_peer(&node_id).err();
            Some(b.unlink(&node_id)?)
        }
        Change::SetRole { node_id, role } => {
            b.set_sync_role(node_id.as_deref(), role).map_err(sync_error)?;
            None
        }
        Change::Reconcile { node_id, project } => {
            return reconciliation::initiate(b, &node_id, &project);
        }
        Change::SyncConfig => {
            b.sync_config();
            None
        }
    };
    let mut peers = b.views();
    let mut config_sync = b.config_sync_view(&mut peers);
    if let Some(code) = role_error {
        config_sync["status"] = json!("stale");
        config_sync["error"] = json!(code);
    }
    Ok(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"peers":peers,"config_sync":config_sync,"revoked":revoked}),
    ))
}

fn sync_error(code: &'static str) -> Response {
    let status = match code {
        "unknown_peer" => 404,
        "peer_not_main" => 403,
        code if code.ends_with("unavailable") => 503,
        _ => 409,
    };
    error(status, code)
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
        && !input.capability_grant.is_some_and(|grant| {
            grant.edit || grant.delegate || grant.publish || grant.merge || grant.test
        })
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
    owner: &str,
    projects: Vec<SharedProject>,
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
        .list_peer_delegates(MAX_AGENTS, owner)
        .map_err(map_service_error)?
        .into_iter()
        .map(metadata)
        .filter(Agent::valid)
        .collect();
    Ok(json_response(
        200,
        &json!(Report {
            schema_version: SCHEMA_VERSION,
            capacity: snapshot.local,
            models,
            projects,
            results: true,
            agents
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
fn receive(
    head: &Head<'_>,
    owner: &str,
    project_ids: &[String],
    b: &WorkloadBalancer,
    svc: &SessionService,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    policy: Option<&AutoPolicyStore>,
    live: Option<&LiveServices>,
    telemetry: Option<&ResourceTelemetry>,
    now: DateTime<Utc>,
) -> Result<Response, Response> {
    let mut input: CreateDelegateBody = parse_json_body(head.body)?;
    let handoff = head.query == Some("scope=handoff");
    if handoff != input.remote_project_id.is_some() || head.fw_run_id.is_some() {
        return Err(error(403, "peer_task_not_permitted"));
    }
    if handoff
        && !shared_projects(toggles, project_ids)?
            .iter()
            .any(|p| Some(&p.id) == input.remote_project_id.as_ref())
    {
        return Err(error(403, "peer_project_not_shared"));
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
    let id = input
        .id
        .clone()
        .ok_or_else(|| error(400, "missing_delegate_id"))?;
    validate_id(&id).map_err(|_| error(400, "invalid_delegate_id"))?;
    validate_id(&input.parent_thread_id).map_err(|_| error(400, "invalid_parent_thread_id"))?;
    delegate_schema::refuse_peer(&input)?;
    peer_export::filter(&mut input)?;
    svc.check_estop().map_err(map_service_error)?;
    let claim = if let Some(key) = input.client_request_id.as_deref() {
        use sha2::{Digest, Sha256};
        let dir = svc.thread_store().lock().map_err(|_| error(503, "store_unavailable"))?
            .state_dir().to_owned();
        let scope = serde_json::to_string(&("peer", owner, head.query, &input.parent_thread_id))
            .map_err(|_| error(400, "bad_delegate"))?;
        let payload = serde_json::to_vec(&input).map_err(|_| error(400, "bad_delegate"))?;
        let hash = hex::encode(Sha256::digest(payload));
        match crate::idempotency_receipts::Claim::begin(&dir, &scope, key, &hash) {
            Ok(claim) => Some(claim),
            Err(reply) if reply.status < 300 => return Ok(reply),
            Err(reply) => return Err(reply),
        }
    } else {
        None
    };
    // A pre-existing delegate cannot have been launched by this claim.
    let existed = claim.is_some() && svc.get_delegate(&id).is_ok();
    let result = (|| {
        let project_id = input.remote_project_id.take();
        let original = input.parent_thread_id;
        input.parent_thread_id = remote_parent(owner, &id, &original);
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
                        project_id: project_id.clone(),
                    },
                    now,
                )
                .map_err(map_service_error)?;
            }
            Ok(t) if t.project_id == project_id && t.title == title && !t.archived => {}
            _ => return Err(error(409, "peer_parent_conflict")),
        }
        // Do not ground untrusted tasks with this machine's personal or project
        // memories. A mandatory local rule cannot be dropped or shown to the peer.
        if svc
            .packet(
                &input.parent_thread_id,
                None,
                None,
                &mut input.prompt,
                Some(0),
            )
            .map_err(map_service_error)?
        {
            return Err(error(409, "peer_requires_local_policy"));
        }
        let balance = BalanceContext {
            prepared_project: Some(project_id.as_deref()),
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
    })();
    if let Some(claim) = claim {
        match &result {
            Ok(response) => {
                // Only the already projected public Agent is stored.
                let receipt = serde_json::from_slice(&response.body)
                    .map_err(|_| error(503, "idempotency_receipts_unavailable"))?;
                claim.complete(response.status, &receipt)?;
            }
            // Preserve the fence for a possibly new, ambiguous launch.
            Err(reply) if reply.status != 502
                && (existed || matches!(svc.get_delegate(&id), Err(ServiceError::NotFound(_)))) => claim.release()?,
            Err(_) => {}
        }
    }
    result
}

/// Return the same linked names used for the sharing decision so callers can
/// bind a signature to that snapshot even during a concurrent relink.
pub(super) fn allowed_inbound_links(
    token: Option<&BearerToken>,
    balancer: &WorkloadBalancer,
    live: Option<&LiveServices>,
    sharing: &crate::toggles::FleetSharingConfig,
    schedule: bool,
) -> Option<Vec<String>> {
    let auth::Browser::Peer(_, Some(source)) = &token?.browser else {
        return None;
    };
    let ip = source.to_canonical();
    let address = ip.to_string();
    let nodes = live.and_then(|l| l.fleet_peers.as_ref())
        .map(|backend| backend.list_peers()).unwrap_or_default();
    let names = balancer.linked_names_at(&address);
    machine_allowed(sharing, ip, &nodes, &names, schedule).then_some(names)
}

fn machine_allowed(
    sharing: &crate::toggles::FleetSharingConfig,
    ip: std::net::IpAddr,
    nodes: &[crate::live_routes::FleetPeer],
    links: &[String],
    schedule: bool,
) -> bool {
    use crate::toggles::FleetCapability::{Services, Schedules};
    let allows = |keys: &[&str]| sharing.effective(keys, Services) && (!schedule || sharing.effective(keys, Schedules));
    let address = ip.to_string();
    let mut matches = nodes.iter().filter(|node| {
        node.tailscale_ips.iter().chain(node.ip.iter())
            .any(|addr| addr.parse::<std::net::IpAddr>() == Ok(ip))
    });
    if let Some(node) = matches.next() {
        if node.is_self || matches.next().is_some() {
            return false;
        }
        return allows(&[
            node.dns_name.as_deref().unwrap_or_default(),
            node.dns.as_deref().unwrap_or_default(),
            &node.hostname, &node.host, &address,
        ]);
    }
    // Never inherit a global allow for an unidentified remote source.
    if ip.is_loopback() {
        return allows(&[&address, "localhost"]);
    }
    matches!(links, [name] if allows(&[name, &address]))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    head: &Head<'_>,
    token: Option<&BearerToken>,
    balancer: Option<&WorkloadBalancer>,
    sessions: Option<&SessionService>,
    telemetry: Option<&ResourceTelemetry>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    policy: Option<&AutoPolicyStore>,
    live: Option<&LiveServices>,
    verified: Option<&crate::peer_identity::VerifiedPeerRequest>,
    now: DateTime<Utc>,
) -> Response {
    let Some(b) = balancer else {
        return error(503, "balance_unavailable");
    };
    // The dashboard polls this. Answer from memory, before any settings read.
    if head.method == "GET" && (head.query.is_none() || local_transfer(head)) {
        let snapshot = || live.and_then(|l| crate::t3_handoff::view(l, b.linked()));
        let t3 = crate::t3_handoff::ViewCache::selected(head.query, snapshot);
        let mut peers = b.views();
        let config_sync = b.config_sync_view(&mut peers);
        let peer_identity = toggles
            .and_then(|store| crate::peer_identity::keys::HostKeyStore::load_public_view_cached(store.state_dir()));
        return json_response(200, &json!({"schema_version":SCHEMA_VERSION,"peers":peers,"config_sync":config_sync,
            "peer_identity":peer_identity, "t3":match t3 { Ok(view) => view, Err(response) => return response }}));
    }
    let sharing = crate::toggles::FleetSharingConfig::from_store(toggles);
    if local_transfer(head) {
        if token.is_none_or(|t| matches!(t.browser, auth::Browser::Peer(..))) {
            return error(403, "local_session_required");
        }
        return transfer(head,b,live);
    }
    if head.method == "POST" && matches!(head.query, Some("scope=thread_inspect" | "scope=thread_send")) {
        let Some(names) = allowed_inbound_links(token, b, live, &sharing, false)
            else { return error(403, "service_sharing_disabled") };
        let [name] = names.as_slice() else { return error(403, "unlinked_peer") };
        if let Err(response) = peer_verify::check_sender(toggles, verified, name, head) {
            return response;
        }
        let Some(svc) = sessions else { return error(503, "sessions_unavailable") };
        return thread_proxy::receive(head, svc, live).unwrap_or_else(|e| e);
    }
    if head.query.is_some() && allowed_inbound_links(token, b, live, &sharing,
        matches!(head.query, Some("scope=schedule" | "scope=lease" | "scope=lease_handoff"))).is_none() {
        return error(403, "service_sharing_disabled");
    }
    let handle = || -> Result<Response, Response> {
        let owner = || auth::peer_id(head).ok_or_else(|| error(403, "peer_session_required"));
        let peer_names = || -> Result<Vec<String>, Response> {
            owner()?;
            let Some(auth::Browser::Peer(_, Some(source))) = token.map(|t| &t.browser) else {
                return Err(error(403, "peer_session_required"));
            };
            Ok(b.linked_names_at(&source.to_canonical().to_string()))
        };
        let linked_peer = |missing: &'static str| -> Result<String, Response> {
            let names = peer_names()?;
            let [name] = names.as_slice() else {
                return Err(error(403, missing));
            };
            peer_verify::check_sender(toggles, verified, name, head)?;
            Ok(name.clone())
        };
        // Allowed unlinked tailnet peers (admitted via Tailscale discovery in
        // `inbound_allowed`) have no local link entry and skip linked-name binding;
        // whenever any linked peer name resolves at the source IP, require a single
        // unique match and bind the verified signer to it.
        let bind_linked_if_present = || -> Result<(), Response> {
            let names = peer_names()?;
            match names.as_slice() {
                [] => Ok(()),
                [name] => peer_verify::check_sender(toggles, verified, name, head),
                _ => peer_verify::check_link_uniqueness(
                    toggles,
                    head,
                    "unlinked_peer",
                    format!("source address matches {} linked peers", names.len()),
                ),
            }
        };
        let service = || sessions.ok_or_else(|| error(503, "sessions_unavailable"));
        match (head.method, head.query) {
            ("GET", Some(query)) if query == "scope=config_sync" || crate::config_sync::ref_prefix(query).is_some() => {
                let names = peer_names()?;
                match names.as_slice() {
                    [name] => peer_verify::check_sender(toggles, verified, name, head)?,
                    [] => peer_verify::check_link_uniqueness(
                        toggles,
                        head,
                        "unlinked_peer",
                        "source address has no linked peer".into(),
                    )?,
                    _ => peer_verify::check_link_uniqueness(
                        toggles,
                        head,
                        "unlinked_peer",
                        format!("source address matches {} linked peers", names.len()),
                    )?,
                }
                let mut response = b.serve_config_http(head).map_err(sync_error)?;
                // The outer pipeline seals only the original exact query. Keep
                // its reply signature domain for explicit delta requests too.
                if query != "scope=config_sync" {
                    let target = Head {
                        query: Some("scope=config_sync"),
                        accept: head.accept.clone(),
                        accept_encoding: head.accept_encoding.clone(),
                        ..*head
                    };
                    peer_verify::seal_reply(toggles, verified, &target, &mut response);
                }
                Ok(response)
            }
            ("POST", Some("scope=config_sync")) => {
                let name = linked_peer("unlinked_peer")?;
                let snapshot = parse_json_body_with_limit(head.body, crate::config_sync::MAX_BYTES)?;
                Ok(json_response(200, &json!(b.receive_config(&name, snapshot).map_err(sync_error)?)))
            }
            // Direct in-process callers. Socket requests use the bounded worker.
            ("POST", None) => change(head.body, b),
            ("GET", Some("scope=lease")) | ("POST", Some("scope=lease_handoff")) => {
                let name = linked_peer("unlinked_peer")?;
                let lease = (head.method == "POST").then(||
                    parse_json_body_with_limit(head.body, crate::failover_leases::MAX_BYTES)).transpose()?;
                let view = b.peer_lease(&name, lease, now.timestamp()).ok_or_else(|| error(409, "lease_fenced"))?;
                Ok(json_response(200, &json!(view)))
            }
            ("POST", Some("scope=t3_checkpoints")) => {
                let sender = linked_peer("unknown_peer")?;
                let record = parse_json_body_with_limit(head.body,16*1024)?;
                crate::t3_handoff::receive(live.ok_or_else(||error(503,"t3_unavailable"))?,b,&sender,record)
                    .map_err(|code|error(409,code))?;
                Ok(json_response(200,&json!({"schema_version":SCHEMA_VERSION,"accepted":true})))
            }
            ("POST", Some("scope=reconcile")) => {
                let name = linked_peer("unlinked_peer")?;
                if verified.is_none_or(|v| !v.sender_peer_id.eq_ignore_ascii_case(&name)) {
                    return Err(error(403, "verified_link_required"));
                }
                let store = toggles.ok_or_else(|| error(503, "backlog_unavailable"))?;
                reconciliation::receive(store, &name, head.body)
            }
            // Direct in-process callers. Socket requests use the bounded worker.
            ("POST", Some(backlog_claim::QUERY)) => {
                Ok(backlog_claim::receive(head, token, b, toggles, live, verified))
            }
            ("GET", Some("scope=projects")) => {
                bind_linked_if_present()?;
                if sharing.shared_project_ids.is_empty() {
                    return Err(error(403, "peer_projects_disabled"));
                }
                let projects = shared_projects(toggles, &sharing.shared_project_ids)?;
                Ok(json_response(
                    200,
                    &json!({"schema_version":SCHEMA_VERSION,"projects":projects}),
                ))
            }
            ("GET", Some(q)) if result_id(q).is_some() => {
                let owner = owner()?;
                bind_linked_if_present()?;
                let missing = || error(404, "unknown_delegate");
                let run = service()?
                    .get_delegate(result_id(q).unwrap())
                    .map_err(|_| missing())?;
                if !owned(owner, &run) {
                    return Err(missing());
                }
                let agent = metadata(run.clone());
                if !agent.valid() {
                    return Err(missing());
                }
                let svc = service()?;
                let logs = svc
                    .delegate_logs_enabled
                    .then(|| {
                        svc.delegate_log_page(
                            &run.id,
                            None,
                            crate::runner::DelegateLogTail::MAX_BYTES,
                        )
                        .ok()?
                        .into_tail()
                    })
                    .flatten();
                Ok(json_response(
                    200,
                    &json!(WorkerResult::new(agent, &run, logs)),
                ))
            }
            ("GET", Some("scope=local")) => {
                let peer = owner()?;
                bind_linked_if_present()?;
                report(
                    peer,
                    shared_projects(toggles, &sharing.shared_project_ids)?,
                    snap,
                    b,
                    sessions.ok_or_else(|| error(503, "sessions_unavailable"))?,
                    telemetry,
                )
            }
            ("POST", Some("scope=delegate" | "scope=schedule" | "scope=handoff")) => {
                let peer = owner()?;
                bind_linked_if_present()?;
                receive(
                    head,
                    peer,
                    &sharing.shared_project_ids,
                    b,
                    sessions.ok_or_else(|| error(503, "sessions_unavailable"))?,
                    snap,
                    toggles,
                    policy,
                    live,
                    telemetry,
                    now,
                )
            }
            _ => Err(error(400, "invalid_peer_request")),
        }
    };
    handle().unwrap_or_else(|e| e)
}

#[test]
fn inbound_peers_require_known_machine_and_apply_service_overrides() {
    let ip = "100.64.1.2".parse().unwrap();
    let node: crate::live_routes::FleetPeer = serde_json::from_value(json!({
        "host":"worker", "hostname":"worker", "dns_name":"worker.example.ts.net",
        "os":"linux", "online":true, "tailscale_ips":["100.64.1.2"], "is_self":false
    })).unwrap();
    let nodes = [node];
    let mut sharing = crate::toggles::FleetSharingConfig::default();
    assert!(!machine_allowed(&sharing, ip, &[], &[], false));
    assert!(machine_allowed(&sharing, ip, &nodes, &[], false));
    sharing.schedules = false;
    assert!(!machine_allowed(&sharing, ip, &nodes, &[], true));
    sharing.peers.entry("worker.example.ts.net".into()).or_default().schedules = Some(true);
    assert!(machine_allowed(&sharing, ip, &nodes, &[], true));
    sharing.peers.entry("worker.example.ts.net".into()).or_default().services = Some(false);
    assert!(!machine_allowed(&sharing, ip, &nodes, &[], false));
    assert!(!machine_allowed(&sharing, ip, &[], &["worker.example.ts.net".into()], false));
    sharing.services = false;
    sharing.peers.clear();
    assert!(!machine_allowed(&sharing, ip, &nodes, &[], false));
    sharing.peers.entry("worker".into()).or_default().services = Some(true);
    assert!(machine_allowed(&sharing, ip, &nodes, &[], false));
}

#[test]
fn peer_identity_get_peers_view_is_public_only_and_handles_absent_and_present() {
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).expect("random suffix");
    let dir = std::env::temp_dir().join(format!("orbis-http-peers-id-{}", hex::encode(suffix)));
    std::fs::create_dir_all(&dir).expect("create temp dir");

    // Absent key returns None cleanly (serialized as null) without creating a key file.
    let absent = crate::peer_identity::keys::HostKeyStore::load_public_view_cached(&dir);
    assert!(absent.is_none());
    assert!(!dir.join("peer_identity").join("host_key.json").exists());

    // After creating a host key, the cached public view updates immediately and never leaks seeds.
    let created = crate::peer_identity::keys::HostKeyStore::load_or_create(&dir, "host-a", 1_760_000_000)
        .expect("create host key");
    let present = crate::peer_identity::keys::HostKeyStore::load_public_view_cached(&dir)
        .expect("cached view present");
    assert_eq!(present.peer_id, "host-a");
    assert_eq!(present.active_key_id, created.key_id());
    let payload = json!({"schema_version": SCHEMA_VERSION, "peer_identity": present}).to_string();
    assert!(payload.contains(&present.public_key_hex));
    assert!(!payload.contains("seed"));
    assert!(!payload.contains("private"));

    let _ = std::fs::remove_dir_all(&dir);
}
