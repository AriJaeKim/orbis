//! Local observations use one shared pool because backlog rows have no provider affinity.
use super::*;
use crate::toggles::{ToggleState, ToggleStore};
use crate::slot_refill_concurrency::{burn_raises_quota_cap, host_constrained, stream_concurrency};
use fw_core::pacing_concurrency::StreamConcurrency;
use fw_core::slot_refill::{ProviderGateDecision, SlotRefillPolicy, plan_refills};
use rusqlite::{Connection, OpenFlags};

#[path = "slot_refill_jobs.rs"]
mod jobs;
#[path = "slot_refill_summary.rs"]
mod cached;
pub(crate) use cached::summary;
use cached::allowed_providers;

const MAX_SCAN_ROWS: usize = 256;
const LOCAL_POOL: &str = "local";

fn settings(dir: &Path) -> Option<(ToggleState, SlotRefillPolicy, Value)> {
    let t = ToggleStore::new(dir).load().ok()?;
    let root = dir.parent()?;
    verify_dir_no_reparse(root).ok()?;
    let limits = fw_core::json::Limits::default();
    let config = match read(&root.join("config.json"), limits.max_bytes) {
        Ok(bytes) => fw_core::json::parse_strict(&bytes, limits).ok()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(_) => return None,
    };
    let policy = effective_policy(dir, &t, &config)?;
    Some((t, policy, config))
}

/// Scale-up needs both the config flag and the Auto Mode policy to allow it.
fn effective_policy(dir: &Path, t: &ToggleState, config: &Value) -> Option<SlotRefillPolicy> {
    let mut policy = fw_hooks::auto_refill::policy(config)?;
    if let Some(engine) = &t.engine_settings {
        engine.slot_refill.apply_to(&mut policy);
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
    dir.parent()
        .and_then(|root| {
            verify_dir_no_reparse(root).ok()?;
            let limits = fw_core::json::Limits::default();
            let config = match read(&root.join("config.json"), limits.max_bytes) {
                Ok(bytes) => fw_core::json::parse_strict(&bytes, limits).ok()?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
                Err(_) => return None,
            };
            effective_policy(dir, t, &config)
        })
        .unwrap_or_else(|| {
            let mut policy = SlotRefillPolicy::default();
            if let Some(engine) = &t.engine_settings {
                engine.slot_refill.apply_to(&mut policy);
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
use routing::Routes;

fn backlog(
    dir: &Path,
    t: &ToggleState,
    policy: Option<&SlotRefillPolicy>,
    automatic: bool,
    active: Option<usize>,
    routes: &mut Routes,
    input: &mut Input,
) -> Option<()> {
    use crate::storage::regular_exists_no_follow;
    let path = dir.join("backlog.sqlite3");
    if !regular_exists_no_follow(&path).ok()? {
        return Some(());
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        regular_exists_no_follow(&dir.join(format!("backlog.sqlite3{suffix}"))).ok()?;
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    db.busy_timeout(std::time::Duration::from_millis(100))
        .ok()?;
    let tx = db.transaction().ok()?;
    let mut keys = tx.prepare("SELECT DISTINCT worktree FROM backlog_items WHERE status='in_progress' AND worktree IS NOT NULL LIMIT ?").ok()?;
    input.snapshot.active_conflict_keys = keys
        .query_map([(MAX_KEYS + 1) as i64], |r| r.get(0))
        .ok()?
        .collect::<rusqlite::Result<_>>()
        .ok()?;
    use crate::workspace_lease::{workspace_key, workspace_keys_overlap};
    if input.snapshot.active_conflict_keys.len() > MAX_KEYS {
        return None;
    }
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
        ORDER BY priority,seq LIMIT ?3",
        )
        .ok()?;
    // Resume after the last probe even if its row was removed between ticks.
    let repos = routes.checks.repos.clone();
    let cursor = routes.cursor.take().unwrap_or_default();
    let rows = rows
        .query_map(rusqlite::params![cursor.0, cursor.1, routes.rows_left as i64], |row| {
            let id: String = row.get(0)?;
            let repo: String = row.get(4)?;
            let title: String = row.get(5)?;
            let notes: String = row.get(6)?;
            let mut branch: Option<String> = row.get(7)?;
            let head: Option<String> = row.get(10)?;
            let pr: bool = row.get(11)?;
            let mut path = row.get::<_, Option<String>>(2)?.filter(|s| !s.trim().is_empty());
            let provision = path.is_none();
            if provision && automatic && let Some(plan) = repos.plan(&repo, &id, branch.as_deref().filter(|s| !s.is_empty()), head.as_deref(), pr) {
                branch = Some(plan.branch);
                path = Some(plan.path);
            }
            let prompt = crate::backlog::refill_prompt(&row.get::<_, String>(9)?, &repo, branch.as_deref().unwrap_or_default(), &title, &notes);
            Ok((RefillCandidate {
                task_id: id,
                priority: match row.get::<_, String>(1)?.as_str() {
                    "P0" => 4,
                    "P1" => 3,
                    "P2" => 2,
                    _ => 1,
                },
                required_pool: LOCAL_POOL.into(),
                provider: String::new(),
                // Backlog rows have no trusted task kind or resource declaration.
                // Every automatic local worker can launch builds or tests.
                is_heavy_local: true,
                remote_eligible: false,
                conflict_key: path,
            }, provision, row.get::<_,bool>(12)?.then_some((repo, branch, head, pr)), prompt, row.get::<_,String>(3)?, (row.get(1)?, row.get(8)?)))
        }).ok()?;
    let mut skipped_for_capacity = false;
    let mut last_position = None;
    for row in rows {
        if routes.checks.exhausted() || input.candidates.len() >= MAX_CANDIDATES {
            break;
        }
        let (mut candidate, provision, imported, prompt, revision, position) = row.ok()?;
        routes.rows_left -= 1;
        last_position = Some(position.clone());
        let Some(path) = candidate.conflict_key.as_deref() else { continue };
        let Some(normalized) = normalize_conflict_key(path) else {
            continue;
        };
        if planner_keys.contains(&normalized)
            || !crate::backlog::retry_allowed(&tx, &candidate.task_id, chrono::Utc::now()).ok()?
        {
            continue;
        }
        let path = Path::new(path);
        if !busy.is_empty() {
            let key = workspace_key(path);
            if busy.iter().any(|other| workspace_keys_overlap(&key, other)) {
                continue;
            }
        }
        // Revalidate at claim time too, since a checkout can disappear after planning.
        let Some(provider) = routes.select(&candidate.task_id, &prompt, revision, position.clone(), &input.snapshot) else {
            continue;
        };
        if automatic
            && let Some(policy) = policy
            && active.is_some_and(|n| n >= candidate_capacity(t, policy, &input.snapshot, &provider))
        {
            skipped_for_capacity = true;
            routes.burn_queued |= input.snapshot.burn_mode_providers.contains(&provider);
            routes.selected.remove(&candidate.task_id);
            continue;
        }
        let checkout = provision || routes.checks.checkout(path).is_some_and(|verified| {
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
            continue;
        }
        routes.burn_queued |= input.snapshot.burn_mode_providers.contains(&provider);
        routes.cursor = None;
        candidate.provider = provider;
        input.candidates.push(candidate);
    }
    // Even rejected rows consume the tick budget, including during refresh,
    // unless a higher-priority valid candidate was skipped solely for capacity.
    if routes.rows_left == 0 && input.candidates.is_empty() && !skipped_for_capacity {
        routes.cursor = last_position;
    }
    Some(())
}

fn flag_not_false(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

fn reset_expired_or_invalid(value: &Value, now_epoch_secs: f64) -> bool {
    let epoch = &value["resets_at_epoch"];
    if !epoch.is_null() {
        let Some(ts) = epoch.as_f64().filter(|v| v.is_finite()) else {
            return true;
        };
        if ts <= now_epoch_secs {
            return true;
        }
    }
    let iso = &value["resets_at"];
    if !iso.is_null() {
        let Some(ts) = iso
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s.trim()).ok())
            .map(|dt| dt.timestamp() as f64)
        else {
            return true;
        };
        if ts <= now_epoch_secs {
            return true;
        }
    }
    false
}

fn invalid_usage(value: &Value, now_epoch_secs: f64) -> bool {
    flag_not_false(&value["reset_invalid"])
        || flag_not_false(&value["reset_passed"])
        || reset_expired_or_invalid(value, now_epoch_secs)
        || match &value["limit_reached"] {
            Value::Null | Value::Bool(false) => false,
            Value::String(s) => !s.trim().is_empty() && !s.trim().eq_ignore_ascii_case("none"),
            _ => true,
        }
}

fn meter_within_caps(meter: &Value, hard_cap: f64, five_h_cap: f64, now_epoch_secs: f64) -> bool {
    if invalid_usage(meter, now_epoch_secs) {
        return false;
    }
    let mut observed = false;
    for key in ["five_hour", "weekly", "seven_day", "primary", "secondary"] {
        let window = &meter[key];
        if window.is_null() {
            continue;
        }
        if !window.is_object() || invalid_usage(window, now_epoch_secs) {
            return false;
        }
        let cap = match key {
            "five_hour" => five_h_cap,
            "primary" | "secondary" if window["window_min"].as_f64() == Some(300.0) => five_h_cap,
            _ => hard_cap,
        };
        if !window["pct"]
            .as_f64()
            .is_some_and(|pct| (0.0..cap).contains(&pct))
        {
            return false;
        }
        observed = true;
    }
    observed
}

#[cfg(test)]
fn pacing_gate(status: &Value, modes: &Value, provider: &str) -> ProviderGateDecision {
    pacing_gate_with_toggles(status, modes, None, provider)
}

pub(crate) fn pacing_gate_with_toggles(
    status: &Value,
    modes: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
) -> ProviderGateDecision {
    use crate::web_host_routes::provider_name_aliases;
    let never_hold = crate::web_host_routes::never_hold(modes, toggles, provider);
    if crate::web_host_routes::held_with_modes(status, &Value::Null, toggles, provider, modes)
    {
        return ProviderGateDecision::Hold;
    }
    const DEFAULT_HARD_CAP_PCT: f64 = 85.0;
    let mut names = std::iter::once(provider).chain(
        provider_name_aliases(provider)
            .iter()
            .copied()
            .filter(|&k| k != provider),
    );
    let mut configured_cap: Option<f64> = None;
    let mut reserve: f64 = 0.0;
    if let Some(t) = toggles {
        for pacing in names.clone().filter_map(|k| t.provider_pacing.get(k)) {
            if pacing.validate().is_err() {
                return ProviderGateDecision::Hold;
            }
            if let Some(cap) = pacing.hard_cap_pct {
                configured_cap = Some(configured_cap.map_or(cap, |old| old.min(cap)));
            }
            reserve = reserve.max(pacing.reserve_5h_pct.unwrap_or_default());
        }
    }
    let burn = burn_raises_quota_cap(modes, toggles, provider);
    let hard_cap = configured_cap.unwrap_or(DEFAULT_HARD_CAP_PCT).min(if burn {
        100.0
    } else {
        DEFAULT_HARD_CAP_PCT
    });
    let five_h_cap = (100.0 - reserve).min(hard_cap);

    let now_epoch_secs = chrono::Utc::now().timestamp() as f64;
    let mut live = false;
    let mut step_down = false;
    for name in names.clone() {
        let meter = &status["meters"][name];
        if !meter.is_null() {
            if !meter.is_object()
                || meter["ok"] != true
                || flag_not_false(&meter["stale"])
                || !meter_within_caps(meter, hard_cap, five_h_cap, now_epoch_secs)
            {
                return ProviderGateDecision::Hold;
            }
            live = true;
        }
        let mode = &status["provider_pacing_modes"][name];
        step_down |= [
            mode,
            &meter["pacing_mode"],
            &modes["provider_pacing_modes"][name],
        ]
        .iter()
        .any(|m| matches!(m.as_str(), Some("slow" | "step_down")));
    }
    if step_down && !never_hold {
        return ProviderGateDecision::StepDown;
    }
    if live {
        return ProviderGateDecision::Allow;
    }
    // Only a live mode can supply evidence in the absence of all alias meters.
    if names.any(|name| {
        matches!(
            status["provider_pacing_modes"][name].as_str(),
            Some("normal" | "burn" | "catch_up")
        )
    }) {
        ProviderGateDecision::Allow
    } else {
        ProviderGateDecision::Hold
    }
}

fn pacing_modes(status: &Value, config: &Value, t: &ToggleState) -> Value {
    let mut modes = json!({"provider_pacing_modes":status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(&mut modes, config, Some(t));
    modes
}

#[allow(clippy::too_many_arguments)]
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
    let modes = pacing_modes(status, config, t);
    let mut gates = BTreeMap::new();
    for key in modes["provider_pacing_modes"]
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys())
        .map(String::as_str)
        .chain(["codex", "claude", "gemini", "antigravity"])
    {
        gates.insert(key.to_owned(), pacing_gate_with_toggles(status, &modes, Some(t), key));
    }
    let mut input = Input {
        snapshot: SlotSnapshot {
            active_slots_per_pool: active.map(|n| (LOCAL_POOL.into(), n)).into_iter().collect(),
            active_slots_per_host: active.map(|n| (LOCAL_POOL.into(), n)).into_iter().collect(),
            current_ram_pct: ram,
            current_cpu_pct: cpu,
            active_heavy_local: (routes.sample_heavy)()?,
            provider_gates: gates,
            burn_mode_providers: Default::default(),
            serial_providers: Default::default(),
            active_conflict_keys: Default::default(),
            open_prs_count: open_prs,
        },
        candidates: vec![],
    };
    let policy = effective_policy(dir, t, config);
    let constrained = policy.as_ref().is_some_and(|p| host_constrained(p, ram, cpu));
    let now = chrono::Utc::now();
    for provider in input.snapshot.provider_gates.keys().chain(t.providers.keys()) {
        let group = match stream_concurrency(status, &modes, routes.providers, Some(t), provider, constrained, now) {
            StreamConcurrency::Parallel => &mut input.snapshot.burn_mode_providers,
            StreamConcurrency::Serial => &mut input.snapshot.serial_providers,
            StreamConcurrency::Normal => continue,
        };
        group.insert(provider.clone());
    }
    backlog(dir, t, policy.as_ref(), automatic_refill(t), active, routes, &mut input)?;
    Some(input)
}

fn automatic_refill(t: &ToggleState) -> bool {
    t.engine_settings.as_ref().is_some_and(|e| e.slot_refill.enabled)
}

fn candidate_capacity(
    t: &ToggleState,
    policy: &SlotRefillPolicy,
    snapshot: &SlotSnapshot,
    provider: &str,
) -> usize {
    let cap = crate::engine_limits_gate::refill_capacity(
        t,
        policy,
        snapshot.burn_mode_providers.contains(provider),
        snapshot.current_ram_pct,
        snapshot.current_cpu_pct,
    );
    if snapshot.serial_providers.contains(provider) { cap.min(1) } else { cap }
}

// Dispatch uses task ID order, while the scan resumes by priority and sequence.
#[derive(Default)]
struct HeldCursor {
    max_held: Option<(String, i64)>,
}

impl HeldCursor {
    fn record(&mut self, position: &(String, i64)) {
        self.max_held = self.max_held.take().max(Some(position.clone()));
    }

    fn continuation(&self, launched: usize, exhausted: bool) -> Option<(String, i64)> {
        if launched == 0 && exhausted { self.max_held.clone() } else { None }
    }
}

pub(crate) struct SlotRefillRuntime {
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
}

impl SlotRefillRuntime {
    #[cfg(test)]
    pub(crate) fn new(store: crate::auto_policy::AutoPolicyStore) -> Self {
        // Cargo and concurrent host builds must not occupy fixture slots.
        Self { sample_heavy: || Some(0), sample_cpu: || None, ..Self::with_providers(store, Value::Null) }
    }

    pub(crate) fn with_providers(store: crate::auto_policy::AutoPolicyStore, providers: Value) -> Self {
        Self {
            failover: None,
            sample_heavy: jobs::sample,
            sample_cpu: crate::host::sample_cpu_pct,
            telemetry: None,
            store,
            providers,
            cursor: None,
            queue: Default::default(),
            worktrees: None,
            pr_snapshot: None,
            repos: Default::default(),
        }
    }
}

pub(crate) fn tick(
    runtime: &mut SlotRefillRuntime,
    status: &Value,
    status_observed_at: Option<f64>,
    mut sample_prompts: impl FnMut() -> Option<usize>,
    sessions: Option<&crate::runner::SessionService>,
    mut sample_ram: impl FnMut() -> Option<f64>,
) -> io::Result<Outcome> {
    let dir = runtime.store.state_dir();
    crate::execution_journal::reconcile(dir)?;
    if let Some(svc) = sessions {
        let store = svc.thread_store().lock().map_err(|_| io::Error::other("store poisoned"))?.clone();
        if crate::backlog::reconcile_refills(&store)?.interrupted {
            svc.recover_completions().map_err(io::Error::other)?;
        }
    }
    let now = epoch_now();
    // Both states invalidate the hook file. summary() distinguishes config errors.
    let Some((t, policy, config)) = settings(dir).filter(|(_, p, _)| p.enabled) else {
        clear(dir)?;
        return Ok(Outcome::Cleared);
    };
    let mut ram = sample_ram();
    let telemetry = runtime.telemetry.clone();
    let cached_cpu = || telemetry.as_ref().and_then(|t| t.host_load().1);
    let mut cpu = cached_cpu().or_else(runtime.sample_cpu);
    let active = sample_prompts().and_then(|count| match sessions {
        Some(svc) => count.checked_add(svc.refill_delegate_count(None)?),
        None => Some(count),
    });
    let automatic = automatic_refill(&t);
    let mut routes = Routes::with_store(runtime.store.clone(), &t, status, &runtime.providers, sessions);
    routes.sample_heavy = runtime.sample_heavy;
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
    let open_prs = live_open_prs_count(runtime.pr_snapshot.as_ref(), dir);
    let sample = (!automatic)
        .then(|| fresh_input(dir, now))
        .flatten()
        .and_then(|(raw, at)| Some((sanitize(raw)?, at, "external_input")))
        .or_else(|| {
            let at = status_observed_at?;
            if !status["error"].is_null() || !(0.0..=MAX_INPUT_AGE_S).contains(&(now - at)) {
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
    let candidates = if stopped { Vec::new() } else { candidates };
    let assignments = plan_refills(&policy, &snapshot, &candidates).assignments;

    let burn_mode = candidates.iter().any(|c| snapshot.burn_mode_providers.contains(&c.provider));
    let cap = crate::engine_limits_gate::refill_capacity(
        &t, &policy, automatic && burn_mode, snapshot.current_ram_pct, snapshot.current_cpu_pct,
    );
    let planned = active.map(|n| assignments.len().min(cap.saturating_sub(n)));
    let mut current = active;
    let mut launched = 0;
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
                let mut queue: Vec<_> = candidates.iter().collect();
                queue.sort_by_key(|c| (std::cmp::Reverse(c.priority), &c.task_id));
                let mut checks = crate::worktrees::RefillChecks::default();
                checks.repos = runtime.repos.clone();
                let mut held = HeldCursor::default();
                let mut stopped_early = false;
                for candidate in queue {
                    if checks.exhausted() || launched >= planned {
                        break;
                    }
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
                    let Some(route) = routes.selected.get(&candidate.task_id) else {
                        continue;
                    };
                    if !routes.available(&candidate.provider) {
                        continue;
                    }
                    let mut approval_held = false;
                    outcome = db
                        .refill_checked(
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
                                    let modes = pacing_modes(status, &config, settings);
                                    if pacing_gate_with_toggles(status, &modes, Some(settings), &candidate.provider)
                                        != ProviderGateDecision::Allow
                                    {
                                        return Err("provider_held");
                                    }
                                    fresh = effective_policy(dir, settings, &config)
                                        .filter(|p| p.enabled)
                                        .ok_or("refill_disabled")?;
                                    let concurrency = stream_concurrency(
                                        status, &modes, routes.providers, Some(settings), &candidate.provider,
                                        host_constrained(&fresh, ram, cpu), chrono::Utc::now(),
                                    );
                                    let burn = concurrency == StreamConcurrency::Parallel;
                                    let cap = crate::engine_limits_gate::refill_capacity(
                                        settings, &fresh, burn, ram, cpu,
                                    );
                                    let slow = concurrency == StreamConcurrency::Serial;
                                    (&fresh, if slow { cap.min(1) } else { cap }, slow)
                                } else {
                                    ram = sample_ram();
                                    cpu = cached_cpu().or(cpu);
                                    let live_cap = crate::engine_limits_gate::refill_capacity(
                                        &t, &policy, snapshot.burn_mode_providers.contains(&candidate.provider), ram, cpu,
                                    );
                                    let slow = snapshot.serial_providers.contains(&candidate.provider);
                                    (&policy, if slow { live_cap.min(1) } else { live_cap }, slow)
                                };
                                current = sample_prompts().and_then(|n| n.checked_add(delegates));
                                if slow {
                                    current = current.and_then(|n| {
                                        let workers = crate::execution_journal::worker::active_count(dir).ok()?;
                                        n.checked_add(workers)
                                    });
                                }
                                crate::engine_limits_gate::admit_refill(limits, cap, current, ram, cpu)
                            },
                            svc,
                            &candidate.provider,
                            (&route.model, route.effort),
                            &route.revision,
                            runtime.failover.as_deref(),
                            |prompt, settings| {
                                approval_held = !routes.admission(settings, prompt).is_some_and(|policy| {
                                    policy.allows_endpoint(&candidate.provider)
                                        && (!policy.claude_ml_context_isolation
                                            || !policy.ml_isolation()
                                            || crate::runner::targets::ml_target(&candidate.provider, &route.model))
                                });
                                !approval_held
                            },
                        )
                        .unwrap_or("ledger_error");
                    if approval_held {
                        held.record(&route.position);
                    }
                    if outcome == "launched" {
                        launched += 1;
                        current = current.map(|n| n.saturating_add(1));
                    } else if outcome == "stream_limit" && current.is_some_and(|n| n < cap) {
                        continue;
                    } else if !matches!(outcome, "conflict" | "provider_held" | "provision_failed") {
                        stopped_early = true;
                        break;
                    }
                }
                runtime.cursor = if stopped_early {
                    None
                } else {
                    held.continuation(
                        launched, routes.checks.exhausted() || checks.exhausted() || routes.rows_left == 0,
                    )
                };
                if launched > 0 && matches!(outcome, "conflict" | "stream_limit" | "provider_held") {
                    "launched"
                } else {
                    outcome
                }
            } else {
                "ledger_error"
            }
        }
        _ => "idle",
    };
    let refresh = automatic
        && (launched > 0
            || current != active
            || ram != snapshot.current_ram_pct
            || cpu != snapshot.current_cpu_pct);
    let active = current;
    // Re-read the queue after claims so the hook sees the new occupancy and
    // conflict keys, and only work that is still queued.
    let (snapshot, candidates) = if refresh {
        routes.burn_queued = false;
        let Some(updated) = local(dir, &t, &config, status, active, ram, cpu, open_prs, &mut routes).and_then(sanitize) else {
            clear(dir)?;
            return Ok(Outcome::Cleared);
        };
        updated
    } else {
        (snapshot, candidates)
    };
    // A stop can also be observed during a claim or the post-claim refresh.
    let estop_blocked = dispatch_status == crate::estop::BLOCKED || crate::estop::active(dir);
    let (dispatch_status, candidates, planned) = if estop_blocked {
        (crate::estop::BLOCKED, Vec::new(), Some(0))
    } else {
        (dispatch_status, candidates, planned)
    };
    let burn_active = !estop_blocked
        && automatic
        && (routes.burn_queued
            || candidates
                .iter()
                .any(|c| snapshot.burn_mode_providers.contains(&c.provider)));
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
    summary["burn_active"] = json!(burn_active);
    summary["parallel_providers"] = json!(allowed_providers(&snapshot, &snapshot.burn_mode_providers));
    summary["serial_providers"] = json!(allowed_providers(&snapshot, &snapshot.serial_providers));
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
