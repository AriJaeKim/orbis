//! Per-host CPU and RAM guards applied to placement.
use super::{BalancePolicy, DEFAULT_MAX_HEAVY_JOBS_PER_NODE};
use fw_core::{
    drfh::{DrfhHost, Ef1HostLimits, ResourceVec, admit_ef1_review},
    elastic_pools::LOCAL_HOST,
    host_guards::{HostGuard, HostLimits, limits_for},
    resource_scaling::ResourceScalingResult,
};
use std::{io, path::Path};

pub(super) const REFERENCE_DISK_HEADROOM_GB: f64 = 150.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum NodeDiskTelemetry {
    /// Disk headroom was not reported on a host without a configured disk guard.
    Unknown,
    /// Verified usable free disk above any configured floor (`free_gb - floor_gb >= 0.0`).
    Probed { usable_gb: f64 },
    /// Disk guard failed (`free_gb < floor_gb`), telemetry was non-finite/negative,
    /// or a disk guard (`engine_settings.disk_free_gb`) is configured and disk telemetry is missing.
    Gated,
}

/// Return `true` when `category` or `prompt` implies heavy build, compile, lint, or test work.
#[must_use]
pub(crate) fn prompt_implies_heavy_build_or_test(category: &str, prompt: &str) -> bool {
    if crate::oss_reuse::is_build(category, prompt) {
        return true;
    }
    let mut prev_cargo = false;
    for w in prompt
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .filter(|w| !w.is_empty())
    {
        if (prev_cargo && w.eq_ignore_ascii_case("check"))
            || matches!(
                w.to_ascii_lowercase().as_str(),
                "build"
                    | "builds"
                    | "rebuild"
                    | "compile"
                    | "compiles"
                    | "compiled"
                    | "compiling"
                    | "clippy"
                    | "lint"
                    | "test"
                    | "tests"
                    | "testing"
                    | "nextest"
                    | "unittest"
                    | "pytest"
                    | "jest"
                    | "vitest"
            )
        {
            return true;
        }
        prev_cargo = w.eq_ignore_ascii_case("cargo");
    }
    false
}

/// Inputs for canonical 0-heavy-slot vs heavy-build placement demand classification.
#[derive(Clone, Copy)]
pub(crate) struct DemandInput<'a> {
    pub read_only: bool,
    pub uses_worktree: bool,
    pub task_kind: crate::dispatch_eval::TaskKind,
    pub category: &'a str,
    pub prompt: &'a str,
    pub prompt_context: Option<&'a str>,
    pub task_packet: Option<&'a fw_contract::delegation_contract::TaskPacket>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlacementDemand {
    /// Heavy build or write workload requiring 1 heavy build slot.
    #[default]
    HeavyBuild,
    /// Read-only review, audit, verification, or research requiring 0 heavy slots (EF1).
    ZeroHeavyReview,
}

impl PlacementDemand {
    /// Classify whether a request qualifies for 0-heavy-slot EF1 concurrent review admission
    /// (`ZeroHeavyReview`) or must occupy a heavy build slot (`HeavyBuild`).
    #[must_use]
    pub(crate) fn classify(input: DemandInput<'_>) -> Self {
        let review_kind = matches!(
            input.task_kind,
            crate::dispatch_eval::TaskKind::Review
                | crate::dispatch_eval::TaskKind::BlindReview
                | crate::dispatch_eval::TaskKind::Verification
                | crate::dispatch_eval::TaskKind::Research
        );
        let packet_heavy = input.task_packet.is_some_and(|p| {
            !p.scope.write_paths.is_empty()
                || p.requires_worktree()
                || !matches!(
                    p.task_kind,
                    fw_contract::delegation_contract::TaskKind::Review
                        | fw_contract::delegation_contract::TaskKind::Research
                )
                || prompt_implies_heavy_build_or_test(input.category, &p.objective)
        });
        let context_heavy = input
            .prompt_context
            .is_some_and(|ctx| prompt_implies_heavy_build_or_test(input.category, ctx));
        if input.read_only
            && !input.uses_worktree
            && review_kind
            && !packet_heavy
            && !context_heavy
            && !prompt_implies_heavy_build_or_test(input.category, input.prompt)
        {
            Self::ZeroHeavyReview
        } else {
            Self::HeavyBuild
        }
    }

    #[must_use]
    pub const fn is_zero_heavy(self) -> bool {
        matches!(self, Self::ZeroHeavyReview)
    }

    #[must_use]
    pub const fn demand_vec(self) -> ResourceVec {
        match self {
            Self::HeavyBuild => ResourceVec { cpu: 0.0, ram: 0.0, heavy_slots: 1.0, disk_headroom: 0.0 },
            Self::ZeroHeavyReview => ResourceVec { cpu: 0.0, ram: 0.0, heavy_slots: 0.0, disk_headroom: 0.0 },
        }
    }

    #[must_use]
    pub const fn affinity_vec(self) -> ResourceVec {
        match self {
            Self::HeavyBuild => ResourceVec { cpu: 1.0, ram: 1.0, heavy_slots: 1.0, disk_headroom: 0.5 },
            Self::ZeroHeavyReview => ResourceVec { cpu: 0.5, ram: 0.5, heavy_slots: 0.0, disk_headroom: 0.1 },
        }
    }
}

/// A delegate may start compiling after placement. Until a reliable PID
/// association exists, both the process and the write permit occupy capacity.
pub(super) fn heavy_load(sessions: Option<&crate::runner::SessionService>) -> Option<usize> {
    #[cfg(not(test))]
    let jobs = crate::slot_refill_publisher::live::jobs::sample()?;
    #[cfg(test)]
    let jobs = 0usize; // Cargo running the test suite is outside the fixture.
    jobs.checked_add(sessions.map_or(Some(0), |s| s.active_write_count())?)
}

impl super::WorkloadBalancer {
    pub(crate) fn bind_pressure(&self, pressure: crate::resource_telemetry::Pressure) {
        let _ = self.pressure.set(pressure);
        // Seed before the first request. A later policy load retries on failure.
        let _ = self.policy();
    }

    pub(super) fn refresh_pressure(&self, policy: &BalancePolicy) {
        if let Some(pressure) = self.pressure.get() {
            pressure.configure(policy.local_limits());
        }
    }

    pub(super) fn local_disk_telemetry(
        &self,
        live: Option<&crate::live_routes::LiveServices>,
    ) -> NodeDiskTelemetry {
        let Ok(state) = crate::toggles::ToggleStore::new(&self.state_dir).load() else {
            return NodeDiskTelemetry::Gated;
        };
        let floor_gb = state
            .engine_settings
            .and_then(|s| s.disk_free_gb)
            .map(f64::from)
            .filter(|&gb| gb > 0.0);
        let free_gb = live
            .and_then(|l| l.hardware_prober.as_ref())
            .and_then(|p| p.probe_hardware().disk_c.free_gb);
        match (free_gb, floor_gb) {
            (Some(free), floor) => {
                let floor = floor.unwrap_or(0.0);
                if !free.is_finite() || free < 0.0 || free < floor {
                    NodeDiskTelemetry::Gated
                } else {
                    NodeDiskTelemetry::Probed { usable_gb: free - floor }
                }
            }
            (None, Some(_)) => NodeDiskTelemetry::Gated,
            (None, None) => NodeDiskTelemetry::Unknown,
        }
    }

    /// Ranked snapshots can predate another launch. Recount under the same
    /// placement lock as refill, through registration with the runner.
    pub(crate) fn reserve_write<'a>(
        &self,
        svc: &'a crate::runner::SessionService,
        telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    ) -> Result<std::sync::MutexGuard<'a, ()>, super::Response> {
        // A missing runner has no write count. Report 501 before checking capacity.
        svc.require_runner().map_err(crate::http::map_service_error)?;
        let unavailable = || super::error(503, "balance_unavailable");
        let guard = svc.write_placement.lock().map_err(|_| unavailable())?;
        let policy = self.policy().map_err(|_| unavailable())?;
        let (sample, held) = super::Capacity::local(&policy, Some(svc), telemetry);
        if held {
            return Err(super::error(503, "delegation_saturated"));
        }
        let limit = policy.node_slots("local", sample.ram_pct, sample.cpu_pct, self.allow_scale_up(), false);
        let slots = if sample.ram_pct.is_some() { limit.effective_slots } else { policy.max_heavy_jobs };
        if sample.active_heavy_jobs.is_none_or(|n| n >= slots.min(DEFAULT_MAX_HEAVY_JOBS_PER_NODE)) {
            return Err(super::error(503, "delegation_saturated"));
        }
        Ok(guard)
    }
}

/// Unreadable settings fail, so a guard is never skipped silently.
pub(super) fn saved(dir: &Path) -> io::Result<Vec<HostGuard>> {
    let state = crate::toggles::ToggleStore::new(dir)
        .load()
        .map_err(|_| io::Error::other("host guards unavailable"))?;
    Ok(state.engine_settings.and_then(|engine| engine.slot_refill.host_guards).unwrap_or_default())
}

impl BalancePolicy {
    fn guard(&self, id: &str) -> HostLimits {
        let local = [LOCAL_HOST, crate::host::name()];
        let peer = [id];
        limits_for(&self.host_guards, if id == LOCAL_HOST { &local } else { &peer })
    }

    /// RAM and CPU limits for one node. A guard replaces the shared limit.
    pub(crate) fn limits(&self, id: &str) -> (f64, f64) {
        let guard = self.guard(id);
        (
            guard.max_ram_pct.map_or(self.max_ram_pct, f64::from),
            guard.max_cpu_pct.map_or(self.max_cpu_pct, f64::from),
        )
    }

    pub(super) fn local_limits(&self) -> (f64, f64) {
        let (ram, cpu) = self.limits(LOCAL_HOST);
        Self::clamped(ram, cpu)
    }

    pub(super) fn effective_limits(&self, id: &str) -> (f64, f64) {
        if id == LOCAL_HOST { self.local_limits() } else { self.limits(id) }
    }

    pub(super) fn ef1_limits(&self, id: &str) -> Option<Ef1HostLimits> {
        let local = [LOCAL_HOST, crate::host::name()];
        let peer = [id];
        let names: &[&str] = if id == LOCAL_HOST { &local } else { &peer };
        let (max_ram, max_cpu) = self.effective_limits(id);
        Ef1HostLimits::resolve(names, &self.host_guards, max_ram, max_cpu)
    }

    pub(super) fn has_cpu_guard(&self, id: &str) -> bool {
        if self.guard(id).max_cpu_pct.is_some() {
            return true;
        }
        let Ok(raw) = std::env::var("ORBIS_HOST_CPU_CEILINGS") else {
            return false;
        };
        let local = [LOCAL_HOST, crate::host::name()];
        let peer = [id];
        let names: &[&str] = if id == LOCAL_HOST { &local } else { &peer };
        names.iter().filter_map(|n| n.split('.').next()).any(|label| {
            !label.is_empty()
                && label != LOCAL_HOST
                && raw.split([',', ';']).any(|entry| {
                    entry.trim().split_once('=').is_some_and(|(name, pct)| {
                        name.trim().eq_ignore_ascii_case(label)
                            && pct.trim().parse::<f64>().is_ok_and(|v| v.is_finite() && v > 0.0)
                    })
                })
        })
    }

    pub(super) fn admits_ef1_node(
        &self,
        id: &str,
        ram_pct: Option<f64>,
        cpu_pct: Option<f64>,
        active_heavy_jobs: usize,
        effective_slots: usize,
        disk: NodeDiskTelemetry,
    ) -> bool {
        let (Some(ram), Some(cpu)) = (ram_pct, cpu_pct) else {
            return false;
        };
        let (disk_used, disk_cap) = match disk {
            NodeDiskTelemetry::Gated => return false,
            NodeDiskTelemetry::Probed { usable_gb } => (
                (REFERENCE_DISK_HEADROOM_GB - usable_gb).max(0.0),
                REFERENCE_DISK_HEADROOM_GB,
            ),
            NodeDiskTelemetry::Unknown => (0.0, 1.0),
        };
        let (max_ram, max_cpu) = self.effective_limits(id);
        let (Some(used), Some(cap), Some(limits)) = (
            ResourceVec::new(cpu, ram, active_heavy_jobs as f64, disk_used),
            ResourceVec::new(max_cpu, max_ram, effective_slots as f64, disk_cap),
            self.ef1_limits(id),
        ) else {
            return false;
        };
        admit_ef1_review(&used, &ResourceVec::default(), &cap, limits, None).is_ok()
    }

    pub(super) fn drfh_host(
        &self,
        node: &super::NodeCapacitySample,
        effective_slots: usize,
        disk_usage: (f64, f64),
    ) -> Option<DrfhHost> {
        let (ram, cpu) = (node.ram_pct?, node.cpu_pct?);
        let (max_ram, max_cpu) = self.effective_limits(&node.node_id);
        Some(DrfhHost {
            host_id: node.node_id.clone(),
            used: ResourceVec::new(cpu, ram, node.active_heavy_jobs as f64, disk_usage.0)?,
            capacity: ResourceVec::new(max_cpu, max_ram, effective_slots as f64, disk_usage.1)?,
            weight: node.weight,
            ef1_limits: self.ef1_limits(&node.node_id)?,
        })
    }

    fn clamped(ram: f64, cpu: f64) -> (f64, f64) {
        (ram.min(super::DEFAULT_MAX_NODE_RAM_PCT), cpu.min(fw_core::pacing::burn_plan::CPU_MAX_PCT))
    }

    pub fn effective_max_heavy_jobs(
        &self, ram_pct: Option<f64>, cpu_pct: Option<f64>, allow_scale_up: bool, require_known_cpu: bool,
    ) -> fw_core::resource_scaling::ResourceScalingResult {
        let (max_ram_pct, max_cpu_pct) = Self::clamped(self.max_ram_pct, self.max_cpu_pct);
        fw_core::resource_scaling::scale_slots(fw_core::resource_scaling::ResourceScalingInput {
            base_slots: self.max_heavy_jobs.min(DEFAULT_MAX_HEAVY_JOBS_PER_NODE), min_step_down_floor: 1,
            hard_cap: Some(DEFAULT_MAX_HEAVY_JOBS_PER_NODE),
            ram_pct, max_ram_pct, cpu_pct, max_cpu_pct,
            allow_scale_up, require_known_ram: true, require_known_cpu,
        })
    }

    pub(super) fn node_slots(
        &self,
        id: &str,
        ram_pct: Option<f64>,
        cpu_pct: Option<f64>,
        allow_scale_up: bool,
        require_known_cpu: bool,
    ) -> ResourceScalingResult {
        let (max_ram_pct, max_cpu_pct) = self.limits(id);
        // An explicit CPU guard cannot hold without a reading, so it always needs one.
        let require_known_cpu = require_known_cpu || self.has_cpu_guard(id);
        Self { max_ram_pct, max_cpu_pct, ..self.clone() }
            .effective_max_heavy_jobs(ram_pct, cpu_pct, allow_scale_up, require_known_cpu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heavy_work_keywords_catch_unittest_nextest_lint_compiles_and_cargo_check_without_bare_check() {
        for heavy in [
            "python -m unittest discover",
            "cargo nextest run",
            "Run cargo check across the workspace",
            "Run `cargo   check` on fw-daemon",
            "Verify the crate compiles and passes lint",
            "Ensure the binary compiled cleanly",
        ] {
            assert!(
                prompt_implies_heavy_build_or_test("code_review", heavy),
                "expected heavy classification for: {heavy}"
            );
        }

        for light_review in [
            "Check the diff for logic errors and check all error paths",
            "Review cargo.toml metadata and check license headers",
        ] {
            assert!(
                !prompt_implies_heavy_build_or_test("code_review", light_review),
                "bare `check` must not classify read-only review as heavy: {light_review}"
            );
        }
    }
}
