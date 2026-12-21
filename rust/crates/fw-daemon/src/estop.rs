//! Global ESTOP for new work. Adapted from NousResearch/hermes-agent
//! (agent/estop.py, Copyright (c) 2025 Nous Research, MIT), which credits
//! gastownhall/gastown (estop.go, MIT). See NOTICE.
#![forbid(unsafe_code)]

use crate::storage;
use chrono::{DateTime, Utc};
use fw_contract::operations::EstopStatus;
use serde::{Deserialize, Serialize};
use same_file::Handle;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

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

// A store writer can recreate a vanished directory between two admission
// checks. Keep the original directory open while paused so file IDs cannot
// be recycled. Only absence in that same directory or an explicit DELETE
// may release the pause. Never cache a negative sentinel lookup.
static PAUSED: LazyLock<Mutex<HashMap<PathBuf, Handle>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn active(dir: &Path) -> bool {
    check(dir).unwrap_or(true)
}

fn check(dir: &Path) -> io::Result<bool> {
    storage::verify_dir_no_reparse(dir)?;
    let mut paused = PAUSED.lock().map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
    let current = Handle::from_path(dir)?;
    if paused.get(dir).is_some_and(|original| *original != current) {
        return Ok(true);
    }
    match storage::regular_exists_no_follow(&dir.join(NAME)) {
        Ok(false) if dir.is_dir() && Handle::from_path(dir)? == current => {
            paused.remove(dir);
            Ok(false)
        }
        _ => {
            paused.insert(dir.to_owned(), current);
            Ok(true)
        }
    }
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
    let mut paused = PAUSED.lock().map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
    paused.insert(dir.to_owned(), Handle::from_path(dir)?);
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
    let mut paused = PAUSED.lock().map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
    if !dir.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let current = Handle::from_path(dir)?;
    storage::regular_exists_no_follow(&dir.join(NAME))?;
    storage::remove_if_present(&dir.join(NAME))?;
    #[cfg(unix)]
    if let Err(err) = storage::sync_dir(dir)
        && !storage::is_ignorable_dir_sync_error(&err)
    {
        return Err(err);
    }
    if Handle::from_path(dir)? != current {
        return Err(storage::invalid("ESTOP state directory changed"));
    }
    paused.remove(dir);
    Ok(())
}

/// A marker forces a fresh status read without exposing the operator's reason.
pub(crate) fn notify(bus: &crate::sse::EventBus, active: bool) {
    bus.publish(crate::sse::LiveEvent::LocalReadingUpdated {
        snapshot: serde_json::json!({"truncated": true, "reason": "estop_changed",
            "estop": {"active": active}}),
        updated_at: None,
    });
}

pub(crate) fn poll(dir: &Path, previous: &mut bool, bus: &crate::sse::EventBus) {
    let current = active(dir);
    if current != *previous {
        *previous = current;
        notify(bus, current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook_timers::{HookRunStatus, HookTimerAccess};
    use std::fs;

    #[test]
    fn estop_survives_hook_tick_and_another_writer_recreating_the_directory() {
        let tmp = storage::tests::TempDir::new("estop-hook-rename");
        let dir = tmp.path().join("daemon");
        engage(&dir, None, Utc::now()).unwrap();
        let access = HookTimerAccess::open(&dir);
        fs::rename(&dir, tmp.path().join("paused")).unwrap();
        assert_eq!(access.service().unwrap().tick(0).executed, 0);
        assert!(!dir.exists());
        storage::ensure_dir_no_reparse(&dir).unwrap();
        assert!(active(&dir) && status(&dir).corrupt);
        clear(&dir).unwrap();
        assert!(!active(&dir));
    }

    #[test]
    fn estop_replacement_between_checks_does_not_release_manual_pause() {
        let tmp = storage::tests::TempDir::new("estop-manual-rename");
        let dir = tmp.path().join("daemon");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(NAME), b"").unwrap();
        assert!(active(&dir));
        fs::rename(&dir, tmp.path().join("paused")).unwrap();
        fs::create_dir(&dir).unwrap();
        assert!(active(&dir));
        clear(&dir).unwrap();
    }

    #[test]
    fn estop_clear_requires_an_existing_directory() {
        let tmp = storage::tests::TempDir::new("estop-missing");
        let dir = tmp.path().join("missing");
        assert_eq!(clear(&dir).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!dir.exists());
    }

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
        let tmp = storage::tests::TempDir::new("estop-hook");
        let access = HookTimerAccess::open(tmp.path());
        let service = access.service().unwrap();
        let input = serde_json::from_value(serde_json::json!({
            "name": "paused", "command": std::env::current_exe().unwrap(),
            "args": ["--help"],
            "cadence": {"kind":"interval", "interval_secs": 3600}
        })).unwrap();
        let timer = service.store().create(input, 0).unwrap();
        service.request_run(&timer.id, 1).unwrap();
        engage(tmp.path(), None, Utc::now()).unwrap();
        assert_eq!(service.tick(3_600_000).executed, 0);
        assert_eq!(service.pending_runs(), 1);
        assert!(service.run_timer_now(&timer.id, 3_600_000).is_err());
        assert_eq!(service.drain_pending(3_600_000).errors, 1);
        let timer = service.store().get(&timer.id).unwrap().unwrap();
        assert_eq!(timer.run_count, 1);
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
