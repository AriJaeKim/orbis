use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use super::*;

/// Generous limit for the operating system to start or end a process under load.
const OS_WAIT: Duration = Duration::from_secs(10);

/// A shell that prints `READY` from a child it leaves running, then waits or exits.
fn tree_command(parent_exits: bool) -> Command {
    #[cfg(windows)]
    let (shell, flags, script) = (
        "cmd.exe",
        ["/d", "/c"].as_slice(),
        if parent_exits {
            "start /b ping -n 120 127.0.0.1"
        } else {
            "ping -n 120 127.0.0.1"
        },
    );
    #[cfg(unix)]
    let (shell, flags, script) = (
        "/bin/sh",
        ["-c"].as_slice(),
        if parent_exits {
            "sleep 120 & echo $!"
        } else {
            "sleep 120 & echo $!; wait"
        },
    );
    let mut cmd = Command::new(shell);
    cmd.args(flags)
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

/// Spawns the command in its own tree and returns its first non-empty output line.
fn spawn_ready(cmd: &mut Command) -> (ChildGuard, String) {
    let mut guard = ChildGuard::spawn_in_tree(cmd).expect("spawn_in_tree");
    let stdout = guard.child_mut().stdout.take().expect("piped stdout");
    let line = BufReader::new(stdout)
        .lines()
        .map(|line| line.expect("read stdout"))
        .find(|line| !line.trim().is_empty())
        .expect("child printed nothing");
    (guard, line)
}

fn wait_exited(guard: &mut ChildGuard) -> std::process::ExitStatus {
    let deadline = Instant::now() + OS_WAIT;
    loop {
        if let Some(status) = guard.try_wait_exited().expect("try_wait_exited") {
            return status;
        }
        assert!(Instant::now() < deadline, "child did not exit");
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn sh(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

#[test]
fn grandchild_dies_with_tree() {
    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    #[cfg(windows)]
    assert!(guard.job.as_ref().unwrap().members().unwrap().len() >= 2);
    assert_eq!(guard.kill_and_report(), Survivors::None);
    #[cfg(unix)]
    assert_process_gone(&_line);
}

#[test]
fn descendants_of_an_exited_parent_are_killed_and_verified() {
    let (mut guard, _line) = spawn_ready(&mut tree_command(true));
    wait_exited(&mut guard);
    assert_eq!(guard.request_stop(), StopRequest::AlreadyExited);
    #[cfg(windows)]
    assert!(guard.job.as_ref().unwrap().members().unwrap().len() >= 1);
    assert_eq!(guard.kill_and_report(), Survivors::None);
    #[cfg(unix)]
    assert_process_gone(&_line);
}

#[test]
fn a_released_tree_is_unknown_not_clean() {
    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    assert_eq!(guard.kill_and_report(), Survivors::None);
    assert_eq!(guard.kill_and_report(), Survivors::Unknown);

    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    guard.terminate_tree();
    assert_eq!(guard.kill_and_report(), Survivors::Unknown);
}

#[test]
fn slot_helpers_empty_the_slot_and_ignore_an_empty_one() {
    for stop in [stop_and_report, kill_slot_and_report] {
        let (guard, _line) = spawn_ready(&mut tree_command(false));
        let slot = Mutex::new(Some(guard));
        assert_eq!(stop(&slot), Some(Survivors::None));
        assert!(slot.lock().unwrap().is_none());
        assert_eq!(stop(&slot), None);
    }
}

#[test]
fn survivors_serialize_with_an_explicit_status_and_default_to_unknown() {
    for (value, json) in [
        (Survivors::None, r#"{"status":"none"}"#),
        (Survivors::Some(2), r#"{"status":"some","count":2}"#),
        (Survivors::Unknown, r#"{"status":"unknown"}"#),
    ] {
        assert_eq!(serde_json::to_string(&value).unwrap(), json);
        assert_eq!(serde_json::from_str::<Survivors>(json).unwrap(), value);
    }
    assert_eq!(Survivors::default(), Survivors::Unknown);
    assert_eq!(Survivors::None.note(), None);
    assert!(Survivors::Some(1).note().unwrap().starts_with("1 process still"));
    assert!(Survivors::Some(3).note().unwrap().starts_with("3 processes still"));
    assert!(Survivors::Unknown.note().unwrap().contains("could not be verified"));
}

/// The job forgets its processes as soon as they are killed, before they have exited.
/// The survivor check must wait on the processes, not on the job's count.
#[cfg(windows)]
#[test]
fn windows_members_are_tracked_past_the_job_kill() {
    use super::super::job::WaitSummary;

    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    let job = guard.job.take().unwrap();
    let members = job.members().unwrap();
    let running = u32::try_from(members.len()).unwrap();
    assert_eq!(
        members.wait_exited(Instant::now()),
        WaitSummary {
            running,
            failed: false,
        }
    );

    let total = job.total_processes().unwrap();
    job.terminate().unwrap();
    assert_eq!(job.members().unwrap().len(), 0);
    assert_eq!(job.total_processes().unwrap(), total);
    assert_eq!(
        members.wait_exited(Instant::now() + OS_WAIT),
        WaitSummary {
            running: 0,
            failed: false,
        }
    );
}

#[cfg(windows)]
#[test]
fn windows_survivors_some_and_bounded_drop_return_within_settle_window() {
    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    let members = guard.job.as_ref().unwrap().members().unwrap();
    let expected = u32::try_from(members.len()).unwrap();
    assert!(expected >= 2, "expected parent + grandchild, got {expected}");

    // Simulate a kill that does not cause members to exit within the settle window.
    // The real job still closes and cleans up the tree when the call returns.
    let settle = Duration::from_millis(120);
    let started = Instant::now();
    let survivors = guard.kill_and_report_with(settle, |_| Ok(()));
    assert!(guard.bounded_kill_attempted);
    drop(guard);
    let elapsed = started.elapsed();

    assert_eq!(survivors, Survivors::Some(expected));
    assert!(elapsed >= Duration::from_millis(100), "returned too early: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "exceeded bounded settle + drop: {elapsed:?}");
    assert_eq!(members.wait_exited(Instant::now() + OS_WAIT).running, 0);
}

#[cfg(windows)]
#[test]
fn windows_fallback_branches_are_bounded_and_report_unknown() {
    // 1. TerminateJobObject error branch.
    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    let members = guard.job.as_ref().unwrap().members().unwrap();
    let started = Instant::now();
    let survivors = guard.kill_and_report_with(Duration::from_millis(120), |_| {
        Err(std::io::Error::other("injected terminate failure"))
    });
    assert!(guard.bounded_kill_attempted);
    drop(guard);
    assert_eq!(survivors, Survivors::Unknown);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(members.wait_exited(Instant::now() + OS_WAIT).running, 0);

    // 2. Missing job fallback branch.
    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    let job = guard.job.take().unwrap();
    let started = Instant::now();
    let survivors = guard.kill_and_report_with(Duration::from_millis(120), |_| Ok(()));
    assert!(guard.bounded_kill_attempted);
    drop(guard);
    drop(job);
    assert_eq!(survivors, Survivors::Unknown);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[cfg(windows)]
#[test]
fn windows_wait_errors_report_unknown_instead_of_some() {
    use super::super::job::WaitSummary;

    assert_eq!(
        resolve_windows_survivors(
            WaitSummary {
                running: 0,
                failed: true,
            },
            ChildExit::Exited,
            || true,
        ),
        Survivors::Unknown
    );
    assert_eq!(
        resolve_windows_survivors(
            WaitSummary {
                running: 0,
                failed: false,
            },
            ChildExit::Error,
            || true,
        ),
        Survivors::Unknown
    );
    assert_eq!(
        resolve_windows_survivors(
            WaitSummary {
                running: 0,
                failed: false,
            },
            ChildExit::Running,
            || true,
        ),
        Survivors::Some(1)
    );
    assert_eq!(
        resolve_windows_survivors(
            WaitSummary {
                running: 2,
                failed: true,
            },
            ChildExit::Error,
            || true,
        ),
        Survivors::Some(2)
    );
    assert_eq!(
        resolve_windows_survivors(
            WaitSummary {
                running: 0,
                failed: false,
            },
            ChildExit::Exited,
            || false,
        ),
        Survivors::Unknown
    );
    assert_eq!(
        resolve_windows_survivors(
            WaitSummary {
                running: 0,
                failed: false,
            },
            ChildExit::Exited,
            || true,
        ),
        Survivors::None
    );
}

#[cfg(windows)]
#[test]
fn windows_stop_is_unsupported_without_wait() {
    let (mut guard, _line) = spawn_ready(&mut tree_command(false));
    assert_eq!(guard.request_stop(), StopRequest::Unsupported);
    assert!(guard.try_wait_exited().unwrap().is_none(), "request_stop killed the child");
    assert_eq!(guard.kill_and_report(), Survivors::None);
}

#[cfg(unix)]
fn assert_process_gone(pid: &str) {
    let pid: libc::pid_t = pid.trim().parse().expect("pid line");
    let status = Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .expect("run kill -0");
    assert!(!status.success(), "grandchild {pid} survived");
}

#[cfg(unix)]
#[test]
fn request_stop_lets_child_exit_cleanly() {
    let script = "trap 'exit 7' TERM; echo READY; while :; do sleep 0.02; done";
    let (mut guard, _line) = spawn_ready(&mut sh(script));
    assert_eq!(guard.request_stop(), StopRequest::Signalled);
    assert_eq!(wait_exited(&mut guard).code(), Some(7));
    assert_eq!(guard.kill_and_report(), Survivors::None);
}

#[cfg(unix)]
#[test]
fn stubborn_child_is_killed_after_grace_without_holding_the_lock() {
    let script = "trap '' TERM; echo READY; while :; do sleep 0.02; done";
    let (guard, _line) = spawn_ready(&mut sh(script));
    let slot = Mutex::new(Some(guard));
    let started = Instant::now();
    thread::scope(|scope| {
        let stop = scope.spawn(|| stop_and_report(&slot));
        // Well inside the grace period the child is still in its slot and reachable.
        thread::sleep(Duration::from_millis(STOP_GRACE_MS / 3));
        let locked = Instant::now();
        assert!(slot.lock().unwrap().is_some());
        assert!(locked.elapsed() < Duration::from_millis(STOP_GRACE_MS / 3));
        assert_eq!(stop.join().unwrap(), Some(Survivors::None));
    });
    assert!(started.elapsed() >= Duration::from_millis(STOP_GRACE_MS));
}

#[cfg(unix)]
#[test]
fn child_without_its_own_group_is_unknown() {
    let child = sh("exec sleep 120").spawn().unwrap();
    assert_eq!(ChildGuard::new(child).kill_and_report(), Survivors::Unknown);
}
