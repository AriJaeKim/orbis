//! Global ESTOP for new work. Adapted from NousResearch/hermes-agent
//! (agent/estop.py, Copyright (c) 2025 Nous Research, MIT), which credits
//! gastownhall/gastown (estop.go, MIT). See NOTICE.
#![forbid(unsafe_code)]

use crate::hook_timers::{
    HookExecutionResult, HookRunStatus, HookTimerExecutor, HookTimerRecord, SubprocessHookTimerExecutor,
};
use crate::storage;
use chrono::{DateTime, Utc};
use fw_contract::operations::EstopStatus;
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

pub(crate) const BLOCKED: &str = "estop_active";
pub(crate) const MAX_REQUEST_BYTES: usize = 4096;
const MAX_SENTINEL_BYTES: usize = 8192;
const NAME: &str = "ESTOP";

#[derive(Serialize, Deserialize)]
struct Sentinel {
    reason: Option<String>,
    activated_at: DateTime<Utc>,
    activated_by: String,
    scope: String,
}

// Never trust an "active" field or cache a negative result. Only confirmed
// absence releases admission, including when an operator creates an empty file.
pub(crate) fn active(dir: &Path) -> bool {
    storage::verify_dir_no_reparse(dir)
        .and_then(|()| storage::regular_exists_no_follow(&dir.join(NAME)))
        .unwrap_or(true)
}

pub(crate) fn status(dir: &Path) -> EstopStatus {
    let mut status = EstopStatus {
        active: active(dir),
        corrupt: false,
        reason: None,
        activated_at: None,
        activated_by: None,
        scope: "global".into(),
    };
    if status.active {
        match storage::read(&dir.join(NAME), MAX_SENTINEL_BYTES)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Sentinel>(&bytes).ok())
        {
            Some(s) if s.scope == "global" && !s.activated_by.trim().is_empty() => {
                status.reason = s.reason;
                status.activated_at = Some(s.activated_at.to_rfc3339());
                status.activated_by = Some(s.activated_by);
            }
            _ => {
                status.corrupt = true;
                status.reason = Some("ESTOP corrupt or unreadable (fail-closed)".into());
            }
        }
    }
    status
}

pub(crate) fn engage(dir: &Path, reason: Option<String>, now: DateTime<Utc>) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Sentinel {
        reason,
        activated_at: now,
        activated_by: "local_api".into(),
        scope: "global".into(),
    })?;
    if bytes.len() > MAX_SENTINEL_BYTES {
        return Err(storage::invalid("ESTOP too large"));
    }
    storage::ensure_dir_no_reparse(dir)?;
    storage::atomic_private(&dir.join(NAME), &bytes)
}

pub(crate) fn clear(dir: &Path) -> io::Result<()> {
    storage::remove_if_present(&dir.join(NAME))?;
    #[cfg(unix)]
    match storage::sync_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
    #[cfg(not(unix))]
    Ok(())
}

// Hook timers have a separate worker that can launch a subprocess without
// going through the scheduler. Report a refused attempt in its existing log.
pub(crate) struct HookExecutor(pub(crate) std::path::PathBuf);

impl HookTimerExecutor for HookExecutor {
    fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
        if !active(&self.0) {
            return SubprocessHookTimerExecutor.execute(timer, started_at_ms);
        }
        HookExecutionResult {
            started_at_ms,
            finished_at_ms: started_at_ms,
            duration_ms: 0,
            status: HookRunStatus::SpawnError,
            exit_code: None,
            timed_out: false,
            error: Some(BLOCKED.into()),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn estop_only_absence_releases_admission() {
        let tmp = storage::tests::TempDir::new("estop");
        let dir = tmp.path();
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(NAME);
        assert!(!active(dir));
        for bytes in [
            b"".as_slice(),
            b"{",
            br#"{"active":false}"#,
            &[b' '; MAX_SENTINEL_BYTES + 1],
        ] {
            fs::write(&path, bytes).unwrap();
            let state = status(dir);
            assert!(state.active && state.corrupt);
            assert!(state.reason.unwrap().contains("fail-closed"));
        }
        clear(dir).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(active(dir) && status(dir).corrupt);
        assert!(clear(dir).is_err());
        assert!(active(dir));
    }

    #[test]
    fn estop_blocks_background_hook_processes() {
        use crate::hook_timers::HookTimerAccess;
        let tmp = storage::tests::TempDir::new("estop-hook");
        let access = HookTimerAccess::open_with_executor(
            tmp.path(),
            Box::new(HookExecutor(tmp.path().to_owned())),
        );
        let service = access.service().unwrap();
        let input = serde_json::from_value(serde_json::json!({
            "name": "paused", "command": "unused-executable",
            "cadence": {"kind":"interval", "interval_secs": 3600}
        })).unwrap();
        let timer = service.store().create(input, 0).unwrap();
        engage(tmp.path(), None, Utc::now()).unwrap();
        assert_eq!(service.tick(3_600_000).errors, 1);
        let timer = service.store().get(&timer.id).unwrap().unwrap();
        assert_eq!(timer.last_error.as_deref(), Some(BLOCKED));
    }

    #[cfg(windows)]
    #[test]
    fn estop_unreadable_file_keeps_pause() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = storage::tests::TempDir::new("estop-lock");
        let dir = tmp.path();
        engage(dir, None, Utc::now()).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join(NAME))
            .unwrap();
        assert!(active(dir) && status(dir).corrupt);
        assert!(clear(dir).is_err());
        drop(lock);
        assert!(!status(dir).corrupt);
    }
}
