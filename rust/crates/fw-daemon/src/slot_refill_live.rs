//! Local observations use one shared pool because backlog rows have no provider affinity.
use super::*;
use crate::toggles::{ToggleState, ToggleStore};
use crate::slot_refill_concurrency::{host_constrained, stream_concurrency};
use fw_core::pacing_concurrency::StreamConcurrency;
use fw_core::slot_refill::{ProviderGateDecision, SlotRefillPolicy, plan_refills};
use rusqlite::Connection;

#[path = "slot_refill_jobs.rs"]
pub(crate) mod jobs;
#[path = "slot_refill_burn_plan.rs"]
pub(crate) mod burn;
#[path = "slot_refill_peer.rs"]
pub(crate) mod peer;
#[path = "slot_refill_summary.rs"]
mod cached;
pub(crate) use cached::summary;
use cached::allowed_providers;
#[path = "slot_refill_pacing.rs"]
mod pacing;
#[cfg(test)]
use {crate::slot_refill_concurrency::burn_raises_quota_cap, pacing::pacing_gate};
pub(crate) use pacing::{is_step_down_mode, pacing_gate_with_toggles, step_down};
use pacing::{ProviderStreams, candidate_capacity};
#[path = "slot_refill_pools.rs"]
pub(crate) mod pools;

const MAX_SCAN_ROWS: usize = 256;
const MAX_POOL_ROWS: usize = 4096;
const LOCAL_POOL: &str = "local";

fn read_config(dir: &Path) -> Option<Value> {
    let root = dir.parent()?;
    match crate::storage::read_skill_config(root, fw_core::json::Limits::default()) {
        Ok(Some(config)) => Some(config),
        Ok(None) => Some(json!({})),
        Err(_) => None,
    }
}

fn settings(dir: &Path) -> Option<(ToggleState, SlotRefillPolicy, Value)> {
    let t = ToggleStore::new(dir).load().ok()?;
    let config = read_config(dir)?;
    effective_policy(dir, &t, &config).map(|policy| (t, policy, config))
}

/// A host guard for this computer replaces the general limits.
fn apply_refill(saved: &fw_core::slot_refill::SlotRefill, policy: &mut SlotRefillPolicy) {
    saved.apply_to(policy);
    saved.guard_host(policy, &[fw_core::elastic_pools::LOCAL_HOST, crate::host::name()]);
}

/// Scale-up needs both the config flag and the Auto Mode policy to allow it.
fn effective_policy(dir: &Path, t: &ToggleState, config: &Value) -> Option<SlotRefillPolicy> {
    let mut policy = fw_hooks::auto_refill::policy(config)?;
    if let Some(engine) = &t.engine_settings {
        apply_refill(&engine.slot_refill, &mut policy);
        if let Some(limit) = engine.limits.max_open_prs.map(std::num::NonZeroU32::get) {
            policy.max_open_prs = Some(policy.max_open_prs.map_or(limit, |max| max.min(limit)));
        }
    }
    policy.dynamic_scaling_enabled &=
        crate::auto_policy::AutoPolicyStore::auto_adjust_capabilities_for_dir(dir);
    Some(policy)
}

/// Resolve the effective `SlotRefillPolicy` for `dir` and `t`, falling back to defaults plus
/// `t.engine_settings` when `config.json` is absent or unreadable.
pub(crate) fn effective_policy_for_state(dir: &Path, t: &ToggleState) -> SlotRefillPolicy {
    read_config(dir)
        .and_then(|config| effective_policy(dir, t, &config))
        .unwrap_or_else(|| {
            let mut policy = SlotRefillPolicy::default();
            if let Some(engine) = &t.engine_settings {
                apply_refill(&engine.slot_refill, &mut policy);
            }
            policy
        })
}

fn live_open_prs_count(
    pr_snapshot: Option<&std::sync::Arc<dyn crate::live_routes::PrSnapshotBackend>>,
    dir: &Path,
) -> Option<u32> {
    let prs = pr_snapshot?.pr_snapshot(Some(dir), chrono::Utc::now(), false).open_prs;
    let fetched = chrono::DateTime::parse_from_rfc3339(prs.fetched_at.as_deref()?).ok()?;
    let age = chrono::Utc::now().signed_duration_since(fetched).to_std().ok()?;
    if !prs.ok || age >= crate::live_routes::PR_CACHE_TTL || prs.count? != prs.items.len() {
        return None;
    }
    u32::try_from(prs.count?).ok()
}

pub(crate) fn enabled(dir: &Path) -> bool {
    settings(dir).is_some_and(|(_, p, _)| p.enabled)
}

pub(crate) fn prompt_count(web: Option<&crate::web_host_routes::WebHostConfig>) -> Option<usize> {
    web?.active_prompt_count()
}

#[path = "slot_refill_route.rs"]
mod routing;
#[path = "slot_refill_fingerprint.rs"]
mod fingerprint;
use routing::Routes;

/// Open the backlog read-only. The inner None means there is no backlog yet.
fn open_backlog(dir: &Path) -> Option<Option<Connection>> {
    use crate::backlog::{Error, Ledger};
    match Ledger::open_readonly(dir, 100) {
        Ok(db) => Some(Some(db)),
        Err(Error::Missing) => Some(None),
        Err(_) => None,
    }
}

#[allow(clippy::too_many_arguments, reason = "separate tick inputs")]
fn backlog(
    dir: &Path,
    t: &ToggleState,
    policy: Option<&SlotRefillPolicy>,
    automatic: bool,
    allowed: impl Fn(&str, &str) -> bool,
    active: Option<usize>,
    routes: &mut Routes,
    input: &mut Input,
) -> Option<()> {
    let Some(mut db) = open_backlog(dir)? else {
        routes.empty_backlog = true;
        return Some(());
    };
    let tx = db.transaction().ok()?;
    input.snapshot.active_conflict_keys = fingerprint::conflict_keys(&tx)?;
    use crate::workspace_lease::{workspace_key, workspace_keys_overlap};
    // Match both the planner's normalized keys and the claim's physical paths.
    let busy: Vec<_> = input.snapshot.active_conflict_keys.iter()
        .map(|path| workspace_key(Path::new(path)))
        .collect();
    let planner_keys = input.snapshot.active_conflict_keys.iter()
        .map(|key| normalize_conflict_key(key))
        .collect::<Option<std::collections::BTreeSet<_>>>()?;
    let mut rows = tx
        .prepare(
            "SELECT id,priority,worktree,updated_at,repo,title,coalesce(notes,''),branch,seq,
            coalesce(queue_id,id),head_sha,pr_number IS NOT NULL,queue_id IS NOT NULL FROM backlog_items q LEFT JOIN queue_links ON item_id=id
        WHERE status='todo' AND terminal_receipt_json IS NULL
        AND NOT EXISTS (SELECT 1 FROM refill_claims WHERE item_id=q.id)
        AND (priority,seq) > (?1,?2)
        AND repo NOT IN (SELECT value FROM json_each(?4))
        ORDER BY priority,seq LIMIT ?3",
        )
        .ok()?;
    // Resume after the last probe even if its row was removed between ticks.
    let repos = routes.checks.repos.clone();
    let cursor = routes.cursor.take();
    // A partial scan cannot tell whether a project has nothing to start.
    let mut complete = cursor.is_none();
    let cursor = cursor.unwrap_or_default();
    let budget = routes.budget.take();
    // Rows past a project's budget cost no checks, so read more of them.
    let (limit, closed) = budget.as_ref()
        .map_or((routes.rows_left, "[]"), |budget| (MAX_POOL_ROWS, budget.closed_repos.as_str()));
    let mut scanned = 0;
    let rows = rows
        .query_map(rusqlite::params![cursor.0, cursor.1, limit as i64, closed], |row| {
            let id: String = row.get(0)?;
            let repo: String = row.get(4)?;
            let title: String = row.get(5)?;
            let light = burn::light_task(&title).is_some();
            let portable = light && burn::portable(&title);
            let project = match &budget {
                Some(budget) => match budget.admits(&repo, &id, portable) {
                    Some(project) => Some(project),
                    None => return Ok(None),
                },
                None => None,
            };
            let notes: String = row.get(6)?;
            let mut branch: Option<String> = row.get(7)?;
            let head: Option<String> = row.get(10)?;
            let pr: bool = row.get(11)?;
            let mut path = row.get::<_, Option<String>>(2)?.filter(|s| !s.trim().is_empty());
            // A worker that can edit needs the same proof as an imported item.
            let verify = row.get(12)? || (automatic && !burn::read_only(&title));
            let provision = path.is_none();
            if !portable && provision && automatic && let Some(plan) = repos.plan(&repo, &id, branch.as_deref().filter(|s| !s.is_empty()), head.as_deref(), pr) {
                branch = Some(plan.branch);
                path = Some(plan.path);
            }
            let prompt = crate::backlog::refill_prompt(&row.get::<_, String>(9)?, &repo, branch.as_deref().unwrap_or_default(), &title, &notes);
            let refill_mode = budget.as_ref().map_or(fw_core::elastic_pools::RefillMode::Always, |b| b.refill_mode(&repo));
            Ok(Some((RefillCandidate {
                task_id: id,
                priority: match row.get::<_, String>(1)?.as_str() {
                    "P0" => 4,
                    "P1" => 3,
                    "P2" => 2,
                    _ => 1,
                },
                required_pool: LOCAL_POOL.into(),
                provider: String::new(),
                // Light work must also run under the runner's read-only ceiling.
                is_heavy_local: !light,
                remote_eligible: portable,
                conflict_key: if portable { None } else { path },
            }, provision, verify.then_some((repo, branch, head, pr)), prompt, row.get::<_,String>(3)?, (row.get(1)?, row.get(8)?), project, refill_mode)))
        }).ok()?;
    let mut skipped_for_capacity = false;
    routes.deferred = false;
    let mut last_position = None;
    for row in rows {
        if routes.checks.exhausted() || input.candidates.len() >= MAX_CANDIDATES || routes.rows_left == 0 {
            complete = false;
            break;
        }
        if budget.as_ref().is_some_and(pools::Budget::filled) {
            break;
        }
        scanned += 1;
        let Some((mut candidate, provision, imported, prompt, revision, position, project, refill_mode)) = row.ok()? else {
            continue;
        };
        routes.rows_left -= 1;
        let previous = last_position.replace(position.clone());
        if !crate::backlog::retry_allowed(&tx, &candidate.task_id, chrono::Utc::now()).ok()? {
            continue;
        }
        // A portable task takes no local lease unless placement selects this
        // host. The claim revalidates the checkout in that case.
        let path = candidate.conflict_key.as_deref().map(Path::new);
        if !candidate.remote_eligible {
            let Some(path) = path else { continue };
            if !provision && crate::worktrees::RefillChecks::missing(path) {
                if let Some(budget) = &budget { budget.rest_task(&candidate.task_id); }
                continue;
            }
            let Some(normalized) = normalize_conflict_key(path.to_str()?) else { continue };
            if planner_keys.contains(&normalized) {
                continue;
            }
            if !busy.is_empty() {
                let key = workspace_key(path);
                if busy.iter().any(|other| workspace_keys_overlap(&key, other)) {
                    continue;
                }
            }
        }
        // Revalidate at claim time too, since a checkout can disappear after planning.
        let Some(provider) = routes.select(&candidate.task_id, &prompt, revision, position.clone(), &input.snapshot, refill_mode) else {
            if routes.deferred {
                complete = false;
                last_position = previous;
                break;
            }
            continue;
        };
        if automatic && !allowed(&provider, &routes.selected.get(&candidate.task_id)?.model) {
            routes.selected.remove(&candidate.task_id);
            continue;
        }
        if automatic
            && let Some(policy) = policy
            && active.is_some_and(|n| n >= candidate_capacity(t, policy, &input.snapshot, &provider))
        {
            skipped_for_capacity = true;
            routes.burn_queued |= input.snapshot.burn_mode_providers.contains(&provider);
            routes.selected.remove(&candidate.task_id);
            continue;
        }
        let checkout = candidate.remote_eligible || provision || path.and_then(|p| routes.checks.checkout(p)).is_some_and(|verified| {
            imported.is_none_or(|(repo, branch, head, pr)| {
                repos.matches_checkout(&repo, Path::new(&verified), branch.as_deref(), head.as_deref(), pr)
            })
        });
        // Resume only past an entirely invalid batch. A full pool must retry
        // the highest priority valid candidate when a slot opens.
        if routes.checks.exhausted() && !checkout && input.candidates.is_empty() && !skipped_for_capacity {
            routes.cursor = Some(position);
        }
        if !checkout {
            routes.selected.remove(&candidate.task_id);
            if let Some(budget) = &budget {
                budget.rest_task(&candidate.task_id);
            }
            continue;
        }
        routes.burn_queued |= input.snapshot.burn_mode_providers.contains(&provider);
        routes.cursor = None;
        routes.record_kept_candidate(&provider);
        candidate.provider = provider;
        if let (Some(budget), Some(project)) = (&budget, project) {
            budget.offer(project, &candidate.task_id, candidate.remote_eligible);
        }
        input.candidates.push(candidate);
    }
    routes.empty_backlog = match &budget {
        Some(budget) => !budget.queued,
        None => complete && scanned == 0,
    };
    if let Some(budget) = &budget
        && complete && scanned < MAX_POOL_ROWS && !skipped_for_capacity
    {
        budget.rest_idle_projects();
    }
    // Even rejected rows consume the tick budget, including during refresh,
    // unless a higher-priority valid candidate was skipped solely for capacity.
    if (routes.deferred || routes.rows_left == 0) && input.candidates.is_empty() && !skipped_for_capacity {
        routes.cursor = last_position;
    }
    routes.budget = budget;
    Some(())
}

fn pacing_modes(status: &Value, config: &Value, t: &ToggleState) -> Value {
    let mut modes = json!({"provider_pacing_modes":status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(&mut modes, config, Some(t));
    modes
}

#[allow(clippy::too_many_arguments, reason = "separate tick inputs")]
fn local(
    dir: &Path,
    t: &ToggleState,
    config: &Value,
    status: &Value,
    active: Option<usize>,
    ram: Option<f64>,
    cpu: Option<f64>,
    open_prs: Option<u32>,
    routes: &mut Routes,
) -> Option<Input> {
    let policy = effective_policy(dir, t, config);
    let streams = ProviderStreams::read(t, policy.as_ref(), config, status, routes.providers, ram, cpu);
    let headroom = streams.headroom(active);
    let burn_headroom = streams.burn_eligible_headroom(active);
    let burn = streams.allows_burn();
    (routes.burn_eligible, routes.burn_weights, routes.burn_room) =
        (streams.burn_eligible, streams.burn_weights, streams.burn_room);
    let mut input = Input {
        snapshot: SlotSnapshot {
            active_slots_per_pool: active.map(|n| (LOCAL_POOL.into(), n)).into_iter().collect(),
            active_slots_per_host: active.map(|n| (LOCAL_POOL.into(), n)).into_iter().collect(),
            current_ram_pct: ram,
            current_cpu_pct: cpu,
            active_heavy_local: 0,
            provider_gates: streams.gates,
            burn_mode_providers: streams.parallel,
            serial_providers: streams.serial,
            active_conflict_keys: Default::default(),
            open_prs_count: open_prs,
        },
        candidates: vec![],
    };
    routes.budget = None;
    if automatic_refill(t) && routes.cursor.is_none() && routes.idle.probe(dir, &mut input) {
        routes.empty_backlog = true;
        return Some(input);
    }
    input.snapshot.active_heavy_local = (routes.sample_heavy)()?;
    routes.seed_burn_assigned();
    if automatic_refill(t)
        && let Some(policy) = policy.as_ref().filter(|p| p.elastic)
    {
        // Unknown occupancy already blocks every start.
        let live = pools::Live {
            t, policy, active: active.unwrap_or(usize::MAX), provider_headroom: headroom,
            burn_provider_headroom: burn_headroom, burn, ram, cpu,
        };
        let budget = live.budget(dir, &routes.resting)?;
        routes.burn_queued |= burn && budget.queued;
        routes.budget = Some(budget);
    }
    let allowed = burn::filter_models(t, status, config, routes.providers);
    backlog(dir, t, policy.as_ref(), automatic_refill(t), allowed, active, routes, &mut input)?;
    Some(input)
}

fn automatic_refill(t: &ToggleState) -> bool {
    t.engine_settings.as_ref().is_some_and(|e| e.slot_refill.enabled)
}

pub(crate) use routing::MeterUpdates;
use routing::HeldCursor;
pub(crate) struct SlotRefillRuntime {
    pub(crate) meters: MeterUpdates,
    classifications: routing::Classifications,
    idle: fingerprint::IdlePlan,
    controller: burn::Controller,
    peers: peer::Pending,
    pub failover: Option<std::sync::Arc<crate::workload_balancer::WorkloadBalancer>>,
    sample_heavy: fn() -> Option<usize>,
    /// Resets the process-wide CPU delta baseline, so `tick` calls it at most once.
    sample_cpu: fn() -> Option<f64>,
    /// Background host readings, which can be re-read mid-tick without a reset.
    pub telemetry: Option<std::sync::Arc<crate::resource_telemetry::ResourceTelemetry>>,
    pub queue: crate::backlog::QueueSync,
    pub worktrees: Option<std::sync::Arc<crate::worktrees::WorktreeService>>,
    pub pr_snapshot: Option<std::sync::Arc<dyn crate::live_routes::PrSnapshotBackend>>,
    repos: crate::worktrees::RefillRepos,
    providers: Value,
    store: crate::auto_policy::AutoPolicyStore,
    cursor: Option<(String, i64)>,
    resting: pools::Resting,
    journal_migrated: bool,
}

impl SlotRefillRuntime {
    #[cfg(test)]
    pub(crate) fn new(store: crate::auto_policy::AutoPolicyStore) -> Self {
        // Use known CPU in the steady band so the fixture keeps its base slot count.
        Self { sample_heavy: || Some(0), sample_cpu: || Some(72.0),
            repos: crate::worktrees::RefillRepos::unverified(), ..Self::with_providers(store, Value::Null) }
    }

    pub(crate) fn with_providers(store: crate::auto_policy::AutoPolicyStore, providers: Value) -> Self {
        Self {
            meters: Default::default(), classifications: Default::default(),
            idle: Default::default(), controller: Default::default(),
            peers: Default::default(), failover: None,
            sample_heavy: jobs::sample, sample_cpu: crate::host::sample_cpu_pct,
            telemetry: None, store, providers, cursor: None,
            resting: Default::default(), queue: Default::default(),
            worktrees: None, pr_snapshot: None, repos: Default::default(),
            journal_migrated: false,
        }
    }
}

/// A bad poll can leave the previous meters in memory. The Claude-only usage
/// error still permits independent meters, subject to their own gates.
pub(crate) fn poll_observation(status: &Value, valid: bool, at: f64) -> Option<f64> {
    (valid && fw_core::pacing::poll_has_usable_meters(status.as_object()?)).then_some(at)
}

pub(crate) fn tick(
    runtime: &mut SlotRefillRuntime,
    status: &std::sync::Arc<Value>,
    status_observed_at: Option<f64>,
    mut sample_prompts: impl FnMut() -> Option<usize>,
    sessions: Option<&crate::runner::SessionService>,
    mut sample_ram: impl FnMut() -> Option<f64>,
) -> io::Result<Outcome> {
    let dir = runtime.store.state_dir();
    let active_settings = settings(dir).filter(|(_, p, _)| p.enabled);
    let has_outstanding = runtime.peers.len() > 0
        || crate::execution_journal::has_outstanding_work(dir, !runtime.journal_migrated)?
        || (sessions.is_some() && crate::backlog::has_refill_work(dir)?);
    if active_settings.is_none() && !has_outstanding {
        runtime.journal_migrated = true; clear(dir)?; return Ok(Outcome::Cleared);
    }
    let mut ram = sample_ram();
    burn::stop_overloaded(dir, sessions, ram);
    crate::execution_journal::reconcile(dir)?;
    runtime.journal_migrated = true;
    runtime.peers.refresh(dir, runtime.failover.as_deref(), sessions)?;
    if let Some(svc) = sessions {
        let store = svc.read_store().map_err(io::Error::other)?;
        if crate::backlog::reconcile_refills(&store)?.interrupted {
            svc.recover_completions().map_err(io::Error::other)?;
        }
    }
    let now = epoch_now();
    // Both states invalidate the hook file. summary() distinguishes config errors.
    let Some((t, policy, config)) = active_settings else {
        clear(dir)?;
        return Ok(Outcome::Cleared);
    };
    let telemetry = runtime.telemetry.clone();
    let cached_cpu = || telemetry.as_ref().and_then(|t| t.host_load().1);
    let mut cpu = cached_cpu().or_else(runtime.sample_cpu);
    let pending = runtime.peers.len();
    let active = sample_prompts().and_then(|n| n.checked_add(pending)).and_then(|count| match sessions {
        Some(svc) => count.checked_add(svc.refill_delegate_count(None)?),
        None => Some(count),
    });
    let automatic = automatic_refill(&t);
    let mut routes = Routes::with_store(runtime.store.clone(), &t, &config, status, &runtime.providers, sessions);
    routes.classifications = std::mem::take(&mut runtime.classifications);
    routes.sample_heavy = runtime.sample_heavy;
    routes.resting = runtime.resting.clone();
    if automatic {
        if let Some(service) = runtime.worktrees.take() {
            runtime.repos = crate::worktrees::RefillRepos::new(service);
        }
        if runtime.queue.refresh(dir, &runtime.repos).is_err() {
            clear(dir)?;
            return Err(io::Error::other("backlog queue sync failed"));
        }
        routes.checks.repos = runtime.repos.clone();
    }
    routes.cursor = runtime.cursor.take();
    routes.idle = runtime.idle.take_for_tick();
    let open_prs = policy.max_open_prs.and_then(|_| live_open_prs_count(runtime.pr_snapshot.as_ref(), dir));
    let sample = (!automatic)
        .then(|| fresh_input(dir, now))
        .flatten()
        .and_then(|(raw, at)| Some((sanitize(raw)?, at, "external_input")))
        .or_else(|| {
            let at = status_observed_at?;
            if !fw_core::pacing::poll_has_usable_meters(status.as_object()?)
                || !(0.0..=MAX_INPUT_AGE_S).contains(&(now - at))
            {
                return None;
            }
            Some((
                sanitize(local(dir, &t, &config, status, active, ram, cpu, open_prs, &mut routes)?)?,
                at,
                "daemon_live",
            ))
        });
    runtime.cursor = routes.cursor.take();
    let Some(((snapshot, candidates), at, source)) = sample else {
        clear(dir)?;
        return Ok(Outcome::Cleared);
    };
    let counts = &snapshot.active_slots_per_pool;
    let active =
        (!counts.is_empty()).then(|| counts.values().copied().fold(0usize, usize::saturating_add));
    let stopped = crate::estop::active(dir);
    let mut candidates = if stopped { Vec::new() } else { candidates };
    // Peer selection, demand and admission must use the same priority order.
    candidates.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.task_id.cmp(&b.task_id)));
    let hosts = peer::hosts(runtime.failover.as_deref(), &t, &mut candidates, &runtime.store, &routes);
    let mut batch = burn::prepare(burn::PlanContext { dir, controller: &mut runtime.controller, t: &t, config: &config, policy: &policy, status,
        providers: &runtime.providers, snapshot: &snapshot, candidates: &candidates, sessions, active,
        additional_hosts: &hosts, pending: &runtime.peers, clock: runtime.meters.planning_clock(),
    });
    let all_candidates = candidates;
    let mut budget = routes.budget.take();
    let mut candidates: Vec<_> = all_candidates.iter().filter(|c| batch.permits(c)).cloned().collect();
    if let Some(pool) = &budget {
        pool.limit(&mut candidates);
    }
    runtime.idle = std::mem::take(&mut routes.idle);
    let assignments = runtime.idle.plan(&policy, &snapshot, &candidates, routes.empty_backlog);

    let burn_mode = candidates.iter().any(|c| snapshot.burn_mode_providers.contains(&c.provider));
    let cap = crate::engine_limits_gate::refill_capacity(
        &t, &policy, automatic && burn_mode, snapshot.current_ram_pct, snapshot.current_cpu_pct,
    );
    let planned = active.map(|n| assignments.len().min(cap.saturating_sub(n)).min(batch.available(&candidates)));
    let mut current = active;
    let mut launched = 0;
    let mut invalidate_plan = false;
    let mut held_providers = std::collections::BTreeSet::new();
    let dispatch_status = match (automatic, sessions, active, planned) {
        _ if stopped => crate::estop::BLOCKED,
        (false, _, _, _) => "advisory",
        (_, _, _, None) => "occupancy_unavailable",
        (_, None, _, _) => "executor_unavailable",
        _ if !policy.allows_ram(ram) => "ram_guard",
        _ if !policy.allows_cpu(cpu) => "cpu_guard",
        (_, Some(svc), Some(n), Some(planned)) if n < cap && planned > 0 => {
            let mut outcome = "idle";
            if let Ok(mut db) = crate::backlog::Ledger::open(dir) {
                // A ledger conflict must not spend a slot. Check policy independently
                // in planner order, then let the transaction check earlier claims.
                let mut checks = crate::worktrees::RefillChecks::default();
                checks.repos = runtime.repos.clone();
                let mut held = HeldCursor::default();
                let mut stopped_early = false;
                let mut approvals = 0;
                for candidate in &all_candidates {
                    if !svc.admission.allows_refill() {
                        outcome = "draining";
                        invalidate_plan = true;
                        break;
                    }
                    if checks.exhausted() || launched >= planned || approvals >= routing::CLASSIFICATIONS_PER_PHASE {
                        break;
                    }
                    if held_providers.contains(&candidate.provider) { continue; }
                    let allowance = if let Some(pool) = &mut budget {
                        let Some(slots) = pool.remaining(&candidate.task_id) else { continue };
                        Some(slots)
                    } else { None };
                    let candidate_cap = candidate_capacity(&t, &policy, &snapshot, &candidate.provider);
                    if current.is_some_and(|n| n >= candidate_cap) {
                        continue;
                    }
                    if plan_refills(&policy, &snapshot, std::slice::from_ref(candidate))
                        .assignments
                        .is_empty()
                    {
                        continue;
                    }
                    let Some(route) = routes.selected.get(&candidate.task_id) else { continue };
                    if !batch.permits(candidate) || !routes.available(&candidate.provider) {
                        continue;
                    }
                    let _write_slot = if candidate.is_heavy_local {
                        Some(svc.write_placement.lock().map_err(|_| io::Error::other("placement lock"))?)
                    } else { None };
                    let mut approval_held = false;
                    outcome = db
                        .refill_guarded(
                            &mut checks,
                            &candidate.task_id,
                            |delegates, locked_settings| {
                                let fresh;
                                let (limits, cap, slow) = if let Some(settings) = locked_settings {
                                    if !automatic_refill(settings)
                                        || settings.auto_delegation.as_ref().is_some_and(|d| !d.enabled)
                                    {
                                        return Err("refill_disabled");
                                    }
                                    // The plan used the previous budgets. The next tick plans again.
                                    if pools::saved_pools(settings) != pools::saved_pools(&t) {
                                        return Err("project_budget");
                                    }
                                    // The heartbeat may have reported a hold or failed during planning.
                                    let latest = runtime.meters.current()?;
                                    let status = batch.checked_status(&candidate.provider, status, latest.as_deref())?;
                                    let modes = route.admitted_modes(
                                        status, &config, settings, routes.providers, &candidate.provider,
                                    )?;
                                    fresh = effective_policy(dir, settings, &config)
                                        .filter(|p| p.enabled)
                                        .ok_or("refill_disabled")?;
                                    let concurrency = stream_concurrency(
                                        status, &modes, routes.providers, Some(settings), &candidate.provider,
                                        host_constrained(&fresh, ram, cpu), chrono::Utc::now(),
                                    );
                                    let burn = concurrency == StreamConcurrency::Parallel
                                        || (batch.controlled.contains(&candidate.provider)
                                        && snapshot.burn_mode_providers.contains(&candidate.provider));
                                    let cap = crate::engine_limits_gate::refill_capacity(
                                        settings, &fresh, burn, ram, cpu,
                                    );
                                    let slow = concurrency == StreamConcurrency::Serial;
                                    (&fresh, if slow { cap.min(1) } else { cap }, slow)
                                } else {
                                    ram = sample_ram();
                                    cpu = if telemetry.is_some() { cached_cpu() } else { cpu };
                                    let live_cap = crate::engine_limits_gate::refill_capacity(
                                        &t, &policy, snapshot.burn_mode_providers.contains(&candidate.provider), ram, cpu,
                                    );
                                    let slow = snapshot.serial_providers.contains(&candidate.provider);
                                    (&policy, if slow { live_cap.min(1) } else { live_cap }, slow)
                                };
                                current = sample_prompts().and_then(|n| n.checked_add(delegates))
                                    .and_then(|n| n.checked_add(runtime.peers.len()));
                                if slow {
                                    current = current.and_then(|n| {
                                        let workers = crate::execution_journal::worker::active_count(dir).ok()?;
                                        n.checked_add(workers)
                                    });
                                }
                                crate::engine_limits_gate::admit_refill(limits, cap, current, ram, cpu)?;
                                batch.recheck(candidate, &t, locked_settings, ram, cpu, || {
                                    (runtime.sample_heavy)()?.checked_add(svc.active_write_count()?)
                                })
                            },
                            jobs::RefillContext { svc, provider: &candidate.provider, model: &route.model,
                                effort: batch.effort(&candidate.provider, route.effort), revision: &route.revision,
                                failover: runtime.failover.as_deref(),
                                peer: peer::Launch::new(&batch, candidate, runtime, status).as_ref().map(|p| p as _) },
                            |prompt, settings| {
                                approvals += 1;
                                approval_held = !routes.admission(settings, prompt).is_some_and(|policy| {
                                    policy.allows_endpoint(&candidate.provider)
                                        && (!policy.claude_ml_context_isolation
                                            || !policy.ml_isolation()
                                            || crate::runner::targets::ml_target(&candidate.provider, &route.model))
                                });
                                !approval_held
                            },
                            || {
                                // batch.recheck already matched locked provider settings to t.
                                let latest = runtime.meters.current()?;
                                let checked = batch.checked_status(&candidate.provider, status, latest.as_deref())?;
                                route.admitted_modes(checked, &config, &t,
                                    routes.providers, &candidate.provider).map(|_| ())
                            },
                        )
                        .unwrap_or("ledger_error");
                    invalidate_plan |= outcome == "draining";
                    if outcome == "provider_held" {
                        held_providers.insert(candidate.provider.clone());
                        batch.plans.remove(&candidate.provider);
                    } else if candidate.remote_eligible && outcome != "launched"
                        && let Some(local) = batch.local_alternatives.remove(&candidate.provider)
                    {
                        batch.plans.insert(candidate.provider.clone(), local);
                    }
                    if approval_held {
                        held.record(&route.position);
                    }
                    if policy.elastic && (approval_held || matches!(outcome, "conflict" | "provision_failed" | crate::managed::MODE_DENIED)) {
                        routes.resting.rest_task(&candidate.task_id);
                    }
                    if outcome == "launched" {
                        if let Some(slots) = allowance { *slots -= 1; }
                        batch.consume(candidate, &mut runtime.controller);
                        launched += 1;
                        current = current.map(|n| n.saturating_add(1));
                    } else if outcome == "stream_limit" && current.is_some_and(|n| n < cap) {
                        continue;
                    } else if !matches!(outcome, "conflict" | "peer_refill_unavailable" | "provider_held" | "provision_failed" | crate::managed::MODE_DENIED) {
                        stopped_early = true;
                        break;
                    }
                }
                runtime.cursor = if stopped_early {
                    None
                } else {
                    held.continuation(
                        launched,
                        routes.checks.exhausted() || checks.exhausted() || routes.rows_left == 0
                            || routes.deferred || approvals >= routing::CLASSIFICATIONS_PER_PHASE,
                    )
                };
                if launched > 0 && matches!(outcome, "conflict" | "peer_refill_unavailable" | "stream_limit" | "provider_held" | "project_budget" | crate::managed::MODE_DENIED) {
                    "launched"
                } else {
                    outcome
                }
            } else {
                "ledger_error"
            }
        }
        (_, Some(_), Some(_), Some(0)) if routes.empty_backlog => "empty_backlog_paused",
        _ => "idle",
    };
    let refresh = automatic && !invalidate_plan
        && (launched > 0
            || current != active
            || ram != snapshot.current_ram_pct
            || cpu != snapshot.current_cpu_pct);
    let active = current;
    // Re-read the queue after claims so the hook sees the new occupancy and
    // conflict keys, and only work that is still queued.
    let (mut snapshot, mut candidates) = if refresh {
        routes.burn_queued = false;
        let Some(updated) = local(dir, &t, &config, status, active, ram, cpu, open_prs, &mut routes).and_then(sanitize) else {
            clear(dir)?;
            return Ok(Outcome::Cleared);
        };
        let (snapshot, mut candidates) = updated;
        if let Some(pool) = &routes.budget {
            pool.limit(&mut candidates);
        }
        (snapshot, candidates)
    } else {
        (snapshot, candidates)
    };
    for provider in &held_providers {
        snapshot.provider_gates.remove(provider);
    }
    candidates.retain(|c| !held_providers.contains(&c.provider));
    let planned = planned.map(|n| if held_providers.is_empty() { n } else { n.min(launched + candidates.len()) });
    runtime.classifications = routes.classifications.finish_tick();
    // A stop can also be observed during a claim or the post-claim refresh.
    let estop_blocked = dispatch_status == crate::estop::BLOCKED || crate::estop::active(dir);
    // Preserve dispatch telemetry, but never republish a rejected plan to the hook.
    let invalid = invalidate_plan || estop_blocked;
    let (dispatch_status, candidates, planned) = if invalid {
        snapshot.provider_gates.clear();
        (if estop_blocked { crate::estop::BLOCKED } else { dispatch_status }, Vec::new(), Some(0))
    } else {
        (dispatch_status, candidates, planned)
    };
    let burn_active = !invalid && automatic
        && (routes.burn_queued || candidates.iter().any(|c| snapshot.burn_mode_providers.contains(&c.provider)));
    let final_scaling = crate::engine_limits_gate::refill_capacity_details(
        &t, &policy, burn_active, snapshot.current_ram_pct, snapshot.current_cpu_pct,
    );
    let final_cap = final_scaling.effective_slots;
    let effective_slots = snapshot.current_ram_pct.map(|_| final_cap);
    let headroom_slots = snapshot.current_ram_pct.map(|_| final_scaling.headroom_bonus_slots);
    let mut summary = json!({"dispatch_status":dispatch_status,"launched":launched,"enabled":true,
        "effective_slots":effective_slots,"effective_target_slots":effective_slots,"resource_headroom_slots":headroom_slots,
        "active_slots":active,"ram_pct":snapshot.current_ram_pct,"cpu_pct":snapshot.current_cpu_pct,
        "open_slots":active.map(|n|final_cap.saturating_sub(n)),"planned_refills":active.and(planned),"source":source});
    if !invalid && automatic {
        summary["burn_plan"] = json!(batch.published_plans());
    }
    summary["burn_active"] = json!(burn_active);
    summary["empty_backlog_paused"] = json!(dispatch_status == "empty_backlog_paused");
    summary["parallel_providers"] = json!(allowed_providers(&snapshot, &snapshot.burn_mode_providers));
    summary["serial_providers"] = json!(allowed_providers(&snapshot, &snapshot.serial_providers));
    if policy.elastic {
        summary["unlaunchable_projects"] = json!(routes.resting.project_ids());
    }
    for (key, value) in cached::capacity_settings(&t, &policy) {
        summary[key] = value;
    }
    let doc = json!({"observed_at":at.floor() as u64,"snapshot":snapshot,"candidates":candidates,"summary":summary});
    atomic(&dir.join(OUTPUT_FILE), &serde_json::to_vec(&doc)?, None)?;
    Ok(Outcome::Published)
}

#[cfg(test)]
#[path = "slot_refill_live_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "slot_refill_burn_mode_tests.rs"]
mod burn_mode_tests;
