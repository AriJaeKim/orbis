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
#[serde(deny_unknown_fields)]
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
        // NotFound on the leaf can also mean that the entire state directory vanished.
        .map(|present| present || !dir.is_dir())
        .unwrap_or(true)
}

fn clean_reason(mut reason: String) -> Option<String> {
    reason.retain(|c| !matches!(c, '\0'..='\x1f' | '\x7f' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'));
    let reason = reason.trim();
    (!reason.is_empty()).then(|| reason.to_owned())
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
        let sentinel = match storage::read(&dir.join(NAME), MAX_SENTINEL_BYTES) {
            Ok(bytes) => {
                let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                serde_json::from_slice::<Sentinel>(json).ok()
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound && !active(dir) => {
                status.active = false;
                return status;
            }
            Err(_) => None,
        };
        match sentinel {
            Some(s) if s.scope == "global" && !s.activated_by.trim().is_empty() => {
                status.reason = s.reason.and_then(clean_reason);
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
        reason: reason.and_then(clean_reason),
        activated_at: now,
        activated_by: "local_api".into(),
        scope: "global".into(),
    })?;
    storage::ensure_dir_no_reparse(dir)?;
    let path = dir.join(NAME);
    storage::regular_exists_no_follow(&path)?;
    let result = if bytes.len() > MAX_SENTINEL_BYTES {
        Err(storage::invalid("ESTOP too large"))
    } else {
        storage::atomic_private(&path, &bytes)
    };
    if result.is_err() {
        // Never truncate a previous pause or follow a redirect on the fallback path.
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let _ = storage::regular(&path, &mut options).and_then(|(file, _)| file.sync_all());
    }
    result
}

pub(crate) fn clear(dir: &Path) -> io::Result<()> {
    storage::verify_dir_no_reparse(dir)?;
    storage::regular_exists_no_follow(&dir.join(NAME))?;
    storage::remove_if_present(&dir.join(NAME))?;
    #[cfg(unix)]
    match storage::sync_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound
            || storage::is_ignorable_dir_sync_error(&err) => Ok(()),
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
    fn missing_or_renamed_directory_never_releases_estop() {
        let tmp = storage::tests::TempDir::new("estop-rename");
        let dir = tmp.path().join("daemon");
        assert!(active(&dir));
        fs::create_dir(&dir).unwrap();
        assert!(!active(&dir));
        engage(&dir, None, Utc::now()).unwrap();
        fs::rename(&dir, tmp.path().join("paused")).unwrap();
        let state = status(&dir);
        assert!(state.active && state.corrupt);
    }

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
            "name": "paused", "command": std::env::current_exe().unwrap(),
            "args": ["--help"],
            "cadence": {"kind":"interval", "interval_secs": 3600}
        })).unwrap();
        let timer = service.store().create(input, 0).unwrap();
        engage(tmp.path(), None, Utc::now()).unwrap();
        assert_eq!(service.tick(3_600_000).errors, 1);
        let timer = service.store().get(&timer.id).unwrap().unwrap();
        assert_eq!(timer.last_error.as_deref(), Some(BLOCKED));
        clear(tmp.path()).unwrap();
        let log = service.run_timer_now(&timer.id, 3_600_001).unwrap();
        assert_eq!(log.status, HookRunStatus::Succeeded, "{log:?}");
    }

    #[test]
    fn estop_metadata_is_strict_and_accepts_bom() {
        let tmp = storage::tests::TempDir::new("estop-metadata");
        let dir = tmp.path();
        let path = dir.join(NAME);
        engage(dir, Some(" \u{202a}\0go\n\u{2069}od\x7f ".into()), Utc::now()).unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, [b"\xef\xbb\xbf".as_slice(), &bytes].concat()).unwrap();
        assert_eq!(status(dir).reason.as_deref(), Some("good"));
        for (key, value) in [("scope", "local"), ("activated_by", "  "), ("extra", "value")] {
            let mut data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            data[key] = value.into();
            fs::write(&path, data.to_string()).unwrap();
            let state = status(dir);
            assert!(state.active && state.corrupt);
        }
        engage(dir, Some(" \t ".into()), Utc::now()).unwrap();
        assert_eq!(status(dir).reason, None);
    }

    #[test]
    fn estop_failed_write_pauses_without_overwriting_existing_reason() {
        let tmp = storage::tests::TempDir::new("estop-size");
        let dir = tmp.path();
        let oversized = || Some("x".repeat(MAX_SENTINEL_BYTES));
        assert!(engage(dir, oversized(), Utc::now()).is_err());
        assert!(active(dir) && status(dir).corrupt);
        engage(dir, Some("keep".into()), Utc::now()).unwrap();
        assert!(engage(dir, oversized(), Utc::now()).is_err());
        assert_eq!(status(dir).reason.as_deref(), Some("keep"));
    }

    #[test]
    fn estop_rejects_redirects() {
        let tmp = storage::tests::TempDir::new("estop-link");
        let dir = tmp.path();
        let target = dir.join("other");
        engage(&target, None, Utc::now()).unwrap();
        let _guard = storage::tests::RedirectGuard::new(dir.join(NAME), &target);
        assert!(active(dir) && status(dir).corrupt);
        assert!(engage(dir, None, Utc::now()).is_err());
        assert!(clear(dir).is_err());
        assert!(active(&target) && !status(&target).corrupt);
    }

    #[cfg(unix)]
    #[test]
    fn estop_unreadable_file_keeps_pause() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = storage::tests::TempDir::new("estop-mode");
        let dir = tmp.path();
        engage(dir, None, Utc::now()).unwrap();
        let path = dir.join(NAME);
        let mode = fs::metadata(&path).unwrap().permissions();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        // Privileged CI processes can bypass mode bits.
        let unreadable = fs::File::open(&path).is_err();
        let state = status(dir);
        fs::set_permissions(&path, mode).unwrap();
        assert!(state.active);
        if unreadable {
            assert!(state.corrupt);
        }
        assert!(!status(dir).corrupt);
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
