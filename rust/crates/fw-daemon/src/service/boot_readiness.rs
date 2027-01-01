//! Opt-in, read-only Linux headless boot-readiness probe.
//!
//! Reports whether the systemd user unit is enabled and whether the owning user has linger
//! enabled, separately from current runtime health. The evaluation logic is cross-platform and
//! driven through [`ProbeRunner`], so tests never invoke the host `systemctl` / `loginctl`.
//! Unknown is never reported as true or false: it stays `None`.

use serde::Serialize;
use std::time::Duration;

/// Hard upper bound for any live probe subprocess.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutput {
    pub success: bool,
    pub stdout: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    /// Binary not found or could not be spawned.
    Unavailable,
    /// The probe did not finish within [`PROBE_TIMEOUT`].
    TimedOut,
}

/// Runs one read-only command and returns its exit status and stdout.
pub trait ProbeRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<ProbeOutput, ProbeError>;
}

impl<F> ProbeRunner for F
where
    F: Fn(&str, &[&str]) -> Result<ProbeOutput, ProbeError>,
{
    fn run(&self, program: &str, args: &[&str]) -> Result<ProbeOutput, ProbeError> {
        self(program, args)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Ready,
    UnitNotEnabled,
    LingerDisabled,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinuxBootReadiness {
    /// Unit enabled and linger on: starts at boot without a login. `None` = unknown.
    pub boot_ready: Option<bool>,
    /// Linger on: user services survive the last logout. `None` = unknown.
    pub logout_survives: Option<bool>,
    pub unit_enabled: Option<bool>,
    pub linger: Option<bool>,
    pub reason: Reason,
}

impl LinuxBootReadiness {
    pub fn unknown() -> Self {
        Self {
            boot_ready: None,
            logout_survives: None,
            unit_enabled: None,
            linger: None,
            reason: Reason::Unknown,
        }
    }
}

/// `systemctl --user is-enabled` state word → enabled?; unrecognized or empty → unknown.
pub fn parse_unit_state(stdout: &str) -> Option<bool> {
    match stdout.trim() {
        "enabled" => Some(true),
        // `enabled-runtime` lives in /run and is gone after reboot; `alias` says nothing about
        // the unit's own enablement.
        "alias" => None,
        "enabled-runtime" | "disabled" | "masked" | "masked-runtime" | "static" | "linked"
        | "linked-runtime" | "indirect" | "generated" | "transient" | "not-found" => Some(false),
        _ => None,
    }
}

/// `loginctl show-user -p Linger --value` output → linger?; anything else → unknown.
pub fn parse_linger(stdout: &str) -> Option<bool> {
    match stdout.trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// `unit` must be a plain unit name and `uid` decimal digits, so no argument can look like a flag.
fn safe_arg(s: &str, allow: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(allow)
}

pub fn evaluate(runner: &impl ProbeRunner, unit: &str, uid: &str) -> LinuxBootReadiness {
    if !safe_arg(unit, |c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
        || !safe_arg(uid, |c| c.is_ascii_digit())
    {
        return LinuxBootReadiness::unknown();
    }
    // A non-zero exit still carries a meaningful state word (e.g. "disabled"), so classify by
    // stdout; a bus failure prints nothing there and stays unknown.
    let enabled = runner
        .run("systemctl", &["--user", "is-enabled", "--", unit])
        .ok()
        .and_then(|o| parse_unit_state(&o.stdout));
    let Some(enabled) = enabled else {
        return LinuxBootReadiness::unknown();
    };
    let linger = runner
        .run("loginctl", &["show-user", uid, "-p", "Linger", "--value"])
        .ok()
        .filter(|o| o.success)
        .and_then(|o| parse_linger(&o.stdout));
    let (boot_ready, reason) = match (enabled, linger) {
        (false, _) => (Some(false), Reason::UnitNotEnabled),
        (true, Some(true)) => (Some(true), Reason::Ready),
        (true, Some(false)) => (Some(false), Reason::LingerDisabled),
        (true, None) => (None, Reason::Unknown),
    };
    LinuxBootReadiness {
        boot_ready,
        logout_survives: linger,
        unit_enabled: Some(enabled),
        linger,
        reason,
    }
}

/// Spawns `program` with null stdin/stderr, waits at most `timeout`, kills it on expiry.
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(crate) fn run_bounded(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<ProbeOutput, ProbeError> {
    use std::{
        io::Read,
        process::Stdio,
        time::Instant,
    };
    let mut child = fw_core::child_env::command(program, fw_core::child_env::Child::Tool)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ProbeError::Unavailable)?;
    let until = Instant::now() + timeout.min(PROBE_TIMEOUT);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProbeError::TimedOut);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProbeError::Unavailable);
            }
        }
    };
    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.by_ref().take(4096).read_to_string(&mut stdout);
    }
    Ok(ProbeOutput {
        success: status.success(),
        stdout,
    })
}

#[cfg(target_os = "linux")]
pub struct LiveRunner;
#[cfg(target_os = "linux")]
impl ProbeRunner for LiveRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<ProbeOutput, ProbeError> {
        run_bounded(program, args, PROBE_TIMEOUT)
    }
}

/// Live read-only probe for the registered unit; unknown on any other platform.
#[allow(unsafe_code, reason = "reads the effective user ID through libc")]
pub fn probe_live(unit: &str) -> LinuxBootReadiness {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() }.to_string();
        evaluate(&LiveRunner, unit, &uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = unit;
        LinuxBootReadiness::unknown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn out(success: bool, stdout: &str) -> Result<ProbeOutput, ProbeError> {
        Ok(ProbeOutput {
            success,
            stdout: stdout.into(),
        })
    }

    fn fixture(
        unit: Result<ProbeOutput, ProbeError>,
        linger: Result<ProbeOutput, ProbeError>,
    ) -> (LinuxBootReadiness, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let runner = |program: &str, args: &[&str]| {
            calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            if program == "systemctl" {
                unit.clone()
            } else {
                linger.clone()
            }
        };
        let r = evaluate(&runner, "fleet-watch-abc.service", "1000");
        (r, calls.into_inner())
    }

    #[test]
    fn enabled_with_linger_is_boot_ready_and_uses_read_only_commands() {
        let (r, calls) = fixture(out(true, "enabled\n"), out(true, "yes\n"));
        assert_eq!(r.boot_ready, Some(true));
        assert_eq!(r.logout_survives, Some(true));
        assert_eq!(r.reason, Reason::Ready);
        assert_eq!(
            calls,
            [
                "systemctl --user is-enabled -- fleet-watch-abc.service",
                "loginctl show-user 1000 -p Linger --value"
            ]
        );
    }

    #[test]
    fn enabled_runtime_is_not_boot_ready_but_logout_follows_linger() {
        let (r, _) = fixture(out(true, "enabled-runtime\n"), out(true, "yes\n"));
        assert_eq!(r.boot_ready, Some(false));
        assert_eq!(r.unit_enabled, Some(false));
        assert_eq!(r.logout_survives, Some(true));
        assert_eq!(r.reason, Reason::UnitNotEnabled);
    }

    #[test]
    fn alias_state_is_unknown() {
        assert_eq!(parse_unit_state("alias\n"), None);
        let (r, _) = fixture(out(true, "alias\n"), out(true, "yes\n"));
        assert_eq!(r, LinuxBootReadiness::unknown());
    }

    #[test]
    fn enabled_without_linger_is_not_boot_ready() {
        let (r, _) = fixture(out(true, "enabled\n"), out(true, "no\n"));
        assert_eq!(r.boot_ready, Some(false));
        assert_eq!(r.logout_survives, Some(false));
        assert_eq!(r.reason, Reason::LingerDisabled);
    }

    #[test]
    fn disabled_masked_static_are_not_enabled() {
        for state in ["disabled", "masked", "static"] {
            let (r, _) = fixture(out(false, &format!("{state}\n")), out(true, "yes\n"));
            assert_eq!(r.boot_ready, Some(false), "{state}");
            assert_eq!(r.reason, Reason::UnitNotEnabled, "{state}");
            assert_eq!(r.unit_enabled, Some(false));
        }
    }

    #[test]
    fn unavailable_bus_failure_or_garbage_is_unknown_never_false() {
        // user bus unavailable: non-zero exit, empty stdout
        let (r, _) = fixture(out(false, ""), out(true, "yes\n"));
        assert_eq!(r, LinuxBootReadiness::unknown());
        let (r, _) = fixture(Err(ProbeError::Unavailable), out(true, "yes\n"));
        assert_eq!(r.boot_ready, None);
        let (r, _) = fixture(out(true, "weird-state\n"), out(true, "yes\n"));
        assert_eq!(r.boot_ready, None);
        // enabled but linger probe failed / unparsable / non-zero
        for linger in [
            Err(ProbeError::Unavailable),
            out(false, "yes\n"),
            out(true, "maybe\n"),
            out(true, ""),
        ] {
            let (r, _) = fixture(out(true, "enabled\n"), linger);
            assert_eq!(r.boot_ready, None);
            assert_eq!(r.logout_survives, None);
            assert_eq!(r.unit_enabled, Some(true));
            assert_eq!(r.reason, Reason::Unknown);
        }
    }

    #[test]
    fn stalled_probe_timeout_is_unknown() {
        let (r, _) = fixture(Err(ProbeError::TimedOut), out(true, "yes\n"));
        assert_eq!(r, LinuxBootReadiness::unknown());
        let (r, _) = fixture(out(true, "enabled\n"), Err(ProbeError::TimedOut));
        assert_eq!(r.boot_ready, None);
        assert_eq!(r.reason, Reason::Unknown);
    }

    #[test]
    fn unsafe_arguments_are_rejected_without_running_anything() {
        let runner =
            |_: &str, _: &[&str]| -> Result<ProbeOutput, ProbeError> { panic!("must not run") };
        assert_eq!(
            evaluate(&runner, "--now", "1000"),
            LinuxBootReadiness::unknown()
        );
        assert_eq!(
            evaluate(&runner, "fw.service", "root"),
            LinuxBootReadiness::unknown()
        );
    }

    #[cfg(unix)]
    #[test]
    fn bounded_runner_kills_stalled_child_and_reports_missing_binary() {
        let start = std::time::Instant::now();
        let r = run_bounded("sleep", &["5"], Duration::from_millis(150));
        assert_eq!(r, Err(ProbeError::TimedOut));
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(
            run_bounded("fw-no-such-binary-xyz", &[], PROBE_TIMEOUT),
            Err(ProbeError::Unavailable)
        );
        let ok = run_bounded("echo", &["yes"], PROBE_TIMEOUT).unwrap();
        assert!(ok.success && ok.stdout.trim() == "yes");
    }

    #[test]
    fn serializes_unknown_as_null() {
        let v = serde_json::to_value(LinuxBootReadiness::unknown()).unwrap();
        assert!(v["boot_ready"].is_null() && v["logout_survives"].is_null());
        assert_eq!(v["reason"], "unknown");
    }
}
