//! Best-effort cleanup of other sessions' old spill files.

use super::{SPILL_HEX_LEN, is_symlink_or_reparse};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const RETENTION_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
const RETENTION_MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
const RETENTION_MAX_FILES: usize = 2_000;
/// Directory entries read per pass, so a huge directory cannot stall a hook.
const RETENTION_MAX_SCAN_ENTRIES: usize = 8_192;

pub(super) struct Limits {
    pub(super) max_age_secs: u64,
    pub(super) max_total_bytes: u64,
    pub(super) max_files: usize,
}

pub(super) const DEFAULT_LIMITS: Limits = Limits {
    max_age_secs: RETENTION_MAX_AGE_SECS,
    max_total_bytes: RETENTION_MAX_TOTAL_BYTES,
    max_files: RETENTION_MAX_FILES,
};

struct Spill {
    path: PathBuf,
    age_secs: u64,
    size_bytes: u64,
}

fn is_spill_name(name: &str) -> bool {
    name.strip_suffix(".txt").is_some_and(|hex| {
        hex.len() == SPILL_HEX_LEN && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Removes expired spills, then the oldest beyond the limits. Errors are ignored because
/// cleanup must never fail a hook. `directory` is user-configurable, so only exact spill
/// names in real session directories are touched, and links are never followed.
pub(super) fn prune(base: &Path, current_session: &str, now: SystemTime, limits: &Limits) {
    let mut budget = RETENTION_MAX_SCAN_ENTRIES;
    let mut spills = Vec::new();
    let Ok(sessions) = fs::read_dir(base) else { return };
    for session in sessions.flatten() {
        if budget == 0 {
            break;
        }
        budget -= 1;
        // Windows opens one directory for names that differ only by case.
        if session.file_name().to_string_lossy().eq_ignore_ascii_case(current_session) {
            continue;
        }
        let dir = session.path();
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !is_symlink_or_reparse(&m)) {
            continue;
        }
        let Ok(files) = fs::read_dir(&dir) else { continue };
        for file in files.flatten().take(budget) {
            budget -= 1;
            if !file.file_name().to_str().is_some_and(is_spill_name) {
                continue;
            }
            let path = file.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            let Ok(modified) = meta.modified() else { continue };
            if meta.is_file() && !is_symlink_or_reparse(&meta) {
                let age_secs = now.duration_since(modified).map_or(0, |age| age.as_secs());
                spills.push(Spill { path, age_secs, size_bytes: meta.len() });
            }
        }
    }
    spills.sort_by_key(|spill| spill.age_secs);
    let (mut kept_files, mut kept_bytes) = (0, 0_u64);
    for spill in spills {
        let total_bytes = kept_bytes.saturating_add(spill.size_bytes);
        if spill.age_secs <= limits.max_age_secs
            && kept_files < limits.max_files
            && total_bytes <= limits.max_total_bytes
        {
            kept_files += 1;
            kept_bytes = total_bytes;
        } else if fs::remove_file(&spill.path).is_ok() {
            // Fails harmlessly unless that was the session's last file.
            let _ = spill.path.parent().map(fs::remove_dir);
        }
    }
}
