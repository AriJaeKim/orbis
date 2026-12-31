// Included in `http::tests`, after `peer_verify_tests.rs`.

use crate::http::onboarding::policy::{Stage, Stored};
use crate::peer_identity::trust::PeerTrustStore;
use fw_contract::onboarding::OnboardingState;

const MODEL: &str = "gpt-6.1-terra";
const REPO: &str = "github.com/example/library";
const LOCAL: &str = "/v1/peers?scope=local";
const HANDOFF: &str = "/v1/peers?scope=handoff";
const PREFLIGHT: &str = "/v1/peers?scope=handoff_preflight";

/// A computer that is linked to a Main and has a checkout, but shares nothing yet.
struct NewComputer {
    mesh: PeerMesh,
    stub: Arc<crate::runner::StubAgentRunner>,
    repo: std::path::PathBuf,
}

fn git(dir: &std::path::Path, args: &[&str]) {
    crate::merge_train::test_repo::run_git(dir, args);
}

fn checkout(dir: &std::path::Path, origin: Option<&str>) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "dev"]);
    if let Some(origin) = origin {
        git(dir, &["remote", "add", "origin", origin]);
    }
}

fn write_json(path: &std::path::Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value.to_string()).unwrap();
}

/// Only the Codex catalog exists. T3 never wrote a record for it.
fn codex_catalog_at(root: &std::path::Path, models: &[&str]) {
    let models: Vec<_> = models.iter().map(|m| json!({"slug":m,"visibility":"list"})).collect();
    write_json(
        &root.join("test-model-home/codex/models_cache.json"),
        &json!({"fetched_at":"2026-12-07T11:00:00Z","models":models}),
    );
}

fn wanted() -> Value {
    json!({
        "schema_version": 1, "role": "receive_read_only",
        "runners": [{"provider":"codex","instance":"codex","models":[MODEL]}],
        "projects": [{"root":"library","repo":REPO,"preferred_id":"library-d2","name":"Library"}],
        "incoming": {"allow":true,"senders":[SENDER_ID],"providers":["codex"],"roots":["library"]}
    })
}

impl NewComputer {
    fn new() -> Self {
        let mut mesh = PeerMesh::new();
        let root = mesh.root.clone();
        let repo = root.join("work").join("library");
        checkout(&repo, Some("git@github.com:Example/Library.git"));
        codex_catalog_at(&root, &[MODEL, "gpt-6.2-sol"]);
        let subscription = json!({"schema_version":1,"enabled":true,"auth_mode":"subscription","protocol":"openai"});
        write_json(&root.join("skill/config.json"), &json!({"providers":{"codex":subscription}}));
        let mut roots = crate::workspace_routes::WorkspaceRoots::new();
        roots.insert("library", repo.clone());
        mesh.server.workspace_roots = Some(roots);
        mesh.server.design_docs = Some(DesignDocStore::new(&root));
        let mut live = delegate_guards::healthy();
        live.skill_dir = Some(root.join("skill"));
        mesh.server.live_services = Some(live);
        mesh.server.resource_telemetry = Some(Arc::new(
            crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(24.0, 8.0),
        ));
        let stub = Arc::new(crate::runner::StubAgentRunner::new());
        let mut computer = Self { mesh, stub, repo };
        computer.restart();
        computer
    }

    /// Drop everything held in memory and read the saved state again.
    fn restart(&mut self) {
        let root = &self.mesh.root;
        let balancer = crate::workload_balancer::WorkloadBalancer::new(root.clone());
        balancer.simulated_refused_link();
        self.mesh.server.workload_balancer = Some(Arc::new(balancer));
        self.mesh.server.toggles = Some(ToggleStore::new(root));
        let store = crate::threads::ThreadStore::open(root).unwrap();
        self.mesh.svc = Arc::new(SessionService::new(store, self.stub.clone()));
    }

    fn owner_get(&self, path: &str) -> (u16, Value) {
        balance_request(&self.mesh.server, &self.mesh.svc, &get(path, &self.mesh.owner))
    }

    fn plan(&self, desired: &Value) -> Value {
        let (status, plan) = self.mesh.owner_post("/v1/onboarding/plan", desired.clone());
        assert_eq!(status, 200, "{plan}");
        plan
    }

    fn apply(&self, desired: &Value, hash: &Value, key: &str) -> (u16, Value) {
        let body = json!({"desired":desired,"plan_hash":hash,"client_request_id":key});
        self.mesh.owner_post("/v1/onboarding/apply", body)
    }

    fn set_up(&self, desired: &Value, key: &str) -> Value {
        let plan = self.plan(desired);
        assert_eq!(plan["blockers"], json!([]), "{plan}");
        let (status, receipt) = self.apply(desired, &plan["plan_hash"], key);
        assert_eq!((status, &receipt["status"]), (200, &json!("applied")), "{receipt}");
        receipt
    }

    /// A signed request from the linked Main.
    fn peer(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        let envelope =
            self.mesh.envelope(method, path, body.as_bytes(), RECEIVER_ID, epoch_secs());
        let extra = self.mesh.headers(&envelope);
        let raw = if method == "GET" { get(path, &extra) } else { post(path, &extra, body.as_bytes()) };
        balance_request(&self.mesh.server, &self.mesh.svc, &raw)
    }

    fn peer_code(&self, method: &str, path: &str, body: &Value) -> (u16, String) {
        let body = if method == "GET" { String::new() } else { body.to_string() };
        let (status, reply) = self.peer(method, path, &body);
        (status, reply["error"]["code"].as_str().unwrap_or_default().to_owned())
    }

    fn handoff(&self, id: &str) -> Value {
        json!({"id":id,"parent_thread_id":"main-thread","provider":"codex","model":MODEL,
            "prompt":"Summarize the public interface.","task_kind":"research",
            "permission_mode":"read_only","target_node":"local","remote_project_id":"library-d2"})
    }

    /// What this computer offers the Main: its models and its project rows.
    fn offer(&self) -> (Value, Value) {
        let (status, report) = self.peer("GET", LOCAL, "");
        assert_eq!(status, 200, "{report}");
        (report["models"].clone(), report["projects"].clone())
    }

    fn assert_offers_nothing(&self) {
        assert_eq!(self.offer(), (json!({}), json!([])));
        assert_eq!(self.peer_code("POST", HANDOFF, &self.handoff("del_closed")).0, 403);
        assert!(self.stub.recorded_runs().is_empty());
    }

    fn blockers(&self, desired: &Value) -> Vec<String> {
        codes(&self.plan(desired)["blockers"])
    }
}

fn codes(notices: &Value) -> Vec<String> {
    notices.as_array().unwrap().iter().map(|n| n["code"].as_str().unwrap().to_owned()).collect()
}

fn shared_row() -> Value {
    json!([{"id":"library-d2","name":"Library","repoTag":REPO}])
}

#[test]
fn onboarding_takes_an_empty_computer_to_ready_without_starting_work() {
    let mut pc = NewComputer::new();
    pc.assert_offers_nothing();
    let (status, found) = pc.owner_get("/v1/onboarding/discover");
    assert_eq!((status, &found["state"], &found["schema_version"]), (200, &json!("unconfigured"), &json!(1)), "{found}");
    assert_eq!(found["roots"][0]["repo"], REPO);
    assert_eq!(found["providers"][0]["models"][0]["id"], MODEL);
    assert_eq!(found["providers"][0]["remote_eligible"], true, "{found}");
    assert_eq!(found["identities"][0]["node_id"], SENDER_ID);
    let local_path = pc.mesh.root.to_string_lossy().replace('\\', "\\\\");
    assert!(!found.to_string().contains(&local_path), "{found}");

    let desired = wanted();
    let plan = pc.plan(&desired);
    assert_eq!(plan["blockers"], json!([]), "{plan}");
    assert_eq!(plan["projects"][0]["action"], "create");
    assert!(codes(&plan["confirmations"]).contains(&"implicit_local_narrowed".to_owned()));
    assert_eq!(pc.plan(&desired)["plan_hash"], plan["plan_hash"]);
    assert!(!pc.mesh.root.join("projects.json").exists(), "a plan writes nothing");
    assert!(!pc.mesh.root.join("onboarding").exists(), "a plan writes nothing");

    let hash = &plan["plan_hash"];
    let (status, receipt) = pc.apply(&desired, hash, "first");
    assert_eq!((status, &receipt["status"]), (200, &json!("applied")), "{receipt}");
    assert_eq!(receipt["sender_verification_pending"], true);
    let (status, again) = pc.apply(&desired, hash, "first");
    assert_eq!(status, 200, "{again}");
    assert_eq!((&again["policy_revision"], &again["drift"]), (&receipt["policy_revision"], &json!([])));

    // The reviewed state is reached, so a new review has nothing to do.
    let settled = pc.plan(&desired);
    assert_eq!((&settled["unchanged"], &settled["changes"]), (&json!(true), &json!([])), "{settled}");
    let (_, same) = pc.apply(&desired, &settled["plan_hash"], "second");
    assert_eq!((&same["status"], &same["policy_revision"]), (&json!("unchanged"), &receipt["policy_revision"]));
    assert_eq!(pc.plan(&desired)["revision"], settled["revision"]);

    pc.restart();
    assert_eq!(pc.offer(), (json!({"codex":[MODEL]}), shared_row()));
    let (status, checked) = pc.peer("POST", PREFLIGHT, &pc.handoff("del_check").to_string());
    assert!(checked.get("stage").is_none());
    assert_eq!((status, &checked["eligible"], &checked["blockers"]), (200, &json!(true), &json!([])), "{checked}");
    assert_eq!(checked["launched"], false);
    assert!(pc.stub.recorded_runs().is_empty());
    assert!(pc.mesh.svc.get_delegate("del_check").is_err());
    let (_, report) = pc.peer("GET", LOCAL, "");
    assert_eq!(report["agents"], json!([]));

    // A real handoff is separate. Its run belongs to the session that sent it.
    let (status, launched) = pc.peer("POST", HANDOFF, &pc.handoff("del_real").to_string());
    assert_eq!(status, 201, "{launched}");
    assert_eq!(pc.stub.recorded_runs().len(), 1);
    let (_, report) = pc.peer("GET", LOCAL, "");
    assert_eq!(report["agents"][0]["id"], "del_real");
}

#[test]
fn onboarding_grant_refuses_everything_outside_it() {
    let pc = NewComputer::new();
    pc.set_up(&wanted(), "first");
    let refused = |field: &str, value: Value, code: &str| {
        let mut body = pc.handoff("del_forged");
        body[field] = value;
        assert_eq!(pc.peer_code("POST", HANDOFF, &body), (403, code.to_owned()), "{field}");
        let (status, checked) = pc.peer("POST", PREFLIGHT, &body.to_string());
        assert_eq!(checked["stage"], "admission");
        assert_eq!((status, &checked["eligible"], &checked["blockers"]), (200, &json!(false), &json!([code])), "{field}");
    };
    refused("remote_project_id", json!("other"), "peer_project_not_shared");
    refused("model", json!("gpt-6.2-sol"), "peer_model_not_allowed");
    refused("model", Value::Null, "peer_model_not_allowed");
    refused("provider", json!("claude"), "peer_task_not_permitted");
    refused("permission_mode", json!("supervised"), "peer_task_not_permitted");
    refused("worktree", json!("wt_local"), "peer_task_not_permitted");
    refused("target_node", json!("auto"), "peer_task_not_permitted");

    // A tag the owner adds later doesn't widen the reviewed grant.
    let balancer = pc.mesh.server.workload_balancer.as_ref().unwrap();
    balancer.merge_capabilities(&["provider:claude".to_owned()], &[]).unwrap();
    refused("provider", json!("claude"), "peer_provider_not_allowed");
    assert_eq!(pc.offer().0, json!({"codex":[MODEL]}));

    let mut portable = pc.handoff("del_portable");
    portable.as_object_mut().unwrap().remove("remote_project_id");
    for (scope, code) in [("delegate", "peer_portable_not_allowed"), ("schedule", "peer_schedules_not_allowed")] {
        let path = format!("/v1/peers?scope={scope}");
        assert_eq!(pc.peer_code("POST", &path, &portable), (403, code.to_owned()));
    }
    let lease = "/v1/peers?scope=lease_handoff";
    assert_eq!(pc.peer_code("POST", lease, &json!({})), (403, "peer_schedules_not_allowed".into()));
    let message = "/v1/peers?scope=thread_send";
    assert_eq!(pc.peer_code("POST", message, &json!({})), (403, "peer_task_not_permitted".into()));

    // An unsigned request doesn't show which linked computer sent it.
    let body = pc.handoff("del_unsigned").to_string();
    let raw = post(HANDOFF, &pc.mesh.peer, body.as_bytes());
    assert_eq!(pc.mesh.send(&raw), (403, "verified_link_required".into()));
    let (_, report) = balance_request(&pc.mesh.server, &pc.mesh.svc, &get(LOCAL, &pc.mesh.peer));
    assert_eq!((&report["models"], &report["projects"]), (&json!({}), &json!([])), "{report}");

    // Settings sync is a separate permission.
    assert_eq!(pc.peer("GET", PEER_SYNC, "").0, 200);
    assert!(pc.stub.recorded_runs().is_empty());
}

#[test]
fn onboarding_revoke_closes_admission_and_keeps_accepted_work() {
    let pc = NewComputer::new();
    pc.set_up(&wanted(), "first");
    let (status, _) = pc.peer("POST", HANDOFF, &pc.handoff("del_kept").to_string());
    assert_eq!(status, 201);
    // Revoking has to work even when the folder is gone.
    let mut desired = wanted();
    desired["role"] = json!("local_only");
    desired["incoming"] = json!({"allow":false});
    std::fs::rename(&pc.repo, pc.repo.with_extension("moved")).unwrap();
    let receipt = pc.set_up(&desired, "revoke");
    assert_eq!(receipt["sender_verification_pending"], false);

    assert_eq!(pc.offer(), (json!({}), json!([])));
    let next = pc.handoff("del_next");
    assert_eq!(pc.peer_code("POST", HANDOFF, &next), (403, "incoming_not_allowed".into()));
    pc.stub.finish_success("del_kept", "Answer").unwrap();
    let (status, result) = pc.peer("GET", "/v1/peers?scope=result&id=del_kept", "");
    assert_eq!((status, &result["summary"]), (200, &json!("Answer")), "{result}");
    let rows = projects::read_projects(&pc.mesh.root.join("projects.json")).unwrap();
    assert_eq!((rows.len(), &rows[0]["id"]), (1, &json!("library-d2")));
    // Onboarding takes back only what it added.
    let sharing = pc.mesh.server.toggles.as_ref().unwrap().load().unwrap().fleet_sharing;
    assert!(sharing.shared_project_ids.is_empty());
    let balancer = pc.mesh.server.workload_balancer.as_ref().unwrap();
    assert!(!balancer.local_capabilities().unwrap().contains(&"provider:codex".to_owned()));
}

#[test]
fn onboarding_peer_only_computer_still_syncs_settings() {
    let pc = NewComputer::new();
    pc.set_up(&json!({"schema_version":1,"role":"peer_only","runners":[],"projects":[],"incoming":{"allow":false}}), "peer");
    pc.assert_offers_nothing();
    assert_eq!(pc.peer("GET", PEER_SYNC, "").0, 200);
}

#[test]
fn onboarding_grant_ends_when_the_sender_or_checkout_changes() {
    let pc = NewComputer::new();
    pc.set_up(&wanted(), "first");
    let root = &pc.mesh.root;
    let refusal = |id: &str| pc.peer_code("POST", HANDOFF, &pc.handoff(id));

    // The same name with the same key, but pinned again since the review.
    PeerTrustStore::unpin_peer(root, SENDER_ID).unwrap();
    PeerTrustStore::pin_peer(root, SENDER_ID, None, pc.mesh.sender.public_key(), None, epoch_secs() + 10).unwrap();
    assert_eq!(refusal("del_relinked"), (403, "sender_identity_changed".into()));
    let plan = pc.plan(&wanted());
    assert!(codes(&plan["confirmations"]).contains(&"sender_relinked".to_owned()), "{plan}");
    pc.set_up(&wanted(), "relinked");
    assert_eq!(pc.offer().1, shared_row());

    git(&pc.repo, &["remote", "set-url", "origin", "https://github.com/fork/library"]);
    assert_eq!(pc.offer().1, json!([]));
    assert_eq!(refusal("del_forked"), (403, "peer_project_not_shared".into()));
    assert_eq!(pc.blockers(&wanted()), ["project_identity_mismatch"]);
    git(&pc.repo, &["remote", "set-url", "origin", "https://github.com/example/library"]);
    assert_eq!(pc.offer().1, shared_row());

    let patch = br#"{"fleet_sharing":{"services":false}}"#;
    let raw = json_request("PATCH", "/v1/toggles", &pc.mesh.owner, patch);
    assert_eq!(pc.mesh.send(&raw).0, 200);
    assert_eq!(refusal("del_blocked"), (403, "service_sharing_disabled".into()));
    assert!(pc.blockers(&wanted()).contains(&"service_sharing_disabled".to_owned()));
    assert!(pc.stub.recorded_runs().is_empty());
}

#[test]
fn onboarding_apply_stopped_at_any_step_stays_closed_and_resumes() {
    let steps = [
        (Stage::Projects, "projects"),
        (Stage::Capabilities, "capabilities"),
        (Stage::SharedProjects, "shared_projects"),
        (Stage::Revalidate, "revalidate"),
        (Stage::Activate, "activate"),
    ];
    for (stage, name) in steps {
        let mut pc = NewComputer::new();
        let desired = wanted();
        let hash = pc.plan(&desired)["plan_hash"].clone();
        crate::http::onboarding::FAIL_AT.set(Some(stage));
        let (status, failed) = pc.apply(&desired, &hash, "first");
        crate::http::onboarding::FAIL_AT.set(None);
        assert_eq!((status, &failed["stage"]), (503, &json!(name)), "{failed}");
        pc.restart();
        assert_eq!(pc.offer(), (json!({}), json!([])), "{name}");
        let refusal = pc.peer_code("POST", HANDOFF, &pc.handoff("del_early"));
        assert_eq!(refusal, (403, "onboarding_incomplete".into()), "{name}");
        assert_eq!(pc.owner_get("/v1/onboarding/discover").1["state"], "denied");

        // The key belongs to the reviewed request.
        let mut other = desired.clone();
        other["projects"][0]["name"] = json!("Other");
        assert_eq!(pc.apply(&other, &hash, "first").0, 409, "{name}");
        let (status, receipt) = pc.apply(&desired, &hash, "first");
        assert_eq!((status, &receipt["state"]), (200, &json!("active")), "{name} {receipt}");
        assert_eq!(pc.offer(), (json!({"codex":[MODEL]}), shared_row()), "{name}");
        let rows = projects::read_projects(&pc.mesh.root.join("projects.json")).unwrap();
        assert_eq!(rows.len(), 1, "{name}");
    }
}

#[test]
fn onboarding_resume_reports_pending_stage_when_model_disappears() {
    let pc = NewComputer::new();
    let desired = wanted();
    let hash = pc.plan(&desired)["plan_hash"].clone();
    crate::http::onboarding::FAIL_AT.set(Some(Stage::SharedProjects));
    let interrupted = pc.apply(&desired, &hash, "first");
    crate::http::onboarding::FAIL_AT.set(None);
    assert_eq!(interrupted.0, 503);

    codex_catalog_at(&pc.mesh.root, &["gpt-6.2-sol"]);
    let (status, failed) = pc.apply(&desired, &hash, "first");
    assert_eq!(status, 422, "{failed}");
    assert_eq!(failed["stage"], "shared_projects");
    assert_eq!(failed["blockers"][0]["code"], "model_not_advertised");
}

#[test]
fn onboarding_resume_keeps_a_concurrent_edit() {
    let pc = NewComputer::new();
    let desired = wanted();
    let hash = pc.plan(&desired)["plan_hash"].clone();
    crate::http::onboarding::FAIL_AT.set(Some(Stage::SharedProjects));
    assert_eq!(pc.apply(&desired, &hash, "first").0, 503);
    crate::http::onboarding::FAIL_AT.set(None);
    git(&pc.repo, &["remote", "set-url", "origin", "https://github.com/fork/library"]);
    let (status, refused) = pc.apply(&desired, &hash, "first");
    assert_eq!((status, &refused["error"]["code"]), (409, &json!("onboarding_changed_during_apply")), "{refused}");
    assert_eq!(pc.offer(), (json!({}), json!([])));

    // The owner reviews again, for the repository that is there now.
    let mut fork = desired;
    fork["projects"][0]["repo"] = json!("github.com/fork/library");
    assert_eq!(pc.blockers(&fork), ["project_tag_conflict"]);
    git(&pc.repo, &["remote", "set-url", "origin", "https://github.com/example/library.git"]);
    pc.set_up(&wanted(), "reviewed-again");
    assert_eq!(pc.offer().1, shared_row());
}

#[test]
fn onboarding_damaged_or_removed_policy_closes_admission() {
    let pc = NewComputer::new();
    pc.set_up(&wanted(), "first");
    let file = pc.mesh.root.join("onboarding/policy.json");
    let saved = std::fs::read_to_string(&file).unwrap();
    let foreign = saved.replacen(&format!("\"host\":{}", json!(crate::host::name())), "\"host\":\"elsewhere\"", 1);
    assert_ne!(foreign, saved);
    for damaged in ["{", "", foreign.as_str()] {
        std::fs::write(&file, damaged).unwrap();
        let refusal = pc.peer_code("POST", HANDOFF, &pc.handoff("del_damaged"));
        assert_eq!(refusal, (403, "onboarding_policy_unavailable".into()));
    }
    std::fs::remove_file(&file).unwrap();
    assert_eq!(pc.offer(), (json!({}), json!([])));
    let plan = pc.plan(&wanted());
    assert!(codes(&plan["confirmations"]).contains(&"policy_replaced".to_owned()), "{plan}");
    pc.set_up(&wanted(), "repair");
    assert_eq!(pc.offer().1, shared_row());
}

#[test]
fn onboarding_apply_needs_the_current_review() {
    let pc = NewComputer::new();
    let desired = wanted();
    let hash = pc.plan(&desired)["plan_hash"].clone();
    let refused = |hash: &Value, key: &str| {
        let (status, body) = pc.apply(&desired, hash, key);
        (status, body["error"]["code"].as_str().unwrap_or_default().to_owned())
    };
    assert_eq!(refused(&json!("0".repeat(64)), "a"), (409, "onboarding_plan_changed".into()));
    assert_eq!(refused(&json!("nope"), "a"), (400, "invalid_plan_hash".into()));
    assert_eq!(refused(&hash, "has space"), (400, "invalid_client_request_id".into()));
    // Another setting changed after the review.
    let balancer = pc.mesh.server.workload_balancer.as_ref().unwrap();
    balancer.merge_capabilities(&["gpu".to_owned()], &[]).unwrap();
    assert_eq!(refused(&hash, "a"), (409, "onboarding_plan_changed".into()));
    pc.assert_offers_nothing();
    assert!(!pc.mesh.root.join("onboarding").exists());

    let mut extra = desired.clone();
    extra["surprise"] = json!(1);
    assert_eq!(pc.mesh.owner_post("/v1/onboarding/plan", extra).0, 400);
    // Only the owner of this computer can use these routes.
    for (path, body) in [("plan", desired.clone()), ("apply", json!({})), ("verify", json!({}))] {
        let path = format!("/v1/onboarding/{path}");
        let (status, _) = pc.peer("POST", &path, &body.to_string());
        assert!(matches!(status, 401 | 403), "{path} {status}");
        let run = format!("{}X-FW-Run-Id: del_run\r\n", pc.mesh.owner);
        let raw = post(&path, &run, body.to_string().as_bytes());
        assert_eq!(pc.mesh.send(&raw).0, 403, "{path}");
        assert_eq!(pc.mesh.send(&get(&path, &pc.mesh.owner)).0, 405, "{path}");
    }
    assert!(matches!(pc.peer("GET", "/v1/onboarding/discover", "").0, 401 | 403));

    // A receipt says what changed since.
    pc.set_up(&desired, "first");
    let hash = pc.plan(&desired)["plan_hash"].clone();
    assert_eq!(refused(&hash, "first"), (409, "onboarding_key_conflict".into()));
}

#[test]
fn onboarding_receipt_reports_later_drift() {
    let pc = NewComputer::new();
    let desired = wanted();
    let hash = pc.plan(&desired)["plan_hash"].clone();
    assert_eq!(pc.apply(&desired, &hash, "first").0, 200);
    let settled = pc.plan(&desired)["plan_hash"].clone();
    assert_eq!(pc.apply(&desired, &settled, "second").1["status"], "unchanged");
    let (status, conflict) = pc.apply(&desired, &hash, "second");
    assert_eq!(status, 409);
    assert_eq!(conflict["error"]["code"], "onboarding_key_conflict");
    let raw = json_request("PATCH", "/v1/toggles", &pc.mesh.owner, br#"{"fleet_sharing":{"shared_project_ids":[]}}"#);
    assert_eq!(pc.mesh.send(&raw).0, 200);
    let (status, replay) = pc.apply(&desired, &settled, "second");
    assert_eq!(status, 200);
    assert_eq!(replay["status"], "unchanged");
    let (status, receipt) = pc.apply(&desired, &hash, "first");
    assert_eq!(replay["drift"], receipt["drift"]);
    assert_eq!((status, codes(&receipt["drift"])), (200, vec!["project_not_shared".to_owned()]), "{receipt}");
    // A replay reports the change and doesn't undo it.
    assert_eq!(pc.offer().1, json!([]));
}

#[test]
fn onboarding_plan_names_each_project_problem() {
    let mut pc = NewComputer::new();
    let origin = |url: &str| git(&pc.repo, &["remote", "set-url", "origin", url]);
    for url in ["https://github.com/fork/library", "ssh://git@github.com/example/other.git"] {
        origin(url);
        assert_eq!(pc.blockers(&wanted()), ["project_identity_mismatch"], "{url}");
    }
    origin("https://user:hunter2@github.com/example/library.git");
    let plan = pc.plan(&wanted());
    assert_eq!(codes(&plan["blockers"]), ["project_remote_untrusted"]);
    let (_, found) = pc.owner_get("/v1/onboarding/discover");
    assert!(!plan.to_string().contains("hunter2") && !found.to_string().contains("hunter2"));
    origin("ssh://git@github.com/Example/Library.git/");
    assert!(pc.blockers(&wanted()).is_empty());

    git(&pc.repo, &["remote", "remove", "origin"]);
    let plan = pc.plan(&wanted());
    assert_eq!(plan["blockers"], json!([]));
    assert!(codes(&plan["confirmations"]).contains(&"project_origin_missing".to_owned()));
    git(&pc.repo, &["remote", "add", "origin", "https://github.com/example/library"]);
    git(&pc.repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
    let second = pc.repo.with_file_name("library-second");
    git(&pc.repo, &["worktree", "add", "-q", second.to_str().unwrap()]);
    let confirmed = codes(&pc.plan(&wanted())["confirmations"]);
    assert!(confirmed.contains(&"project_multiple_checkouts".to_owned()), "{confirmed:?}");
    assert!(!confirmed.contains(&"project_linked_worktree".to_owned()), "{confirmed:?}");
    let roots = pc.mesh.server.workspace_roots.as_mut().unwrap();
    roots.insert("library", second);
    let confirmed = codes(&pc.plan(&wanted())["confirmations"]);
    assert!(confirmed.contains(&"project_linked_worktree".to_owned()), "{confirmed:?}");

    let roots = pc.mesh.server.workspace_roots.as_mut().unwrap();
    roots.insert("library", pc.repo.with_file_name("missing"));
    assert_eq!(pc.blockers(&wanted()), ["root_unavailable"]);
    let mut unknown = wanted();
    unknown["projects"][0]["root"] = json!("elsewhere");
    unknown["incoming"]["roots"] = json!(["elsewhere"]);
    assert_eq!(pc.blockers(&unknown), ["root_unavailable"]);
}

#[test]
fn onboarding_reuses_registered_projects_and_never_overwrites_them() {
    let pc = NewComputer::new();
    let file = pc.mesh.root.join("projects.json");
    let create = |body: Value| {
        let (status, row) = pc.mesh.owner_post("/v1/projects", body);
        assert_eq!(status, 201, "{row}");
    };
    create(json!({"id":"library-d2","name":"Taken","repoTag":""}));
    assert_eq!(pc.blockers(&wanted()), ["project_id_conflict"]);

    // The folder already has a project under another ID.
    create(json!({"id":"books","name":"Books","workspace":"library","repoTag":""}));
    let plan = pc.plan(&wanted());
    assert_eq!(plan["blockers"], json!([]), "{plan}");
    assert_eq!((&plan["projects"][0]["id"], &plan["projects"][0]["action"]), (&json!("books"), &json!("tag")));
    assert!(codes(&plan["confirmations"]).contains(&"project_id_differs".to_owned()));
    pc.set_up(&wanted(), "first");
    let rows = projects::read_projects(&file).unwrap();
    assert_eq!(rows.len(), 2);
    let books = rows.iter().find(|r| r["id"] == "books").unwrap();
    assert_eq!((&books["name"], &books["repoTag"]), (&json!("Books"), &json!(REPO)));

    // An archived project is never brought back.
    let mut archived = rows.clone();
    archived.iter_mut().find(|r| r["id"] == "books").unwrap()["archived"] = json!(true);
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    if saved.is_array() { saved = json!(archived) } else { saved["projects"] = json!(archived) }
    std::fs::write(&file, saved.to_string()).unwrap();
    assert_eq!(pc.offer().1, json!([]));
    assert_eq!(pc.blockers(&wanted()), ["project_archived"]);
}

#[test]
fn onboarding_discovery_reports_unknowns_and_never_invents_models() {
    let pc = NewComputer::new();
    let root = &pc.mesh.root;
    let provider = |name: &str| {
        let (_, found) = pc.owner_get("/v1/onboarding/discover");
        let list = found["providers"].as_array().unwrap().clone();
        list.into_iter().find(|p| p["provider"] == name).unwrap()
    };
    let reasons = |p: &Value| p["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_owned()).collect::<Vec<_>>();
    // T3 knows Claude and Antigravity under its own names. Neither has a catalog here.
    let claude = provider("claude");
    assert_eq!((&claude["catalog_id"], &claude["models"]), (&json!("claudeAgent"), &json!([])));
    assert_eq!(claude["authenticated"], Value::Null);
    let found = reasons(&claude);
    assert!(found.contains(&"catalog_missing".to_owned()) && found.contains(&"provider_auth_unknown".to_owned()));
    assert_eq!(provider("agy")["catalog_id"], "antigravity");
    let mut aliased = wanted();
    aliased["runners"][0] = json!({"provider":"antigravity","instance":"antigravity","models":["gemini-x"]});
    aliased["incoming"]["providers"] = json!(["gemini"]);
    let blocked = pc.blockers(&aliased);
    assert!(blocked.contains(&"catalog_missing".to_owned()), "{blocked:?}");
    let mut local = wanted();
    local["runners"].as_array_mut().unwrap().push(json!({"provider":"my-harness","instance":"my-harness","models":[]}));
    assert_eq!(pc.blockers(&local), ["runner_unavailable"]);

    codex_catalog_at(root, &["gpt-6.2-sol"]);
    assert_eq!(pc.blockers(&wanted()), ["model_not_advertised"]);
    std::fs::remove_file(root.join("test-model-home/codex/models_cache.json")).unwrap();
    let codex = provider("codex");
    assert_eq!((&codex["models"], &codex["remote_eligible"]), (&json!([]), &json!(false)));
    assert_eq!(pc.blockers(&wanted()), ["catalog_missing"]);
    codex_catalog_at(root, &[MODEL]);

    std::fs::remove_file(root.join("skill/config.json")).unwrap();
    assert_eq!(pc.blockers(&wanted()), ["provider_auth_unknown"]);
    let off = json!({"schema_version":1,"enabled":false,"auth_mode":"subscription","protocol":"openai"});
    write_json(&root.join("skill/config.json"), &json!({"providers":{"codex":off}}));
    assert_eq!(pc.blockers(&wanted()), ["provider_not_authenticated"]);
    assert!(pc.stub.recorded_runs().is_empty());
}

#[test]
fn onboarding_preflight_names_receiver_limits_and_holds_nothing() {
    let mut pc = NewComputer::new();
    pc.set_up(&wanted(), "first");
    let check = |pc: &NewComputer| {
        let (status, checked) = pc.peer("POST", PREFLIGHT, &pc.handoff("del_check").to_string());
        assert_eq!((status, &checked["launched"]), (200, &json!(false)), "{checked}");
        if checked["blockers"] == json!(["model_unavailable"]) {
            assert_eq!(checked["stage"], "placement");
        }
        checked["blockers"].clone()
    };
    let threads = |pc: &NewComputer| std::fs::read_dir(pc.mesh.root.join("threads")).map_or(0, Iterator::count);
    let before = threads(&pc);
    assert_eq!(check(&pc), json!([]));

    codex_catalog_at(&pc.mesh.root, &["gpt-6.2-sol"]);
    assert_eq!(check(&pc), json!(["model_unavailable"]));
    codex_catalog_at(&pc.mesh.root, &[MODEL]);
    let (status, _) = pc.mesh.owner_post("/v1/estop", json!({"reason":"maintenance"}));
    assert_eq!(status, 200);
    assert_ne!(check(&pc), json!([]));
    crate::estop::clear(&pc.mesh.root).unwrap();
    assert_eq!(check(&pc), json!([]));

    // A computer that can't measure its load doesn't promise capacity.
    pc.mesh.server.resource_telemetry = None;
    assert_eq!(check(&pc), json!(["delegation_saturated"]));
    assert_eq!(threads(&pc), before);
    assert!(pc.stub.recorded_runs().is_empty());
    assert!(!pc.mesh.root.join("idempotency-receipts.json").exists());
    assert_eq!(pc.peer_code("POST", PREFLIGHT, &json!({"surprise":1})).0, 400);
}

#[test]
fn onboarding_replayed_grant_cannot_undo_revocation() {
    let pc = NewComputer::new();
    let grant = wanted();
    let grant_hash = pc.plan(&grant)["plan_hash"].clone();
    let (status, granted) = pc.apply(&grant, &grant_hash, "grant-1");
    assert_eq!((status, &granted["status"]), (200, &json!("applied")), "{granted}");
    let grant_rev = granted["policy_revision"].as_u64().unwrap();
    assert_eq!(pc.peer("POST", HANDOFF, &pc.handoff("del_before_revoke").to_string()).0, 201);

    let mut revoke = wanted();
    revoke["role"] = json!("local_only");
    revoke["incoming"] = json!({"allow": false});
    let revoked = pc.set_up(&revoke, "revoke-1");
    let revoke_rev = revoked["policy_revision"].as_u64().unwrap();
    assert!(revoke_rev > grant_rev);
    assert_eq!(pc.offer(), (json!({}), json!([])));
    assert_eq!(
        pc.peer_code("POST", HANDOFF, &pc.handoff("del_after_revoke")),
        (403, "incoming_not_allowed".into())
    );

    // 1. Replay with the same idempotency key while still retained in receipts.
    let (status, replay) = pc.apply(&grant, &grant_hash, "grant-1");
    assert_eq!(status, 200, "{replay}");
    assert!(codes(&replay["drift"]).contains(&"policy_superseded".to_owned()), "{replay}");
    assert_eq!(pc.offer(), (json!({}), json!([])));
    assert_eq!(
        pc.peer_code("POST", HANDOFF, &pc.handoff("del_after_replay_1")),
        (403, "incoming_not_allowed".into())
    );

    // 2. Replay with a fresh idempotency key and the original grant plan hash.
    let (status, fresh) = pc.apply(&grant, &grant_hash, "grant-new-key");
    assert_eq!((status, &fresh["error"]["code"]), (409, &json!("onboarding_plan_changed")));
    assert_eq!(
        pc.peer_code("POST", HANDOFF, &pc.handoff("del_after_replay_2")),
        (403, "incoming_not_allowed".into())
    );

    // 3. Evict the grant receipt past MAX_RECEIPTS and replay the original key and plan hash.
    let settled = pc.plan(&revoke)["plan_hash"].clone();
    for idx in 0..super::onboarding::policy::MAX_RECEIPTS {
        let (status, row) = pc.apply(&revoke, &settled, &format!("evict-{idx}"));
        assert_eq!((status, &row["status"]), (200, &json!("unchanged")), "{idx}: {row}");
    }
    let (status, evicted) = pc.apply(&grant, &grant_hash, "grant-1");
    assert_eq!((status, &evicted["error"]["code"]), (409, &json!("onboarding_plan_changed")));
    assert_eq!(pc.offer(), (json!({}), json!([])));
    assert_eq!(
        pc.peer_code("POST", HANDOFF, &pc.handoff("del_after_evict_replay")),
        (403, "incoming_not_allowed".into())
    );
    let stored = Stored::load(&pc.mesh.root);
    assert_eq!(stored.policy().unwrap().revision, revoke_rev);
}

#[test]
fn onboarding_interrupted_grant_superseded_by_revoke_cannot_replay() {
    let pc = NewComputer::new();
    let grant = wanted();
    let grant_hash = pc.plan(&grant)["plan_hash"].clone();

    super::onboarding::FAIL_AT.set(Some(Stage::SharedProjects));
    let (status, failed) = pc.apply(&grant, &grant_hash, "grant-interrupted");
    super::onboarding::FAIL_AT.set(None);
    assert_eq!(status, 503, "{failed}");
    assert_eq!(Stored::load(&pc.mesh.root).state(), OnboardingState::Denied);

    let mut revoke = wanted();
    revoke["role"] = json!("local_only");
    revoke["incoming"] = json!({"allow": false});
    pc.set_up(&revoke, "revoke-after-crash");
    assert_eq!(Stored::load(&pc.mesh.root).state(), OnboardingState::Active);
    assert_eq!(pc.offer(), (json!({}), json!([])));

    let (status, replay) = pc.apply(&grant, &grant_hash, "grant-interrupted");
    assert_eq!((status, &replay["error"]["code"]), (409, &json!("onboarding_plan_changed")));
    assert_eq!(
        pc.peer_code("POST", HANDOFF, &pc.handoff("del_after_superseded")),
        (403, "incoming_not_allowed".into())
    );
}

#[test]
fn onboarding_replayed_grant_while_revoke_pending_stays_denied() {
    let pc = NewComputer::new();
    let grant = wanted();
    let grant_hash = pc.plan(&grant)["plan_hash"].clone();
    assert_eq!(pc.apply(&grant, &grant_hash, "grant-1").0, 200);

    let mut revoke = wanted();
    revoke["role"] = json!("local_only");
    revoke["incoming"] = json!({"allow": false});
    let revoke_hash = pc.plan(&revoke)["plan_hash"].clone();
    super::onboarding::FAIL_AT.set(Some(Stage::SharedProjects));
    let (status, failed) = pc.apply(&revoke, &revoke_hash, "revoke-pending");
    super::onboarding::FAIL_AT.set(None);
    assert_eq!(status, 503, "{failed}");
    assert_eq!(Stored::load(&pc.mesh.root).state(), OnboardingState::Denied);

    let (status, replay) = pc.apply(&grant, &grant_hash, "grant-1");
    assert_eq!((status, &replay["state"]), (200, &json!("denied")), "{replay}");
    assert!(codes(&replay["drift"]).contains(&"onboarding_incomplete".to_owned()), "{replay}");
    assert_eq!(
        pc.peer_code("POST", HANDOFF, &pc.handoff("del_while_revoke_pending")),
        (403, "onboarding_incomplete".into())
    );
}

#[test]
fn onboarding_replayed_grant_after_peer_unpin_cannot_reopen_access() {
    let pc = NewComputer::new();
    let grant = wanted();
    let grant_hash = pc.plan(&grant)["plan_hash"].clone();
    assert_eq!(pc.apply(&grant, &grant_hash, "grant-1").0, 200);

    PeerTrustStore::unpin_peer(&pc.mesh.root, SENDER_ID).unwrap();
    let (status, code) = pc.peer_code("POST", HANDOFF, &pc.handoff("del_after_unpin"));
    assert_eq!(status, 403);
    assert!(matches!(code.as_str(), "verified_link_required" | "sender_identity_changed"), "{code}");
    let (status, replay) = pc.apply(&grant, &grant_hash, "grant-1");
    assert_eq!(status, 200, "{replay}");
    assert!(codes(&replay["drift"]).contains(&"sender_identity_changed".to_owned()), "{replay}");
    let (status, fresh) = pc.apply(&grant, &grant_hash, "grant-after-unpin");
    assert_eq!((status, &fresh["error"]["code"]), (409, &json!("onboarding_plan_changed")));
    let (status, code) = pc.peer_code("POST", HANDOFF, &pc.handoff("del_after_unpin_replay"));
    assert_eq!(status, 403);
    assert!(matches!(code.as_str(), "verified_link_required" | "sender_identity_changed"), "{code}");
}
