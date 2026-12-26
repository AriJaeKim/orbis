//! Deterministic worker budgets for projects that share one refill ceiling.
//!
//! Budgets only gate new starts. A project above its budget keeps its running
//! workers and shrinks as they finish.
#![forbid(unsafe_code)]

use crate::host_guards::{host_matches, valid_host};
use crate::remote_refill::{HostCapacity, HostRejection};
use crate::slot_refill::MAX_ENGINE_COUNT;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeMap;

pub const MAX_PROJECT_POOLS: usize = 64;
pub const MAX_PROJECT_ID_BYTES: usize = 128;
pub const MAX_LABEL_BYTES: usize = 128;
pub const MAX_PREFERRED_HOSTS: usize = 32;
pub const MAX_PRIORITY_WEIGHT: u32 = 10_000;
pub const DEFAULT_PRIORITY_WEIGHT: u32 = 100;
/// Names the computer that runs the refill loop, in host lists and `preferred_hosts`.
pub const LOCAL_HOST: &str = "local";

fn enabled() -> bool {
    true
}

fn default_weight() -> u32 {
    DEFAULT_PRIORITY_WEIGHT
}

/// Controls when automatic slot refill admits new work for a project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefillMode {
    /// Refill whenever any provider is allowed and slots are available.
    #[default]
    Always,
    /// Refill only on providers in explicit burn mode or behind weekly pace (`CatchUp`).
    BurnUntilOnPace,
}

impl RefillMode {
    /// The default is left out of saved and synced settings. 0.6.0 does not know this field,
    /// and config sync refuses a configuration that it cannot reproduce exactly.
    fn is_always(&self) -> bool {
        *self == Self::Always
    }
}

/// One project's share of the refill ceiling, saved under `slot_refill.project_pools`.
/// Saved values tolerate future fields. The toggles route rejects unknown ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPool {
    /// A repository name (`orbis`) or full slug (`owner/orbis`), in lower case.
    pub project_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    /// Reserved while the project has work.
    #[serde(default)]
    pub min_workers: u32,
    /// None lets the project stretch to the global ceiling.
    #[serde(default)]
    pub max_workers: Option<u32>,
    #[serde(default = "default_weight")]
    pub priority_weight: u32,
    #[serde(default = "enabled")]
    pub stretch_enabled: bool,
    /// Empty allows any healthy host. Otherwise only these hosts are used.
    #[serde(default)]
    pub preferred_hosts: Vec<String>,
    /// Controls whether automatic refill runs normally or only while burning/catching up.
    #[serde(default, skip_serializing_if = "RefillMode::is_always")]
    pub refill_mode: RefillMode,
}

impl ProjectPool {
    pub fn new(project_id: impl Into<String>) -> Self {
        Self {
            project_id: project_id.into(),
            label: String::new(),
            enabled: true,
            min_workers: 0,
            max_workers: None,
            priority_weight: DEFAULT_PRIORITY_WEIGHT,
            stretch_enabled: true,
            preferred_hosts: Vec::new(),
            refill_mode: RefillMode::Always,
        }
    }

    fn valid(&self) -> bool {
        let id = &self.project_id;
        !id.is_empty()
            && id.len() <= MAX_PROJECT_ID_BYTES
            && id.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-' | b'/')
            })
            && id.split('/').all(|part| !part.is_empty())
            && self.label.len() <= MAX_LABEL_BYTES
            && !self.label.chars().any(char::is_control)
            && self.min_workers <= MAX_ENGINE_COUNT
            && self
                .max_workers
                .is_none_or(|max| (self.min_workers.max(1)..=MAX_ENGINE_COUNT).contains(&max))
            && (1..=MAX_PRIORITY_WEIGHT).contains(&self.priority_weight)
            && self.preferred_hosts.len() <= MAX_PREFERRED_HOSTS
            && self.preferred_hosts.iter().all(|host| valid_host(host))
    }

    /// `names` are the ID and label of one host. Full names and first DNS labels both match.
    pub fn allows_host(&self, names: &[&str]) -> bool {
        self.preferred_hosts.is_empty()
            || self.preferred_hosts.iter().any(|want| host_matches(want, names))
    }
}

/// Validate a complete list. IDs must be unique.
pub fn valid_pools(pools: &[ProjectPool]) -> bool {
    pools.len() <= MAX_PROJECT_POOLS
        && pools.iter().all(ProjectPool::valid)
        && pools.iter().enumerate().all(|(i, pool)| {
            pools[..i]
                .iter()
                .all(|other| other.project_id != pool.project_id)
        })
}

/// Map a backlog repository to its pool. A full slug wins over a bare name, and
/// a repository without a pool is its own project.
pub fn project_for_repo(pools: &[ProjectPool], repo: &str) -> String {
    let repo = repo.trim().to_ascii_lowercase();
    let repo = repo.trim_end_matches(".git").trim_end_matches('/');
    let name = repo.rsplit('/').next().unwrap_or(repo);
    [repo, name]
        .into_iter()
        .find(|key| pools.iter().any(|pool| pool.project_id == *key))
        .unwrap_or(repo)
        .to_owned()
}

/// Live automatic workers and queued tasks of one project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ProjectLoad {
    pub active: usize,
    pub queued: usize,
}

#[derive(Debug, Clone)]
pub struct ElasticInput<'a> {
    pub pools: &'a [ProjectPool],
    /// Keyed by [`project_for_repo`].
    pub loads: &'a BTreeMap<String, ProjectLoad>,
    /// Ceiling for all workers on this computer.
    pub max_active_streams: usize,
    /// Running work that belongs to no project, such as prompts and manual delegates.
    pub unattributed_active: usize,
    pub ram_pct: Option<f64>,
    pub max_ram_pct: f64,
    pub cpu_gated: bool,
    /// New workers the providers may take now. Zero holds every start.
    pub provider_headroom: usize,
    /// New workers burn-eligible (`burn` or `CatchUp`) providers may take now.
    /// None falls back to `provider_headroom`.
    pub burn_provider_headroom: Option<usize>,
    /// Includes [`LOCAL_HOST`]. Capacity that is stale or missing blocks a host.
    pub hosts: &'a [HostCapacity],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolReason {
    Disabled,
    NoDemand,
    DemandMet,
    AtMaxWorkers,
    StretchDisabled,
    GlobalLimit,
    /// More workers run than the budget allows. They finish normally.
    Draining,
    RamGated,
    CpuGated,
    ProviderHeld,
    /// None of the project's preferred hosts can take work.
    NoEligibleHost,
    /// Queued tasks cannot start, for example because they need approval or have no
    /// usable checkout. Other projects use the share until the next retry.
    NoLaunchableWork,
    /// Zero new claimable backlog work; refill paused to avoid churn.
    EmptyBacklogPaused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElasticReason {
    Ok,
    RamGated,
    RamUnknown,
    CpuGated,
    ProviderHeld,
    GlobalLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostWorkers {
    pub host_id: String,
    pub workers: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectBudget {
    pub project_id: String,
    /// False for work whose repository has no saved pool.
    pub configured: bool,
    pub active_workers: usize,
    pub queued_demand: usize,
    /// Workers the project may hold now.
    pub allocated_budget: usize,
    /// Part of the budget above `min_workers`.
    pub stretched_slots: usize,
    /// Workers that may start now. Slots still held by draining work are excluded.
    pub new_starts: usize,
    /// Whether this computer is one of the project's hosts.
    pub runs_locally: bool,
    /// Recommended hosts for `new_starts`.
    pub placements: Vec<HostWorkers>,
    pub unplaced_slots: usize,
    pub reason: PoolReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElasticBudgets {
    pub global_available_slots: usize,
    pub ram_gated: bool,
    pub reason: ElasticReason,
    pub projects: Vec<ProjectBudget>,
}

impl ElasticBudgets {
    pub fn project(&self, id: &str) -> Option<&ProjectBudget> {
        self.projects.iter().find(|project| project.project_id == id)
    }
}

/// Sum that stops at `usize::MAX`.
fn total(counts: impl IntoIterator<Item = usize>) -> usize {
    counts.into_iter().fold(0, usize::saturating_add)
}

/// Raise `alloc` toward `cap` by at most `slots`. Each slot goes to the entry with
/// the highest `weight / (granted + 1)`, and ties go to the first entry.
/// Entries with `is_burn[i]` only consume `burn_left` once `alloc[i] >= active[i]`.
/// Grants at most [`MAX_ENGINE_COUNT`] slots, the largest ceiling settings accept, because
/// the loop runs once per slot.
fn share_by_weight(
    alloc: &mut [usize],
    cap: &[usize],
    weight: &[u32],
    is_burn: &[bool],
    active: &[usize],
    slots: usize,
    burn_left: &mut usize,
) {
    let mut slots = slots.min(MAX_ENGINE_COUNT as usize);
    let mut granted = vec![0u64; alloc.len()];
    while slots > 0 {
        let mut best: Option<usize> = None;
        for i in 0..alloc.len() {
            let burn_blocked = is_burn[i] && alloc[i] >= active[i] && *burn_left == 0;
            if alloc[i] < cap[i]
                && !burn_blocked
                && best.is_none_or(|b| {
                    u128::from(weight[i]) * u128::from(granted[b] + 1)
                        > u128::from(weight[b]) * u128::from(granted[i] + 1)
                })
            {
                best = Some(i);
            }
        }
        let Some(i) = best else { return };
        if is_burn[i] && alloc[i] >= active[i] {
            *burn_left = burn_left.saturating_sub(1);
        }
        alloc[i] += 1;
        granted[i] += 1;
        slots -= 1;
    }
}

/// Scale reservations to `slots` by largest remainder when they do not all fit.
fn fit_floors(floors: &mut [usize], slots: usize) {
    let total: u128 = floors.iter().map(|n| *n as u128).sum();
    if total <= slots as u128 {
        return;
    }
    let mut rest = Vec::with_capacity(floors.len());
    let mut left = slots;
    for (i, floor) in floors.iter_mut().enumerate() {
        let scaled = *floor as u128 * slots as u128;
        *floor = (scaled / total) as usize;
        left -= *floor;
        rest.push((Reverse(scaled % total), i));
    }
    rest.sort_unstable();
    for (_, i) in rest.into_iter().take(left) {
        floors[i] += 1;
    }
}

struct Entry<'a> {
    pool: std::borrow::Cow<'a, ProjectPool>,
    configured: bool,
    load: ProjectLoad,
    local: bool,
    floor: usize,
    cap: usize,
    target: usize,
    starts: usize,
    /// Part of `target` for workers this computer already runs.
    kept: usize,
    /// Local starts are held, but another allowed host has room.
    remote: bool,
    /// Project uses `BurnUntilOnPace` and no provider is currently burn/catch-up eligible.
    burn_held: bool,
}

/// Reserve floors, then share the rest of `slots` by weight, keeping total burn-only growth
/// above active workers within `burn_headroom`.
fn set_targets(entries: &mut [&mut Entry<'_>], slots: usize, burn_headroom: usize) {
    let mut targets: Vec<_> = entries.iter().map(|e| e.floor).collect();
    let is_burn: Vec<_> = entries
        .iter()
        .map(|e| e.pool.refill_mode == RefillMode::BurnUntilOnPace)
        .collect();
    let active: Vec<_> = entries.iter().map(|e| e.load.active).collect();
    let mut burn_new_floors: Vec<usize> = entries
        .iter()
        .zip(&is_burn)
        .map(|(e, &burn)| if burn { e.floor.saturating_sub(e.load.active) } else { 0 })
        .collect();
    if total(burn_new_floors.iter().copied()) > burn_headroom {
        fit_floors(&mut burn_new_floors, burn_headroom);
        for ((target, entry), extra) in targets.iter_mut().zip(entries.iter()).zip(burn_new_floors) {
            if entry.pool.refill_mode == RefillMode::BurnUntilOnPace {
                *target = entry.floor.min(entry.load.active).saturating_add(extra);
            }
        }
    }
    fit_floors(&mut targets, slots);
    let left = slots.saturating_sub(total(targets.iter().copied()));
    let caps: Vec<_> = entries
        .iter()
        .zip(&targets)
        .map(|(e, floor)| if e.pool.stretch_enabled { e.cap } else { *floor })
        .collect();
    let weights: Vec<_> = entries.iter().map(|e| e.pool.priority_weight).collect();
    let used_burn = total(
        entries
            .iter()
            .zip(&targets)
            .filter(|(e, _)| e.pool.refill_mode == RefillMode::BurnUntilOnPace)
            .map(|(e, &t)| t.saturating_sub(e.load.active)),
    );
    let mut burn_left = burn_headroom.saturating_sub(used_burn);
    share_by_weight(&mut targets, &caps, &weights, &is_burn, &active, left, &mut burn_left);
    for (entry, target) in entries.iter_mut().zip(targets) {
        entry.target = target;
    }
}

/// Start only into slots that are free now, filling reservations first, while keeping total
/// `BurnUntilOnPace` starts within `burn_headroom`.
fn set_starts(entries: &mut [&mut Entry<'_>], slots: usize, burn_headroom: usize) {
    let weights: Vec<_> = entries.iter().map(|e| e.pool.priority_weight).collect();
    let is_burn: Vec<_> = entries
        .iter()
        .map(|e| e.pool.refill_mode == RefillMode::BurnUntilOnPace)
        .collect();
    let zeros = vec![0; entries.len()];
    let wants: Vec<_> = entries
        .iter()
        .map(|e| e.target.saturating_sub(e.load.active))
        .collect();
    let owed: Vec<_> = entries
        .iter()
        .zip(&wants)
        .map(|(e, want)| e.floor.saturating_sub(e.load.active).min(*want))
        .collect();
    let mut starts = vec![0; entries.len()];
    let mut burn_left = burn_headroom;
    share_by_weight(&mut starts, &owed, &weights, &is_burn, &zeros, slots, &mut burn_left);
    let left = slots.saturating_sub(total(starts.iter().copied()));
    share_by_weight(&mut starts, &wants, &weights, &is_burn, &zeros, left, &mut burn_left);
    for (entry, count) in entries.iter_mut().zip(starts) {
        entry.starts = count;
    }
}

struct HostSlots<'a> {
    host: &'a HostCapacity,
    left: usize,
    ram: f64,
}

/// Put each start on the allowed host with the most free slots, then the least RAM in use.
fn place(pool: &ProjectPool, count: usize, hosts: &mut [HostSlots<'_>]) -> Vec<HostWorkers> {
    let mut placed = BTreeMap::<&str, usize>::new();
    for _ in 0..count {
        let Some(slot) = hosts
            .iter_mut()
            .filter(|h| h.left > 0 && pool.allows_host(&[&h.host.host_id, &h.host.label]))
            .min_by(|a, b| {
                b.left
                    .cmp(&a.left)
                    .then(a.ram.total_cmp(&b.ram))
                    .then_with(|| a.host.host_id.cmp(&b.host.host_id))
            })
        else {
            break;
        };
        slot.left -= 1;
        *placed.entry(&slot.host.host_id).or_default() += 1;
    }
    placed
        .into_iter()
        .map(|(host_id, workers)| HostWorkers { host_id: host_id.to_owned(), workers })
        .collect()
}

/// Compute every project's budget. The result depends only on the input values.
///
/// Projects that may run on this computer share its ceiling and its RAM, CPU and
/// provider gates. Projects restricted to other hosts never take a local slot;
/// their budget follows the free slots of those hosts. While the RAM or CPU gate is
/// closed, projects that may also run elsewhere share those remote slots.
pub fn allocate_elastic_budgets(input: &ElasticInput<'_>) -> ElasticBudgets {
    let ram_known = input.ram_pct.is_some_and(|pct| (0.0..=100.0).contains(&pct));
    let ram_open = (0.0..=100.0).contains(&input.max_ram_pct)
        && input
            .ram_pct
            .is_some_and(|pct| (0.0..input.max_ram_pct).contains(&pct));
    let gated = !ram_open || input.cpu_gated;
    let held = gated || input.provider_headroom == 0;
    let burn_headroom = input
        .burn_provider_headroom
        .unwrap_or(input.provider_headroom)
        .min(input.provider_headroom);

    let local = input.hosts.iter().find(|h| h.host_id == LOCAL_HOST);
    let local_names = [LOCAL_HOST, local.map_or(LOCAL_HOST, |h| h.label.as_str())];
    let mut pools: BTreeMap<&str, Entry<'_>> = BTreeMap::new();
    for (pool, configured) in input.pools.iter().map(|p| (Some(p), true)).chain([(None, false)]) {
        let ids: Vec<&str> = match pool {
            Some(pool) => vec![&pool.project_id],
            None => input.loads.keys().map(String::as_str).collect(),
        };
        for id in ids {
            pools.entry(id).or_insert_with(|| {
                let pool = pool.map_or_else(
                    || std::borrow::Cow::Owned(ProjectPool::new(id)),
                    std::borrow::Cow::Borrowed,
                );
                let load = input.loads.get(id).copied().unwrap_or_default();
                let burn_held = pool.refill_mode == RefillMode::BurnUntilOnPace && burn_headroom == 0;
                let cap = if !pool.enabled {
                    0
                } else {
                    let demand = if burn_held { load.active } else { load.active.saturating_add(load.queued) };
                    demand.min(pool.max_workers.map_or(usize::MAX, |max| max as usize))
                };
                Entry {
                    configured,
                    load,
                    local: pool.allows_host(&local_names),
                    floor: cap.min(pool.min_workers as usize),
                    cap,
                    target: 0,
                    starts: 0,
                    kept: 0,
                    remote: false,
                    burn_held,
                    pool,
                }
            });
        }
    }
    let mut entries: Vec<_> = pools.into_values().collect();

    let running = total(entries.iter().map(|e| e.load.active));
    let free = input
        .max_active_streams
        .saturating_sub(input.unattributed_active.saturating_add(running));
    // Paused and remote-only projects keep the slots their running workers occupy.
    let occupied = entries
        .iter()
        .filter(|e| !e.pool.enabled || !e.local)
        .map(|e| e.load.active)
        .fold(input.unattributed_active, usize::saturating_add);
    let mut here: Vec<_> = entries.iter_mut().filter(|e| e.local && e.pool.enabled).collect();
    set_targets(&mut here, input.max_active_streams.saturating_sub(occupied), burn_headroom);
    if held {
        for entry in &mut here {
            entry.target = entry.target.min(entry.load.active);
        }
    }
    set_starts(
        &mut here,
        if held { 0 } else { free.min(input.provider_headroom) },
        if held { 0 } else { burn_headroom },
    );

    let mut hosts: Vec<_> = input
        .hosts
        .iter()
        .filter_map(|host| {
            let room = host.headroom();
            let blocked: Option<HostRejection> = room.blocked_by;
            blocked.is_none().then_some(HostSlots {
                host,
                left: room.remaining_job_slots.unwrap_or_default(),
                ram: room.projected_ram_used_pct.unwrap_or(100.0),
            })
        })
        .collect();
    if gated {
        hosts.retain(|h| h.host.host_id != LOCAL_HOST);
    }
    let remote_free = if input.provider_headroom == 0 {
        0
    } else {
        total(hosts.iter().filter(|h| h.host.host_id != LOCAL_HOST).map(|h| h.left))
            .min(input.provider_headroom)
    };
    for entry in entries.iter_mut().filter(|e| e.local && e.pool.enabled) {
        entry.remote = gated
            && remote_free > 0
            && hosts.iter().any(|h| {
                h.host.host_id != LOCAL_HOST
                    && h.left > 0
                    && entry.pool.allows_host(&[&h.host.host_id, &h.host.label])
            });
        entry.kept = entry.target;
    }
    let local_burn_starts = total(
        entries
            .iter()
            .filter(|e| e.local && !e.remote && e.pool.refill_mode == RefillMode::BurnUntilOnPace)
            .map(|e| e.starts),
    );
    let away_burn_headroom = burn_headroom.saturating_sub(local_burn_starts);
    let mut away: Vec<_> =
        entries.iter_mut().filter(|e| e.pool.enabled && (!e.local || e.remote)).collect();
    let away_active = total(away.iter().map(|e| e.load.active));
    set_targets(&mut away, remote_free.saturating_add(away_active), away_burn_headroom);
    set_starts(&mut away, remote_free, away_burn_headroom);

    // Restricted projects choose first, so flexible ones do not take their only hosts.
    let mut order: Vec<_> = (0..entries.len()).collect();
    order.sort_by_key(|&i| entries[i].pool.preferred_hosts.is_empty());
    let mut placements = vec![Vec::new(); entries.len()];
    for i in order {
        placements[i] = place(&entries[i].pool, entries[i].starts, &mut hosts);
    }

    let burn_allocated = total(
        entries
            .iter()
            .filter(|e| e.pool.refill_mode == RefillMode::BurnUntilOnPace)
            .map(|e| e.starts),
    );
    debug_assert!(burn_allocated <= burn_headroom);
    let mut reserved = 0_usize;
    let projects = entries
        .into_iter()
        .zip(placements)
        .map(|(mut e, placements)| {
            let placed = total(placements.iter().map(|p| p.workers));
            let short = e.starts.saturating_sub(placed);
            let mut unplaced = short;
            if !e.local || e.remote {
                // Without a host there is nowhere to start, so there is no budget either.
                e.starts = placed;
                e.target = e.target.min(e.load.active.saturating_add(placed)).max(e.kept);
                unplaced = 0;
            } else {
                reserved = reserved.saturating_add(e.starts);
            }
            let reason = if !e.pool.enabled {
                PoolReason::Disabled
            } else if e.load.active > e.target {
                PoolReason::Draining
            } else if e.load.queued == 0 {
                if e.pool.refill_mode == RefillMode::BurnUntilOnPace {
                    PoolReason::EmptyBacklogPaused
                } else if e.load.active == 0 {
                    PoolReason::NoDemand
                } else {
                    PoolReason::DemandMet
                }
            } else if e.starts >= e.load.queued {
                PoolReason::DemandMet
            } else if e
                .pool
                .max_workers
                .is_some_and(|max| e.load.active.saturating_add(e.starts) >= max as usize)
            {
                PoolReason::AtMaxWorkers
            } else if input.provider_headroom == 0
                || e.burn_held
                || (e.pool.refill_mode == RefillMode::BurnUntilOnPace && burn_allocated >= burn_headroom)
            {
                PoolReason::ProviderHeld
            } else if !e.local {
                PoolReason::NoEligibleHost
            } else if !e.pool.stretch_enabled && e.target >= e.floor {
                PoolReason::StretchDisabled
            } else if e.remote && e.starts == 0 {
                // Another host has room, so this computer's gate is not what holds the project.
                if short > 0 { PoolReason::NoEligibleHost } else { PoolReason::GlobalLimit }
            } else if !ram_open {
                PoolReason::RamGated
            } else if input.cpu_gated {
                PoolReason::CpuGated
            } else {
                PoolReason::GlobalLimit
            };
            ProjectBudget {
                configured: e.configured,
                active_workers: e.load.active,
                queued_demand: e.load.queued,
                allocated_budget: e.target,
                stretched_slots: e.target.saturating_sub(e.pool.min_workers as usize),
                new_starts: e.starts,
                runs_locally: e.local,
                placements,
                unplaced_slots: unplaced,
                reason,
                project_id: e.pool.project_id.clone(),
            }
        })
        .collect();
    debug_assert!(reserved <= free);
    ElasticBudgets {
        global_available_slots: if held { 0 } else { free },
        ram_gated: !ram_open,
        reason: if !ram_known {
            ElasticReason::RamUnknown
        } else if !ram_open {
            ElasticReason::RamGated
        } else if input.cpu_gated {
            ElasticReason::CpuGated
        } else if input.provider_headroom == 0 {
            ElasticReason::ProviderHeld
        } else if free == 0 {
            ElasticReason::GlobalLimit
        } else {
            ElasticReason::Ok
        },
        projects,
    }
}

#[cfg(test)]
#[path = "elastic_pools_tests.rs"]
mod tests;

#[cfg(test)]
mod overflow_tests {
    use super::*;

    const HUGE: usize = usize::MAX;

    fn pool(id: &str, refill_mode: RefillMode) -> ProjectPool {
        ProjectPool {
            min_workers: MAX_ENGINE_COUNT,
            refill_mode,
            ..ProjectPool::new(id)
        }
    }

    fn plan(active: usize, queued: usize, remote_only: bool) -> ElasticBudgets {
        let mut pools = [
            pool("a", RefillMode::Always),
            pool("b", RefillMode::BurnUntilOnPace),
            pool("c", RefillMode::BurnUntilOnPace),
        ];
        if remote_only {
            for pool in &mut pools {
                pool.preferred_hosts = vec!["far".into()];
            }
        }
        let loads = ["a", "b", "c"]
            .map(|id| (id.to_owned(), ProjectLoad { active, queued }))
            .into();
        let host = |id: &str| HostCapacity {
            host_id: id.into(),
            label: id.into(),
            ram_used_pct: Some(10.0),
            ram_limit_pct: 90.0,
            cpu_used_pct: Some(10.0),
            cpu_limit_pct: Some(90.0),
            require_known_cpu: true,
            total_ram_mb: None,
            active_jobs: Some(0),
            max_heavy_jobs: Some(HUGE),
            online: true,
            supports_rust: true,
            supports_desktop: true,
            supports_python: true,
        };
        allocate_elastic_budgets(&ElasticInput {
            pools: &pools,
            loads: &loads,
            max_active_streams: HUGE,
            unattributed_active: 0,
            ram_pct: Some(10.0),
            max_ram_pct: 90.0,
            cpu_gated: false,
            provider_headroom: HUGE,
            burn_provider_headroom: Some(HUGE),
            hosts: &[host(LOCAL_HOST), host("far")],
        })
    }

    #[test]
    fn total_stops_at_the_largest_count() {
        assert_eq!(total([HUGE, HUGE, 1]), HUGE);
        assert_eq!(total([1, 2, 3]), 6);
        assert_eq!(total([]), 0);
    }

    #[test]
    fn largest_counts_neither_panic_nor_wrap() {
        for remote_only in [false, true] {
            for (active, queued) in [(0, HUGE), (HUGE, 0), (HUGE, HUGE), (HUGE - 1, 2)] {
                let plan = plan(active, queued, remote_only);
                for project in &plan.projects {
                    let case = format!("{active} {queued} {remote_only}: {project:?}");
                    assert_eq!(project.active_workers, active, "{case}");
                    assert!(project.new_starts <= queued, "{case}");
                    // A wrapped sum would report unmet demand as met.
                    if queued == HUGE {
                        assert_ne!(project.reason, PoolReason::DemandMet, "{case}");
                    }
                }
                // The projects share the slots, and at least one full pass is granted.
                let starts = total(plan.projects.iter().map(|project| project.new_starts));
                if active == 0 {
                    assert!(starts >= MAX_ENGINE_COUNT as usize, "{starts} {remote_only}");
                }
            }
        }
    }
}
