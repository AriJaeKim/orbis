//! Per-host CPU and RAM guards applied to placement.
use super::{BalancePolicy, DEFAULT_MAX_HEAVY_JOBS_PER_NODE};
use fw_core::{
    elastic_pools::LOCAL_HOST,
    host_guards::{HostGuard, HostLimits, limits_for},
    resource_scaling::ResourceScalingResult,
};
use std::{io, path::Path};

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
        let require_known_cpu = require_known_cpu || self.guard(id).max_cpu_pct.is_some();
        Self { max_ram_pct, max_cpu_pct, ..self.clone() }
            .effective_max_heavy_jobs(ram_pct, cpu_pct, allow_scale_up, require_known_cpu)
    }
}
