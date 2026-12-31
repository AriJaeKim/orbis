//! The onboarding routes: owner requests from this computer only.
//!
//! `verify` checks a handoff on both computers. It sends one dry-run request and starts,
//! claims and stores nothing on either side.
use super::*;
use crate::{
    http::onboarding::{self, Context, OnboardingRoute, desired, policy, repo},
    workload_balancer::{PeerEndpoint, WorkloadBalancer, linked::SharedProject},
    workspace_routes::WorkspaceRoots,
};
use fw_contract::onboarding::{
    HandoffPreflight, ONBOARDING_SCHEMA_VERSION, OnboardingState, OnboardingVerifyRequest,
    OnboardingVerifyResponse,
};
use peers::preflight::{code, safe_code};

/// The peer never runs this. It only has to pass the export filter.
const PROMPT: &str = "Check that this handoff would be accepted.";

/// These routes change what other computers may do, so a delegated run can't call them.
fn owner(head: &Head<'_>) -> Result<(), Response> {
    if head.fw_run_id.is_some() {
        return Err(error(403, "local_session_required"));
    }
    if head.query.is_some() {
        return Err(error(400, "invalid_query"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    route: OnboardingRoute,
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    rw: Option<&RwOptions>,
    sessions: Option<&SessionService>,
    toggles: Option<&ToggleStore>,
    docs: Option<&DesignDocStore>,
    roots: Option<&WorkspaceRoots>,
    balancer: Option<&WorkloadBalancer>,
    live: Option<&crate::live_routes::LiveServices>,
    custom_providers: Option<&CustomProviderStore>,
    rag_policy: Option<&RagPolicyStore>,
    now: DateTime<Utc>,
) -> Response {
    if let Err(refusal) = owner(head) {
        return refusal;
    }
    let (Some(toggles), Some(balancer), Some(sessions)) = (toggles, balancer, sessions) else {
        return error(503, "onboarding_unavailable");
    };
    // Every store onboarding writes has to be the one the peer routes read.
    let dir = toggles.state_dir();
    if docs.and_then(|d| d.root().parent()) != Some(dir) || balancer.state_dir() != dir {
        return error(503, "projects_unavailable");
    }
    let policy_dir = rag_policy.map(RagPolicyStore::state_dir);
    let changed = std::cell::Cell::new(false);
    let register = |id: Option<&str>, body: &Value| {
        let bytes = body.to_string();
        let head = Head {
            method: if id.is_some() { "PATCH" } else { "POST" },
            query: None,
            body: bytes.as_bytes(),
            accept: None,
            accept_encoding: None,
            ..*head
        };
        let resource = id.map_or(Resource::Projects, Resource::Project);
        let response =
            projects::respond(resource, &head, docs, Some(sessions), roots, policy_dir, now, live);
        changed.set(changed.get() || (200..300).contains(&response.status));
        response
    };
    let response = onboarding::respond(route, head.body, &Context {
        dir,
        toggles,
        balancer,
        sessions,
        roots,
        policy_dir,
        skill_dir: rw
            .map(|r| r.skill_dir.as_path())
            .or_else(|| live.and_then(|s| s.skill_dir.as_deref())),
        custom_providers,
        status: snap.status,
        providers: snap.providers,
        now,
        register: &register,
    });
    if changed.get() {
        crate::rag_indexer::projects_changed(live, rag_policy);
    }
    response
}

/// The project on the peer for this repository. Labels never decide it.
fn resolve<'a>(rows: &'a [SharedProject], repo: &str) -> Result<&'a str, &'static str> {
    let mut matches =
        rows.iter().filter(|p| repo::canonical(&p.repo_tag).as_deref() == Some(repo));
    match (matches.next(), matches.next()) {
        (Some(project), None) => Ok(&project.id),
        (None, _) => Err("project_not_shared"),
        _ => Err("ambiguous_project"),
    }
}

/// Refuse a handoff whose two projects name different repositories. Projects without a
/// `github.com/owner/repo` tag keep relying on the ID the owner chose.
pub(super) fn check_identity(
    svc: &SessionService,
    project: Option<&str>,
    rows: Option<Vec<SharedProject>>,
    remote: Option<&str>,
) -> Result<(), Response> {
    let rows = rows.unwrap_or_default();
    let Some(theirs) = rows
        .iter()
        .find(|p| Some(p.id.as_str()) == remote)
        .and_then(|p| repo::canonical(&p.repo_tag))
    else {
        return Ok(());
    };
    let ours = svc
        .thread_store()
        .lock()
        .map_err(|_| error(503, "threads_unavailable"))?
        .project_row(project)
        .map_err(|code| error(503, code))?
        .and_then(|row| repo::canonical(row["repoTag"].as_str()?));
    match ours {
        Some(ours) if ours != theirs => Err(error(409, "project_identity_mismatch")),
        Some(_) => resolve(&rows, &theirs).map(drop).map_err(|code| error(409, code)),
        None => Ok(()),
    }
}

/// A handoff that passed every check on this computer.
pub(super) struct Ready {
    endpoint: PeerEndpoint,
    export: peer_export::Export,
    answer: OnboardingVerifyResponse,
}

fn refuse(mut answer: OnboardingVerifyResponse, stage: &str, blocker: String) -> Response {
    answer.stage = Some(stage.into());
    answer.blockers = vec![blocker];
    json_response(200, &json!(answer))
}

/// Run every check that needs no connection. `Err` is the finished answer.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(
    head: &Head<'_>,
    svc: Option<&SessionService>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    auto_policy: Option<&AutoPolicyStore>,
    balancer: Option<&WorkloadBalancer>,
    live: Option<&crate::live_routes::LiveServices>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    now: DateTime<Utc>,
) -> Result<Box<Ready>, Response> {
    owner(head)?;
    let bad = |code| error(400, code);
    let request: OnboardingVerifyRequest = parse_json_body(head.body)?;
    if !request.dry_run {
        return Err(bad("dry_run_required"));
    }
    let target = request.target_node.trim_end_matches('.').to_ascii_lowercase();
    if !crate::workload_balancer::linked::valid_host(&target) {
        return Err(bad("invalid_target_node"));
    }
    let repo = repo::canonical(&request.repo).ok_or_else(|| bad("invalid_repo"))?;
    validate_id(&request.parent_thread_id).map_err(|_| bad("invalid_parent_thread_id"))?;
    let provider = desired::remote_provider(&request.provider)
        .ok_or_else(|| bad("explicit_provider_required"))?;
    if request.model == "auto"
        || crate::provider_ingest::validate_model_id(&request.model).is_err()
    {
        return Err(bad("explicit_model_required"));
    }
    let task_kind = serde_json::from_value::<crate::dispatch_eval::TaskKind>(json!(request.task_kind))
        .ok()
        .filter(|kind| !kind.requires_worktree(false))
        .ok_or_else(|| bad("unsupported_task_kind"))?;
    if request.permission_mode != "read_only" {
        return Err(bad("read_only_required"));
    }
    let (Some(svc), Some(b)) = (svc, balancer) else {
        return Err(error(503, "onboarding_unavailable"));
    };
    let mut answer = OnboardingVerifyResponse {
        schema_version: ONBOARDING_SCHEMA_VERSION,
        eligible: false,
        target_node: target.clone(),
        remote_project_id: None,
        provider: provider.into(),
        model: request.model.clone(),
        receiver_checked: false,
        launched: false,
        stage: None,
        blockers: Vec::new(),
        checked_at: now.timestamp(),
        version: env!("CARGO_PKG_VERSION").into(),
    };
    if !policy::may_send(b.state_dir()) {
        let code = match policy::Stored::load(b.state_dir()).state() {
            OnboardingState::Corrupt => "onboarding_policy_unavailable",
            OnboardingState::Denied => "onboarding_incomplete",
            _ => "role_send_disabled",
        };
        return Err(refuse(answer, "role", code.into()));
    }
    let view = b.readiness();
    let blocker = match view.peers.iter().find(|p| p.node_id == target) {
        None => Some("unknown_peer"),
        Some(p) if p.status == "login_required" => Some("peer_login_required"),
        Some(p) if p.status != "online" => Some("peer_offline"),
        Some(p) if !p.results => Some("peer_results_unavailable"),
        Some(p) => match p.agents.iter().find(|a| a.provider == provider) {
            None => Some("peer_provider_unavailable"),
            Some(a) if !a.models.contains(&request.model) => Some("peer_model_unavailable"),
            Some(_) => None,
        },
    };
    if let Some(code) = blocker {
        return Err(refuse(answer, "peer", code.into()));
    }
    let rows = b.peer_projects(&target).unwrap_or_default();
    let remote = match resolve(&rows, &repo) {
        Ok(id) => id.to_owned(),
        Err(code) => return Err(refuse(answer, "project", code.into())),
    };
    answer.remote_project_id = Some(remote.clone());
    if let Err(err) = svc.check_estop() {
        return Err(refuse(answer, "placement", code(&map_service_error(err))));
    }
    let parent = match svc.get_thread(&request.parent_thread_id) {
        Ok(thread) if !thread.archived => thread,
        Ok(_) => return Err(refuse(answer, "parent", "thread_archived".into())),
        Err(ServiceError::NotFound(_)) => {
            return Err(refuse(answer, "parent", "unknown_parent_thread".into()));
        }
        Err(err) => return Err(refuse(answer, "parent", code(&map_service_error(err)))),
    };
    let id = crate::threads::generate_id("del").map_err(|_| error(503, "random_unavailable"))?;
    let input: CreateDelegateBody = serde_json::from_value(json!({
        "id": id, "parent_thread_id": parent.id, "provider": provider, "model": request.model,
        "prompt": PROMPT, "task_kind": task_kind, "permission_mode": "read_only",
        "target_node": target, "remote_project_id": remote,
    }))
    .map_err(|_| error(400, "bad_delegate"))?;
    let balance = BalanceContext {
        balancer,
        live,
        telemetry,
        authenticated: true,
        ..Default::default()
    };
    // The same placement a real handoff takes, stopped before its claim and its send.
    let placed =
        place_admitted_delegate(input, svc, snap, toggles, auto_policy, balance, now, &mut None);
    let (endpoint, input) = match placed {
        Ok(DelegatePlacement::Remote { endpoint, input, .. }) if endpoint.name == target => {
            (endpoint, *input)
        }
        Ok(_) => return Err(refuse(answer, "placement", "peer_handoff_not_permitted".into())),
        Err(refusal) => return Err(refuse(answer, "placement", code(&refusal))),
    };
    match peer_export::Export::checked(input) {
        Ok(export) => Ok(Box::new(Ready { endpoint, export, answer })),
        Err(refusal) => Err(refuse(answer, "placement", code(&refusal))),
    }
}

impl Ready {
    /// Ask the other computer. Nothing falls back to a real handoff.
    pub(super) fn ask(self, store: &ToggleStore) -> Response {
        let Self { endpoint, export, mut answer } = self;
        let reply = crate::tailnet_dispatch::handoff_preflight(store, &endpoint, &export);
        answer.checked_at = Utc::now().timestamp();
        conclude(answer, reply)
    }
}

/// Turn the receiver's reply into the answer.
fn conclude(mut answer: OnboardingVerifyResponse, reply: Option<(u16, Vec<u8>)>) -> Response {
    let blocker = match reply {
        None => "peer_unreachable".to_owned(),
        Some((200, bytes)) => match serde_json::from_slice::<HandoffPreflight>(&bytes) {
            Ok(checked) if checked.schema_version == ONBOARDING_SCHEMA_VERSION && !checked.launched => {
                answer.receiver_checked = true;
                if checked.eligible && checked.blockers.is_empty() {
                    answer.eligible = true;
                    return json_response(200, &json!(answer));
                }
                let first = checked.blockers.iter().find_map(|c| safe_code(c));
                first.unwrap_or("preflight_failed").to_owned()
            }
            _ => "preflight_unsupported".into(),
        },
        // Versions before this check answer an unknown scope with one of these.
        Some((400 | 401 | 404 | 405, _)) => "preflight_unsupported".into(),
        Some((status, bytes)) => code(&Response { status, body: bytes, ..error(status, "") }),
    };
    refuse(answer, "receiver", blocker)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, tag: &str) -> SharedProject {
        SharedProject { id: id.into(), name: "Library".into(), repo_tag: tag.into() }
    }

    #[test]
    fn a_repository_must_match_exactly_one_shared_project() {
        let rows = [
            row("a", "github.com/example/library"),
            row("b", "library"),
            row("c", "github.com/fork/library"),
        ];
        assert_eq!(resolve(&rows, "github.com/example/library"), Ok("a"));
        assert_eq!(resolve(&rows, "github.com/example/other"), Err("project_not_shared"));
        let twice = [rows[0].clone(), row("d", "github.com/example/library")];
        assert_eq!(resolve(&twice, "github.com/example/library"), Err("ambiguous_project"));
    }

    #[test]
    fn onboarding_verify_accepts_only_a_complete_receiver_answer() {
        let answer = || OnboardingVerifyResponse {
            schema_version: ONBOARDING_SCHEMA_VERSION,
            eligible: false,
            target_node: "receiver.example.org".into(),
            remote_project_id: Some("library".into()),
            provider: "codex".into(),
            model: "gpt-6.1-terra".into(),
            receiver_checked: false,
            launched: false,
            stage: None,
            blockers: Vec::new(),
            checked_at: 0,
            version: "0".into(),
        };
        let read = |reply| -> Value { serde_json::from_slice(&conclude(answer(), reply).body).unwrap() };
        let checked = |eligible: bool, launched: bool, blockers: Value| {
            let body = json!({"schema_version":ONBOARDING_SCHEMA_VERSION,"eligible":eligible,
                "launched":launched,"blockers":blockers});
            Some((200, body.to_string().into_bytes()))
        };
        assert_eq!(read(checked(true, false, json!([])))["eligible"], true);
        let denied = Some((403, br#"{"error":{"code":"service_sharing_disabled"}}"#.to_vec()));
        for (reply, blocker, reached) in [
            (None, "peer_unreachable", false),
            (Some((401, b"{}".to_vec())), "preflight_unsupported", false),
            (Some((404, b"{}".to_vec())), "preflight_unsupported", false),
            (Some((200, b"{}".to_vec())), "preflight_unsupported", false),
            (checked(true, true, json!([])), "preflight_unsupported", false),
            (denied, "service_sharing_disabled", false),
            (checked(false, false, json!([])), "preflight_failed", true),
            (checked(true, false, json!(["delegation_saturated"])), "delegation_saturated", true),
            (checked(false, false, json!(["C:/Users/example"])), "preflight_failed", true),
        ] {
            let answer = read(reply);
            assert_eq!(answer["eligible"], false, "{blocker}");
            assert_eq!((&answer["stage"], &answer["blockers"]), (&json!("receiver"), &json!([blocker])));
            assert_eq!(answer["receiver_checked"], reached, "{blocker}");
        }
    }
}
