//! Local samples and their admission decisions are published under one lock.
use super::{HostLoad, MAX_HOST_SAMPLE_AGE};
use crate::live_routes::LiveTrim;
use std::{
    sync::{
        Arc, RwLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

type Reading = Option<(f64, Instant)>;

impl HostLoad {
    fn fresh(&self, now: Instant) -> (Reading, Reading) {
        let valid = |&(pct, at): &(f64, Instant)| {
            fw_core::resource_scaling::valid_utilization_pct(pct)
                && now.saturating_duration_since(at) < MAX_HOST_SAMPLE_AGE
        };
        (
            self.ram_pct.zip(self.ram_sampled_at).filter(valid),
            self.cpu_pct.zip(self.cpu_sampled_at).filter(valid),
        )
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
    live: Option<LiveTrim>,
    schedule_ram: Option<f64>,
    cadence: Hold,
}

impl State {
    fn limits(&self) -> (f64, f64) {
        use crate::workload_balancer::{DEFAULT_MAX_NODE_CPU_PCT, DEFAULT_MAX_NODE_RAM_PCT};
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
        let old = self.limits();
        if old == limits {
            return;
        }
        self.limits = Some(limits);
        let (ram, cpu) = self.load.fresh(now);
        // Re-evaluate changed gates, without releasing a hold on missing data.
        if old.0 != limits.0 && ram.is_some() {
            self.ram = Hold::default();
            self.reclaim_ram = Hold::default();
        }
        if old.1 != limits.1 && cpu.is_some() {
            self.cpu = Hold::default();
        }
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
    pub(super) fn publish(&self, load: HostLoad) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        state.load = load;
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

    pub(crate) fn bind_live(&self, live: LiveTrim) {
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
        #[allow(deprecated)] // try_update is newer than the daemon's Rust 1.89 minimum.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_telemetry::ResourceTelemetry;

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
