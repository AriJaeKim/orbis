use super::*;
use crate::storage::{tests::TempDir, verify_dir_no_reparse};
use std::collections::VecDeque;

const BASE: &str = "/installed/fw-daemon";
const RESTART: i32 = EXIT_RESTART_REQUESTED as i32;
const DUPLICATE: i32 = EXIT_ALREADY_RUNNING as i32;
/// Newer than any package version of this crate.
const GOOD: &str = "1000.0.0";
const BAD: &str = "1001.0.0";

/// One scripted child. Without an end it runs until it is killed.
struct Child {
    end: Option<(Duration, Option<i32>)>,
    probe: Probe,
}

fn exits(after: Duration, code: Option<i32>) -> Child {
    Child { end: Some((after, code)), probe: Probe::NotReady }
}

fn crashes(after: Duration) -> Child {
    exits(after, Some(1))
}

fn serves(probe: Probe) -> Child {
    Child { end: None, probe }
}

/// Fake clock and children. A signal arrives once the script is over.
#[derive(Default)]
struct Script {
    clock: Duration,
    children: VecDeque<Child>,
    running: Option<(Duration, Child)>,
    starts: Vec<(Duration, PathBuf)>,
    jitter_ranges: Vec<(Duration, Duration)>,
    /// Picks the upper bound of the jitter instead of the lower one.
    high_jitter: bool,
    signal_at: Option<Duration>,
    stop_at: Option<Duration>,
    stop_signals: u32,
    keep_alives: u32,
    probes: u32,
    probe_script: VecDeque<Probe>,
    probe_time: Duration,
}

impl Script {
    fn new(children: impl IntoIterator<Item = Child>) -> Self {
        Self { children: children.into_iter().collect(), high_jitter: true, ..Self::default() }
    }

    fn supervise(&mut self, dir: &Path) -> Outcome {
        supervise(self, dir, Path::new(BASE)).unwrap()
    }

    /// Pauses between one start and the next, for children that end at once.
    fn gaps(&self) -> Vec<Duration> {
        self.starts.windows(2).map(|pair| pair[1].0 - pair[0].0).collect()
    }
}

impl Host for Script {
    fn now(&self) -> Duration {
        self.clock
    }
    fn pause(&mut self, duration: Duration) {
        self.clock += duration;
    }
    fn signalled(&mut self) -> bool {
        self.signal_at.is_some_and(|at| self.clock >= at)
    }
    fn stop_marker(&mut self) -> bool {
        self.stop_at.is_some_and(|at| self.clock >= at)
    }
    fn spawn(&mut self, exe: &Path) -> io::Result<()> {
        self.starts.push((self.clock, exe.to_owned()));
        let child = self.children.pop_front().unwrap_or_else(|| {
            self.signal_at = Some(self.clock);
            serves(Probe::NotReady)
        });
        self.running = Some((self.clock, child));
        Ok(())
    }
    fn exited(&mut self) -> io::Result<Option<Option<i32>>> {
        let (started, child) = self.running.as_ref().expect("a child was started");
        Ok(child.end.filter(|(after, _)| self.clock - *started >= *after).map(|(_, code)| code))
    }
    fn kill(&mut self) {
        self.running = None;
    }
    fn request_stop(&mut self) -> StopRequest {
        self.stop_signals += 1;
        StopRequest::Signalled
    }
    fn probe(&mut self, _version: &str) -> Probe {
        self.probes += 1;
        self.clock += self.probe_time;
        let child = &self.running.as_ref().expect("a child was started").1;
        self.probe_script.pop_front().unwrap_or(child.probe)
    }
    fn jitter(&mut self, low: Duration, high: Duration) -> Duration {
        self.jitter_ranges.push((low, high));
        if self.high_jitter { high } else { low }
    }
    fn keep_alive(&mut self) {
        self.keep_alives += 1;
    }
}

#[test]
fn crashes_back_off_from_one_second_to_five_minutes() {
    let dir = TempDir::new("fw-supervise-backoff");
    let mut host = Script::new((0..8).map(|_| crashes(Duration::ZERO)));
    assert_eq!(host.supervise(dir.path()), Outcome::Stopped);
    let gaps: Vec<_> = host.gaps().iter().map(Duration::as_secs).collect();
    assert_eq!(gaps, [3, 9, 27, 81, 243, 300, 300, 300]);
    assert!(host.jitter_ranges.iter().all(|(low, _)| *low == BACKOFF_BASE));
    assert!(host.keep_alives > 0, "the service manager hears from the supervisor");

    let mut host = Script::new((0..8).map(|_| crashes(Duration::ZERO)));
    host.high_jitter = false;
    host.supervise(dir.path());
    assert!(host.gaps().iter().all(|gap| *gap == BACKOFF_BASE));
}

#[test]
fn a_stable_run_resets_the_backoff() {
    let dir = TempDir::new("fw-supervise-stable");
    let mut host = Script::new([
        crashes(Duration::ZERO),
        crashes(Duration::ZERO),
        exits(STABLE_UPTIME, None),
    ]);
    host.supervise(dir.path());
    let highs: Vec<_> = host.jitter_ranges.iter().map(|(_, high)| high.as_secs()).collect();
    assert_eq!(highs, [3, 9, 3]);
}

#[test]
fn a_duplicate_daemon_ends_supervision_without_another_start() {
    let dir = TempDir::new("fw-supervise-duplicate");
    let mut host = Script::new([exits(Duration::ZERO, Some(DUPLICATE)), serves(Probe::Healthy)]);
    assert_eq!(host.supervise(dir.path()), Outcome::AlreadyRunning);
    assert_eq!(host.starts.len(), 1);
    assert!(host.jitter_ranges.is_empty());
}

#[test]
fn a_requested_restart_is_immediate_but_not_an_endless_loop() {
    let dir = TempDir::new("fw-supervise-restart");
    let run = RAPID_UPTIME;
    let mut host = Script::new((0..20).map(|_| exits(run, Some(RESTART))));
    host.supervise(dir.path());
    assert_eq!(host.gaps(), vec![run; 20], "no pause after a normal run");
    assert!(host.jitter_ranges.is_empty());

    let mut host = Script::new((0..7).map(|_| exits(Duration::ZERO, Some(RESTART))));
    host.supervise(dir.path());
    let instant = host.gaps().iter().filter(|gap| gap.is_zero()).count();
    assert_eq!(instant, MAX_RAPID_RESTARTS as usize);
    assert_eq!(host.jitter_ranges.len(), 2);
}

#[test]
fn a_clean_exit_a_stop_or_a_signal_ends_supervision() {
    let dir = TempDir::new("fw-supervise-stop");
    let mut host = Script::new([exits(Duration::from_secs(1), Some(0))]);
    assert_eq!(host.supervise(dir.path()), Outcome::Stopped);
    assert_eq!((host.starts.len(), host.stop_signals), (1, 0));

    // `--stop` during a pause.
    let mut host = Script::new([crashes(Duration::ZERO), serves(Probe::Healthy)]);
    host.stop_at = Some(Duration::from_secs(2));
    assert_eq!(host.supervise(dir.path()), Outcome::Stopped);
    assert_eq!((host.starts.len(), host.clock), (1, Duration::from_secs(2)));

    let mut host = Script::new([serves(Probe::Healthy)]);
    host.signal_at = Some(Duration::from_secs(5));
    assert_eq!(host.supervise(dir.path()), Outcome::Stopped);
    assert_eq!((host.starts.len(), host.stop_signals), (1, 1));
}

/// Makes `GOOD` the active slot and puts `BAD` on trial. Returns both executables.
fn slots_on_trial(dir: &Path) -> (PathBuf, PathBuf) {
    let good = slots::tests::install(dir, GOOD);
    slots::commit(dir).unwrap();
    (good, slots::tests::install(dir, BAD))
}

fn last_rollback(dir: &Path) -> serde_json::Value {
    slots::report(dir)["last_rollback"]["reason"].clone()
}

/// HTTP goes silent after the initial healthy series. Probe six blocks from 3.0 to 3.1 s.
fn draining_child() -> Script {
    let mut host = Script::new([serves(Probe::NotReady)]);
    host.probe_script = [Probe::Healthy; 3].into();
    host.probe_time = Duration::from_millis(100);
    host
}

#[test]
fn stop_before_or_during_missed_probes_leaves_the_trial_pending() {
    for (stop_ms, probes, drain_ms) in [(1500, 3, 1800), (3050, 6, 3100)] {
        let root = TempDir::new("fw-supervise-trial-stop");
        let dir = root.path();
        let (_, new) = slots_on_trial(dir);
        let mut host = draining_child();
        host.stop_at = Some(Duration::from_millis(stop_ms));
        assert_eq!(host.supervise(dir), Outcome::Stopped);
        assert_eq!(host.starts, [(Duration::ZERO, new.clone())]);
        assert_eq!((host.probes, host.stop_signals), (probes, 0));
        assert_eq!(host.clock, Duration::from_millis(drain_ms) + STOP_GRACE);
        assert!(host.running.is_none());
        let report = slots::report(dir);
        assert_eq!(report["active"]["version"], BAD);
        assert_eq!(report["previous"]["version"], GOOD);
        assert_eq!(report["trial_starts"], 1);
        assert!(report["last_rollback"].is_null());

        // A fresh supervisor after an explicit start must try the same slot again.
        let mut retry = Script::new([exits(Duration::ZERO, Some(0))]);
        assert_eq!(retry.supervise(dir), Outcome::Stopped);
        assert_eq!(retry.starts, [(Duration::ZERO, new)]);
        assert_eq!(slots::report(dir)["trial_starts"], 2);
        assert!(last_rollback(dir).is_null());
    }
}

#[test]
fn the_same_outage_without_a_stop_rolls_back() {
    let root = TempDir::new("fw-supervise-trial-outage");
    let dir = root.path();
    let (good, bad) = slots_on_trial(dir);
    let mut host = draining_child();
    assert_eq!(host.supervise(dir), Outcome::Stopped);
    assert_eq!(host.probes, 6);
    assert_eq!(host.starts, [(Duration::ZERO, bad), (Duration::from_millis(3100), good)]);
    assert_eq!(last_rollback(dir), "unhealthy");
}

#[test]
fn a_clean_exit_during_the_last_missed_probe_preempts_rollback() {
    let root = TempDir::new("fw-supervise-trial-exit");
    let dir = root.path();
    let (_, new) = slots_on_trial(dir);
    let mut host = draining_child();
    host.children[0].end = Some((Duration::from_millis(3050), Some(0)));
    assert_eq!(host.supervise(dir), Outcome::Stopped);
    assert_eq!(host.starts, [(Duration::ZERO, new)]);
    assert_eq!(host.probes, 6);
    assert_eq!(slots::report(dir)["trial_starts"], 1);
    assert!(last_rollback(dir).is_null());
}

#[test]
fn a_signal_or_a_clean_child_exit_during_soak_neither_commits_nor_rolls_back() {
    let stop = Duration::from_secs(5);
    for signal in [true, false] {
        let root = TempDir::new("fw-supervise-trial-signal");
        let dir = root.path();
        let (_, new) = slots_on_trial(dir);
        let child = Child { end: Some((stop + POLL, Some(0))), probe: Probe::Healthy };
        let mut host = Script::new([child]);
        host.signal_at = signal.then_some(stop);
        assert_eq!(host.supervise(dir), Outcome::Stopped);
        assert_eq!(host.starts, [(Duration::ZERO, new)]);
        assert_eq!(host.stop_signals, u32::from(signal));
        assert!(host.clock < stop + STOP_GRACE);
        assert_eq!(slots::report(dir)["trial_starts"], 1);
        assert!(last_rollback(dir).is_null());
    }
}

#[test]
fn a_failed_health_probe_rolls_back_to_the_prior_slot_within_three_seconds() {
    const LIMIT: Duration = Duration::from_secs(3);
    let root = TempDir::new("fw-supervise-rollback");
    let dir = root.path();
    let (good, bad) = slots_on_trial(dir);
    let mut host = Script::new([serves(Probe::Unhealthy)]);
    let real = Instant::now();
    assert_eq!(host.supervise(dir), Outcome::Stopped);
    assert!(real.elapsed() < LIMIT);

    let started: Vec<_> = host.starts.iter().map(|(_, exe)| exe.as_path()).collect();
    assert_eq!(started, [bad.as_path(), good.as_path()]);
    assert!(host.gaps()[0] < LIMIT, "{:?}", host.gaps());
    assert!(host.jitter_ranges.is_empty(), "a rollback does not wait");
    assert_eq!(last_rollback(dir), "unhealthy");
    for exe in [&good, &bad] {
        verify_dir_no_reparse(exe.parent().unwrap()).unwrap();
        verify_file_no_reparse(exe).unwrap();
    }
}

#[test]
fn a_crash_during_the_soak_rolls_back_after_three_healthy_probes() {
    let root = TempDir::new("fw-supervise-soak-crash");
    let dir = root.path();
    let (good, bad) = slots_on_trial(dir);
    let crash_at = Duration::from_millis(1500);
    let mut host = Script::new([Child { end: Some((crash_at, Some(1))), probe: Probe::Healthy }]);
    assert_eq!(host.supervise(dir), Outcome::Stopped);
    assert_eq!(host.probes, 3);
    assert_eq!(host.starts, [(Duration::ZERO, bad), (crash_at, good)]);
    assert_eq!(last_rollback(dir), "exited");
    assert_eq!(slots::report(dir)["active"]["version"], GOOD);
}

#[test]
fn a_healthy_trial_commits_only_after_the_soak() {
    let root = TempDir::new("fw-supervise-commit");
    let dir = root.path();
    let (_, new) = slots_on_trial(dir);
    // A restart request during the soak repeats the trial.
    let early = Child { end: Some((Duration::from_secs(30), Some(RESTART))), probe: Probe::Healthy };
    let late = Child { end: Some((Duration::from_secs(90), Some(RESTART))), probe: Probe::Healthy };
    let mut host = Script::new([early, late]);
    host.supervise(dir);
    assert!(host.starts.iter().all(|(_, exe)| *exe == new), "{:?}", host.starts);
    let report = slots::report(dir);
    assert_eq!(report["active"]["version"], BAD);
    assert!(report["trial_starts"].is_null() && report["last_rollback"].is_null(), "{report}");
}

#[test]
fn a_silent_or_crashing_trial_rolls_back() {
    for (child, reason, limit) in [
        (serves(Probe::NotReady), "not_ready", Duration::from_secs(11)),
        (crashes(Duration::from_secs(1)), "exited", Duration::from_secs(2)),
        (exits(Duration::ZERO, None), "exited", Duration::from_secs(1)),
    ] {
        let root = TempDir::new("fw-supervise-trial");
        let (good, _) = slots_on_trial(root.path());
        let mut host = Script::new([child]);
        host.supervise(root.path());
        assert_eq!(last_rollback(root.path()), reason);
        assert_eq!(host.starts[1].1, good);
        assert!(host.gaps()[0] <= limit, "{reason}: {:?}", host.gaps());
    }
}

#[test]
fn only_a_living_parent_for_the_same_state_directory_counts() {
    let root = TempDir::new("fw-supervise-parent");
    let dir = root.path();
    let alive = Some(std::process::id());
    assert!(started_by(dir, Some(dir), alive));
    assert!(!started_by(dir, Some(Path::new("/other")), alive));
    assert!(!started_by(dir, None, alive));
    assert!(!started_by(dir, Some(dir), None));
}

#[test]
fn a_second_supervisor_leaves_the_first_one_alone() {
    let root = TempDir::new("fw-supervise-lock");
    let dir = root.path();
    assert!(!running(dir).unwrap());
    let _held = lock(&dir.join(LOCK_FILE)).unwrap().unwrap();
    assert!(running(dir).unwrap());
    assert_eq!(run(dir, Path::new(BASE), false).unwrap(), Outcome::AlreadyRunning);
}

#[test]
fn a_child_only_shutdown_is_visible_only_while_the_trial_is_draining() {
    let root = TempDir::new("fw-supervise-trial-drain");
    let dir = root.path();
    let (_, new) = slots_on_trial(dir);
    assert!(slots::trial_drain_path(dir).is_none());
    assert_eq!(slots::select(dir, Path::new(BASE)).exe, new);
    let mut host = Process::new(dir, false);
    host.trial_drain = slots::trial_drain_path(dir);
    assert!(!host.stop_marker());
    let path = new.with_file_name("draining.lock");
    let drain = lock_with_retry(&path).unwrap().unwrap();
    assert!(matches!(
        trial::run(&mut host, BAD).unwrap(),
        trial::Verdict::Ended(Ended::StopRequested)
    ));
    assert!(!dir.join(STOP_MARKER_FILE).exists());
    drop(drain);
    assert!(path.exists() && !host.stop_marker(), "an old lock file must not block a retry");
    slots::commit(dir).unwrap();
    assert!(slots::trial_drain_path(dir).is_none());
}

/// A real child in a real job or process group; the test binary stands in for the daemon.
#[test]
fn the_real_host_reports_the_exit_code_and_kills_the_child() {
    let root = TempDir::new("fw-supervise-process");
    let mut host = Process::new(root.path(), false);
    assert_eq!(host.exited().unwrap(), Some(None), "no child");
    // libtest refuses the daemon options and exits with a failure code.
    host.spawn(&std::env::current_exe().unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let code = loop {
        if let Some(code) = host.exited().unwrap() {
            break code;
        }
        assert!(Instant::now() < deadline, "the child never ended");
        thread::sleep(POLL);
    };
    assert!(code.is_some_and(|code| code != 0), "{code:?}");
    host.kill();
    let (low, high) = (BACKOFF_BASE, BACKOFF_CAP);
    assert!((0..100).all(|_| (low..=high).contains(&host.jitter(low, high))));
}

#[test]
fn the_child_can_recognise_its_supervisor() {
    let dir = std::path::absolute("state").unwrap();
    let command = child_command(Path::new("fw-daemon"), &dir, false);
    let value = |name: &str| {
        command.get_envs().find(|(key, _)| *key == name).and_then(|(_, value)| value).unwrap()
    };
    let pid = value(LAUNCHER_PID_ENV_VAR).to_str().unwrap().parse().ok();
    assert!(started_by(&dir, Some(Path::new(value(SUPERVISED_DIR_ENV_VAR))), pid));
}
