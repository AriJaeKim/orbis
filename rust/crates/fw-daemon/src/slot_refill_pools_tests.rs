use super::*;
use crate::{
    auto_policy::AutoPolicyStore,
    backlog::{Entry, Ledger},
    runner::StubAgentRunner,
    threads::ThreadStore,
};
use fw_contract::slot_refill::{ProjectPoolStatus, ProjectPoolsResponse};

const PEER: &str = "linked.example.org";

struct Fixture {
    dir: std::path::PathBuf,
    svc: SessionService,
    runner: Arc<StubAgentRunner>,
    rt: SlotRefillRuntime,
    status: std::sync::Arc<Value>,
}

impl Fixture {
    /// Scaling is off, so `max` is the exact worker ceiling.
    fn new(max: u32, pools: Value) -> Self {
        let root = crate::storage::tests::temp_root("project-pools");
        let dir = root.join("daemon");
        fs::create_dir_all(&dir).unwrap();
        fs::write(root.join("config.json"), r#"{"slot_refill":{"dynamic_scaling_enabled":false}}"#).unwrap();
        let runner = Arc::new(StubAgentRunner::new());
        let svc = SessionService::new(ThreadStore::open(&dir).unwrap(), runner.clone());
        let mut rt = SlotRefillRuntime::new(AutoPolicyStore::new(&dir));
        rt.sample_cpu = || Some(20.0);
        let status = json!({"provider_pacing_modes":{"codex":"normal"}, "meters":{"codex":{
            "as_of":chrono::Utc::now().to_rfc3339(), "ok":true, "stale":false,
            "five_hour":{"pct":20.0}, "weekly":{"pct":35.0}
        }}});
        save(&dir, max, pools);
        Self { dir, svc, runner, rt, status: status.into() }
    }

    fn queue(&self, repo: &str, count: usize) {
        for i in 0..count {
            let path = self.dir.parent().unwrap().join(format!("{repo}-{i}"));
            assert!(std::process::Command::new("git").args(["init", "-q"]).arg(&path).status().unwrap().success());
            self.add(repo, i, &path);
        }
    }

    fn add(&self, repo: &str, i: usize, path: &Path) {
        Ledger::open(&self.dir)
            .unwrap()
            .upsert(&Entry {
                repo: repo.into(),
                worktree: Some(path.to_string_lossy().into_owned()),
                title: format!("[read-only] Review documentation {i}"),
                branch: Some(format!("{repo}-{i}")),
                ..Default::default()
            })
            .unwrap();
    }

    fn tick(&mut self, ram: f64) -> Value {
        self.tick_with(|| Some(ram))
    }

    fn tick_with(&mut self, ram: impl FnMut() -> Option<f64>) -> Value {
        super::super::tick(&mut self.rt, &self.status, Some(epoch_now()), || Some(0), Some(&self.svc), ram).unwrap();
        let bytes = fs::read(self.dir.join(OUTPUT_FILE)).unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()["summary"].clone()
    }

    /// Tick until `total` workers have started. Each tick limits its git checks, so a slow host
    /// needs several. One more tick then shows that the budgets start nothing else.
    fn fill(&mut self, total: usize) {
        for _ in 0..20 {
            self.tick(40.0);
            self.rt.resting = Default::default();
            if self.started() >= total {
                break;
            }
        }
        self.tick(40.0);
        assert_eq!(self.started(), total);
    }

    /// Running automatic workers of one repository.
    fn running(&self, repo: &str) -> usize {
        repo_loads(&self.dir).unwrap().get(repo).map_or(0, |load| load.active)
    }

    fn started(&self) -> usize {
        self.runner.recorded_runs().len()
    }

    fn pools(&self, ram: Option<f64>, balancer: Option<&WorkloadBalancer>) -> ProjectPoolsResponse {
        let telemetry = ram.map(|ram| ResourceTelemetry::with_host_sample_for_test(ram, 20.0));
        let toggles = ToggleStore::new(&self.dir);
        let response = respond(None, &self.snap(), &self.services(&toggles, balancer, telemetry.as_ref()));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(response.status, 200, "{body}");
        // The strict contract type rejects missing, extra and unknown values.
        let parsed: ProjectPoolsResponse = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(json!(parsed), body);
        parsed
    }

    fn snap(&self) -> Snapshot<'_> {
        Snapshot { status: &self.status, providers: &Value::Null }
    }

    fn services<'a>(
        &'a self,
        toggles: &'a ToggleStore,
        balancer: Option<&'a WorkloadBalancer>,
        telemetry: Option<&'a ResourceTelemetry>,
    ) -> Services<'a> {
        Services { toggles: Some(toggles), sessions: Some(&self.svc), web: None, live: None, balancer, telemetry }
    }
}

fn save(dir: &Path, max: u32, pools: Value) {
    save_with(dir, max, pools, json!([]));
}

fn save_with(dir: &Path, max: u32, pools: Value, guards: Value) {
    let patch = json!({"engine_settings":{
        "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
        "phone_https_bridge":false, "parallel_streams":null,
        "slot_refill":{"enabled":true, "min_active_streams":1, "max_active_streams":max,
            "max_ram_pct":85, "project_pools":pools, "host_guards":guards},
        "limits":{"max_concurrent_agents":null, "max_open_prs":null, "max_backlog_items":null}
    }});
    ToggleStore::new(dir).apply_patch(&serde_json::from_value(patch).unwrap(), 123).unwrap();
}

fn project<'a>(seen: &'a ProjectPoolsResponse, id: &str) -> &'a ProjectPoolStatus {
    seen.projects.iter().find(|p| p.settings.project_id == id).unwrap()
}

fn reason(status: &ProjectPoolStatus) -> Value {
    json!(status.reason)
}

#[test]
fn project_pool_tick_lets_one_project_stretch_to_the_global_maximum() {
    let mut f = Fixture::new(4, json!([{"project_id":"orbis"},{"project_id":"elnath","min_workers":2}]));
    f.queue("orbis", 5);
    f.fill(4);
    let seen = f.pools(Some(40.0), None);
    let orbis = project(&seen, "orbis");
    assert_eq!((orbis.active_workers, orbis.allocated_budget, orbis.stretched_slots), (4, 4, 4));
    assert_eq!((seen.max_active_streams, seen.global_available_slots), (4, 0));
    assert_eq!(reason(project(&seen, "elnath")), "no_demand");
}

#[test]
fn project_pool_tick_shares_slots_by_weight_and_max_workers() {
    let mut f = Fixture::new(4, json!([
        {"project_id":"orbis"}, {"project_id":"elnath","priority_weight":300}]));
    f.queue("orbis", 4);
    f.queue("elnath", 4);
    f.fill(4);
    assert_eq!((f.running("orbis"), f.running("elnath")), (1, 3));

    let mut f = Fixture::new(4, json!([{"project_id":"orbis","max_workers":1}]));
    f.queue("orbis", 3);
    f.fill(1);
    assert_eq!(f.running("orbis"), 1);
    assert_eq!(reason(project(&f.pools(Some(40.0), None), "orbis")), "at_max_workers");
}

#[test]
fn project_pool_tick_skips_paused_and_peer_only_projects() {
    let mut f = Fixture::new(4, json!([
        {"project_id":"orbis","enabled":false}, {"project_id":"elnath","preferred_hosts":[PEER]}]));
    f.queue("orbis", 2);
    f.queue("elnath", 2);
    f.queue("other", 1);
    f.fill(1);
    assert_eq!((f.running("orbis"), f.running("elnath"), f.running("other")), (0, 0, 1));
}

#[test]
fn project_pool_rebalance_drains_without_stopping_workers() {
    let mut f = Fixture::new(4, json!([{"project_id":"orbis"},{"project_id":"elnath"}]));
    f.queue("orbis", 5);
    f.fill(4);
    assert_eq!(f.running("orbis"), 4);
    f.queue("elnath", 3);
    f.tick(40.0);
    assert_eq!((f.running("orbis"), f.running("elnath"), f.started()), (4, 0, 4));
    assert!(f.runner.recorded_runs().iter().all(|run| !run.state.is_terminal()));
    let seen = f.pools(Some(40.0), None);
    assert_eq!((project(&seen, "orbis").allocated_budget, project(&seen, "elnath").allocated_budget), (2, 2));
    assert_eq!(reason(project(&seen, "orbis")), "draining");

    for run in f.runner.recorded_runs().iter().take(2) {
        f.runner.finish_success(&run.run_id, "done").unwrap();
    }
    f.fill(6);
    assert_eq!((f.running("orbis"), f.running("elnath")), (2, 2));
}

#[test]
fn project_pool_releases_the_share_of_work_that_cannot_start() {
    let mut f = Fixture::new(2, json!([{"project_id":"orbis"},{"project_id":"elnath"}]));
    f.add("orbis", 0, &f.dir.parent().unwrap().join("missing"));
    f.queue("elnath", 3);
    let first = f.tick(40.0);
    assert_eq!(f.running("elnath"), 1);
    assert_eq!(first["unlaunchable_projects"], json!(["orbis"]));
    let seen = f.pools(Some(40.0), None);
    assert_eq!(reason(project(&seen, "orbis")), "no_launchable_work");
    assert_eq!(project(&seen, "orbis").queued_demand, 1);
    f.tick(40.0);
    assert_eq!(f.running("elnath"), 2);
}

#[test]
fn project_pool_ram_cap_starts_nothing() {
    let mut f = Fixture::new(4, json!([{"project_id":"orbis","min_workers":2}]));
    f.queue("orbis", 2);
    assert_eq!(f.tick(90.0)["dispatch_status"], "ram_guard");
    assert_eq!(f.started(), 0);
    let gated = f.pools(Some(90.0), None);
    assert!(gated.ram_gated);
    assert_eq!((json!(gated.reason), gated.global_available_slots), (json!("ram_gated"), 0));
    let unknown = f.pools(None, None);
    assert!(unknown.ram_gated);
    assert_eq!(json!(unknown.reason), "ram_unknown");
    assert_eq!(project(&unknown, "orbis").new_starts, 0);
}

#[test]
fn project_pool_change_during_a_claim_waits_for_the_next_tick() {
    let mut f = Fixture::new(4, json!([{"project_id":"orbis"}]));
    f.queue("orbis", 2);
    let dir = f.dir.clone();
    let mut samples = 0;
    let summary = f.tick_with(|| {
        samples += 1;
        // The second reading happens inside the first claim.
        if samples == 2 {
            save(&dir, 4, json!([{"project_id":"orbis","enabled":false}]));
        }
        Some(40.0)
    });
    assert_eq!((summary["dispatch_status"].as_str(), f.started()), (Some("project_budget"), 0));
}

#[test]
fn project_pool_absence_keeps_the_existing_refill_target() {
    let mut f = Fixture::new(4, json!([]));
    f.queue("orbis", 3);
    let summary = f.tick(40.0);
    assert_eq!(summary["launched"], 1);
    assert!(summary.get("unlaunchable_projects").is_none());
    assert!(!f.pools(Some(40.0), None).pools_configured);
}

#[test]
fn project_pool_status_places_work_on_linked_hosts() {
    let f = Fixture::new(4, json!([{"project_id":"orbis","preferred_hosts":["LINKED"]}]));
    f.queue("orbis", 1);
    f.queue("elnath", 1);
    let balancer = WorkloadBalancer::new(f.dir.clone());
    balancer.simulated_link();
    let seen = f.pools(Some(40.0), Some(&balancer));
    let hosts: Vec<_> = seen.hosts.iter().map(|h| (h.host_id.as_str(), h.online)).collect();
    assert_eq!(hosts, [("local", true), (PEER, true)]);
    let orbis = project(&seen, "orbis");
    assert!(!orbis.runs_locally);
    assert_eq!((orbis.placements[0].host_id.as_str(), orbis.placements[0].workers), (PEER, 1));
    assert!(project(&seen, "elnath").runs_locally);
    // Without the peer there is no host for the project.
    assert_eq!(reason(project(&f.pools(Some(40.0), None), "orbis")), "no_eligible_host");
}

#[test]
fn project_pool_dispatch_check_holds_paused_and_full_projects() {
    let mut f = Fixture::new(4, json!([
        {"project_id":"orbis","max_workers":1}, {"project_id":"elnath","enabled":false},
        {"project_id":"remote","preferred_hosts":[PEER]}]));
    f.queue("orbis", 1);
    let telemetry = ResourceTelemetry::with_host_sample_for_test(40.0, 20.0);
    let toggles = ToggleStore::new(&f.dir);
    let check = |f: &Fixture, project: &str| {
        let budget = f.services(&toggles, None, Some(&telemetry)).check_dispatch(&f.snap(), project).unwrap();
        (budget.hold, budget.runs_locally(), budget.allows_peer(PEER))
    };
    assert_eq!(check(&f, "owner/Orbis"), (None, true, true));
    assert_eq!(check(&f, "elnath"), (Some("project_budget"), true, true));
    assert_eq!(check(&f, "remote"), (Some("project_budget"), false, true));
    assert_eq!(check(&f, "unlisted"), (None, true, true));
    f.tick(40.0);
    assert_eq!(check(&f, "orbis").0, Some("project_budget"));
    fs::write(f.dir.join("backlog.sqlite3"), "damaged").unwrap();
    assert_eq!(check(&f, "orbis").0, Some("project_budget_unavailable"));
    save(&f.dir, 4, json!([]));
    assert!(f.services(&toggles, None, None).check_dispatch(&f.snap(), "orbis").is_none());
}

#[test]
fn project_pool_status_rejects_queries_and_missing_services() {
    let f = Fixture::new(4, json!([]));
    let toggles = ToggleStore::new(&f.dir);
    let services = f.services(&toggles, None, None);
    assert_eq!(respond(Some("x=1"), &f.snap(), &services).status, 400);
    assert_eq!(respond(None, &f.snap(), &Services { sessions: None, ..services }).status, 503);
}

#[test]
fn project_pool_host_guard_stops_starts_at_90_and_95_percent_cpu() {
    for (limit, below, at) in [
        (90, (|| Some(89.9)) as fn() -> Option<f64>, (|| Some(90.0)) as fn() -> Option<f64>),
        (95, || Some(94.9), || Some(95.0)),
    ] {
        let mut f = Fixture::new(1, json!([{"project_id":"orbis"}]));
        // The guard for this computer wins over the default for every host.
        save_with(&f.dir, 1, json!([{"project_id":"orbis"}]), json!([
            {"host":"*","max_cpu_pct":50}, {"host":crate::host::name(),"max_cpu_pct":limit}]));
        f.queue("orbis", 1);
        for held in [at, || None] {
            f.rt.sample_cpu = held;
            assert_eq!(f.tick(40.0)["dispatch_status"], "cpu_guard", "{limit}");
            assert_eq!(f.started(), 0);
        }
        f.rt.sample_cpu = below;
        assert_eq!(f.tick(40.0)["launched"], 1, "{limit}");
    }
}

#[test]
fn project_pool_status_reports_cpu_gates_for_each_host() {
    let f = Fixture::new(4, json!([{"project_id":"orbis"}]));
    f.queue("orbis", 1);
    let toggles = ToggleStore::new(&f.dir);
    let balancer = WorkloadBalancer::new(f.dir.clone());
    balancer.simulated_link();
    let see = |cpu: f64, guards: Value| {
        save_with(&f.dir, 4, json!([{"project_id":"orbis"}]), guards);
        let telemetry = ResourceTelemetry::with_host_sample_for_test(40.0, cpu);
        let response = respond(None, &f.snap(), &f.services(&toggles, Some(&balancer), Some(&telemetry)));
        serde_json::from_slice::<ProjectPoolsResponse>(&response.body).unwrap()
    };
    for limit in [90.0, 95.0] {
        let guards = json!([{"host":"local","max_cpu_pct":limit as u8}, {"host":PEER,"max_cpu_pct":10,"max_ram_pct":10}]);
        let open = see(limit - 0.5, guards.clone());
        let here = &open.hosts[0];
        assert_eq!((here.cpu_pct, here.max_cpu_pct, here.cpu_gated), (Some(limit - 0.5), limit, false));
        assert_eq!((open.max_cpu_pct, open.cpu_gated), (limit, false));
        assert!(project(&open, "orbis").new_starts > 0);
        // The linked host follows its own guard.
        let peer = &open.hosts[1];
        assert_eq!((peer.max_cpu_pct, peer.max_ram_pct, peer.available_slots), (10.0, 10.0, 0));

        let gated = see(limit, guards);
        assert!(gated.cpu_gated && gated.hosts[0].cpu_gated);
        assert_eq!((json!(gated.reason), gated.global_available_slots), (json!("cpu_gated"), 0));
        assert_eq!(project(&gated, "orbis").new_starts, 0);
    }
}

#[test]
fn project_pool_status_agrees_when_cpu_is_unknown() {
    let f = Fixture::new(4, json!([{"project_id":"orbis"}]));
    f.queue("orbis", 2);
    let balancer = WorkloadBalancer::new(f.dir.clone());
    let see = |balancer: Option<&WorkloadBalancer>, guards: Value| {
        save_with(&f.dir, 4, json!([{"project_id":"orbis"}]), guards);
        let toggles = ToggleStore::new(&f.dir);
        let telemetry = ResourceTelemetry::with_host_sample_for_test(40.0, None::<f64>);
        let response = respond(None, &f.snap(), &f.services(&toggles, balancer, Some(&telemetry)));
        serde_json::from_slice::<ProjectPoolsResponse>(&response.body).unwrap()
    };
    for balancer in [None, Some(&balancer)] {
        // Without a CPU guard the refill does not need a CPU reading.
        let open = see(balancer, json!([]));
        assert_eq!((open.cpu_pct, open.cpu_gated, open.hosts[0].cpu_gated), (None, false, false));
        assert!(open.hosts[0].available_slots > 0);
        let orbis = project(&open, "orbis");
        assert_eq!((orbis.new_starts, orbis.placements[0].host_id.as_str()), (2, "local"));

        let held = see(balancer, json!([{"host":"local","max_cpu_pct":90}]));
        assert_eq!((held.cpu_gated, held.hosts[0].cpu_gated), (true, true));
        assert_eq!((held.hosts[0].available_slots, project(&held, "orbis").new_starts), (0, 0));
    }
}

#[test]
fn project_pool_closed_local_gate_plans_work_on_an_open_peer() {
    let mut f = Fixture::new(4, json!([{"project_id":"orbis"}, {"project_id":"pinned","preferred_hosts":["local"]}]));
    f.queue("orbis", 1);
    f.queue("pinned", 1);
    let balancer = WorkloadBalancer::new(f.dir.clone());
    balancer.simulated_link();
    let toggles = ToggleStore::new(&f.dir);
    for (ram, cpu, guards) in [
        (40.0, 95.0, json!([{"host":"local","max_cpu_pct":90}])),
        (90.0, 20.0, json!([])),
    ] {
        save_with(&f.dir, 4, json!([{"project_id":"orbis"}, {"project_id":"pinned","preferred_hosts":["local"]}]), guards);
        let telemetry = ResourceTelemetry::with_host_sample_for_test(ram, cpu);
        let response = respond(None, &f.snap(), &f.services(&toggles, Some(&balancer), Some(&telemetry)));
        let seen: ProjectPoolsResponse = serde_json::from_slice(&response.body).unwrap();
        let places = |id| project(&seen, id).placements.iter().map(|p| (p.host_id.clone(), p.workers)).collect::<Vec<_>>();
        assert_eq!(places("orbis"), [(PEER.to_owned(), 1)], "{seen:?}");
        assert!(places("pinned").is_empty());
    }
    // The refill loop starts work only here, so it starts nothing.
    f.tick(90.0);
    assert_eq!(f.started(), 0);
}

#[test]
fn project_pool_dispatch_check_keeps_limits_when_only_a_peer_is_open() {
    let mut f = Fixture::new(4, json!([{"project_id":"fixed","stretch_enabled":false}]));
    f.queue("fixed", 1);
    f.queue("open", 1);
    let balancer = WorkloadBalancer::new(f.dir.clone());
    balancer.simulated_link();
    let toggles = ToggleStore::new(&f.dir);
    let telemetry = ResourceTelemetry::with_host_sample_for_test(90.0, 20.0);
    let check = |f: &Fixture, project: &str| {
        let budget = f.services(&toggles, Some(&balancer), Some(&telemetry)).check_dispatch(&f.snap(), project).unwrap();
        (budget.hold, budget.budget.unwrap().reason)
    };
    assert_eq!(check(&f, "fixed"), (Some("project_budget"), PoolReason::StretchDisabled));
    assert_eq!(check(&f, "open").0, None);
    // A project with nearly all the weight takes the peer's slots.
    save(&f.dir, 4, json!([{"project_id":"heavy","priority_weight":10000}, {"project_id":"open","priority_weight":1}]));
    f.queue("heavy", 9);
    assert_eq!(check(&f, "open"), (Some("project_budget"), PoolReason::GlobalLimit));
    f.tick(90.0);
    assert_eq!(f.started(), 0);
}
