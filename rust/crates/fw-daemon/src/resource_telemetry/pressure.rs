//! Local samples and their admission decisions are published under one lock.
use super::{
    DEFAULT_MAX_NODE_CPU_PCT, DEFAULT_MAX_NODE_RAM_PCT, HostLoad, MAX_HOST_SAMPLE_AGE,
    envelope::{CPU_RAM_TTL_SECS, DISK_TTL_SECS, GPU_TTL_SECS, HostSensorEnvelopes, from_pct_age},
};
use crate::host::CpuProbeOutcome;
use std::{
    sync::{
        Arc, RwLock, RwLockWriteGuard,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

type Reading = Option<(f64, Instant)>;

/// Maximum lifetime of an in-process RAII `WaveInhibitGuard` lease if never dropped.
pub(crate) const WAVE_INHIBIT_LEASE_TTL: Duration = Duration::from_secs(30 * 60);
/// Maximum lifetime of an external gate-wave inhibit signal without a fresh heartbeat.
pub(crate) const WAVE_INHIBIT_EXTERNAL_TTL: Duration = Duration::from_secs(30);

/// Result of one non-CPU host probe (`ram` or `disk`) on a telemetry tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ProbeReading {
    /// Probe returned a valid utilization percentage (`0.0..=100.0`).
    Sample(f64),
    /// Platform does not expose this probe; retains prior state without flagging an error.
    Unsupported,
    /// Probe is supported on this platform and failed; preserves last-good timestamps as `Uncertain`.
    Failed,
}

pub(crate) trait LiveTrim: Send + Sync {
    /// Publish the flag under the sample lock without taking a cache lock.
    fn set(&self, held: bool);
    /// Best-effort eviction after releasing the sample lock.
    fn try_trim(&self);
}

impl HostLoad {
    fn fresh(&self, now: Instant) -> (Reading, Reading) {
        let valid = |&(pct, at): &(f64, Instant)| {
            fw_core::resource_scaling::valid_utilization_pct(pct)
                && now.saturating_duration_since(at) < MAX_HOST_SAMPLE_AGE
        };
        (
            (!self.ram_error)
                .then(|| self.ram_pct.zip(self.ram_sampled_at).filter(valid))
                .flatten(),
            (!self.cpu_error)
                .then(|| self.cpu_pct.zip(self.cpu_sampled_at).filter(valid))
                .flatten(),
        )
    }

    pub(super) fn apply_probe_tick(
        &mut self,
        now: Instant,
        now_ms: u64,
        ram: ProbeReading,
        cpu: CpuProbeOutcome,
        disk: ProbeReading,
    ) {
        match ram {
            ProbeReading::Sample(pct) => {
                self.ram_pct = Some(pct);
                self.ram_sampled_at = Some(now);
                self.ram_observed_at_ms = Some(now_ms);
                self.ram_error = false;
            }
            ProbeReading::Unsupported => {}
            ProbeReading::Failed => {
                self.ram_error = true;
            }
        }
        match cpu {
            CpuProbeOutcome::Sample(r) => {
                self.cpu_pct = Some(r.pct);
                self.cpu_sampled_at = Some(r.sampled_at);
                self.cpu_observed_at_ms = Some(r.observed_at_ms);
                self.cpu_error = false;
            }
            CpuProbeOutcome::Baseline | CpuProbeOutcome::Stalled => {
                self.cpu_error = false;
            }
            CpuProbeOutcome::Error => {
                self.cpu_error = true;
            }
        }
        match disk {
            ProbeReading::Sample(pct) => {
                self.disk_pct = Some(pct);
                self.disk_sampled_at = Some(now);
                self.disk_observed_at_ms = Some(now_ms);
                self.disk_error = false;
            }
            ProbeReading::Unsupported => {}
            ProbeReading::Failed => {
                self.disk_error = true;
            }
        }
    }

    fn envelopes(&self, now: Instant, wave_inhibit: bool) -> HostSensorEnvelopes {
        let ram_age = self.ram_sampled_at.map(|at| now.saturating_duration_since(at));
        let cpu_age = self.cpu_sampled_at.map(|at| now.saturating_duration_since(at));
        let disk_age = self.disk_sampled_at.map(|at| now.saturating_duration_since(at));
        let gpu_age = self.gpu_sampled_at.map(|at| now.saturating_duration_since(at));
        HostSensorEnvelopes {
            cpu: from_pct_age(self.cpu_pct, cpu_age, self.cpu_observed_at_ms, CPU_RAM_TTL_SECS, self.cpu_error),
            ram: from_pct_age(self.ram_pct, ram_age, self.ram_observed_at_ms, CPU_RAM_TTL_SECS, self.ram_error),
            disk: from_pct_age(self.disk_pct, disk_age, self.disk_observed_at_ms, DISK_TTL_SECS, self.disk_error),
            gpu: from_pct_age(self.gpu_pct, gpu_age, self.gpu_observed_at_ms, GPU_TTL_SECS, self.gpu_error),
            wave_inhibit,
        }
    }
}

#[derive(Default)]
struct Hold {
    held: bool,
    // One timestamp per required axis. A cached CPU delta cannot count twice.
    first: Option<(Instant, Instant)>,
    last: Option<(Instant, Instant)>,
}

impl Hold {
    fn update(&mut self, enter: bool, cool: Option<(Instant, Instant)>, now: Instant) {
        if enter {
            self.held = true;
            self.first = None;
        } else if self.held {
            if let Some((x, y)) = cool {
                if self.last.is_some_and(|(a, b)| x <= a || y <= b) {
                    return;
                }
                self.last = cool;
            }
            match (self.first, cool) {
                (Some((a, b)), Some(_))
                    if now.saturating_duration_since(a.min(b)) < MAX_HOST_SAMPLE_AGE =>
                {
                    *self = Self::default();
                }
                (_, next) => self.first = next,
            }
        }
    }

    fn axis(&mut self, reading: Reading, limit: f64, strict: bool, now: Instant) {
        let enter = reading.is_some_and(|(v, _)| if strict { v > limit } else { v >= limit });
        let cool = reading
            .filter(|(v, _)| *v <= (limit - 3.).max(0.))
            .map(|(_, at)| (at, at));
        self.update(enter, cool, now);
    }
}

#[derive(Default)]
struct State {
    load: HostLoad,
    limits: Option<(f64, f64)>,
    ram: Hold,
    cpu: Hold,
    reclaim_ram: Hold,
    live_ram: Hold,
    live: Option<Arc<dyn LiveTrim>>,
    schedule_ram: Option<f64>,
    cadence: Hold,
    external_wave_until: Option<Instant>,
    next_wave_lease_id: u64,
    wave_leases: Vec<(u64, Instant)>,
}

impl State {
    fn is_wave_inhibited(&self, now: Instant) -> bool {
        self.external_wave_until.is_some_and(|until| now < until)
            || self.wave_leases.iter().any(|&(_, until)| now < until)
    }

    fn prune_expired_waves(&mut self, now: Instant) {
        if self.external_wave_until.is_some_and(|until| now >= until) {
            self.external_wave_until = None;
        }
        self.wave_leases.retain(|&(_, until)| now < until);
    }

    fn limits(&self) -> (f64, f64) {
        self.limits
            .unwrap_or((DEFAULT_MAX_NODE_RAM_PCT, DEFAULT_MAX_NODE_CPU_PCT))
    }

    fn evaluate(&mut self, now: Instant) {
        let (ram, cpu) = self.load.fresh(now);
        let (r, c) = self.limits();
        self.ram.axis(ram, r, false, now);
        self.cpu.axis(cpu, c, false, now);
        self.reclaim_ram.axis(ram, r, true, now);
        if let Some(schedule) = self.schedule_ram {
            let r = r.min(schedule);
            let near =
                ram.is_some_and(|(v, _)| v >= r - 5.) || cpu.is_some_and(|(v, _)| v >= c - 5.);
            let cool = ram
                .zip(cpu)
                .filter(|((rv, _), (cv, _))| *rv < r - 7. && *cv < c - 7.)
                .map(|((_, a), (_, b))| (a, b));
            self.cadence.update(near, cool, now);
        }
    }

    fn reset_recovery(&mut self) {
        self.ram.first = None;
        self.reclaim_ram.first = None;
        self.cpu.first = None;
        self.cadence.first = None;
    }

    fn configure(&mut self, limits: (f64, f64), now: Instant) {
        if self.limits() == limits {
            return;
        }
        self.limits = Some(limits);
        // A new limit can start a hold, but only new samples can end one.
        self.reset_recovery();
        self.evaluate(now);
        // Re-reading an old sample on configuration is not a recovery step.
        self.reset_recovery();
    }

    fn background_limit(&self, now: Instant) -> usize {
        if self.reclaim_ram.held || self.cpu.held {
            return 0;
        }
        let (r, c) = self.limits();
        match self.load.fresh(now) {
            (Some((ram, _)), Some((cpu, _))) if ram < r - 5. && cpu < c - 5. => 2,
            _ => 1,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Pressure(Arc<RwLock<State>>);

impl Pressure {
    fn finish_publish(mut state: RwLockWriteGuard<'_, State>, now: Instant) {
        state.evaluate(now);
        let ram = state.load.fresh(now).0;
        state.live_ram.axis(ram, super::RAM_GUARD_PCT, true, now);
        let trim = state.live.clone();
        let held = state.live_ram.held;
        if let Some(live) = &trim {
            live.set(held);
        }
        drop(state);
        if held && let Some(trim) = trim {
            trim.try_trim();
        }
    }

    #[cfg(test)]
    pub(super) fn publish(&self, load: HostLoad) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        state.load = load;
        Self::finish_publish(state, now);
    }

    pub(super) fn record_probes(
        &self,
        now: Instant,
        now_ms: u64,
        ram: ProbeReading,
        cpu: CpuProbeOutcome,
        disk: ProbeReading,
    ) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        state.load.apply_probe_tick(now, now_ms, ram, cpu, disk);
        Self::finish_publish(state, now);
    }

    pub(crate) fn bind_live(&self, live: Arc<dyn LiveTrim>) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        let trim = state.live_ram.held;
        live.set(trim);
        state.live = Some(live.clone());
        drop(state);
        if trim {
            live.try_trim();
        }
    }

    pub(crate) fn configure(&self, limits: (f64, f64)) {
        self.0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .configure(limits, Instant::now());
    }

    pub(crate) fn placement(&self, limits: (f64, f64)) -> ((Option<f64>, Option<f64>), bool) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        state.configure(limits, now);
        let (ram, cpu) = state.load.fresh(now);
        (
            (ram.map(|v| v.0), cpu.map(|v| v.0)),
            state.ram.held || state.cpu.held,
        )
    }

    pub(super) fn load(&self, now: Instant) -> (Option<f64>, Option<f64>) {
        let state = self.0.read().unwrap_or_else(|e| e.into_inner());
        let (ram, cpu) = state.load.fresh(now);
        (ram.map(|v| v.0), cpu.map(|v| v.0))
    }

    pub(crate) fn set_wave_inhibit(&self, active: bool) {
        self.set_wave_inhibit_at(active, Instant::now(), WAVE_INHIBIT_EXTERNAL_TTL);
    }

    pub(crate) fn set_wave_inhibit_at(&self, active: bool, now: Instant, ttl: Duration) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        state.prune_expired_waves(now);
        state.external_wave_until = active.then(|| now + ttl);
    }

    pub(crate) fn inhibit_wave(&self) -> WaveInhibitGuard {
        self.inhibit_wave_for(Instant::now(), WAVE_INHIBIT_LEASE_TTL)
    }

    pub(crate) fn inhibit_wave_for(&self, now: Instant, ttl: Duration) -> WaveInhibitGuard {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        state.prune_expired_waves(now);
        state.next_wave_lease_id = state.next_wave_lease_id.wrapping_add(1);
        let lease_id = state.next_wave_lease_id;
        state.wave_leases.push((lease_id, now + ttl));
        WaveInhibitGuard {
            pressure: self.clone(),
            lease_id,
        }
    }

    fn release_wave_lease(&self, lease_id: u64) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        state.wave_leases.retain(|&(id, _)| id != lease_id);
    }

    #[cfg(test)]
    pub(crate) fn wave_inhibit(&self) -> bool {
        self.wave_inhibit_at(Instant::now())
    }

    pub(crate) fn wave_inhibit_at(&self, now: Instant) -> bool {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_wave_inhibited(now)
    }

    pub(super) fn envelopes(&self, now: Instant) -> HostSensorEnvelopes {
        let state = self.0.read().unwrap_or_else(|e| e.into_inner());
        state.load.envelopes(now, state.is_wave_inhibited(now))
    }

    #[cfg(test)]
    pub(super) fn expire_cpu(&self) {
        self.0.write().unwrap().load.cpu_sampled_at = None;
    }

    pub(crate) fn cadence(&self, max_ram: f64) -> Cadence {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        state.schedule_ram = Some(max_ram);
        state.evaluate(Instant::now());
        Cadence(self.0.clone())
    }
}

pub(crate) struct Cadence(Arc<RwLock<State>>);

impl Cadence {
    pub(crate) fn reduced(&self) -> bool {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .cadence
            .held
    }
}

#[derive(Clone, Default)]
pub(crate) struct Background {
    pressure: Pressure,
    active: Arc<AtomicUsize>,
}

impl Background {
    pub(crate) fn new(pressure: Pressure) -> Self {
        Self {
            pressure,
            ..Self::default()
        }
    }

    pub(crate) fn acquire(&self) -> Option<Permit> {
        let state = self.pressure.0.try_read().ok()?;
        let limit = state.background_limit(Instant::now());
        #[allow(deprecated, reason = "try_update is newer than the daemon's Rust 1.89 minimum")]
        self.active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < limit).then_some(active + 1)
            })
            .ok()?;
        Some(Permit(self.active.clone()))
    }
}

pub(crate) struct Permit(Arc<AtomicUsize>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// RAII lease keeping `wave_inhibit` active for the duration of a heavy build/verification wave.
///
/// Dropping the guard — including during panic unwinding — immediately releases its lease.
#[must_use = "dropping WaveInhibitGuard immediately releases wave_inhibit"]
pub(crate) struct WaveInhibitGuard {
    pressure: Pressure,
    lease_id: u64,
}

impl Drop for WaveInhibitGuard {
    fn drop(&mut self) {
        self.pressure.release_wave_lease(self.lease_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_telemetry::ResourceTelemetry;

    #[test]
    fn reconfiguring_a_held_gate_requires_two_new_recovery_samples() {
        let t = ResourceTelemetry::with_host_sample_for_test(85., 10.);
        t.set_host_sample_for_test(84., 10.);
        let limits = (84.5, 85.);
        assert!(t.pressure.placement(limits).1);
        t.set_host_sample_for_test(81., 10.);
        assert!(t.pressure.placement(limits).1);
        t.set_host_sample_for_test(81., 10.);
        assert!(!t.pressure.placement(limits).1);

        let budget = Background::new(t.pressure.clone());
        for (ram, cpu, changed) in [(86., 10., (85., 85.)), (10., 86., (85., 90.))] {
            t.set_host_sample_for_test(ram, cpu);
            t.set_host_sample_for_test(10., 10.);
            t.pressure.configure(changed);
            assert!(budget.acquire().is_none());
            t.set_host_sample_for_test(10., 10.);
            assert!(t.pressure.placement(changed).1);
            assert!(budget.acquire().is_none());
            t.set_host_sample_for_test(10., 10.);
            assert!(!t.pressure.placement(changed).1);
            assert!(budget.acquire().is_some());
        }
    }

    #[test]
    fn w24_background_shared_counter_tracks_headroom_and_releases_on_unwind() {
        let t = ResourceTelemetry::with_host_sample_for_test(79.9, 79.9);
        let budget = Background::new(t.pressure.clone());
        let other = budget.clone();
        let a = budget.acquire().unwrap();
        let b = other.acquire().unwrap();
        assert!(budget.acquire().is_none());
        t.set_host_sample_for_test(80., 10.);
        drop(a);
        assert!(other.acquire().is_none());
        drop(b);
        let result = std::panic::catch_unwind(|| {
            let _running = other.acquire().unwrap();
            panic!("worker failed");
        });
        assert!(result.is_err());
        let running = budget.acquire().unwrap();
        t.set_host_sample_for_test(10., 80.);
        assert!(other.acquire().is_none());
        drop(running);
        t.sample_at_for_test(Some(10.), Some(10.), Instant::now() - MAX_HOST_SAMPLE_AGE);
        let _one = budget.acquire().unwrap();
        assert!(other.acquire().is_none());
    }

    #[test]
    fn wave_inhibit_flag_preserves_raw_telemetry_envelopes() {
        use super::super::envelope::SensorEnvelope;
        let t = ResourceTelemetry::with_host_sample_for_test(88.0, 72.0);
        assert!(!t.pressure.wave_inhibit());
        t.set_wave_inhibit(true);
        assert!(t.pressure.wave_inhibit());
        let env = t.sensor_envelopes_at(Instant::now());
        assert!(env.wave_inhibit);
        assert_eq!(env.ram.value, Some(88.0));
        assert_eq!(env.cpu.value, Some(72.0));
        assert_eq!(env.disk, SensorEnvelope::unknown(DISK_TTL_SECS));
        assert_eq!(env.gpu, SensorEnvelope::unknown(GPU_TTL_SECS));
        t.set_wave_inhibit(false);
        assert!(!t.sensor_envelopes_at(Instant::now()).wave_inhibit);
    }

    #[test]
    fn w24_background_uses_effective_limits_and_recovers_only_triggering_axes() {
        let t = ResourceTelemetry::with_host_sample_for_test(70., 10.);
        t.pressure.configure((70., 65.));
        let budget = Background::new(t.pressure.clone());
        assert!(budget.acquire().is_some(), "RAM equality allows one");
        t.set_host_sample_for_test(70.1, 10.);
        assert!(budget.acquire().is_none());
        let at = Instant::now();
        for _ in 0..2 {
            t.sample_at_for_test(Some(67.), None, at);
            assert!(budget.acquire().is_none());
        }
        t.set_host_sample_for_test(67., None);
        assert!(budget.acquire().is_some());
        t.set_host_sample_for_test(20., 65.);
        t.set_host_sample_for_test(20., 62.);
        assert!(budget.acquire().is_none());
        t.set_host_sample_for_test(20., 62.);
        assert!(budget.acquire().is_some());
    }
}
