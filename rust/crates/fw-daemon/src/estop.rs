//! Global ESTOP for new work. Adapted from NousResearch/hermes-agent
//! (agent/estop.py, Copyright (c) 2025 Nous Research, MIT), which credits
//! gastownhall/gastown (estop.go, MIT). See NOTICE.
#![forbid(unsafe_code)]

use crate::storage;
use chrono::{DateTime, Utc};
use fw_contract::operations::EstopStatus;
use fw_core::storage::{VerifiedDir, estop_latch_path};
use same_file::Handle;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

pub(crate) mod audit;
pub(crate) use audit::{EstopAuditRecord, record_audit};

pub(crate) const BLOCKED: &str = "estop_active";
pub(crate) const MAX_REQUEST_BYTES: usize = 4096;
const MAX_SENTINEL_BYTES: usize = 8192;
const MAX_GEN_BYTES: usize = 64;
const NAME: &str = "ESTOP";
const LATCH: &[u8] = b"Orbis ESTOP\n";
const GEN_PREFIX: &[u8] = b"Orbis ESTOP gen ";

struct SiblingPaths {
    absolute: PathBuf,
    parent: PathBuf,
    dir_name: String,
    latch_name: String,
    gen_name: String,
    lock_path: PathBuf,
}

fn resolve_siblings(dir: &Path) -> io::Result<SiblingPaths> {
    storage::verify_dir_no_reparse(dir)?;
    let absolute = std::path::absolute(dir)?;
    let dir_name = absolute
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| storage::invalid("missing ESTOP state directory name"))?
        .to_owned();
    let parent = absolute
        .parent()
        .ok_or_else(|| storage::invalid("missing ESTOP parent directory"))?
        .to_owned();
    let latch_name = format!(".{dir_name}.estop-latch");
    let gen_name = format!(".{dir_name}.estop-gen");
    let lock_path = parent.join(format!(".{dir_name}.estop-lock"));
    Ok(SiblingPaths {
        absolute,
        parent,
        dir_name,
        latch_name,
        gen_name,
        lock_path,
    })
}

// Sibling advisory lock outside the replaceable state directory so concurrent
// POST/DELETE across processes serialize even if the state directory is replaced.
pub(crate) fn estop_lock_path(dir: &Path) -> io::Result<PathBuf> {
    let normalized = std::path::absolute(dir)?;
    let mut name = std::ffi::OsString::from(".");
    name.push(
        normalized
            .file_name()
            .ok_or_else(|| storage::invalid("missing ESTOP state directory name"))?,
    );
    name.push(".estop-lock");
    Ok(normalized.with_file_name(name))
}

#[cfg(test)]
fn estop_gen_path(dir: &Path) -> io::Result<PathBuf> {
    let normalized = std::path::absolute(dir)?;
    let mut name = std::ffi::OsString::from(".");
    name.push(
        normalized
            .file_name()
            .ok_or_else(|| storage::invalid("missing ESTOP state directory name"))?,
    );
    name.push(".estop-gen");
    Ok(normalized.with_file_name(name))
}

// The sibling lives outside the state directory. Never replace or delete an
// unrelated file occupying the reserved path, even if it is a regular file.
fn verify_latch_bytes(bytes: &[u8]) -> io::Result<()> {
    if bytes != LATCH {
        return Err(storage::invalid("unrecognized ESTOP latch"));
    }
    Ok(())
}

fn verify_latch_in(parent: &VerifiedDir, latch_name: &str) -> io::Result<()> {
    match parent.bounded_read(latch_name, LATCH.len()) {
        Ok(bytes) => verify_latch_bytes(&bytes),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

// Persisted monotonic clear generation outside the replaceable state directory.
// Allows a second daemon holding an old directory handle to resume ONLY after
// an explicit DELETE has cleared ESTOP and advanced this generation.
fn parse_clear_gen(bytes: &[u8]) -> io::Result<u64> {
    let body = bytes
        .strip_prefix(GEN_PREFIX)
        .and_then(|rest| rest.strip_suffix(b"\n"))
        .ok_or_else(|| storage::invalid("unrecognized ESTOP clear generation"))?;
    let text = std::str::from_utf8(body)
        .map_err(|_| storage::invalid("unrecognized ESTOP clear generation"))?;
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(storage::invalid("unrecognized ESTOP clear generation"));
    }
    let generation = text
        .parse::<u64>()
        .map_err(|_| storage::invalid("unrecognized ESTOP clear generation"))?;
    if generation == 0 {
        return Err(storage::invalid("unrecognized ESTOP clear generation"));
    }
    Ok(generation)
}

fn read_clear_gen(parent: &VerifiedDir, gen_name: &str) -> io::Result<u64> {
    match parent.bounded_read(gen_name, MAX_GEN_BYTES) {
        Ok(bytes) => parse_clear_gen(&bytes),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(err),
    }
}

fn sync_verified_dir(dir: &VerifiedDir) -> io::Result<()> {
    #[cfg(unix)]
    if let Err(err) = dir.sync()
        && !storage::is_ignorable_dir_sync_error(&err)
    {
        return Err(err);
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sentinel {
    reason: Option<String>,
    activated_at: DateTime<Utc>,
    activated_by: String,
    scope: String,
}

struct PauseRecord {
    handle: Handle,
    clear_gen: u64,
}

// A store writer can recreate a vanished directory between two admission
// checks. Keep the original directory handle and observed clear generation
// while paused so file IDs cannot be recycled. Only absence in that same
// directory or an explicit DELETE advancing the shared clear generation may
// release the pause. Never cache a negative sentinel lookup.
static PAUSED: LazyLock<Mutex<HashMap<PathBuf, PauseRecord>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Keep the original spelling for filesystem access. Case folding is only for
// the Windows map key, after checking every component for redirects.
fn pause_key(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(path) = dir.to_str() {
        return PathBuf::from(path.to_lowercase());
    }
    dir.to_owned()
}

pub(crate) fn active(dir: &Path) -> bool {
    check(dir).unwrap_or(true)
}

fn check(dir: &Path) -> io::Result<bool> {
    let paths = resolve_siblings(dir)?;
    let dir = paths.absolute.as_path();
    let key = pause_key(dir);
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(dir)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    let mut paused = PAUSED
        .lock()
        .map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
    // Read clear generation BEFORE probing ESTOP/latch so a concurrent clear()
    // that finishes after we observe ESTOP always produces a strictly greater gen.
    let gen_before = read_clear_gen(&parent_vdir, &paths.gen_name)?;
    let current = Handle::from_path(dir)?;
    if let Some(record) = paused.get(&key)
        && record.handle != current
        && gen_before <= record.clear_gen
    {
        return Ok(true);
    }
    match state_vdir.regular_exists(NAME) {
        Ok(false)
            if matches!(parent_vdir.regular_exists(&paths.latch_name), Ok(false))
                && parent_vdir.verify_subdir(&paths.dir_name, &state_vdir).is_ok()
                && Handle::from_path(dir)? == current =>
        {
            paused.remove(&key);
            Ok(false)
        }
        _ => {
            paused.insert(
                key,
                PauseRecord {
                    handle: current,
                    clear_gen: gen_before,
                },
            );
            Ok(true)
        }
    }
}

pub(crate) fn clean_text(mut value: String) -> Option<String> {
    value.retain(|c| {
        !matches!(
            c,
            '\0'..='\x1f' | '\x7f' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
    });
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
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
            Some(s) if s.scope == "global" => {
                if let Some(actor) = clean_text(s.activated_by) {
                    status.reason = s.reason.and_then(clean_text);
                    status.activated_at = Some(s.activated_at.to_rfc3339());
                    status.activated_by = Some(actor);
                } else {
                    status.corrupt = true;
                    status.reason = Some("ESTOP corrupt or unreadable (fail-closed)".into());
                }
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
        reason: reason.and_then(clean_text),
        activated_at: now,
        activated_by: "local_api".into(),
        scope: "global".into(),
    })?;
    storage::ensure_dir_no_reparse(dir)?;
    let paths = resolve_siblings(dir)?;
    let dir = paths.absolute.as_path();
    let key = pause_key(dir);
    let latch = estop_latch_path(dir)?;
    let path = dir.join(NAME);
    storage::regular_exists_no_follow(&path)?;
    // Always acquire the cross-process lock before PAUSED so waiting for a
    // sibling process never blocks local check() or bus.last_estop polling.
    let lock = storage::store_lock(&paths.lock_path);
    let outcome = {
        let mut paused = PAUSED
            .lock()
            .map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
        storage::ensure_dir_no_reparse(dir)?;
        let parent_vdir = VerifiedDir::strict(&paths.parent)?;
        let state_vdir = VerifiedDir::strict(dir)?;
        parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
        state_vdir.regular_exists(NAME)?;
        let gen_res = read_clear_gen(&parent_vdir, &paths.gen_name);
        let clear_gen = gen_res.as_ref().copied().unwrap_or(u64::MAX);
        paused.insert(
            key,
            PauseRecord {
                handle: Handle::from_path(dir)?,
                clear_gen,
            },
        );
        // Write the durable pause first. Still block work in the state directory
        // if its parent is read-only, and surface the failure to the API caller.
        let latched = match &lock {
            Ok(_) => verify_latch_in(&parent_vdir, &paths.latch_name)
                .and_then(|()| storage::atomic_private(&latch, LATCH)),
            Err(_) => Ok(()),
        };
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
        result.and(latched).and(gen_res.map(|_| ()))
    };
    drop(lock?);
    outcome
}

pub(crate) fn clear(dir: &Path) -> io::Result<()> {
    clear_with_hook(dir, || {})
}

fn clear_with_hook(dir: &Path, after_sentinel_removed: impl FnOnce()) -> io::Result<()> {
    let paths = resolve_siblings(dir)?;
    let dir = paths.absolute.as_path();
    let key = pause_key(dir);
    if !dir.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    // Acquire cross-process lock before PAUSED; PAUSED drops before _lock.
    let _lock = storage::store_lock(&paths.lock_path)?;
    let mut paused = PAUSED
        .lock()
        .map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
    storage::verify_dir_no_reparse(dir)?;
    if !dir.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(dir)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    // Validate sibling latch and clear-generation files BEFORE removing ESTOP
    // so an unrelated colliding file or redirect never unpauses the directory.
    state_vdir.regular_exists(NAME)?;
    verify_latch_in(&parent_vdir, &paths.latch_name)?;
    let current_gen = read_clear_gen(&parent_vdir, &paths.gen_name)?;
    // Directory-handle-relative verified removal of ESTOP.
    state_vdir.remove_if_present_checked(NAME, 0, |_| Ok(()))?;
    sync_verified_dir(&state_vdir)?;
    after_sentinel_removed();
    // Re-verify directory identity before removing the durable latch or advancing gen.
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    // DELETE is the only operation allowed to remove the companion marker,
    // bound directly to the validated open handle inside parent_vdir.
    parent_vdir.remove_if_present_checked(&paths.latch_name, LATCH.len(), verify_latch_bytes)?;
    let next_gen = current_gen
        .checked_add(1)
        .ok_or_else(|| storage::invalid("ESTOP clear generation overflow"))?;
    let gen_bytes = format!("Orbis ESTOP gen {next_gen}\n");
    parent_vdir.atomic_replace_checked(&paths.gen_name, gen_bytes.as_bytes(), || {
        read_clear_gen(&parent_vdir, &paths.gen_name).map(|_| ())
    })?;
    sync_verified_dir(&parent_vdir)?;
    paused.remove(&key);
    Ok(())
}

/// Serialize observations and publication per bus, including local API changes.
pub(crate) fn notify(bus: &crate::sse::EventBus, active: bool) {
    let mut last = bus.last_estop.lock().unwrap_or_else(|err| err.into_inner());
    *last = active;
    publish_marker(bus, active);
}

/// A marker forces a fresh status read without exposing the operator's reason.
fn publish_marker(bus: &crate::sse::EventBus, active: bool) {
    bus.publish(crate::sse::LiveEvent::LocalReadingUpdated {
        snapshot: serde_json::json!({"truncated": true, "reason": "estop_changed",
            "estop": {"active": active}}),
        updated_at: None,
    });
}

pub(crate) fn poll(dir: &Path, bus: &crate::sse::EventBus) {
    let mut last = bus.last_estop.lock().unwrap_or_else(|err| err.into_inner());
    observe(dir, bus, &mut last);
}

fn observe(dir: &Path, bus: &crate::sse::EventBus, last: &mut bool) -> bool {
    let current = active(dir);
    if *last != current {
        *last = current;
        publish_marker(bus, current);
    }
    current
}

/// Sample independently of the telemetry timestamp, without changing persisted status.
pub(crate) fn publish_reading(
    dir: &Path,
    bus: &crate::sse::EventBus,
    mut snapshot: serde_json::Value,
) {
    let mut last = bus.last_estop.lock().unwrap_or_else(|err| err.into_inner());
    snapshot["estop"] = serde_json::json!({"active": observe(dir, bus, &mut last)});
    bus.publish(crate::sse::LiveEvent::LocalReadingUpdated {
        updated_at: snapshot["updated_at"].as_str().map(str::to_owned),
        snapshot,
    });
}

#[cfg(test)]
mod tests;
