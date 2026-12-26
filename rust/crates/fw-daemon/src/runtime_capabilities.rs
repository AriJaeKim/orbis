//! Read-only snapshot of daemon services and background workers. Active means
//! wired for use in this process, without promising a successful upstream call.
#![forbid(unsafe_code)]

#[cfg(test)]
use crate::runtime::Options;
pub trait CapabilityOptions {
    fn http_enabled(&self) -> bool;
    fn harness_enabled(&self) -> bool;
    fn harness_targets_is_empty(&self) -> bool;
    fn delegate_runner_enabled(&self) -> bool;
    fn pr_watch_enabled(&self) -> bool;
    fn shared_state(&self) -> bool;
    fn hook_timers_enabled(&self) -> bool;
    fn schedules_enabled(&self) -> bool;
}

use serde::Serialize;

const ENABLE_HTTP: &str = "Set daemon_http.enabled to true and restart the daemon.";
const ENABLE_HARNESS: &str = "Set native_harness.enabled to true and restart the daemon.";
const CONFIGURE_TARGET: &str = "Configure a loopback server in native_harness.targets.";
const CHECK_HARNESS: &str = "Check daemon startup logs for native harness initialization errors.";
const CONFIGURE_RUNNER: &str = "Set delegate_runner.enabled to true and restart the daemon.";
const CHECK_RUNNER: &str = "Check delegate_runner.program_paths and runner startup errors.";
const ENABLE_PRS: &str = "Enable PR Watch in Settings on the primary daemon.";
const CHECK_WATCHER: &str = "Check daemon startup logs and access to pr_watches.json.";
const CHECK_GH: &str = "Install gh on the daemon PATH and verify access with gh auth status.";
pub(crate) const ENABLE_TIMERS: &str =
    "Set daemon_hook_timers.enabled to true and restart the daemon.";
const CHECK_TIMERS: &str = "Check access to hook-timers.json and timer worker startup errors.";
const USE_PRIMARY: &str = "Use the primary daemon. Shared-state instances skip background ticks.";
const ENABLE_SCHEDULES: &str = "Set daemon_schedules.enabled to true and restart the daemon.";
const SCHEDULES_RECORD_ONLY: &str =
    "Schedules are recorded but not run. Enable native_harness and restart the daemon.";
const CHECK_SCHEDULER: &str = "Check access to schedules.json and scheduler startup errors.";
const REFILL_NEEDS_WEB: &str =
    "Enable daemon_web_host and restart the daemon to track active prompts.";
const REFILL_NEEDS_RUNNER: &str =
    "Slot refill only records targets. Enable delegate_runner and restart the daemon.";

/// Observations from startup or existing health checks. Unknown defaults to
/// absent. Do not infer these from enabled flags or counts of in-flight work.
#[derive(Debug, Default, Clone, Copy)]
pub struct RuntimeWiring {
    pub harness_attached: bool,
    /// Includes an explicit runner passed to run_with_options_and_runner.
    pub runner_attached: bool,
    /// Provides prompt occupancy for refill admission.
    pub refill_web_attached: bool,
    pub pr_watcher_attached: bool,
    /// Whether the daemon can use the GitHub CLI for PR polling.
    pub gh_available: bool,
    /// Requires both a ready hook timer store and a successfully started worker.
    pub hook_timer_worker_running: bool,
    /// Schedules run through the native harness instead of only being recorded.
    pub schedule_executor_attached: bool,
    pub scheduler_running: bool,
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
    pub schedules: Capability,
    /// The refill loop is wired; engine_settings.slot_refill.enabled decides if it acts.
    pub slot_refill: Capability,
}

pub(crate) fn pr_status(enabled: bool, shared: bool, attached: bool, gh: bool) -> Capability {
    use Capability::*;
    if !enabled {
        Disabled(ENABLE_PRS)
    } else if shared {
        Unavailable(USE_PRIMARY)
    } else if !attached {
        Unavailable(CHECK_WATCHER)
    } else if !gh {
        Unavailable(CHECK_GH)
    } else {
        Active
    }
}

/// Use the effective options after run overrides. No file reads, process
/// launches, or network calls are needed to render this snapshot.
pub fn snapshot(options: &impl CapabilityOptions, wiring: RuntimeWiring) -> RuntimeCapabilities {
    use Capability::*;

    if !options.http_enabled() {
        return RuntimeCapabilities {
            harness: Disabled(ENABLE_HTTP),
            delegates: Disabled(ENABLE_HTTP),
            prs: Disabled(ENABLE_HTTP),
            hook_timers: Disabled(ENABLE_HTTP),
            schedules: Disabled(ENABLE_HTTP),
            slot_refill: Disabled(ENABLE_HTTP),
        };
    }

    RuntimeCapabilities {
        harness: if !options.harness_enabled() {
            Disabled(ENABLE_HARNESS)
        } else if options.harness_targets_is_empty() {
            Unconfigured(CONFIGURE_TARGET)
        } else if !wiring.harness_attached {
            Unavailable(CHECK_HARNESS)
        } else {
            Active
        },
        delegates: if wiring.runner_attached {
            Active
        } else if options.delegate_runner_enabled() {
            Unavailable(CHECK_RUNNER)
        } else {
            Unconfigured(CONFIGURE_RUNNER)
        },
        prs: pr_status(
            options.pr_watch_enabled(),
            options.shared_state(),
            wiring.pr_watcher_attached,
            wiring.gh_available,
        ),
        hook_timers: if !options.hook_timers_enabled() {
            Disabled(ENABLE_TIMERS)
        } else if options.shared_state() {
            Unavailable(USE_PRIMARY)
        } else if !wiring.hook_timer_worker_running {
            Unavailable(CHECK_TIMERS)
        } else {
            Active
        },
        schedules: if !options.schedules_enabled() {
            Disabled(ENABLE_SCHEDULES)
        } else if options.shared_state() {
            Unavailable(USE_PRIMARY)
        } else if !wiring.schedule_executor_attached {
            Unconfigured(SCHEDULES_RECORD_ONLY)
        } else if !wiring.scheduler_running {
            Unavailable(CHECK_SCHEDULER)
        } else {
            Active
        },
        slot_refill: if options.shared_state() {
            Unavailable(USE_PRIMARY)
        } else if !wiring.refill_web_attached {
            Unavailable(REFILL_NEEDS_WEB)
        } else if !wiring.runner_attached {
            Unconfigured(REFILL_NEEDS_RUNNER)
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
        refill_web_attached: true,
        pr_watcher_attached: true,
        gh_available: true,
        hook_timer_worker_running: true,
        schedule_executor_attached: true,
        scheduler_running: true,
    };

    fn enabled() -> Options {
        let mut options = Options::default();
        options.http.enabled = true;
        options.harness.enabled = true;
        options.delegate_runner.enabled = true;
        options.pr_watch_enabled = true;
        options.hook_timers.enabled = true;
        options.schedules.enabled = true;
        options
    }

    #[test]
    fn http_is_required_for_every_subsystem() {
        let mut options = enabled();
        options.http.enabled = false;
        let caps = snapshot(&options, READY);
        let all = [
            caps.harness,
            caps.delegates,
            caps.prs,
            caps.hook_timers,
            caps.schedules,
            caps.slot_refill,
        ];
        for cap in all {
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
        assert_eq!(caps.schedules, Disabled(ENABLE_SCHEDULES));
        assert_eq!(caps.slot_refill, Unavailable(REFILL_NEEDS_WEB));
        let web = RuntimeWiring {
            refill_web_attached: true,
            ..Default::default()
        };
        assert_eq!(
            snapshot(&options, web).slot_refill,
            Unconfigured(REFILL_NEEDS_RUNNER)
        );
    }

    #[test]
    fn enabled_flags_alone_cannot_confirm_availability() {
        let caps = snapshot(&enabled(), RuntimeWiring::default());
        assert_eq!(caps.harness, Unavailable(CHECK_HARNESS));
        assert_eq!(caps.delegates, Unavailable(CHECK_RUNNER));
        assert_eq!(caps.prs, Unavailable(CHECK_WATCHER));
        assert_eq!(caps.hook_timers, Unavailable(CHECK_TIMERS));
        assert_eq!(caps.schedules, Unconfigured(SCHEDULES_RECORD_ONLY));
        let recorder = RuntimeWiring {
            schedule_executor_attached: true,
            ..RuntimeWiring::default()
        };
        assert_eq!(
            snapshot(&enabled(), recorder).schedules,
            Unavailable(CHECK_SCHEDULER)
        );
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
        assert_eq!(caps.schedules, Unavailable(USE_PRIMARY));
        assert_eq!(caps.slot_refill, Unavailable(USE_PRIMARY));
    }

    #[test]
    fn primary_can_use_an_injected_runner_without_subprocess_opt_in() {
        let mut options = enabled();
        options.delegate_runner.enabled = false;
        let caps = snapshot(&options, READY);
        let all = [
            caps.harness,
            caps.delegates,
            caps.prs,
            caps.hook_timers,
            caps.schedules,
            caps.slot_refill,
        ];
        for cap in all {
            assert_eq!(cap, Active);
        }
    }

    #[test]
    fn missing_targets_and_gh_have_distinct_public_setup_hints() {
        let mut options = enabled();
        options.harness.targets.clear();
        options.hook_timers.enabled = false;
        options.schedules.enabled = false;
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
                "hook_timers": {"status": "disabled", "setup_hint": ENABLE_TIMERS},
                "schedules": {"status": "disabled", "setup_hint": ENABLE_SCHEDULES},
                "slot_refill": {"status": "active"}
            })
        );
    }
}
