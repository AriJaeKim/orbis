//! Offline native bundle: manifest.json (signed canonical JSON) plus one "payload"
//! file. The installer supplies the trusted installation directory. No manifest path
//! is ever interpreted as a filesystem path or command. Apply from a separate helper
//! after stopping the target on Windows.
//!
//! Transaction guarantees (after T3 Code's durable server-update pattern):
//! - Disk preflight: nothing is staged or snapshotted unless the install volume reports
//!   `free >= required + DISK_RESERVE_BYTES`; unknown free space fails closed.
//! - The rollback snapshot (`fleet-watch.previous`) is written at most once per base
//!   executable and is never rewritten while an unsettled transaction owns it.
//! - The trial binary must report [`TrialReport::Prepared`] before the swap commits; any
//!   other report or error rolls back and bumps the persisted `consecutive_rollbacks`
//!   at most once per `attempt_id` (tracked via `last_counted_rollback_id`).
//! - After [`MAX_CONSECUTIVE_ROLLBACKS`] rollbacks (trial failures or crash recoveries)
//!   automatic applies are refused until a clean commit or [`reset_rollbacks`].
//!
//! A bundle may add TUF metadata in `tuf/`. It is then checked as well and never ignored.
use crate::{
    service::tuf_trust,
    storage::{
        atomic, atomic_with, invalid, lock, read, regular, regular_exists_no_follow,
        remove_if_present, verify_dir_no_reparse,
    },
};
use curve25519_dalek::edwards::CompressedEdwardsY;
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const KEY: &str = include_str!("../../../assets/update_key.pub");
const MAX: usize = 64 << 20;
/// Reusable chunk buffer size for streaming payload hashing, staging, backup, and rollback.
pub(crate) const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const TARGET: &str = if cfg!(windows) {
    "fleet-watch.exe"
} else {
    "fleet-watch"
};
const BACKUP: &str = "fleet-watch.previous";
const JOURNAL: &str = ".fw-update-pending.json";
const STATE: &str = ".fw-update-state.json";
const SMALL_RECORD_LIMIT: usize = 512;
/// Free space that must remain on the install volume after staging the payload and
/// writing the rollback snapshot.
pub const DISK_RESERVE_BYTES: u64 = 64 << 20;
/// Automatic applies stop after this many consecutive rollbacks.
pub const MAX_CONSECUTIVE_ROLLBACKS: u32 = 3;

// Lexical order matches the release signer's compact sorted UTF-8 JSON.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    from_sha256: String,
    from_version: String,
    product: String,
    schema: u32,
    sha256: String,
    #[serde(skip_serializing)]
    signature: String,
    size: u64,
    target: String,
    version: String,
}
impl Manifest {
    fn canonical(&self) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }
}

#[cfg(test)]
fn digest(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileDigest {
    pub(crate) len: u64,
    pub(crate) sha256: String,
}

fn stream_hash_and_copy(
    reader: &mut impl Read,
    mut writer: Option<&mut dyn Write>,
    limit: usize,
    buf: &mut [u8],
) -> io::Result<FileDigest> {
    if buf.is_empty() {
        return Err(invalid("stream buffer must be non-empty"));
    }
    let limit_u64 = limit as u64;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let max_read = limit_u64.saturating_sub(total).saturating_add(1);
        let to_read = (buf.len() as u64).min(max_read) as usize;
        let n = match reader.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| invalid("file exceeds size limit"))?;
        if total > limit_u64 {
            return Err(invalid("file exceeds size limit"));
        }
        let chunk = &buf[..n];
        hasher.update(chunk);
        if let Some(ref mut dst) = writer {
            dst.write_all(chunk)?;
        }
    }
    Ok(FileDigest {
        len: total,
        sha256: hex::encode(hasher.finalize()),
    })
}

fn hash_reader(reader: &mut impl Read, limit: usize, buf: &mut [u8]) -> io::Result<FileDigest> {
    stream_hash_and_copy(reader, None, limit, buf)
}

pub(crate) fn hash_file(path: &Path, limit: usize, buf: &mut [u8]) -> io::Result<FileDigest> {
    let (mut file, _) = regular(path, OpenOptions::new().read(true))?;
    hash_reader(&mut file, limit, buf)
}

pub(crate) fn atomic_copy_verified(
    src: &mut fs::File,
    dst_path: &Path,
    perms: Option<fs::Permissions>,
    limit: usize,
    expected: &FileDigest,
    mismatch_message: &str,
    buf: &mut [u8],
) -> io::Result<()> {
    src.seek(SeekFrom::Start(0))?;
    atomic_with(dst_path, perms, |dst| {
        let staged = stream_hash_and_copy(src, Some(dst), limit, buf)?;
        if staged != *expected {
            return Err(invalid(mismatch_message));
        }
        Ok(())
    })
}

fn point(bytes: [u8; 32]) -> bool {
    let enc = CompressedEdwardsY(bytes);
    enc.decompress()
        .is_some_and(|p| p.compress() == enc && !p.is_small_order() && p.is_torsion_free())
}
pub fn platform() -> String {
    format!("{}-{}", fw_core::windows_host::process_arch().target_name(), std::env::consts::OS)
}
fn verify_manifest(m: &Manifest, key: [u8; 32]) -> io::Result<()> {
    let sig = hex::decode(&m.signature)
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or_else(|| invalid("invalid update signature encoding"))?;
    if !point(key)
        || !point(*sig.r_bytes())
        || !VerifyingKey::from_bytes(&key).is_ok_and(|k| {
            m.canonical()
                .is_ok_and(|msg| k.verify_strict(&msg, &sig).is_ok())
        })
    {
        return Err(invalid("update signature rejected"));
    }
    if m.schema != 1 || m.product != "fleet-watch" || m.target != platform() {
        return Err(invalid("update product, platform or schema mismatch"));
    }
    let parse = |s: &str| Version::parse(s).map_err(|e| invalid(e.to_string()));
    if !parse(&m.version)?
        .cmp_precedence(&parse(&m.from_version)?)
        .is_gt()
    {
        return Err(invalid("update must increase version"));
    }
    Ok(())
}
fn verify_payload(m: &Manifest, payload: &FileDigest) -> io::Result<()> {
    if m.size != payload.len || payload.len == 0 || m.sha256 != payload.sha256 {
        return Err(invalid("update payload differs from signed manifest"));
    }
    Ok(())
}

/// Second check for a bundle with TUF metadata: the payload must be the target
/// `<platform>/<version>/<executable>`. Releases without `tuf/` rely on the signed manifest.
fn verify_tuf(
    dir: &Path,
    bundle: &Path,
    root: &[u8],
    now: chrono::DateTime<chrono::Utc>,
    version: &str,
    payload: &FileDigest,
) -> io::Result<()> {
    let digest = hex::decode(&payload.sha256)
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .ok_or_else(|| invalid("invalid payload digest"))?;
    let name = format!("{}/{version}/{TARGET}", platform());
    tuf_trust::verify_bundle(dir, bundle, root, now)?.check(&name, payload.len, &digest)?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    original_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempt_id: Option<String>,
}

/// Durable transaction counters kept beside the executable.
#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TxnState {
    pub consecutive_rollbacks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_counted_rollback_id: Option<String>,
}

fn effective_attempt_id(pending: &Pending) -> String {
    match pending.attempt_id.as_deref() {
        Some(id) if !id.trim().is_empty() => id.to_owned(),
        _ => format!("legacy:{}", pending.original_sha256),
    }
}

fn load_state(dir: &Path) -> io::Result<TxnState> {
    let path = dir.join(STATE);
    if !regular_exists_no_follow(&path)? {
        return Ok(TxnState::default());
    }
    Ok(serde_json::from_slice(&read(&path, SMALL_RECORD_LIMIT)?)?)
}
fn store_state(dir: &Path, state: &TxnState) -> io::Result<()> {
    atomic(&dir.join(STATE), &serde_json::to_vec(state)?, None)
}
fn record_rollback(dir: &Path, attempt_id: &str) -> io::Result<()> {
    // An unreadable counter must not block a rollback; treat it as exhausted instead.
    let mut state = load_state(dir).unwrap_or(TxnState {
        consecutive_rollbacks: MAX_CONSECUTIVE_ROLLBACKS,
        last_counted_rollback_id: None,
    });
    if state.last_counted_rollback_id.as_deref() == Some(attempt_id) {
        return Ok(());
    }
    state.consecutive_rollbacks = state.consecutive_rollbacks.saturating_add(1);
    state.last_counted_rollback_id = Some(attempt_id.to_owned());
    store_state(dir, &state)
}

/// Pure retry gate: refuse automatic applies once the rollback cap is reached.
pub fn check_retry_cap(state: &TxnState) -> io::Result<()> {
    if state.consecutive_rollbacks >= MAX_CONSECUTIVE_ROLLBACKS {
        return Err(io::Error::other(format!(
            "automatic updates disabled after {} consecutive rollbacks; reset required",
            state.consecutive_rollbacks
        )));
    }
    Ok(())
}

/// Pure disk preflight. `free` is `None` when the platform cannot report free space,
/// which fails closed.
pub fn check_disk_space(free: Option<u64>, required: u64, reserve: u64) -> io::Result<()> {
    let need = required
        .checked_add(reserve)
        .ok_or_else(|| invalid("update space requirement overflows"))?;
    match free {
        None => Err(io::Error::other(
            "free disk space is unknown; refusing to stage update",
        )),
        Some(free) if free < need => Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("insufficient disk space for update: {free} free, {need} required"),
        )),
        Some(_) => Ok(()),
    }
}

/// Bytes available to this process on the volume holding `dir`, or `None` if unknown.
#[cfg(windows)]
pub fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; the optional totals are null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(available)
}
/// Bytes available to this process on the volume holding `dir`, or `None` if unknown.
#[cfg(unix)]
pub fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated; `stat` is only read after statvfs succeeds.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned success, so the struct is initialised.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
    (stat.f_bavail as u64).checked_mul(stat.f_frsize as u64)
}
/// Unsupported platforms never report free space, so updates fail closed.
#[cfg(not(any(windows, unix)))]
pub fn free_bytes(_dir: &Path) -> Option<u64> {
    None
}

#[derive(Debug, PartialEq, Eq)]
enum SnapshotPlan {
    /// No snapshot of this exact base exists; write one.
    Write,
    /// The existing snapshot already holds this exact base; keep it untouched.
    Preserve,
}
/// Pure snapshot decision. A snapshot owned by an unsettled transaction is only ever
/// consumed by recovery, never rewritten (it may be the only copy of the original).
fn plan_snapshot(
    existing_digest: Option<&str>,
    before_digest: &str,
    pending: bool,
) -> io::Result<SnapshotPlan> {
    if pending {
        return Err(invalid(
            "an unsettled update owns the rollback snapshot; recover it first",
        ));
    }
    Ok(match existing_digest {
        Some(d) if d == before_digest => SnapshotPlan::Preserve,
        _ => SnapshotPlan::Write,
    })
}

/// What a launched trial binary reported back before the commit boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialReport {
    /// Started, verified itself, and is ready for the updater to commit.
    Prepared,
    Failed,
    TimedOut,
}

fn recover_locked_with(dir: &Path, max_bytes: usize, buf: &mut [u8]) -> io::Result<bool> {
    recover_locked_with_settle(dir, max_bytes, buf, settle)
}
fn recover_locked_with_settle(
    dir: &Path,
    max_bytes: usize,
    buf: &mut [u8],
    settle_fn: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<bool> {
    verify_dir_no_reparse(dir)?;
    let marker = dir.join(JOURNAL);
    if !regular_exists_no_follow(&marker)? {
        return Ok(false);
    }
    let p: Pending = serde_json::from_slice(&read(&marker, SMALL_RECORD_LIMIT)?)?;
    let backup = dir.join(BACKUP);
    let (mut backup_file, backup_meta) = regular(&backup, OpenOptions::new().read(true))?;
    let backup_perms = backup_meta.permissions();
    let backup_digest = hash_reader(&mut backup_file, max_bytes, buf)?;
    if backup_digest.sha256 != p.original_sha256 {
        return Err(invalid(
            "rollback backup failed verification; pending record retained",
        ));
    }
    let target = dir.join(TARGET);
    // A failed Windows replacement can leave a still-running executable intact.
    // In that case there is nothing to rename, even if the destination is busy.
    if !hash_file(&target, max_bytes, buf).is_ok_and(|h| h.sha256 == p.original_sha256) {
        atomic_copy_verified(
            &mut backup_file,
            &target,
            Some(backup_perms),
            max_bytes,
            &backup_digest,
            "rollback backup failed verification; pending record retained",
            buf,
        )?;
        drop(backup_file);
        if hash_file(&target, max_bytes, buf)?.sha256 != p.original_sha256 {
            return Err(invalid("restored executable failed verification"));
        }
    }
    // Count before settling, keyed by attempt_id: a crash before settle is idempotent on replay.
    let attempt_id = effective_attempt_id(&p);
    record_rollback(dir, &attempt_id)?;
    settle_fn(dir)?;
    Ok(true)
}
fn settle(dir: &Path) -> io::Result<()> {
    remove_if_present(&dir.join(JOURNAL))?;
    #[cfg(unix)]
    crate::storage::sync_dir(dir)?;
    Ok(())
}
fn update_lock(dir: &Path) -> io::Result<crate::storage::FileLock> {
    lock(&dir.join(".update.oslock"))?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "an update is already in progress",
        )
    })
}
/// Idempotent recovery for a helper interrupted after its backup was committed.
/// A recovery counts as a rollback toward [`MAX_CONSECUTIVE_ROLLBACKS`].
pub fn recover(dir: &Path) -> io::Result<bool> {
    recover_with_limit(dir, MAX)
}
fn recover_with_limit(dir: &Path, max_bytes: usize) -> io::Result<bool> {
    verify_dir_no_reparse(dir)?;
    let _guard = update_lock(dir)?;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    recover_locked_with(dir, max_bytes, &mut buf)
}
/// Current durable transaction counters.
pub fn state(dir: &Path) -> io::Result<TxnState> {
    verify_dir_no_reparse(dir)?;
    load_state(dir)
}
/// Explicit operator reset of the rollback cap (also repairs an unreadable state file).
pub fn reset_rollbacks(dir: &Path) -> io::Result<()> {
    verify_dir_no_reparse(dir)?;
    let _guard = update_lock(dir)?;
    store_state(dir, &TxnState::default())
}
#[derive(Serialize, Debug)]
pub struct Applied {
    pub version: String,
    pub backup: PathBuf,
}
/// Only the compiled package updater key is accepted. A license key, bundle-supplied
/// key or environment override is never a release trust anchor. The health callback
/// must finish before the transaction commits; `Ok(())` is the trial's `prepared`
/// report and any error rolls back.
pub fn apply(
    dir: &Path,
    bundle: &Path,
    health: impl FnOnce(&Path, &str) -> io::Result<()>,
) -> io::Result<Applied> {
    apply_trial(dir, bundle, |path, version| {
        health(path, version).map(|()| TrialReport::Prepared)
    })
}
/// Like [`apply`], with a trial callback that reports its outcome explicitly. Only
/// [`TrialReport::Prepared`] commits.
pub fn apply_trial(
    dir: &Path,
    bundle: &Path,
    trial: impl FnOnce(&Path, &str) -> io::Result<TrialReport>,
) -> io::Result<Applied> {
    verify_dir_no_reparse(dir)?;
    verify_dir_no_reparse(bundle)?;
    let mut key = [0; 32];
    hex::decode_to_slice(KEY.trim(), &mut key)
        .map_err(|_| invalid("invalid package updater key"))?;
    apply_key(dir, bundle, key, free_bytes, trial)
}
fn apply_key(
    dir: &Path,
    bundle: &Path,
    key: [u8; 32],
    free_space: impl FnOnce(&Path) -> Option<u64>,
    trial: impl FnOnce(&Path, &str) -> io::Result<TrialReport>,
) -> io::Result<Applied> {
    apply_key_with_limit(dir, bundle, key, MAX, free_space, trial)
}
fn apply_key_with_limit(
    dir: &Path,
    bundle: &Path,
    key: [u8; 32],
    max_bytes: usize,
    free_space: impl FnOnce(&Path) -> Option<u64>,
    trial: impl FnOnce(&Path, &str) -> io::Result<TrialReport>,
) -> io::Result<Applied> {
    verify_dir_no_reparse(dir)?;
    verify_dir_no_reparse(bundle)?;
    let _guard = update_lock(dir)?;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    recover_locked_with(dir, max_bytes, &mut buf)?;
    check_retry_cap(&load_state(dir)?)?;
    let m: Manifest = serde_json::from_slice(&read(&bundle.join("manifest.json"), 16 * 1024)?)?;
    verify_manifest(&m, key)?;
    let (mut payload_file, _) = regular(&bundle.join("payload"), OpenOptions::new().read(true))?;
    let payload = hash_reader(&mut payload_file, max_bytes, &mut buf)?;
    verify_payload(&m, &payload)?;
    if tuf_trust::has_metadata(bundle)? {
        verify_tuf(dir, bundle, fw_core::tuf::EMBEDDED_ROOT, chrono::Utc::now(), &m.version, &payload)?;
    }
    let target = dir.join(TARGET);
    let (mut target_file, target_meta) = regular(&target, OpenOptions::new().read(true))?;
    let target_perms = target_meta.permissions();
    let before = hash_reader(&mut target_file, max_bytes, &mut buf)?;
    if before.sha256 != m.from_sha256 || m.sha256 == m.from_sha256 {
        return Err(invalid("bundle does not upgrade this exact executable"));
    }
    let backup = dir.join(BACKUP);
    let existing = if regular_exists_no_follow(&backup)? {
        Some(hash_file(&backup, max_bytes, &mut buf)?.sha256)
    } else {
        None
    };
    let plan = plan_snapshot(
        existing.as_deref(),
        &m.from_sha256,
        regular_exists_no_follow(&dir.join(JOURNAL))?,
    )?;
    // The swap stages a full payload copy beside the target; a new snapshot adds another.
    let snapshot_bytes = match plan {
        SnapshotPlan::Write => before.len,
        SnapshotPlan::Preserve => 0,
    };
    let required_bytes = snapshot_bytes
        .checked_add(payload.len)
        .ok_or_else(|| invalid("update space requirement overflows"))?;
    check_disk_space(free_space(dir), required_bytes, DISK_RESERVE_BYTES)?;
    if plan == SnapshotPlan::Write {
        atomic_copy_verified(
            &mut target_file,
            &backup,
            Some(target_perms.clone()),
            max_bytes,
            &before,
            "backup failed verification",
            &mut buf,
        )?;
    }
    drop(target_file);
    if hash_file(&backup, max_bytes, &mut buf)?.sha256 != m.from_sha256 {
        return Err(invalid("backup failed verification"));
    }
    let attempt_id = crate::storage::nonce()?;
    atomic(
        &dir.join(JOURNAL),
        &serde_json::to_vec(&Pending {
            original_sha256: before.sha256.clone(),
            attempt_id: Some(attempt_id.clone()),
        })?,
        None,
    )?;
    let swap = (|| {
        atomic_copy_verified(
            &mut payload_file,
            &target,
            Some(target_perms),
            max_bytes,
            &payload,
            "update payload differs from signed manifest",
            &mut buf,
        )?;
        drop(payload_file);
        if hash_file(&target, max_bytes, &mut buf)?.sha256 != m.sha256 {
            return Err(invalid("installed executable failed verification"));
        }
        match trial(&target, &m.version)? {
            TrialReport::Prepared => {}
            TrialReport::TimedOut => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "trial executable timed out before reporting prepared",
                ));
            }
            TrialReport::Failed => {
                return Err(io::Error::other(
                    "trial executable failed before reporting prepared",
                ));
            }
        }
        if hash_file(&target, max_bytes, &mut buf)?.sha256 != m.sha256 {
            return Err(invalid("executable changed during health check"));
        }
        settle(dir)
    })();
    if let Err(e) = swap {
        if !regular_exists_no_follow(&dir.join(JOURNAL))? {
            atomic(
                &dir.join(JOURNAL),
                &serde_json::to_vec(&Pending {
                    original_sha256: before.sha256,
                    attempt_id: Some(attempt_id),
                })?,
                None,
            )?;
        }
        recover_locked_with(dir, max_bytes, &mut buf).map_err(|restore| {
            io::Error::other(format!("update failed ({e}); rollback failed ({restore})"))
        })?;
        return Err(io::Error::new(
            e.kind(),
            format!("update failed; previous executable restored: {e}"),
        ));
    }
    // Committed (journal removed). A clean commit clears the rollback streak.
    if load_state(dir).map_or(true, |s| s != TxnState::default()) {
        store_state(dir, &TxnState::default()).map_err(|e| {
            io::Error::other(format!(
                "update committed but rollback counter reset failed: {e}"
            ))
        })?;
    }
    Ok(Applied {
        version: m.version,
        backup,
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tuf_tests {
    use super::*;
    use crate::{service::tuf_trust::tests as repo, storage::tests::TempDir};

    const PAYLOAD: &[u8] = b"new release";

    fn check(dir: &Path, bundle: &Path, version: &str, payload: &[u8]) -> io::Result<()> {
        let payload = FileDigest { len: payload.len() as u64, sha256: digest(payload) };
        verify_tuf(dir, bundle, &repo::root(), repo::now(), version, &payload)
    }

    #[test]
    fn a_tuf_bundle_must_pin_this_platform_version_and_payload() {
        let root = TempDir::new("fw-update-tuf");
        let (dir, bundle) = (root.path(), root.path().join("bundle"));
        let name = format!("{}/1.2.4/{TARGET}", platform());
        repo::write_metadata(&bundle, 1, &[(name, PAYLOAD)]);
        check(dir, &bundle, "1.2.4", PAYLOAD).unwrap();
        assert!(check(dir, &bundle, "1.2.5", PAYLOAD).is_err(), "version not listed");
        assert!(check(dir, &bundle, "1.2.4", b"evil").is_err(), "different payload");
    }

    #[test]
    fn apply_refuses_unverifiable_tuf_metadata_before_it_changes_anything() {
        use ed25519_dalek::{Signer, SigningKey};
        let root = TempDir::new("fw-update-tuf-apply");
        let (dir, bundle) = (root.path(), root.path().join("bundle"));
        // The embedded root does not trust the test keys.
        repo::write_metadata(&bundle, 1, &[]);
        fs::write(dir.join(TARGET), b"old release").unwrap();
        fs::write(bundle.join("payload"), PAYLOAD).unwrap();
        let mut manifest = Manifest {
            from_sha256: digest(b"old release"),
            from_version: "1.2.3".into(),
            product: "fleet-watch".into(),
            schema: 1,
            sha256: digest(PAYLOAD),
            signature: String::new(),
            size: PAYLOAD.len() as u64,
            target: platform(),
            version: "1.2.4".into(),
        };
        let key = SigningKey::from_bytes(&[29; 32]);
        manifest.signature = hex::encode(key.sign(&manifest.canonical().unwrap()).to_bytes());
        let mut signed = serde_json::to_value(&manifest).unwrap();
        signed["signature"] = manifest.signature.clone().into();
        fs::write(bundle.join("manifest.json"), signed.to_string()).unwrap();
        let apply = || {
            apply_key(dir, &bundle, key.verifying_key().to_bytes(), |_| Some(u64::MAX), |_, _| {
                Ok(TrialReport::Prepared)
            })
        };
        assert!(apply().is_err());
        assert_eq!(fs::read(dir.join(TARGET)).unwrap(), b"old release");
        assert!(!dir.join(BACKUP).exists());
        // Without `tuf/` the signed manifest alone decides, as before.
        fs::remove_dir_all(bundle.join("tuf")).unwrap();
        assert_eq!(apply().unwrap().version, "1.2.4");
    }
}
