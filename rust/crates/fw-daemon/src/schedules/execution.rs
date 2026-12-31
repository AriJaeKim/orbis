//! Honest answer to "will a due schedule or loop actually run work?".
//!
//! Stored `active` / `enabled` flags only say what a user asked for. Whether a
//! tick launches anything depends on how the daemon wired the scheduler, so every
//! client-facing payload carries this status next to those flags.

use super::*;
use serde::Serialize;

/// How this daemon process is wired to execute due schedules and loops.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedulerMode {
    /// `daemon_schedules.enabled` is off (or the HTTP API is off): no store, no tick.
    Disabled,
    /// `schedules.json` is unreadable or corrupt: nothing is scheduled.
    StoreUnavailable,
    /// Records can be edited (and manual Run Now executes when an executor is
    /// wired), but this process runs no background tick (shared-state daemon).
    EditOnly,
    /// A tick runs, but the dispatcher launches nothing (no prompt executor wired).
    RecordOnly,
    /// A tick runs and the dispatcher launches real work.
    Executing,
}

impl SchedulerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::StoreUnavailable => "store_unavailable",
            Self::EditOnly => "edit_only",
            Self::RecordOnly => "record_only",
            Self::Executing => "executing",
        }
    }

    fn reason(self) -> Option<&'static str> {
        match self {
            Self::Disabled => Some("daemon_schedules is not enabled; nothing is scheduled"),
            Self::StoreUnavailable => Some("schedules.json is unreadable; nothing is scheduled"),
            Self::EditOnly => Some("this daemon runs no scheduler tick; runs are not launched"),
            Self::RecordOnly => {
                Some("no prompt executor is wired; due runs are recorded but launch nothing")
            }
            Self::Executing => None,
        }
    }
}

/// Last tick's health, so a failing tick cannot look like a healthy one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastTickStatus {
    pub succeeded: usize,
    pub failed: usize,
    pub store_error: Option<String>,
    pub loops_error: Option<String>,
}

/// Scheduler capability reported to every client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SchedulerStatus {
    pub mode: SchedulerMode,
    /// `true` only when due work is actually launched by this daemon.
    pub executes: bool,
    /// `true` when it executes but the latest tick hit a store or loop-config error.
    pub degraded: bool,
    pub reason: Option<String>,
    pub last_tick: Option<LastTickStatus>,
}

impl SchedulerStatus {
    fn without_tick(mode: SchedulerMode) -> Self {
        Self {
            mode,
            executes: mode == SchedulerMode::Executing,
            degraded: false,
            reason: mode.reason().map(str::to_owned),
            last_tick: None,
        }
    }

    /// Status for a daemon with no schedule access wired at all.
    pub fn unavailable() -> Self {
        Self::without_tick(SchedulerMode::Disabled)
    }

    /// Whether enabled work can run right now (executing, even if the last tick erred).
    pub fn can_run(&self) -> bool {
        self.executes
    }
}

impl ScheduleAccess {
    /// Capability of this access: never reports execution it cannot perform.
    pub fn scheduler_status(&self) -> SchedulerStatus {
        match self {
            Self::Disabled => SchedulerStatus::without_tick(SchedulerMode::Disabled),
            Self::StoreUnavailable => {
                SchedulerStatus::without_tick(SchedulerMode::StoreUnavailable)
            }
            Self::EditOnly(service) => {
                let mut status = SchedulerStatus::without_tick(SchedulerMode::EditOnly);
                if service.dispatcher_executes() {
                    status.reason = Some(
                        "this daemon runs no background scheduler tick; automatic runs are disabled (manual Run Now is available)"
                            .to_owned(),
                    );
                }
                status
            }
            Self::Ready(service) => {
                let mode = if service.dispatcher_executes() {
                    SchedulerMode::Executing
                } else {
                    SchedulerMode::RecordOnly
                };
                let mut status = SchedulerStatus::without_tick(mode);
                if let Some(tick) = service.last_tick_report() {
                    status.degraded = mode == SchedulerMode::Executing
                        && (tick.store_error.is_some() || tick.loops_error.is_some());
                    if status.degraded {
                        status.reason = tick
                            .store_error
                            .clone()
                            .or_else(|| tick.loops_error.clone());
                    }
                    status.last_tick = Some(LastTickStatus {
                        succeeded: tick.succeeded,
                        failed: tick.failed,
                        store_error: tick.store_error,
                        loops_error: tick.loops_error,
                    });
                }
                status
            }
        }
    }
}
