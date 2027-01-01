//! Milliseconds since boot, counted through sleep and hibernation.
//!
//! Lease windows use this clock. `Utc::now()` moves when NTP or a person sets
//! the time, and `Instant` stops during sleep on some systems. Readings from
//! two computers, or from before and after a reboot, are not comparable.
#![allow(unsafe_code, reason = "audited FFI module: reads the OS boot clock and boot session")]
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
    // The field widths differ between targets.
    u64::try_from(time.tv_sec)
        .unwrap_or(0)
        .saturating_mul(MS_PER_SEC)
        .saturating_add(u64::try_from(time.tv_nsec).unwrap_or(0) / NS_PER_MS)
}

/// Same for every process until the computer restarts, and unaffected by wall-clock
/// changes. Boot times compare only within one session. `None` when the OS does not say.
#[must_use]
pub fn boot_session() -> Option<String> {
    os_boot_session().filter(|id| !id.is_empty())
}

#[cfg(windows)]
fn os_boot_session() -> Option<String> {
    /// `KUSER_SHARED_DATA.BootId` in ntddk.h. The kernel counts it up at each start.
    const BOOT_ID_ADDRESS: usize = 0x7FFE_0000 + 0x2C4;
    // SAFETY: Windows maps this page readable at this address in every process.
    let id = unsafe { std::ptr::with_exposed_provenance::<u32>(BOOT_ID_ADDRESS).read_volatile() };
    (id != 0).then(|| id.to_string())
}

#[cfg(target_os = "linux")]
fn os_boot_session() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_owned())
}

/// Not `kern.boottime`, which moves when the wall clock is set.
#[cfg(target_vendor = "apple")]
fn os_boot_session() -> Option<String> {
    let mut id = [0u8; 64];
    let mut len = id.len();
    // SAFETY: the call writes at most `len` bytes into a buffer of that size.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            id.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    let text = std::ffi::CStr::from_bytes_until_nul(&id).ok()?.to_str().ok()?;
    (status == 0).then(|| text.to_owned())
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
    /// Project a later boot tick onto this anchor's timestamp scale. Both
    /// readings must belong to the same boot session. Never use a failed tick.
    #[must_use]
    pub fn projected_wall_ms(&self, boot_ms: u64) -> Option<i64> {
        if self.boot_ms == 0 {
            return None;
        }
        let elapsed = i64::try_from(boot_ms.checked_sub(self.boot_ms)?).ok()?;
        self.wall_ms.checked_add(elapsed)
    }

    /// How far the wall clock was set forward (+) or back (-) since `earlier`.
    /// `None` within the threshold, or when a reboot separates the readings.
    #[must_use]
    pub fn step_since(&self, earlier: &Self) -> Option<i64> {
        let step = self.wall_ms.checked_sub(earlier.projected_wall_ms(self.boot_ms)?)?;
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
        // The OS clock failed. Keep the last good reading to compare with.
        if now.boot_ms == 0 {
            return None;
        }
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

    #[test]
    fn boot_session_is_known_and_stable() {
        let session = boot_session();
        assert!(session.is_some());
        assert_eq!(session, boot_session());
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
    fn projection_uses_elapsed_boot_time_or_fails_closed() {
        let clock = FakeBootClock::new(100, WALL);
        let anchor = clock.reading();
        clock.step_wall(-HOUR_MS);
        clock.advance(60_000);
        assert_eq!(anchor.projected_wall_ms(clock.boot_ms()), Some(WALL + 60_000));
        assert_eq!(anchor.projected_wall_ms(99), None);
        assert_eq!(anchor.projected_wall_ms(u64::MAX), None);
        assert_eq!(ClockReading { boot_ms: 0, ..anchor }.projected_wall_ms(100), None);
        assert_eq!(ClockReading { wall_ms: i64::MAX, ..anchor }.projected_wall_ms(101), None);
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
        clock.step_wall(HOUR_MS);
        assert_eq!(detector.observe(ClockReading { boot_ms: 0, ..clock.reading() }), None);
        assert_eq!(detector.observe(clock.reading()), Some(HOUR_MS), "a failed reading hides no step");
        clock.reboot();
        clock.advance(1);
        clock.step_wall(HOUR_MS);
        assert_eq!(detector.observe(clock.reading()), None, "boot clocks do not compare");
    }
}
