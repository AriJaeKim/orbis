//! Read-only snapshot of daemon services and background workers. Active means
//! wired for use in this process, without promising a successful upstream call.
#![forbid(unsafe_code)]

use crate::runtime::Options;
use serde::Serialize;

const ENABLE_HTTP: &str = "Set daemon_http.enabled to true and restart the daemon.";
const ENABLE_HARNESS: &str = "Set native_harness.enabled to true and restart the daemon.";
const CONFIGURE_TARGET: &str = "Configure a loopback server in native_harness.targets.";
const CHECK_HARNESS: &str = "Check daemon startup logs for native harness initialization errors.";
const CONFIGURE_RUNNER: &str = "Set delegate_runner.enabled to true and restart the daemon.";
const CHECK_RUNNER: &str = "Check delegate_runner.program_paths and runner startup errors.";
const ENABLE_PRS: &str = "Set pr_watch.enabled to true and restart the daemon.";
const CHECK_WATCHER: &str = "Check daemon startup logs and access to pr_watches.json.";
const CHECK_GH: &str = "Install gh on the daemon PATH and verify access with gh auth status.";
const ENABLE_TIMERS: &str = "Set daemon_hook_timers.enabled to true and restart the daemon.";
const CHECK_TIMERS: &str = "Check access to hook-timers.json and timer worker startup errors.";
const USE_PRIMARY: &str = "Use the primary daemon. Shared-state instances skip background ticks.";

/// Observations from startup or existing health checks. Unknown defaults to
/// absent. Do not infer these from enabled flags or counts of in-flight work.
#[derive(Debug, Default, Clone, Copy)]
pub struct RuntimeWiring {
    pub harness_attached: bool,
    /// Includes an explicit runner passed to run_with_options_and_runner.
    pub runner_attached: bool,
    pub pr_watcher_attached: bool,
    /// Whether the daemon can use the GitHub CLI for PR polling.
    pub gh_available: bool,
    /// Requires both a ready hook timer store and a successfully started worker.
    pub hook_timer_worker_running: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "setup_hint", rename_all = "snake_case")]
pub enum Capability {
    Active,
    Disabled(&'static str),
    Unconfigured(&'static str),
    Unavailable(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RuntimeCapabilities {
    pub harness: Capability,
    pub delegates: Capability,
    pub prs: Capability,
    pub hook_timers: Capability,
}

/// Use the effective options after run overrides. No file reads, process
/// launches, or network calls are needed to render this snapshot.
pub fn snapshot(options: &Options, wiring: RuntimeWiring) -> RuntimeCapabilities {
    use Capability::*;

    if !options.http.enabled {
        return RuntimeCapabilities {
            harness: Disabled(ENABLE_HTTP),
            delegates: Disabled(ENABLE_HTTP),
            prs: Disabled(ENABLE_HTTP),
            hook_timers: Disabled(ENABLE_HTTP),
        };
    }

    RuntimeCapabilities {
        harness: if !options.harness.enabled {
            Disabled(ENABLE_HARNESS)
        } else if options.harness.targets.is_empty() {
            Unconfigured(CONFIGURE_TARGET)
        } else if !wiring.harness_attached {
            Unavailable(CHECK_HARNESS)
        } else {
            Active
        },
        delegates: if wiring.runner_attached {
            Active
        } else if options.delegate_runner.enabled {
            Unavailable(CHECK_RUNNER)
        } else {
            Unconfigured(CONFIGURE_RUNNER)
        },
        prs: if !options.pr_watch_enabled {
            Disabled(ENABLE_PRS)
        } else if options.shared_state {
            Unavailable(USE_PRIMARY)
        } else if !wiring.pr_watcher_attached {
            Unavailable(CHECK_WATCHER)
        } else if !wiring.gh_available {
            Unavailable(CHECK_GH)
        } else {
            Active
        },
        hook_timers: if !options.hook_timers.enabled {
            Disabled(ENABLE_TIMERS)
        } else if options.shared_state {
            Unavailable(USE_PRIMARY)
        } else if !wiring.hook_timer_worker_running {
            Unavailable(CHECK_TIMERS)
        } else {
            Active
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{Capability::*, *};
    use serde_json::{json, to_value};

    const READY: RuntimeWiring = RuntimeWiring {
        harness_attached: true,
        runner_attached: true,
        pr_watcher_attached: true,
        gh_available: true,
        hook_timer_worker_running: true,
    };

    fn enabled() -> Options {
        let mut options = Options::default();
        options.http.enabled = true;
        options.harness.enabled = true;
        options.delegate_runner.enabled = true;
        options.pr_watch_enabled = true;
        options.hook_timers.enabled = true;
        options
    }

    #[test]
    fn http_is_required_for_every_subsystem() {
        let mut options = enabled();
        options.http.enabled = false;
        let caps = snapshot(&options, READY);
        for cap in [caps.harness, caps.delegates, caps.prs, caps.hook_timers] {
            assert_eq!(cap, Disabled(ENABLE_HTTP));
        }
    }

    #[test]
    fn http_and_delegate_logs_alone_do_not_enable_workers() {
        let mut options = Options::default();
        options.http.enabled = true;
        options.delegate_logs_enabled = true;
        let caps = snapshot(&options, RuntimeWiring::default());
        assert_eq!(caps.harness, Disabled(ENABLE_HARNESS));
        assert_eq!(caps.delegates, Unconfigured(CONFIGURE_RUNNER));
        assert_eq!(caps.prs, Disabled(ENABLE_PRS));
        assert_eq!(caps.hook_timers, Disabled(ENABLE_TIMERS));
    }

    #[test]
    fn enabled_flags_alone_cannot_confirm_availability() {
        let caps = snapshot(&enabled(), RuntimeWiring::default());
        assert_eq!(caps.harness, Unavailable(CHECK_HARNESS));
        assert_eq!(caps.delegates, Unavailable(CHECK_RUNNER));
        assert_eq!(caps.prs, Unavailable(CHECK_WATCHER));
        assert_eq!(caps.hook_timers, Unavailable(CHECK_TIMERS));
    }

    #[test]
    fn shared_state_only_suppresses_background_ticks() {
        let mut options = enabled();
        options.shared_state = true;
        let caps = snapshot(&options, READY);
        assert_eq!(caps.harness, Active);
        assert_eq!(caps.delegates, Active);
        assert_eq!(caps.prs, Unavailable(USE_PRIMARY));
        assert_eq!(caps.hook_timers, Unavailable(USE_PRIMARY));
    }

    #[test]
    fn primary_can_use_an_injected_runner_without_subprocess_opt_in() {
        let mut options = enabled();
        options.delegate_runner.enabled = false;
        let caps = snapshot(&options, READY);
        for cap in [caps.harness, caps.delegates, caps.prs, caps.hook_timers] {
            assert_eq!(cap, Active);
        }
    }

    #[test]
    fn missing_targets_and_gh_have_distinct_public_setup_hints() {
        let mut options = enabled();
        options.harness.targets.clear();
        options.hook_timers.enabled = false;
        let wiring = RuntimeWiring {
            gh_available: false,
            ..READY
        };
        assert_eq!(
            to_value(snapshot(&options, wiring)).unwrap(),
            json!({
                "harness": {"status": "unconfigured", "setup_hint": CONFIGURE_TARGET},
                "delegates": {"status": "active"},
                "prs": {"status": "unavailable", "setup_hint": CHECK_GH},
                "hook_timers": {"status": "disabled", "setup_hint": ENABLE_TIMERS}
            })
        );
    }
}
