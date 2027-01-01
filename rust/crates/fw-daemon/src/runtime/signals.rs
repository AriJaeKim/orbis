use crate::storage::regular_exists_no_follow;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub(super) use crate::ports::shutdown::SIGNAL;
pub use crate::ports::shutdown::request_shutdown;
#[cfg(unix)]
extern "C" fn signal(_: libc::c_int) {
    SIGNAL.store(true, Ordering::Relaxed)
}
#[cfg(windows)]
#[allow(unsafe_code, reason = "Windows calls this handler through its C ABI")]
unsafe extern "system" fn signal(event: u32) -> i32 {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    match event {
        CTRL_BREAK_EVENT | CTRL_C_EVENT | CTRL_CLOSE_EVENT | CTRL_SHUTDOWN_EVENT => {
            SIGNAL.store(true, Ordering::Relaxed);
            1
        }
        _ => 0,
    }
}
#[allow(unsafe_code, reason = "installs the stop handler through the OS")]
pub fn install_signals() -> io::Result<()> {
    #[cfg(unix)]
    // SAFETY: an all-zero sigaction is valid and sigemptyset then initializes its mask. The
    // handler has the C signature sigaction expects and only stores to an atomic, which is
    // async-signal-safe. `action` outlives each call and the old-action pointer may be null.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        for sig in [libc::SIGINT, libc::SIGTERM] {
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    #[cfg(windows)]
    // SAFETY: `signal` is a static function with the required handler signature. Windows calls
    // it on its own thread, where it only stores to an atomic.
    if unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(signal), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) const ESTOP_POLL_INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn stop_check_due(deadline: &mut Instant, now: Instant) -> bool {
    if now < *deadline {
        return false;
    }
    *deadline = now + Duration::from_millis(250);
    true
}

/// Looks for the `stopped.json` marker. Opening the path on every 250 ms check was most of an
/// idle daemon's CPU, so on Windows one directory watch, kept armed, says when to look.
/// The path itself is still checked every two seconds, whatever the watch reports. That covers
/// a missed event and a replaced directory, which the watch does not follow.
pub(super) struct StopProbe {
    marker: PathBuf,
    by_path_at: Instant,
    #[cfg(windows)]
    dir: PathBuf,
    #[cfg(windows)]
    watch: Option<fw_core::windows_host::DirChangeWatch>,
}

impl StopProbe {
    const BY_PATH_INTERVAL: Duration = Duration::from_secs(2);

    /// The first check always reads the path, after the watch is armed.
    pub(super) fn new(dir: &Path, marker: &Path, now: Instant) -> Self {
        #[cfg(not(windows))]
        let _ = dir;
        Self {
            marker: marker.to_path_buf(),
            by_path_at: now,
            #[cfg(windows)]
            dir: dir.to_path_buf(),
            #[cfg(windows)]
            watch: Self::arm(dir),
        }
    }

    pub(super) fn stopped(&mut self, now: Instant) -> io::Result<bool> {
        let by_path = now >= self.by_path_at;
        if by_path {
            self.by_path_at = now + Self::BY_PATH_INTERVAL;
        }
        // Poll the watch first. A marker written after this line signals the next check.
        let changed = self.changed(by_path);
        if !changed && !by_path {
            return Ok(false);
        }
        regular_exists_no_follow(&self.marker)
    }

    #[cfg(windows)]
    fn arm(dir: &Path) -> Option<fw_core::windows_host::DirChangeWatch> {
        fw_core::windows_host::DirChangeWatch::new_shallow_name_or_attr(dir).ok()
    }

    /// Without a working watch every check reads the path. Arming again waits for a by-path check.
    #[cfg(windows)]
    fn changed(&mut self, by_path: bool) -> bool {
        if let Some(watch) = &mut self.watch {
            if let Ok(changed) = watch.poll_changed() {
                return changed;
            }
            self.watch = None;
        }
        if by_path {
            self.watch = Self::arm(&self.dir);
        }
        true
    }

    #[cfg(not(windows))]
    fn changed(&mut self, _by_path: bool) -> bool {
        true
    }
}

pub(super) fn estop_poll_due(deadline: &mut Instant, now: Instant) -> bool {
    if now < *deadline {
        return false;
    }
    *deadline = now + ESTOP_POLL_INTERVAL;
    true
}

#[test]
fn stop_checks_are_throttled_independently_of_api_ticks() {
    let start = Instant::now();
    let mut deadline = start;
    let ticks = (0..50).map(|i| start + Duration::from_millis(i * 20));
    assert_eq!(
        ticks
            .filter(|&at| stop_check_due(&mut deadline, at))
            .count(),
        4
    );
}

#[test]
fn estop_poll_is_decoupled_from_stop_checks_at_two_second_cadence() {
    let start = Instant::now();
    let mut stop_deadline = start;
    let mut estop_deadline = start;
    let ticks: Vec<Instant> = (0..24)
        .map(|i| start + Duration::from_millis(i * 250))
        .collect();
    let stop_fires = ticks
        .iter()
        .filter(|&&at| stop_check_due(&mut stop_deadline, at))
        .count();
    let estop_fires = ticks
        .iter()
        .filter(|&&at| estop_poll_due(&mut estop_deadline, at))
        .count();
    assert_eq!(stop_fires, 24);
    assert_eq!(estop_fires, 3);
}

#[cfg(test)]
mod stop_probe_tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::fs;

    const TICK: Duration = Duration::from_millis(250);

    fn setup(name: &str) -> (TempDir, PathBuf, PathBuf, Instant, StopProbe) {
        let tmp = TempDir::new(name);
        let dir = tmp.path().join("daemon");
        fs::create_dir(&dir).unwrap();
        let marker = dir.join("stopped.json");
        let start = Instant::now();
        let probe = StopProbe::new(&dir, &marker, start);
        (tmp, dir, marker, start, probe)
    }

    /// Poll at one fixed time before the by-path deadline, so only the watch can answer.
    fn stops_within_one_tick(probe: &mut StopProbe, at: Instant) -> bool {
        assert!(at < probe.by_path_at);
        (0..200).any(|_| {
            let stopped = probe.stopped(at).unwrap();
            if !stopped {
                std::thread::sleep(Duration::from_millis(10));
            }
            stopped
        })
    }

    #[test]
    fn stop_marker_is_seen_at_startup_and_on_the_next_daemon_loop_check() {
        let (_tmp, dir, marker, start, mut probe) = setup("stop-probe-event");
        assert!(!probe.stopped(start).unwrap());
        assert!(!probe.stopped(start + TICK).unwrap());
        // Other files in the directory never count as a stop, and the watch stays armed.
        for n in 0..3 {
            fs::write(dir.join(format!("other-{n}")), b"{}").unwrap();
            assert!(!probe.stopped(start + TICK).unwrap());
        }
        // The stop command replaces the marker atomically.
        fs::write(dir.join("staged.tmp"), b"{}").unwrap();
        fs::rename(dir.join("staged.tmp"), &marker).unwrap();
        assert!(stops_within_one_tick(&mut probe, start + 2 * TICK));
        let mut restarted = StopProbe::new(&dir, &marker, start);
        assert!(restarted.stopped(start).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn daemon_loop_finds_a_stop_marker_by_path_when_the_watch_misses_it() {
        let (tmp, dir, marker, start, mut probe) = setup("stop-probe-fallback");
        assert!(!probe.stopped(start).unwrap());
        // The watch keeps following the old directory and reports nothing from the new one.
        fs::rename(&dir, tmp.path().join("daemon-old")).unwrap();
        fs::create_dir(&dir).unwrap();
        let second = start + StopProbe::BY_PATH_INTERVAL;
        assert!(!probe.stopped(second).unwrap());
        fs::write(&marker, b"{}").unwrap();
        // Still unseen here, which also shows that the by-path check did not arm a new watch.
        std::thread::sleep(Duration::from_millis(100));
        assert!(!probe.stopped(second + TICK).unwrap());
        let third = second + StopProbe::BY_PATH_INTERVAL;
        assert!(!probe.stopped(third - Duration::from_millis(1)).unwrap());
        assert!(probe.stopped(third).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn daemon_loop_reads_the_stop_marker_every_check_without_a_watch() {
        let (_tmp, _dir, marker, start, mut probe) = setup("stop-probe-no-watch");
        assert!(!probe.stopped(start).unwrap());
        probe.watch = None;
        assert!(!probe.stopped(start + TICK).unwrap());
        assert!(probe.watch.is_none());
        fs::write(&marker, b"{}").unwrap();
        assert!(probe.stopped(start + 2 * TICK).unwrap());
        fs::remove_file(&marker).unwrap();
        // The next by-path check arms it again.
        assert!(!probe.stopped(start + StopProbe::BY_PATH_INTERVAL).unwrap());
        assert!(probe.watch.is_some());
    }

    #[test]
    fn daemon_loop_rejects_a_redirected_stop_marker() {
        let (tmp, _dir, marker, start, mut probe) = setup("stop-probe-redirect");
        assert!(!probe.stopped(start).unwrap());
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        let _guard = crate::storage::tests::RedirectGuard::new(marker, &target);
        assert!(probe.stopped(start + StopProbe::BY_PATH_INTERVAL).is_err());
    }
}
