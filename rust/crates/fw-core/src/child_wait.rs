//! One bounded poll loop for child processes the caller owns.
#![forbid(unsafe_code)]

use std::io;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

/// What [`wait_child_until`] does with a child it did not see exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutPolicy {
    /// Kill and reap the child when the deadline passes or polling fails. Errors are ignored.
    KillAndWait,
    /// Leave the child as it is. The caller owns cleanup.
    Detach,
}

/// A child process that can be polled and killed.
pub trait PollChild {
    /// Returns the exit status if the child has exited, without blocking.
    fn poll_exit(&mut self) -> io::Result<Option<ExitStatus>>;
    /// Kills the child and reaps it, ignoring errors.
    fn kill_and_reap(&mut self);
}

impl PollChild for Child {
    fn poll_exit(&mut self) -> io::Result<Option<ExitStatus>> {
        self.try_wait()
    }

    fn kill_and_reap(&mut self) {
        let _ = self.kill();
        let _ = self.wait();
    }
}

/// Polls `child` every `poll_interval` until it exits or `deadline` passes.
///
/// The child is polled at least once, so one that already exited is reported even when the
/// deadline is past. A sleep never runs beyond the deadline.
///
/// Returns `Ok(Some(status))` on exit, `Ok(None)` on timeout and `Err` if polling fails.
pub fn wait_child_until(
    child: &mut impl PollChild,
    deadline: Instant,
    poll_interval: Duration,
    on_timeout: TimeoutPolicy,
) -> io::Result<Option<ExitStatus>> {
    let result = loop {
        match child.poll_exit() {
            Ok(None) => {}
            done => break done,
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Ok(None);
        }
        thread::sleep(remaining.min(poll_interval));
    };
    if on_timeout == TimeoutPolicy::KillAndWait && !matches!(result, Ok(Some(_))) {
        child.kill_and_reap();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    const POLL: Duration = Duration::from_millis(5);
    const EXIT_WAIT: Duration = Duration::from_secs(60);
    const SHORT_WAIT: Duration = Duration::from_millis(100);

    /// Child body: blocks until the parent closes stdin. A no-op when run with a closed stdin.
    #[test]
    #[ignore = "helper process for the wait_child_until tests"]
    fn block_until_stdin_closes() {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
    }

    fn spawn_self(args: &[&str]) -> Child {
        crate::child_env::command(
            std::env::current_exe().unwrap(),
            crate::child_env::Child::Tool,
        )
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
    }

    fn spawn_blocked() -> Child {
        spawn_self(&[
            "child_wait::tests::block_until_stdin_closes",
            "--exact",
            "--ignored",
        ])
    }

    #[test]
    fn early_exit_returns_status_before_the_deadline() {
        for policy in [TimeoutPolicy::KillAndWait, TimeoutPolicy::Detach] {
            let mut child = spawn_self(&["--list"]);
            let deadline = Instant::now() + EXIT_WAIT;
            let status = wait_child_until(&mut child, deadline, POLL, policy).unwrap();
            assert!(status.is_some_and(|s| s.success()), "{policy:?}");
            assert!(Instant::now() < deadline, "{policy:?}");
        }
    }

    #[test]
    fn exited_child_is_reported_after_the_deadline() {
        let mut child = spawn_self(&["--list"]);
        child.wait().unwrap();
        let status = wait_child_until(&mut child, Instant::now(), POLL, TimeoutPolicy::KillAndWait);
        assert!(status.unwrap().is_some_and(|s| s.success()));
    }

    #[test]
    fn kill_and_wait_reaps_on_timeout() {
        let mut child = spawn_blocked();
        // Held open so the helper cannot exit on its own.
        let _stdin = child.stdin.take();
        let deadline = Instant::now() + SHORT_WAIT;
        let status = wait_child_until(&mut child, deadline, POLL, TimeoutPolicy::KillAndWait);
        assert!(status.unwrap().is_none());
        assert!(Instant::now() >= deadline);
        assert!(child.try_wait().unwrap().is_some_and(|s| !s.success()));
    }

    #[test]
    fn detach_leaves_the_child_running_on_timeout() {
        let mut child = spawn_blocked();
        let stdin = child.stdin.take();
        let deadline = Instant::now() + SHORT_WAIT;
        let status = wait_child_until(&mut child, deadline, POLL, TimeoutPolicy::Detach);
        assert!(status.unwrap().is_none());
        assert!(child.try_wait().unwrap().is_none());
        drop(stdin);
        assert!(child.wait().unwrap().success());
    }
}
