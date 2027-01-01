//! Global ESTOP for new work. Adapted from NousResearch/hermes-agent
//! (agent/estop.py, Copyright (c) 2025 Nous Research, MIT), which credits
//! gastownhall/gastown (estop.go, MIT). See NOTICE.
#![forbid(unsafe_code)]

use crate::{audit_text::clean_text, storage};
use chrono::{DateTime, Utc};
use fw_contract::operations::EstopStatus;
use fw_core::storage::VerifiedDir;
#[cfg(test)]
use fw_core::storage::estop_latch_path;
use same_file::Handle;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

pub(crate) mod audit;
#[cfg(test)]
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

fn resolve_siblings_path(dir: &Path) -> io::Result<SiblingPaths> {
    if dir.as_os_str().is_empty()
        || dir.components().any(|c| c == std::path::Component::ParentDir)
    {
        return Err(storage::invalid("invalid ESTOP state directory path"));
    }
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

fn resolve_siblings(dir: &Path) -> io::Result<SiblingPaths> {
    storage::verify_dir_no_reparse(dir)?;
    resolve_siblings_path(dir)
}

// Sibling advisory lock outside the replaceable state directory so concurrent
// POST/DELETE across processes serialize even if the state directory is replaced.
#[cfg(test)]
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
type PauseSlot = Arc<Mutex<Option<PauseRecord>>>;
static PAUSED: LazyLock<Mutex<HashMap<PathBuf, PauseSlot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Serialize a check with mutations of its own state directory. Never hold the
// registry during filesystem I/O or let a busy, unrelated directory deny work.
fn pause_slot(dir: &Path) -> io::Result<PauseSlot> {
    let key = pause_key(dir);
    let mut slots = PAUSED.lock().map_err(|_| storage::invalid("ESTOP registry poisoned"))?;
    if let Some(slot) = slots.get(&key) {
        return Ok(slot.clone());
    }
    // A live guard or a remembered pause must keep its slot across replacement.
    slots.retain(|_, slot| Arc::strong_count(slot) > 1
        || !slot.try_lock().is_ok_and(|record| record.is_none()));
    Ok(slots.entry(key).or_default().clone())
}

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
    check(dir, None).unwrap_or(true)
}

/// Resolve the directory's synchronization slot before dialing. The final
/// check still verifies the directory and reads the current sentinel and latch.
pub(crate) struct DispatchCheck {
    dir: PathBuf,
    slot: PauseSlot,
}

impl DispatchCheck {
    pub(crate) fn prepare(dir: &Path) -> io::Result<Self> {
        let dir = resolve_siblings(dir)?.absolute;
        Ok(Self { slot: pause_slot(&dir)?, dir })
    }

    pub(crate) fn blocked_before_write(&self) -> bool {
        check(&self.dir, Some(&self.slot)).unwrap_or(true)
    }
}

fn check(dir: &Path, prepared: Option<&PauseSlot>) -> io::Result<bool> {
    check_with_hook(dir, prepared, || {})
}

fn check_with_hook(
    dir: &Path, prepared: Option<&PauseSlot>, before_probe: impl FnOnce(),
) -> io::Result<bool> {
    let paths = resolve_siblings_path(dir)?;
    let dir = paths.absolute.as_path();
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = parent_vdir.open_subdir(&paths.dir_name)?;
    let slot;
    let mut paused = if let Some(prepared) = prepared {
        prepared.try_lock().map_err(|_| storage::invalid("ESTOP state busy"))?
    } else {
        slot = pause_slot(dir)?;
        slot.lock().map_err(|_| storage::invalid("ESTOP lock poisoned"))?
    };
    // Read clear generation BEFORE probing ESTOP/latch so a concurrent clear()
    // that finishes after we observe ESTOP always produces a strictly greater gen.
    let gen_before = read_clear_gen(&parent_vdir, &paths.gen_name)?;
    let mut current = None;
    if let Some(record) = paused.as_ref() {
        let pinned = Handle::from_file(parent_vdir.pin_subdir(&paths.dir_name, &state_vdir)?)?;
        if record.handle != pinned && gen_before <= record.clear_gen {
            return Ok(true);
        }
        current = Some(pinned);
    }
    before_probe();
    // Unix handles do not stop an ancestor from being replaced, so walk the absolute
    // path once more: the directory just probed must still be the one it names.
    match state_vdir.regular_exists(NAME) {
        Ok(false)
            if matches!(parent_vdir.estop_latch_present(&paths.latch_name), Ok(false))
                && parent_vdir.verify_subdir(&paths.dir_name, &state_vdir).is_ok()
                && VerifiedDir::strict(dir)
                    .and_then(|fresh| Ok(fresh.dir_id()? == state_vdir.dir_id()?))
                    .unwrap_or(false) =>
        {
            *paused = None;
            Ok(false)
        }
        _ => {
            let handle = match current {
                Some(pinned) => pinned,
                None => Handle::from_file(parent_vdir.pin_subdir(&paths.dir_name, &state_vdir)?)?,
            };
            *paused = Some(PauseRecord { handle, clear_gen: gen_before });
            Ok(true)
        }
    }
}

pub(crate) fn status(dir: &Path) -> EstopStatus {
    if !active(dir) {
        return inactive_status();
    }
    match storage::read(&dir.join(NAME), MAX_SENTINEL_BYTES) {
        Ok(bytes) => active_status(Some(&bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound && !active(dir) => inactive_status(),
        Err(_) => active_status(None),
    }
}

fn inactive_status() -> EstopStatus {
    EstopStatus {
        active: false,
        corrupt: false,
        reason: None,
        activated_at: None,
        activated_by: None,
        scope: "global".into(),
    }
}

/// Describe an active stop from its sentinel bytes. Missing or invalid bytes never release it.
fn active_status(bytes: Option<&[u8]>) -> EstopStatus {
    let committed = bytes
        .and_then(|bytes| {
            let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            serde_json::from_slice::<Sentinel>(json).ok()
        })
        .filter(|s| s.scope == "global")
        .and_then(|s| Some((clean_text(s.activated_by)?, s.activated_at, s.reason)));
    let mut status = EstopStatus { active: true, ..inactive_status() };
    if let Some((actor, at, reason)) = committed {
        status.reason = reason.as_deref().and_then(crate::audit_text::clean_reason);
        status.activated_at = Some(at.to_rfc3339());
        status.activated_by = Some(actor);
    } else {
        status.corrupt = true;
        status.reason = Some("ESTOP corrupt or unreadable (fail-closed)".into());
    }
    status
}

/// The state directory and its parent, walked once without following redirects. An engage
/// pins them under the ESTOP lock and uses these handles for the prior status, the write
/// and the audit record. Admission checks never use a pin.
struct Pinned {
    paths: SiblingPaths,
    parent: VerifiedDir,
    state: VerifiedDir,
}

impl Pinned {
    fn open(dir: &Path) -> io::Result<Self> {
        let paths = resolve_siblings_path(dir)?;
        let parent = VerifiedDir::strict(&paths.parent)?;
        let state = parent.open_subdir(&paths.dir_name)?;
        Ok(Self { paths, parent, state })
    }

    /// The path must still name the pinned directory. Windows keeps every ancestor open, so
    /// only the last component can change. Unix handles allow that, so walk the path again.
    fn verify(&self) -> io::Result<()> {
        self.parent.verify_subdir(&self.paths.dir_name, &self.state)?;
        #[cfg(unix)]
        if VerifiedDir::strict(&self.paths.absolute)?.dir_id()? != self.state.dir_id()? {
            return Err(storage::invalid("ESTOP state directory changed"));
        }
        Ok(())
    }

    /// The sentinel is on disk in the directory the path names now. Memory is not consulted.
    fn holds_sentinel(&self) -> bool {
        matches!(self.state.regular_exists(NAME), Ok(true)) && self.verify().is_ok()
    }

    /// Same answer as `status`. Anything unusual takes that full path.
    fn status(&self) -> EstopStatus {
        if self.idle().unwrap_or(false) {
            return inactive_status();
        }
        match self.state.bounded_read(NAME, MAX_SENTINEL_BYTES) {
            Ok(bytes) if self.verify().is_ok() => active_status(Some(&bytes)),
            _ => status(&self.paths.absolute),
        }
    }

    fn idle(&self) -> io::Result<bool> {
        let slot = pause_slot(&self.paths.absolute)?;
        let paused = slot.lock().map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
        read_clear_gen(&self.parent, &self.paths.gen_name)?;
        let idle = paused.is_none()
            && !self.state.regular_exists(NAME)?
            && !self.parent.estop_latch_present(&self.paths.latch_name)?;
        self.verify()?;
        Ok(idle)
    }
}

#[cfg(test)]
pub(crate) fn engage(dir: &Path, reason: Option<String>, now: DateTime<Utc>) -> io::Result<()> {
    storage::ensure_dir_no_reparse(dir)?;
    let lock = storage::store_lock(&resolve_siblings(dir)?.lock_path);
    let result = engage_locked(dir, reason, now, lock.is_ok(), "local_api", None);
    drop(lock?);
    result.map(drop)
}

/// Every local engage ends here, with or without an event bus. Returns the committed stop.
fn engage_locked(
    dir: &Path, reason: Option<String>, now: DateTime<Utc>, locked: bool, actor: &str,
    pin: Option<&Pinned>,
) -> io::Result<EstopStatus> {
    let result = write_pause(dir, reason, now, locked, actor, pin);
    // Close after the pause is written. A failed write can still have paused this process.
    crate::t3_chat::close_sessions();
    result
}

fn write_pause(
    dir: &Path, reason: Option<String>, now: DateTime<Utc>, locked: bool, actor: &str,
    pin: Option<&Pinned>,
) -> io::Result<EstopStatus> {
    let bytes = serde_json::to_vec(&Sentinel {
        reason: reason.as_deref().and_then(crate::audit_text::clean_reason),
        activated_at: now,
        activated_by: actor.into(),
        scope: "global".into(),
    })?;
    if pin.is_none() {
        storage::ensure_dir_no_reparse(dir)?;
    }
    let slot = pause_slot(&resolve_siblings_path(dir)?.absolute)?;
    {
        let mut paused = slot
            .lock()
            .map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
        // Waiting for the slot can take time. Walk again unless the pin is still current.
        let fresh;
        let Pinned { paths, parent: parent_vdir, state: state_vdir } = match pin {
            Some(pin) if pin.verify().is_ok() => pin,
            _ => {
                storage::ensure_dir_no_reparse(dir)?;
                fresh = Pinned::open(dir)?;
                fresh.verify()?;
                &fresh
            }
        };
        state_vdir.regular_exists(NAME)?;
        let gen_res = read_clear_gen(parent_vdir, &paths.gen_name);
        let clear_gen = gen_res.as_ref().copied().unwrap_or(u64::MAX);
        let current = Handle::from_file(parent_vdir.pin_subdir(&paths.dir_name, state_vdir)?)?;
        *paused = Some(PauseRecord { handle: current, clear_gen });
        // Write the durable pause first via handle-bound replace. Still block work
        // in the state directory if its parent is read-only, and surface the failure.
        let latched = if locked {
            parent_vdir
                .atomic_replace_checked(&paths.latch_name, LATCH, || {
                    parent_vdir.verify_subdir(&paths.dir_name, state_vdir)?;
                    verify_latch_in(parent_vdir, &paths.latch_name)
                })
                .and_then(|()| sync_verified_dir(parent_vdir))
        } else {
            Ok(())
        };
        let result = if bytes.len() > MAX_SENTINEL_BYTES {
            Err(storage::invalid("ESTOP too large"))
        } else {
            state_vdir
                .atomic_replace_checked(NAME, &bytes, || {
                    parent_vdir.verify_subdir(&paths.dir_name, state_vdir)
                })
                .and_then(|()| sync_verified_dir(state_vdir))
        };
        if result.is_err() && parent_vdir.verify_subdir(&paths.dir_name, state_vdir).is_ok() {
            // Never truncate a previous pause or follow a redirect on the fallback path.
            if state_vdir.create_empty_if_absent(NAME).is_ok() {
                let _ = sync_verified_dir(state_vdir);
            }
        }
        result.and(latched).and(gen_res).map(|_| active_status(Some(&bytes)))
    }
}

/// Drop this process's remembered pause, as a restart does.
#[cfg(test)]
fn forget(dir: &Path) {
    PAUSED.lock().unwrap().remove(&pause_key(&std::path::absolute(dir).unwrap()));
}

#[cfg(test)]
pub(crate) fn clear(dir: &Path) -> io::Result<()> {
    clear_with_hook(dir, || {})
}

#[cfg(test)]
fn clear_with_hook(dir: &Path, after_sentinel_removed: impl FnOnce()) -> io::Result<()> {
    let _lock = storage::store_lock(&resolve_siblings(dir)?.lock_path)?;
    clear_locked(dir, after_sentinel_removed)
}

fn clear_locked(dir: &Path, after_sentinel_removed: impl FnOnce()) -> io::Result<()> {
    let paths = resolve_siblings(dir)?;
    let dir = paths.absolute.as_path();
    let slot = pause_slot(dir)?;
    if !dir.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut paused = slot
        .lock()
        .map_err(|_| storage::invalid("ESTOP lock poisoned"))?;
    storage::verify_dir_no_reparse(dir)?;
    if !dir.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(dir)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    // Validate sibling latch, clear-generation, and overflow BEFORE removing anything
    // so an overflow, unrelated colliding file, or redirect never unpauses the directory.
    let had_sentinel = state_vdir.regular_exists(NAME)?;
    #[cfg(unix)]
    let staged = format!("{}.removing", paths.latch_name);
    #[cfg(unix)]
    let interrupted = parent_vdir.regular_exists(&staged)?;
    #[cfg(windows)]
    let interrupted = false;
    let had_latch = parent_vdir.regular_exists(&paths.latch_name)?;
    verify_latch_in(&parent_vdir, &paths.latch_name)?;
    let current_gen = read_clear_gen(&parent_vdir, &paths.gen_name)?;
    let next_gen = current_gen
        .checked_add(1)
        .ok_or_else(|| storage::invalid("ESTOP clear generation overflow"))?;
    let gen_bytes = format!("Orbis ESTOP gen {next_gen}\n");
    let guarded = had_latch || had_sentinel || interrupted;
    if guarded && !had_latch {
        parent_vdir.atomic_replace_checked(&paths.latch_name, LATCH, || {
            parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
            verify_latch_in(&parent_vdir, &paths.latch_name)
        })?;
        sync_verified_dir(&parent_vdir)?;
    }
    #[cfg(unix)]
    if interrupted {
        // A previous process exited during staged unlink. Only discard a validated
        // stage after the primary latch is durable again.
        parent_vdir.remove_if_present_checked(&staged, LATCH.len(), verify_latch_bytes)?;
        sync_verified_dir(&parent_vdir)?;
    }
    if guarded {
        // Directory-handle-relative verified removal of ESTOP while latch still guards admission.
        state_vdir.remove_if_present_checked(NAME, 0, |_| Ok(()))?;
        sync_verified_dir(&state_vdir)?;
        after_sentinel_removed();
        // Re-verify directory identity and latch before advancing clear_gen or removing latch.
        parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
        verify_latch_bytes(&parent_vdir.bounded_read(&paths.latch_name, LATCH.len())?)?;
        // Advance clear_gen BEFORE removing the latch so a failed generation write
        // leaves the durable latch intact and never reopens admission.
        parent_vdir.atomic_replace_checked(&paths.gen_name, gen_bytes.as_bytes(), || {
            parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
            verify_latch_in(&parent_vdir, &paths.latch_name)?;
            if read_clear_gen(&parent_vdir, &paths.gen_name)? != current_gen {
                return Err(storage::invalid("ESTOP clear generation changed during clear"));
            }
            Ok(())
        })?;
        sync_verified_dir(&parent_vdir)?;
        // DELETE is the only operation allowed to remove the companion marker,
        // bound directly to the validated open handle inside parent_vdir.
        parent_vdir.remove_if_present_checked(&paths.latch_name, LATCH.len(), verify_latch_bytes)?;
        sync_verified_dir(&parent_vdir)?;
    } else {
        // A stale handle alone needs only a generation update.
        parent_vdir.atomic_replace_checked(&paths.gen_name, gen_bytes.as_bytes(), || {
            parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
            if parent_vdir.regular_exists(&paths.latch_name)? {
                return Err(storage::invalid("ESTOP latch appeared during clear"));
            }
            if read_clear_gen(&parent_vdir, &paths.gen_name)? != current_gen {
                return Err(storage::invalid("ESTOP clear generation changed during clear"));
            }
            Ok(())
        })?;
        sync_verified_dir(&parent_vdir)?;
    }
    *paused = None;
    Ok(())
}

/// Serialize observations and publication per bus, including local API changes.
pub(crate) fn notify(bus: &crate::sse::EventBus, active: bool) {
    let mut last = bus.last_estop.lock().unwrap_or_else(|err| err.into_inner());
    let engaged = active && !*last;
    *last = active;
    publish_marker(bus, active);
    if active {
        run_stop_action(bus, engaged);
    }
    drop(last);
    push_if_engaged(bus, engaged);
}

/// Run `action` every time this process sees an active ESTOP. It must not block.
pub(crate) fn on_active(bus: &crate::sse::EventBus, action: impl Fn() + Send + Sync + 'static) {
    let _ = bus.on_estop.set(Box::new(action));
}

/// `engaged` is true only when ESTOP was not active before. Closing the sessions again on every
/// poll would also end the calls that stop T3 work.
fn run_stop_action(bus: &crate::sse::EventBus, engaged: bool) {
    if engaged {
        crate::t3_chat::close_sessions();
    }
    if let Some(action) = bus.on_estop.get() {
        action();
    }
}

fn push_if_engaged(bus: &crate::sse::EventBus, engaged: bool) {
    if engaged && let Some(push) = bus.push.upgrade() {
        push.alert(crate::push_notify::Severity::Estop);
    }
}

/// A marker forces a fresh status read without exposing the operator's reason.
fn publish_marker(bus: &crate::sse::EventBus, active: bool) {
    bus.publish(crate::sse::LiveEvent::LocalReadingUpdated {
        snapshot: serde_json::json!({"truncated": true, "reason": "estop_changed",
            "estop": {"active": active}}),
        updated_at: None,
    });
}

#[cfg(test)]
pub(crate) fn poll(dir: &Path, bus: &crate::sse::EventBus) {
    let mut last = bus.last_estop.lock().unwrap_or_else(|err| err.into_inner());
    let was_active = *last;
    let current = observe(dir, bus, &mut last);
    drop(last);
    push_if_engaged(bus, current && !was_active);
}

/// Stateful background poller for the daemon's SSE event loop.
///
/// Direct admission checks (`active()`, `status()`, `DispatchCheck`) always run
/// the full fail-closed `VerifiedDir::strict` walk. On Windows, the periodic
/// background SSE poller watches `dir`'s parent subtree with `DirChangeWatch`
/// when ESTOP is inactive, skipping redundant 2 s ancestor walks while nothing
/// in the parent or state directory has changed and falling back to a full
/// fail-closed `observe()` on any watch signal, watch failure, or active ESTOP.
pub(crate) struct Poller {
    dir: PathBuf,
    #[cfg(windows)]
    watches: Option<(
        fw_core::windows_host::DirChangeWatch,
        fw_core::windows_host::DirChangeWatch,
    )>,
}

impl Poller {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            #[cfg(windows)]
            watches: None,
        }
    }

    pub(crate) fn poll(&mut self, bus: &crate::sse::EventBus) {
        let mut last = bus.last_estop.lock().unwrap_or_else(|err| err.into_inner());
        let was_active = *last;
        #[cfg(windows)]
        {
            if !was_active {
                if let Some((parent_watch, state_watch)) = &mut self.watches {
                    match (parent_watch.poll_changed(), state_watch.poll_changed()) {
                        (Ok(false), Ok(false)) => return,
                        (Ok(false), Ok(true)) => {}
                        // A watch follows its directory, not the path. After any change in
                        // the parent, the state directory may be a different one.
                        _ => self.watches = None,
                    }
                }
                if self.watches.is_none()
                    && let Ok(paths) = resolve_siblings_path(&self.dir)
                    && let (Ok(pw), Ok(sw)) = (
                        fw_core::windows_host::DirChangeWatch::new_shallow(&paths.parent),
                        fw_core::windows_host::DirChangeWatch::new_shallow_name_or_attr(&self.dir),
                    )
                {
                    // Arm BEFORE observe() so any mutation racing with observe()
                    // is captured on the next poll (zero TOCTOU gap).
                    self.watches = Some((pw, sw));
                }
            } else {
                self.watches = None;
            }
        }
        let current = observe(&self.dir, bus, &mut last);
        #[cfg(windows)]
        if current {
            self.watches = None;
        }
        drop(last);
        push_if_engaged(bus, current && !was_active);
    }
}

fn observe(dir: &Path, bus: &crate::sse::EventBus, last: &mut bool) -> bool {
    let current = active(dir);
    let changed = *last != current;
    if changed {
        *last = current;
        publish_marker(bus, current);
    }
    if current {
        run_stop_action(bus, changed);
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
    let was_active = *last;
    let current = observe(dir, bus, &mut last);
    snapshot["estop"] = serde_json::json!({"active": current});
    bus.publish(crate::sse::LiveEvent::LocalReadingUpdated {
        updated_at: snapshot["updated_at"].as_str().map(str::to_owned),
        snapshot,
    });
    drop(last);
    push_if_engaged(bus, current && !was_active);
}

#[cfg(test)]
mod tests;
