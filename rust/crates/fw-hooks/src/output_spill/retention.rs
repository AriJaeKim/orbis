//! Best-effort cleanup of other sessions' old spill files.

use super::{SPILL_HEX_LEN, is_symlink_or_reparse};
use crate::core_compat::storage::{atomic_write_bytes, read_bytes_bounded};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const RETENTION_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
const RETENTION_MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
const RETENTION_MAX_FILES: usize = 2_000;
/// Sessions and spills inspected per pass, so a huge directory cannot stall a hook.
const RETENTION_MAX_SCAN_ENTRIES: usize = 8_192;
/// Where the next pass resumes. Present only while one pass cannot inspect everything.
pub(super) const CURSOR_FILE: &str = ".retention-cursor";
const CURSOR_MAX_BYTES: usize = 8 * 1024;
const CURSOR_WRITE_RETRIES: usize = 2;
const CURSOR_RETRY_BASE_MS: u64 = 5;

pub(super) struct Limits {
    pub(super) max_age_secs: u64,
    pub(super) max_total_bytes: u64,
    pub(super) max_files: usize,
    /// At least 2: each pass spends one on the session it resumes in.
    pub(super) max_scan_entries: usize,
}

pub(super) const DEFAULT_LIMITS: Limits = Limits {
    max_age_secs: RETENTION_MAX_AGE_SECS,
    max_total_bytes: RETENTION_MAX_TOTAL_BYTES,
    max_files: RETENTION_MAX_FILES,
    max_scan_entries: RETENTION_MAX_SCAN_ENTRIES,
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

/// The last session and spill inspected, in name order.
type Cursor = (String, String);

fn load_cursor(path: &Path) -> Option<Cursor> {
    serde_json::from_slice(&read_bytes_bounded(path, None, CURSOR_MAX_BYTES).0?).ok()
}

fn save_cursor(path: &Path, cursor: Option<&Cursor>) {
    match cursor.and_then(|cursor| serde_json::to_vec(cursor).ok()) {
        Some(bytes) => {
            let _ = atomic_write_bytes(path, &bytes, true, CURSOR_WRITE_RETRIES, CURSOR_RETRY_BASE_MS);
        }
        None => {
            let _ = fs::remove_file(path);
        }
    }
}

/// Entry names in a fixed order, which needs the whole listing but no per-file metadata, so the cursor means the same place in every pass.
fn sorted_names(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> =
        entries.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| keep(n)).collect();
    names.sort_unstable();
    names
}

fn inspect(path: PathBuf, now: SystemTime) -> Option<Spill> {
    let meta = fs::symlink_metadata(&path).ok()?;
    let modified = meta.modified().ok()?;
    (meta.is_file() && !is_symlink_or_reparse(&meta)).then(|| Spill {
        path,
        age_secs: now.duration_since(modified).map_or(0, |age| age.as_secs()),
        size_bytes: meta.len(),
    })
}

/// Inspects up to `max_entries` sessions and spills after `cursor`, wrapping around once.
/// Returns where to resume, or `None` when everything was inspected.
fn scan(
    base: &Path, current_session: &str, now: SystemTime, max_entries: usize, cursor: Option<Cursor>,
) -> (Vec<Spill>, Option<Cursor>) {
    let mut budget = max_entries;
    let mut spills = Vec::new();
    let sessions = sorted_names(base, |_| true);
    let (from_session, from_file) = cursor.unwrap_or_default();
    let start = sessions.partition_point(|name| *name < from_session);
    let resumed = sessions.get(start).filter(|name| **name == from_session);
    let mut last = (from_session.clone(), from_file.clone());
    // The resumed session comes up twice: first past the cursor, and last up to it.
    let order = sessions[start..].iter().chain(&sessions[..start]).chain(resumed);
    for (position, session) in order.enumerate() {
        if budget == 0 {
            return (spills, Some(last));
        }
        budget -= 1;
        let closing = position == sessions.len();
        if !closing && *session != from_session {
            last = (session.clone(), String::new());
        }
        // Windows opens one directory for names that differ only by case.
        if session.eq_ignore_ascii_case(current_session) {
            continue;
        }
        let dir = base.join(session);
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !is_symlink_or_reparse(&m)) {
            continue;
        }
        let files = sorted_names(&dir, |name| {
            is_spill_name(name) && (*session != from_session || (name <= from_file.as_str()) == closing)
        });
        for file in files {
            if budget == 0 {
                return (spills, Some(last));
            }
            budget -= 1;
            spills.extend(inspect(dir.join(&file), now));
            last = (session.clone(), file);
        }
    }
    (spills, None)
}

/// Removes expired spills, then the oldest beyond the limits. Errors are ignored because
/// cleanup must never fail a hook. `directory` is user-configurable, so only exact spill
/// names in real session directories are touched, and links are never followed.
pub(super) fn prune(base: &Path, current_session: &str, now: SystemTime, limits: &Limits) {
    let cursor_path = base.join(CURSOR_FILE);
    let cursor = load_cursor(&cursor_path);
    let (mut spills, next) = scan(base, current_session, now, limits.max_scan_entries, cursor);
    save_cursor(&cursor_path, next.as_ref());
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
