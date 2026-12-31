//! Co-versioned program slots `slots/slot-a` and `slots/slot-b`.
//!
//! `active-slot.json` names the slot that runs. It is replaced atomically, and every slot
//! path is a real directory: no junction or symbolic link is ever created or followed. With
//! no active slot the installed executable runs.
//!
//! [`apply`] stages a TUF-verified bundle into the inactive slot and marks it as a trial.
//! From then on only the supervisor writes the pointer, until the trial is committed or
//! rolled back, so the two writers never overlap.
#![forbid(unsafe_code)]

use super::{control, restart_request, supervisor, tuf_trust};
use crate::{
    release_channel::{self, ReleaseChannel},
    storage::{
        atomic, ensure_dir_no_reparse, invalid, read, regular, regular_exists_no_follow,
        verify_dir_no_reparse, verify_file_no_reparse,
    },
    updater::{
        DISK_RESERVE_BYTES, FileDigest, STREAM_CHUNK_BYTES, atomic_copy_verified,
        check_disk_space, free_bytes, hash_file, platform,
    },
};
use chrono::{DateTime, Utc};
use fw_core::tuf::{EMBEDDED_ROOT, TargetFile, VerifiedTargets};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{OpenOptions, Permissions},
    io,
    path::{Path, PathBuf},
};

const POINTER_FILE: &str = "active-slot.json";
const SLOTS_DIR: &str = "slots";
const SCHEMA_VERSION: u32 = 1;
const MAX_POINTER_BYTES: usize = 8 * 1024;
const MAX_BINARY_BYTES: usize = 256 << 20;
/// Starts of one trial, including restarts the daemon asked for, before it is given up.
const MAX_TRIAL_STARTS: u32 = 3;
const DAEMON: &str = "fw-daemon";
/// Programs that are only ever replaced together.
const PROGRAMS: [&str; 4] = ["fleet-watch", DAEMON, "fw-hook-shim", "fw-mcp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SlotId {
    A,
    B,
}

impl SlotId {
    fn dir(self, state_dir: &Path) -> PathBuf {
        state_dir.join(SLOTS_DIR).join(match self {
            Self::A => "slot-a",
            Self::B => "slot-b",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    id: SlotId,
    version: String,
    /// SHA-256 of every program file, by file name.
    sha256: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rollback {
    id: SlotId,
    version: String,
    reason: String,
    at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    schema_version: u32,
    /// `None` runs the installed executable.
    active: Option<Slot>,
    /// Where a rollback of `active` leads. `None` is the installed executable.
    previous: Option<Slot>,
    /// Starts so far while `active` is on trial.
    trial_starts: Option<u32>,
    last_rollback: Option<Rollback>,
}

impl Pointer {
    fn load(dir: &Path) -> io::Result<Self> {
        let path = dir.join(POINTER_FILE);
        if !regular_exists_no_follow(&path)? {
            return Ok(Self::default());
        }
        let pointer: Self = serde_json::from_slice(&read(&path, MAX_POINTER_BYTES)?)?;
        if pointer.schema_version != SCHEMA_VERSION {
            return Err(invalid("unsupported active-slot.json version"));
        }
        Ok(pointer)
    }

    fn store(&mut self, dir: &Path) -> io::Result<()> {
        self.schema_version = SCHEMA_VERSION;
        atomic(&dir.join(POINTER_FILE), &serde_json::to_vec(self)?, None)
    }

    fn revert(&mut self, reason: &str) {
        if let Some(failed) = self.active.take() {
            self.last_rollback = Some(Rollback {
                id: failed.id,
                version: failed.version,
                reason: reason.to_owned(),
                at: Utc::now(),
            });
        }
        self.active = self.previous.take();
        self.trial_starts = None;
    }
}

fn file_name(program: &str) -> String {
    format!("{program}{}", std::env::consts::EXE_SUFFIX)
}

/// The lock belongs to the trial slot. Its file may survive, but the OS releases the
/// lock when the child exits, so it cannot suppress probes on a subsequent launch.
pub(super) fn trial_drain_path(dir: &Path) -> Option<PathBuf> {
    let pointer = Pointer::load(dir).ok()?;
    if pointer.trial_starts? == 0 {
        return None; // Still waiting for the first launch.
    }
    let root = pointer.active?.id.dir(dir);
    verify_dir_no_reparse(&root).ok()?;
    Some(root.join("draining.lock"))
}

/// The pointer for `--status`; null before the first slot was applied.
pub fn report(dir: &Path) -> Value {
    match Pointer::load(dir) {
        Ok(pointer) if pointer == Pointer::default() => Value::Null,
        Ok(pointer) => json!(pointer),
        Err(error) => json!({"error": error.to_string()}),
    }
}

/// What the supervisor starts next.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Launch {
    pub(super) exe: PathBuf,
    /// Version that must prove itself healthy first.
    pub(super) trial: Option<String>,
}

/// Picks the executable for the next start. Every problem leads to the installed one.
pub(super) fn select(dir: &Path, base: &Path) -> Launch {
    let base_version = Version::parse(env!("CARGO_PKG_VERSION")).expect("package version");
    let chosen = choose(dir, &base_version).unwrap_or_else(|error| {
        eprintln!("supervisor: ignoring the program slots: {error}");
        None
    });
    chosen.unwrap_or_else(|| Launch { exe: base.to_owned(), trial: None })
}

fn choose(dir: &Path, base_version: &Version) -> io::Result<Option<Launch>> {
    let mut pointer = Pointer::load(dir)?;
    // An installer that brought a newer executable wins over an older slot.
    let usable = |slot: &Slot| {
        Version::parse(&slot.version).is_ok_and(|version| version > *base_version)
            && intact(dir, slot)
    };
    if let (Some(active), Some(starts)) = (&pointer.active, pointer.trial_starts) {
        let refusal = if starts >= MAX_TRIAL_STARTS {
            Some("too_many_starts")
        } else {
            (!usable(active)).then_some("damaged_or_superseded")
        };
        let Some(reason) = refusal else {
            let launch = Launch {
                exe: active.id.dir(dir).join(file_name(DAEMON)),
                trial: Some(active.version.clone()),
            };
            // Count first. A start that cannot be counted does not happen.
            pointer.trial_starts = Some(starts + 1);
            pointer.store(dir)?;
            return Ok(Some(launch));
        };
        pointer.revert(reason);
        pointer.store(dir)?;
    }
    // Persist the fallback before launching it so stage() never overwrites a running slot.
    while pointer.active.as_ref().is_some_and(|slot| !usable(slot)) {
        pointer.revert("damaged_or_superseded");
        pointer.store(dir)?;
    }
    Ok(pointer
        .active
        .map(|slot| Launch { exe: slot.id.dir(dir).join(file_name(DAEMON)), trial: None }))
}

/// True when every program of `slot` is a plain file with the recorded content.
fn intact(dir: &Path, slot: &Slot) -> bool {
    let root = slot.id.dir(dir);
    let mut buf = vec![0; STREAM_CHUNK_BYTES];
    verify_dir_no_reparse(&root).is_ok()
        && PROGRAMS.into_iter().map(file_name).all(|name| {
            let path = root.join(&name);
            verify_file_no_reparse(&path).is_ok()
                && hash_file(&path, MAX_BINARY_BYTES, &mut buf)
                    .is_ok_and(|digest| slot.sha256.get(&name) == Some(&digest.sha256))
        })
}

/// The trial passed.
pub(super) fn commit(dir: &Path) -> io::Result<()> {
    let mut pointer = Pointer::load(dir)?;
    pointer.trial_starts = None;
    pointer.store(dir)
}

/// The trial failed: the previous slot, or the installed executable, is active again.
pub(super) fn roll_back(dir: &Path, reason: &str) -> io::Result<()> {
    let mut pointer = Pointer::load(dir)?;
    pointer.revert(reason);
    pointer.store(dir)
}

/// The newest version in `verified` that is eligible for `channel` and has all
/// programs for this platform. Channel eligibility runs before ranking.
fn newest_for_channel(
    verified: &VerifiedTargets,
    channel: ReleaseChannel,
) -> io::Result<(Version, BTreeMap<String, TargetFile>)> {
    let platform = platform();
    let mut releases: BTreeMap<Version, BTreeMap<String, TargetFile>> = BTreeMap::new();
    for (name, target) in &verified.targets {
        if let [os, version, file] = name.split('/').collect::<Vec<_>>()[..]
            && os == platform
            && let Some(version) = release_channel::eligible_slot_version(channel, version)
            && PROGRAMS.into_iter().any(|program| file_name(program) == file)
        {
            releases.entry(version).or_default().insert(file.to_owned(), target.clone());
        }
    }
    releases
        .into_iter()
        .rfind(|(_, files)| files.len() == PROGRAMS.len())
        .ok_or_else(|| {
            invalid(format!(
                "the bundle has no complete release for {platform} eligible for {}",
                channel.as_str()
            ))
        })
}

/// The newest stable version in `verified` that has all programs for this platform.
fn newest(verified: &VerifiedTargets) -> io::Result<(Version, BTreeMap<String, TargetFile>)> {
    newest_for_channel(verified, ReleaseChannel::Stable)
}

fn executable() -> Option<Permissions> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::PermissionsExt::from_mode(0o755));
    #[cfg(not(unix))]
    None
}

/// Copies the verified programs of `bundle` into the inactive slot and puts it on trial.
/// The caller holds the service control lock.
fn stage(
    dir: &Path,
    bundle: &Path,
    root: &[u8],
    now: DateTime<Utc>,
    base_version: &Version,
    free_space: impl FnOnce(&Path) -> Option<u64>,
) -> io::Result<Slot> {
    verify_dir_no_reparse(dir)?;
    verify_dir_no_reparse(bundle)?;
    let mut pointer = Pointer::load(dir)?;
    if pointer.trial_starts.is_some() {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "another slot is still on trial"));
    }
    let (version, files) = newest(&tuf_trust::verify_bundle(dir, bundle, root, now)?)?;
    let active = pointer.active.as_ref().and_then(|slot| Version::parse(&slot.version).ok());
    let current = active.as_ref().map_or(base_version, |active| base_version.max(active));
    if version <= *current {
        return Err(invalid(format!("version {version} is not newer than {current}")));
    }
    let id = match &pointer.active {
        Some(Slot { id: SlotId::A, .. }) => SlotId::B,
        _ => SlotId::A,
    };
    let required = files
        .values()
        .try_fold(0u64, |sum, file| sum.checked_add(file.length))
        .ok_or_else(|| invalid("bundle size overflows"))?;
    check_disk_space(free_space(dir), required, DISK_RESERVE_BYTES)?;

    let target = id.dir(dir);
    ensure_dir_no_reparse(&target)?;
    let mut buf = vec![0; STREAM_CHUNK_BYTES];
    let mut sha256 = BTreeMap::new();
    for (name, file) in files {
        let expected = FileDigest { len: file.length, sha256: hex::encode(file.sha256) };
        let (mut source, _) = regular(&bundle.join(&name), OpenOptions::new().read(true))?;
        atomic_copy_verified(
            &mut source,
            &target.join(&name),
            executable(),
            MAX_BINARY_BYTES,
            &expected,
            "a bundle file differs from its signed metadata",
            &mut buf,
        )?;
        sha256.insert(name, expected.sha256);
    }
    let slot = Slot { id, version: version.to_string(), sha256 };
    if !intact(dir, &slot) {
        return Err(invalid("the staged slot failed verification"));
    }
    pointer.previous = pointer.active.replace(slot.clone());
    pointer.trial_starts = Some(0);
    pointer.store(dir)?;
    Ok(slot)
}

/// `fw-daemon --apply-slot`: stages `bundle` and asks the running daemon to restart into it.
pub fn apply(dir: &Path, bundle: &Path) -> io::Result<Value> {
    let slot = {
        let _control = control(dir)?;
        // Without a supervisor nothing would run the trial or roll it back.
        if !supervisor::running(dir)? {
            return Err(invalid("program slots need a daemon that runs under --supervise"));
        }
        if !supervisor::can_probe(dir) {
            return Err(invalid("the daemon HTTP API must be enabled to check a new slot"));
        }
        let base_version = Version::parse(env!("CARGO_PKG_VERSION")).expect("package version");
        stage(dir, bundle, EMBEDDED_ROOT, Utc::now(), &base_version, free_bytes)?
    };
    // A refused restart leaves the slot pending for the next one.
    let restart = restart_request::restart_when_idle(dir, None)
        .unwrap_or_else(|error| json!({"ok": false, "error": error.to_string()}));
    Ok(json!({
        "ok": true,
        "action": "apply-slot",
        "slot": slot.id,
        "version": slot.version,
        "restart": restart,
    }))
}

#[cfg(test)]
pub(super) mod tests;
