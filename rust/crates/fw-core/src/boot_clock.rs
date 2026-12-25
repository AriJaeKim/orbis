//! Milliseconds since boot, counted through sleep and hibernation.
//!
//! Lease windows use this clock. `Utc::now()` moves when NTP or a person sets
//! the time, and `Instant` stops during sleep on some systems. Readings from
//! two computers, or from before and after a reboot, are not comparable.
use std::{
    sync::atomic::{AtomicI64, AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Wall time may differ from boot time by this much before it counts as a step.
pub const CLOCK_STEP_THRESHOLD_MS: u64 = 2_000;

pub trait BootClock: Send + Sync {
    /// Never decreases while the computer is up. Includes time spent asleep.
    /// `0` means the OS call failed. Callers treat a backward reading as fenced.
    fn boot_ms(&self) -> u64;
    /// Unix wall time. For labels and step detection only.
    fn wall_ms(&self) -> i64;
    fn reading(&self) -> ClockReading {
        ClockReading { boot_ms: self.boot_ms(), wall_ms: self.wall_ms() }
    }
}

/// The OS clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemBootClock;

impl BootClock for SystemBootClock {
    fn boot_ms(&self) -> u64 {
        os_boot_ms()
    }
    fn wall_ms(&self) -> i64 {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        since.map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    }
}

#[cfg(windows)]
fn os_boot_ms() -> u64 {
    const INTERRUPT_UNITS_PER_MS: u64 = 10_000;
    // windows-sys has this only behind a feature this crate does not enable.
    #[link(name = "api-ms-win-core-realtime-l1-1-1", kind = "raw-dylib")]
    unsafe extern "system" {
        fn QueryInterruptTimePrecise(time: *mut u64);
    }
    let mut time = 0u64;
    // SAFETY: the call only writes one u64 through a valid pointer.
    unsafe { QueryInterruptTimePrecise(&mut time) };
    time / INTERRUPT_UNITS_PER_MS
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn os_boot_ms() -> u64 {
    const MS_PER_SEC: u64 = 1_000;
    const NS_PER_MS: u64 = 1_000_000;
    // CLOCK_MONOTONIC stops during sleep on Linux. On macOS the RAW clock keeps
    // counting and CLOCK_UPTIME_RAW is the one that stops.
    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(target_vendor = "apple")]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW;
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the call only writes one timespec through a valid pointer.
    if unsafe { libc::clock_gettime(CLOCK, &mut time) } != 0 {
        return 0;
    }
    let part = |v: i64| u64::try_from(v).unwrap_or(0);
    part(time.tv_sec) * MS_PER_SEC + part(time.tv_nsec) / NS_PER_MS
}

/// A clock that moves only when told to.
#[derive(Debug)]
pub struct FakeBootClock {
    boot_ms: AtomicU64,
    wall_ms: AtomicI64,
}

impl FakeBootClock {
    #[must_use]
    pub const fn new(boot_ms: u64, wall_ms: i64) -> Self {
        Self { boot_ms: AtomicU64::new(boot_ms), wall_ms: AtomicI64::new(wall_ms) }
    }
    /// Time passes, awake or asleep. Both clocks move.
    pub fn advance(&self, ms: u64) {
        self.boot_ms.fetch_add(ms, Ordering::SeqCst);
        self.step_wall(i64::try_from(ms).unwrap_or(i64::MAX));
    }
    /// Someone sets the wall clock. No time passes.
    pub fn step_wall(&self, delta_ms: i64) {
        self.wall_ms.fetch_add(delta_ms, Ordering::SeqCst);
    }
    /// The computer restarts. Boot time starts over and wall time does not.
    pub fn reboot(&self) {
        self.boot_ms.store(0, Ordering::SeqCst);
    }
}

impl BootClock for FakeBootClock {
    fn boot_ms(&self) -> u64 {
        self.boot_ms.load(Ordering::SeqCst)
    }
    fn wall_ms(&self) -> i64 {
        self.wall_ms.load(Ordering::SeqCst)
    }
}

/// Both clocks at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockReading {
    pub boot_ms: u64,
    pub wall_ms: i64,
}

impl ClockReading {
    /// How far the wall clock was set forward (+) or back (-) since `earlier`.
    /// `None` within the threshold, or when a reboot separates the readings.
    #[must_use]
    pub fn step_since(&self, earlier: &Self) -> Option<i64> {
        let boot = i64::try_from(self.boot_ms.checked_sub(earlier.boot_ms)?).ok()?;
        let step = self.wall_ms.checked_sub(earlier.wall_ms)?.checked_sub(boot)?;
        (step.unsigned_abs() > CLOCK_STEP_THRESHOLD_MS).then_some(step)
    }
}

/// Reports each wall-clock step once.
#[derive(Debug, Default)]
pub struct ClockStepDetector {
    last: Option<ClockReading>,
}

impl ClockStepDetector {
    /// The step since the previous call. Slow NTP slew stays below the
    /// threshold because every call moves the reference point.
    pub fn observe(&mut self, now: ClockReading) -> Option<i64> {
        self.last.replace(now).and_then(|last| now.step_since(&last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: i64 = 1_800_000_000_000;
    const HOUR_MS: i64 = 3_600_000;

    #[test]
    fn system_clock_is_live_and_never_goes_back() {
        let mut last = SystemBootClock.boot_ms();
        assert!(last > 0);
        for _ in 0..1_000 {
            let next = SystemBootClock.boot_ms();
            assert!(next >= last);
            last = next;
        }
        assert!(SystemBootClock.wall_ms() > 1_700_000_000_000);
    }

    /// Both count sleep, so a clock that stops during sleep fails this on any
    /// computer that has slept since boot.
    #[cfg(windows)]
    #[test]
    fn precise_clock_agrees_with_tick_count() {
        const TOLERANCE_MS: u64 = 1_000;
        // SAFETY: no arguments and no failure mode.
        let ticks = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        assert!(SystemBootClock.boot_ms().abs_diff(ticks) < TOLERANCE_MS);
    }

    #[test]
    fn fake_clock_separates_elapsed_time_from_wall_steps() {
        let clock = FakeBootClock::new(5, WALL);
        clock.advance(60_000);
        assert_eq!(clock.reading(), ClockReading { boot_ms: 60_005, wall_ms: WALL + 60_000 });
        clock.step_wall(-HOUR_MS);
        assert_eq!(clock.boot_ms(), 60_005);
        assert_eq!(clock.wall_ms(), WALL + 60_000 - HOUR_MS);
    }

    #[test]
    fn detector_reports_each_step_once_and_ignores_sleep_slew_and_reboot() {
        let clock = FakeBootClock::new(1, WALL);
        let mut detector = ClockStepDetector::default();
        assert_eq!(detector.observe(clock.reading()), None);
        for step in [HOUR_MS, -HOUR_MS, 2_001, -2_001] {
            clock.advance(10_000);
            clock.step_wall(step);
            assert_eq!(detector.observe(clock.reading()), Some(step));
            assert_eq!(detector.observe(clock.reading()), None);
        }
        clock.advance(8 * HOUR_MS as u64);
        assert_eq!(detector.observe(clock.reading()), None, "sleep is not a step");
        for _ in 0..10 {
            clock.step_wall(2_000);
            assert_eq!(detector.observe(clock.reading()), None, "at the threshold");
        }
        clock.reboot();
        clock.step_wall(HOUR_MS);
        assert_eq!(detector.observe(clock.reading()), None, "boot clocks do not compare");
    }
}
