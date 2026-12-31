//! Live project budgets for the refill loop, `GET /v1/slot-refill/pools` and dispatch.
use super::*;
use crate::{
    http::{Response, Snapshot, error, json_response},
    live_routes::LiveServices,
    resource_telemetry::ResourceTelemetry,
    runner::SessionService,
    web_host_routes::WebHostConfig,
    workload_balancer::{PlacementScope, WorkloadBalancer},
};
use fw_core::{
    elastic_pools::{
        ElasticBudgets, ElasticInput, LOCAL_HOST, PoolReason, ProjectBudget, ProjectLoad, ProjectPool,
        RefillMode, allocate_elastic_budgets, project_for_repo,
    },
    remote_refill::HostCapacity,
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// How long the refill loop skips work that could not start.
const REST: Duration = Duration::from_secs(60);

#[derive(Default)]
struct RestState {
    tasks: BTreeMap<String, Instant>,
    projects: BTreeMap<String, (Instant, ProjectLoad)>,
}

/// Work that recently failed to start. Without this, a project whose queued tasks all
/// need approval or a checkout would reserve slots that other projects could use.
#[derive(Clone, Default)]
pub(super) struct Resting(Arc<Mutex<RestState>>);

impl Resting {
    fn state(&self) -> MutexGuard<'_, RestState> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.tasks.retain(|_, at| at.elapsed() < REST);
        state.projects.retain(|_, (at, _)| at.elapsed() < REST);
        state
    }

    pub fn rest_task(&self, id: &str) {
        self.state().tasks.insert(id.to_owned(), Instant::now());
    }

    fn tasks(&self) -> BTreeSet<String> {
        self.state().tasks.keys().cloned().collect()
    }

    /// A finished worker or new task ends the rest early.
    fn projects(&self, loads: &BTreeMap<String, ProjectLoad>) -> BTreeSet<String> {
        let mut state = self.state();
        state.projects.retain(|id, (_, load)| loads.get(id) == Some(load));
        state.projects.keys().cloned().collect()
    }

    pub fn project_ids(&self) -> Vec<String> {
        self.state().projects.keys().cloned().collect()
    }
}

#[derive(Default)]
struct Offers {
    project_by_task: BTreeMap<String, String>,
    total: BTreeMap<String, usize>,
    local: BTreeMap<String, usize>,
}

/// Start allowance for one backlog scan.
pub(super) struct Budget {
    pools: Vec<ProjectPool>,
    loads: BTreeMap<String, ProjectLoad>,
    starts: BTreeMap<String, usize>,
    offered: RefCell<Offers>,
    resting: Resting,
    resting_tasks: BTreeSet<String>,
    /// JSON list of repositories that may not start work, so SQLite can skip their rows.
    pub closed_repos: String,
    pub queued: bool,
}

impl Budget {
    /// Keep at most one local replacement per portable offer. Both share the
    /// same start allowance. The overall scan and checkout limits still apply.
    pub fn admits(&self, repo: &str, task: &str, portable: bool) -> Option<String> {
        let project = project_for_repo(&self.pools, repo);
        let slots = *self.starts.get(&project)?;
        let offered = self.offered.borrow();
        let counts = if portable { &offered.total } else { &offered.local };
        (counts.get(&project).copied().unwrap_or(0) < slots && !self.resting_tasks.contains(task))
            .then_some(project)
    }

    pub fn offer(&self, project: String, id: &str, portable: bool) {
        let mut offered = self.offered.borrow_mut();
        *offered.total.entry(project.clone()).or_default() += 1;
        if !portable {
            *offered.local.entry(project.clone()).or_default() += 1;
        }
        offered.project_by_task.insert(id.into(), project);
    }

    /// The hook and the plan must never count a replacement as another slot.
    pub fn limit(&self, candidates: &mut Vec<RefillCandidate>) {
        let mut slots = self.starts.clone();
        let offered = self.offered.borrow();
        candidates.retain(|c| {
            let Some(n) = offered.project_by_task.get(&c.task_id).and_then(|p| slots.get_mut(p)) else {
                return false;
            };
            if *n == 0 { return false }
            *n -= 1;
            true
        });
    }

    pub fn remaining(&mut self, task: &str) -> Option<&mut usize> {
        let project = self.offered.get_mut().project_by_task.get(task)?;
        self.starts.get_mut(project).filter(|n| **n > 0)
    }

    pub fn rest_task(&self, id: &str) {
        self.resting.rest_task(id);
    }

    pub fn refill_mode(&self, repo: &str) -> RefillMode {
        let project = project_for_repo(&self.pools, repo);
        self.pools.iter().find(|p| p.project_id == project).map_or(RefillMode::Always, |p| p.refill_mode)
    }

    pub fn filled(&self) -> bool {
        self.offered.borrow().local.values().sum::<usize>() >= self.starts.values().sum()
    }

    /// After a complete scan, release the share of projects that had nothing to start.
    pub fn rest_idle_projects(&self) {
        let offered = self.offered.borrow();
        let mut state = self.resting.state();
        for project in self.starts.iter().filter(|(id, n)| **n > 0 && !offered.total.contains_key(*id)).map(|(id, _)| id) {
            let load = self.loads.get(project).copied().unwrap_or_default();
            state.projects.insert(project.clone(), (Instant::now(), load));
        }
    }
}

/// Automatic workers and queued tasks for each repository.
fn repo_loads(dir: &Path) -> Option<BTreeMap<String, ProjectLoad>> {
    let Some(db) = open_backlog(dir)? else { return Some(BTreeMap::new()) };
    let mut query = db
        .prepare(
            "SELECT repo, sum(claimed AND status='in_progress'),
                sum(NOT claimed AND status='todo' AND terminal_receipt_json IS NULL)
            FROM (SELECT repo, status, terminal_receipt_json,
                EXISTS (SELECT 1 FROM refill_claims WHERE item_id=backlog_items.id) AS claimed
                FROM backlog_items WHERE status IN ('todo','in_progress'))
            GROUP BY repo",
        )
        .ok()?;
    query
        .query_map([], |row| {
            let count = |i| Ok::<_, rusqlite::Error>(usize::try_from(row.get::<_, i64>(i)?).unwrap_or_default());
            Ok((row.get(0)?, ProjectLoad { active: count(1)?, queued: count(2)? }))
        })
        .ok()?
        .collect::<rusqlite::Result<_>>()
        .ok()
}

fn project_loads(pools: &[ProjectPool], repos: &BTreeMap<String, ProjectLoad>) -> BTreeMap<String, ProjectLoad> {
    let mut loads = BTreeMap::<String, ProjectLoad>::new();
    for (repo, load) in repos.iter().filter(|(_, load)| load.active + load.queued > 0) {
        let total = loads.entry(project_for_repo(pools, repo)).or_default();
        total.active += load.active;
        total.queued += load.queued;
    }
    loads
}

/// Host and provider state shared by every project.
pub(super) struct Live<'a> {
    pub t: &'a ToggleState,
    pub policy: &'a SlotRefillPolicy,
    pub active: usize,
    pub provider_headroom: usize,
    pub burn_provider_headroom: usize,
    pub burn: bool,
    pub ram: Option<f64>,
    pub cpu: Option<f64>,
}

impl Live<'_> {
    fn max_active(&self) -> usize {
        match crate::engine_limits_gate::refill_capacity(self.t, self.policy, self.burn, self.ram, self.cpu) {
            // A closed RAM or CPU gate returns zero. The allocator reports the gate itself.
            0 => self.policy.max_active_streams.unwrap_or(self.policy.target_slots_per_pool),
            cap => cap,
        }
    }

    /// This computer.
    fn host(&self) -> HostCapacity {
        HostCapacity {
            host_id: LOCAL_HOST.into(),
            label: crate::host::name().into(),
            online: true,
            ram_used_pct: self.ram,
            ram_limit_pct: self.policy.max_ram_pct,
            cpu_used_pct: self.cpu,
            cpu_limit_pct: Some(self.policy.effective_max_cpu_pct()),
            require_known_cpu: self.policy.require_known_cpu,
            active_jobs: Some(self.active),
            max_heavy_jobs: Some(self.max_active()),
            total_ram_mb: None,
            supports_rust: true,
            supports_desktop: true,
            supports_python: true,
        }
    }

    fn unattributed(&self, loads: &BTreeMap<String, ProjectLoad>) -> usize {
        self.active.saturating_sub(loads.values().map(|load| load.active).sum())
    }

    /// `extra` is a project that asks for one worker outside the backlog.
    fn allocate(
        &self,
        pools: &[ProjectPool],
        loads: &BTreeMap<String, ProjectLoad>,
        resting: &BTreeSet<String>,
        hosts: &[HostCapacity],
        extra: Option<&str>,
    ) -> ElasticBudgets {
        let mut demand = loads.clone();
        for id in resting {
            if let Some(load) = demand.get_mut(id) {
                load.queued = 0;
            }
        }
        if let Some(id) = extra {
            demand.entry(id.to_owned()).or_default().queued += 1;
        }
        let mut budgets = allocate_elastic_budgets(&ElasticInput {
            pools,
            loads: &demand,
            max_active_streams: self.max_active(),
            unattributed_active: self.unattributed(loads),
            ram_pct: self.ram,
            max_ram_pct: self.policy.max_ram_pct,
            cpu_gated: !self.policy.allows_cpu(self.cpu),
            provider_headroom: self.provider_headroom,
            burn_provider_headroom: Some(self.burn_provider_headroom),
            hosts,
        });
        let globally_empty = extra.is_none() && loads.values().all(|load| load.queued == 0);
        for project in &mut budgets.projects {
            let queued = loads.get(&project.project_id).map_or(0, |load| load.queued);
            if queued > 0 && resting.contains(&project.project_id) && extra != Some(project.project_id.as_str()) {
                project.queued_demand = queued;
                if matches!(
                    project.reason,
                    PoolReason::NoDemand | PoolReason::DemandMet | PoolReason::EmptyBacklogPaused
                ) {
                    project.reason = PoolReason::NoLaunchableWork;
                }
            } else if globally_empty && matches!(project.reason, PoolReason::NoDemand | PoolReason::DemandMet) {
                project.reason = PoolReason::EmptyBacklogPaused;
            }
        }
        budgets
    }

    pub fn budget(&self, dir: &Path, resting: &Resting) -> Option<Budget> {
        let pools = saved_pools(self.t);
        let repos = repo_loads(dir)?;
        let loads = project_loads(&pools, &repos);
        // Automatic refill starts work here only, so other hosts do not matter.
        let here = self.host();
        let budgets = self.allocate(&pools, &loads, &resting.projects(&loads), &[here], None);
        let starts: BTreeMap<_, _> = budgets
            .projects
            .iter()
            .filter(|project| project.runs_locally && project.new_starts > 0)
            .map(|project| (project.project_id.clone(), project.new_starts))
            .collect();
        let closed: Vec<_> =
            repos.keys().filter(|repo| !starts.contains_key(&project_for_repo(&pools, repo))).collect();
        Some(Budget {
            closed_repos: json!(closed).to_string(),
            queued: loads.values().any(|load| load.queued > 0),
            resting_tasks: resting.tasks(),
            resting: resting.clone(),
            offered: RefCell::default(),
            pools,
            loads,
            starts,
        })
    }
}

pub(super) fn saved_pools(t: &ToggleState) -> Vec<ProjectPool> {
    t.engine_settings.as_ref().map(|e| e.slot_refill.pools().to_vec()).unwrap_or_default()
}

/// Everything a request handler can observe.
pub(crate) struct Services<'a> {
    pub toggles: Option<&'a ToggleStore>,
    pub sessions: Option<&'a SessionService>,
    pub web: Option<&'a WebHostConfig>,
    pub live: Option<&'a LiveServices>,
    pub balancer: Option<&'a WorkloadBalancer>,
    pub telemetry: Option<&'a ResourceTelemetry>,
}

struct Observation {
    pools: Vec<ProjectPool>,
    budgets: ElasticBudgets,
    hosts: Vec<HostCapacity>,
    refill_enabled: bool,
    max_active: usize,
    active: usize,
    unattributed: usize,
    ram: Option<f64>,
    cpu: Option<f64>,
    policy: SlotRefillPolicy,
}

impl Services<'_> {
    /// This computer and every linked or tailnet peer the balancer knows.
    fn hosts(&self, here: HostCapacity) -> Result<Vec<HostCapacity>, Response> {
        let Some(balancer) = self.balancer else { return Ok(vec![here]) };
        let fleet = balancer.snapshot(self.live, self.sessions, self.telemetry, PlacementScope::Fleet, &[])?;
        let count = |value: &Value| value.as_u64().and_then(|n| usize::try_from(n).ok());
        Ok(fleet
            .views
            .iter()
            .filter_map(|view| {
                let id = view["node_id"].as_str()?;
                let (max_ram, max_cpu) = fleet.policy.limits(id);
                let mut host = HostCapacity {
                    host_id: id.into(),
                    label: id.into(),
                    online: view["reachable"] == true,
                    ram_used_pct: view["ram_pct"].as_f64(),
                    ram_limit_pct: max_ram,
                    cpu_used_pct: view["cpu_pct"].as_f64(),
                    cpu_limit_pct: Some(max_cpu),
                    require_known_cpu: true,
                    active_jobs: count(&view["active_heavy_jobs"]),
                    max_heavy_jobs: count(&view["effective_max_heavy_jobs"]),
                    ..here.clone()
                };
                if id == LOCAL_HOST {
                    // The refill loop and the balancer both apply here, so the lower limit wins.
                    host.label.clone_from(&here.label);
                    host.ram_limit_pct = max_ram.min(here.ram_limit_pct);
                    host.cpu_limit_pct = here.cpu_limit_pct.map(|limit| max_cpu.min(limit));
                    host.require_known_cpu = here.require_known_cpu;
                    // The balancer reports no job limit without a CPU reading. Refill still has one.
                    if host.cpu_used_pct.is_none() && !host.require_known_cpu {
                        host.max_heavy_jobs = here.max_heavy_jobs;
                    }
                }
                Some(host)
            })
            .collect())
    }

    fn observe(&self, snap: &Snapshot, extra: Option<&str>) -> Result<Observation, Response> {
        let unavailable = || error(503, "slot_refill_unavailable");
        let dir = self.toggles.ok_or_else(unavailable)?.state_dir();
        let (t, policy, config) = settings(dir).ok_or_else(unavailable)?;
        let sessions = self.sessions.ok_or_else(|| error(503, "sessions_unavailable"))?;
        let active = self
            .web
            .map_or(Some(0), |web| prompt_count(Some(web)))
            .and_then(|prompts| prompts.checked_add(sessions.refill_delegate_count(None)?))
            .ok_or_else(|| error(503, "occupancy_unavailable"))?;
        let (ram, cpu) = self.telemetry.map(ResourceTelemetry::host_load).unwrap_or_default();
        let streams = ProviderStreams::read(&t, Some(&policy), &config, snap.status, snap.providers, ram, cpu);
        let live = Live {
            t: &t, policy: &policy, active, provider_headroom: streams.headroom(Some(active)),
            burn_provider_headroom: streams.burn_eligible_headroom(Some(active)),
            burn: streams.allows_burn(), ram, cpu,
        };
        let pools = saved_pools(&t);
        let loads = project_loads(&pools, &repo_loads(dir).ok_or_else(|| error(503, "backlog_unavailable"))?);
        let hosts = self.hosts(live.host())?;
        let extra = extra.map(|id| project_for_repo(&pools, id));
        let budgets = live.allocate(&pools, &loads, &published_rest(dir), &hosts, extra.as_deref());
        Ok(Observation {
            refill_enabled: policy.enabled && automatic_refill(&t) && !crate::estop::active(dir),
            max_active: live.max_active(),
            unattributed: live.unattributed(&loads),
            pools,
            budgets,
            hosts,
            active,
            ram,
            cpu,
            policy,
        })
    }

    /// Check a dispatch that names its project. None means no pools are saved.
    pub fn check_dispatch(&self, snap: &Snapshot, project: &str) -> Option<DispatchBudget> {
        let saved = self.toggles?.load().map(|t| saved_pools(&t));
        if saved.as_ref().is_ok_and(Vec::is_empty) {
            return None;
        }
        let unavailable = DispatchBudget {
            pool: ProjectPool::new(project),
            budget: None,
            hold: Some("project_budget_unavailable"),
        };
        let Ok(seen) = self.observe(snap, Some(project)) else { return Some(unavailable) };
        let id = project_for_repo(&seen.pools, project);
        let Some(budget) = seen.budgets.project(&id).cloned() else { return Some(unavailable) };
        // The existing admission checks report RAM, CPU and provider holds.
        let full = matches!(
            budget.reason,
            PoolReason::Disabled
                | PoolReason::AtMaxWorkers
                | PoolReason::StretchDisabled
                | PoolReason::GlobalLimit
                | PoolReason::Draining
                | PoolReason::NoEligibleHost
        );
        Some(DispatchBudget {
            pool: seen.pools.into_iter().find(|p| p.project_id == id).unwrap_or_else(|| ProjectPool::new(id)),
            hold: (budget.new_starts == 0 && full).then_some("project_budget"),
            budget: Some(budget),
        })
    }
}

/// Budget for one requested worker.
pub(crate) struct DispatchBudget {
    pool: ProjectPool,
    pub budget: Option<ProjectBudget>,
    pub hold: Option<&'static str>,
}

impl DispatchBudget {
    pub fn runs_locally(&self) -> bool {
        self.pool.allows_host(&[LOCAL_HOST, crate::host::name()])
    }

    pub fn allows_peer(&self, name: &str) -> bool {
        self.pool.allows_host(&[name])
    }
}

/// Projects the last tick found nothing to start for.
fn published_rest(dir: &Path) -> BTreeSet<String> {
    read(&dir.join(OUTPUT_FILE), MAX_INPUT_BYTES * 2)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|doc| {
            doc["observed_at"].as_f64().is_some_and(|at| (0.0..=MAX_INPUT_AGE_S).contains(&(epoch_now() - at)))
        })
        .and_then(|doc| serde_json::from_value(doc["summary"]["unlaunchable_projects"].clone()).ok())
        .unwrap_or_default()
}

/// Handle `GET /v1/slot-refill/pools`.
pub(crate) fn respond(query: Option<&str>, snap: &Snapshot, services: &Services<'_>) -> Response {
    if query.is_some() {
        return error(400, "invalid_query");
    }
    let seen = match services.observe(snap, None) {
        Ok(seen) => seen,
        Err(response) => return response,
    };
    let projects: Vec<_> = seen
        .budgets
        .projects
        .iter()
        .map(|budget| {
            let mut row = json!(budget);
            row.as_object_mut().expect("budget is an object").remove("project_id");
            row["settings"] = json!(
                seen.pools
                    .iter()
                    .find(|pool| pool.project_id == budget.project_id)
                    .cloned()
                    .unwrap_or_else(|| ProjectPool::new(budget.project_id.clone()))
            );
            row
        })
        .collect();
    let hosts: Vec<_> = seen
        .hosts
        .iter()
        .map(|host| {
            let room = host.headroom();
            json!({
                "host_id": host.host_id, "label": host.label, "online": host.online,
                "ram_pct": host.ram_used_pct, "max_ram_pct": host.ram_limit_pct,
                "ram_gated": host.ram_used_pct.is_none_or(|used| used >= host.ram_limit_pct),
                "cpu_pct": host.cpu_used_pct, "max_cpu_pct": host.cpu_limit_pct, "cpu_gated": host.cpu_gated(),
                "active_jobs": host.active_jobs, "max_jobs": host.max_heavy_jobs,
                "available_slots": if room.blocked_by.is_some() { 0 } else { room.remaining_job_slots.unwrap_or_default() },
                "blocked_by": room.blocked_by,
            })
        })
        .collect();
    json_response(
        200,
        &json!({
            "schema_version": crate::http::SCHEMA_VERSION,
            "refill_enabled": seen.refill_enabled,
            "pools_configured": !seen.pools.is_empty(),
            "max_active_streams": seen.max_active,
            "active_workers": seen.active,
            "unattributed_workers": seen.unattributed,
            "global_available_slots": seen.budgets.global_available_slots,
            "ram_pct": seen.ram, "max_ram_pct": seen.policy.max_ram_pct,
            "ram_gated": seen.budgets.ram_gated,
            "cpu_pct": seen.cpu, "max_cpu_pct": seen.policy.effective_max_cpu_pct(),
            "cpu_gated": !seen.policy.allows_cpu(seen.cpu), "reason": seen.budgets.reason,
            "empty_backlog_paused": seen.budgets.projects.iter().all(|p| p.queued_demand == 0),
            "projects": projects, "hosts": hosts,
        }),
    )
}

#[cfg(test)]
#[path = "slot_refill_pools_tests.rs"]
mod tests;
