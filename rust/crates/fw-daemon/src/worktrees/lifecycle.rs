//! Registered worktree metadata, creation and teardown under workspace leases.

#[cfg(test)]
use super::IGNORED_SCAN_OVERRIDE;
use super::git::{
    collect_filter_drivers, git_command, git_command_with_dirs, neutralize_filter_drivers,
    registered_worktree_head, removal_command, resolve_repo_common_git_dir,
    run_git_bounded_with_timeout, verify_repo_root,
};
use super::redaction::sanitized_stderr_bounded;
use super::validation::{
    path_for_git, validate_base_ref, validate_branch_name, validate_repo_path,
    validate_worktree_id, validate_worktree_root, verify_direct_child, verify_worktree_absent,
};
use super::{
    DEFAULT_GIT_TIMEOUT, MAX_COMMAND_STDOUT_BYTES, MAX_IGNORED_INVENTORY_BYTES,
    MAX_REMOVE_WALK_DEPTH, MAX_REMOVE_WALK_ENTRIES, MAX_REV_PARSE_PATH_BYTES, MAX_STDERR_BYTES,
    WorktreeError, WorktreeInfo, WorktreeRemoval,
};
use crate::{
    storage::{is_reparse_or_symlink, verify_dir_no_reparse},
    workspace_lease::{GLOBAL_COORDINATOR, ReservationKind},
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Counts complete NUL-terminated paths returned by `git ls-files -z`.
pub(super) fn ignored_untracked_count(
    bytes: &[u8],
    truncated: bool,
) -> Result<usize, WorktreeError> {
    if truncated || (!bytes.is_empty() && bytes.last() != Some(&0)) {
        return Err(WorktreeError::IgnoredInventoryIncomplete);
    }
    Ok(bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .count())
}

/// Lists ignored, untracked paths with a hard output cap and the caller's Git deadline.
/// The bytes never leave this module; only a count or a fixed redacted error is returned.
pub(super) fn check_ignored_untracked(
    wt_git_dir: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    #[cfg(test)]
    if let Some(mode) = IGNORED_SCAN_OVERRIDE.with(std::cell::Cell::get) {
        return match mode {
            1 => ignored_untracked_count(b"partial", true).map(|_| ()),
            2 => Err(WorktreeError::IgnoredInventoryIncomplete),
            _ => unreachable!("invalid ignored scan test mode"),
        };
    }
    let mut cmd = removal_command(wt_git_dir, canonical_target);
    cmd.args([
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "--no-empty-directory",
        "-z",
    ]);
    let out =
        run_git_bounded_with_timeout(cmd, MAX_IGNORED_INVENTORY_BYTES, MAX_STDERR_BYTES, timeout)
            .map_err(|_| WorktreeError::IgnoredInventoryIncomplete)?;
    if !out.status.success() {
        return Err(WorktreeError::IgnoredInventoryIncomplete);
    }
    let count = ignored_untracked_count(&out.stdout, out.stdout_truncated)?;
    if count > 0 {
        return Err(WorktreeError::IgnoredUntrackedFiles { count });
    }
    Ok(())
}

pub(super) fn resolve_registered_worktree_git_dir(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    if registered_worktree_head(canonical_repo, canonical_target, timeout)?.is_none() {
        return Err(WorktreeError::NotFound(
            "target is not a registered linked worktree of repo_path".into(),
        ));
    }

    registered_worktree_metadata(canonical_repo, canonical_target, timeout)
}

pub(super) fn repo_has_regular_dot_git_dir(canonical_repo: &Path) -> bool {
    let dot_git = canonical_repo.join(".git");
    matches!(fs::symlink_metadata(&dot_git), Ok(m) if !is_reparse_or_symlink(&m) && m.is_dir())
        && verify_dir_no_reparse(&dot_git).is_ok()
        && matches!(
            crate::storage::regular_exists_no_follow(&dot_git.join("HEAD")),
            Ok(true)
        )
}

pub(super) use super::service::verify_tree_no_reparse_fast;

pub(super) fn resolve_repo_common_git_dir_fast(
    canonical_repo: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    if repo_has_regular_dot_git_dir(canonical_repo) {
        return Ok(fs::canonicalize(canonical_repo.join(".git"))?);
    }
    resolve_repo_common_git_dir(canonical_repo, timeout)
}

pub(super) fn registered_worktree_metadata(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let common_git_dir = resolve_repo_common_git_dir_fast(canonical_repo, timeout)?;
    let worktrees_meta_dir = common_git_dir.join("worktrees");
    verify_dir_no_reparse(&worktrees_meta_dir).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            WorktreeError::ForbiddenPath(format!(
                "repo worktrees metadata dir is redirected: {err}"
            ))
        } else {
            WorktreeError::Io(err)
        }
    })?;
    let canonical_worktrees_meta = match fs::canonicalize(&worktrees_meta_dir) {
        Ok(p) => p,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(
                "worktree metadata directory does not exist in owning repo".into(),
            ));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };

    for entry in fs::read_dir(&canonical_worktrees_meta)? {
        let entry = entry?;
        let entry_path = entry.path();
        let entry_meta = fs::symlink_metadata(&entry_path)?;
        if is_reparse_or_symlink(&entry_meta) || !entry_meta.is_dir() {
            continue;
        }
        let gitdir_file = entry_path.join("gitdir");
        let gitdir_meta = match fs::symlink_metadata(&gitdir_file) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if is_reparse_or_symlink(&gitdir_meta)
            || !gitdir_meta.is_file()
            || gitdir_meta.len() > MAX_REV_PARSE_PATH_BYTES as u64
        {
            continue;
        }
        let Ok(raw_gitdir) = fs::read_to_string(&gitdir_file) else {
            continue;
        };
        let trimmed = raw_gitdir.trim();
        if trimmed.is_empty() {
            continue;
        }
        let wt_gitfile = {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                entry_path.join(p)
            }
        };
        if wt_gitfile.file_name() != Some(OsStr::new(".git")) {
            continue;
        }
        let Some(wt_dir) = wt_gitfile.parent() else {
            continue;
        };
        let Ok(canon_wt_dir) = fs::canonicalize(wt_dir) else {
            continue;
        };
        if canon_wt_dir == canonical_target {
            let canonical_entry = fs::canonicalize(&entry_path)?;
            if canonical_entry.parent() != Some(canonical_worktrees_meta.as_path()) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree gitdir escaped owning repo metadata directory".into(),
                ));
            }
            return Ok(canonical_entry);
        }
    }

    Err(WorktreeError::NotFound(
        "registered worktree gitdir not found in owning repo".into(),
    ))
}

/// Create a linked Git worktree at `<worktree_root>/<worktree_id>` on a new branch
/// `branch_name` starting from `base_ref`.
pub fn create_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: &str,
) -> Result<WorktreeInfo, WorktreeError> {
    create_worktree_with_timeout(
        repo_path,
        worktree_root,
        worktree_id,
        branch_name,
        Some(base_ref),
        None,
        DEFAULT_GIT_TIMEOUT,
    )
}

pub(super) fn create_worktree_with_timeout(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: Option<&str>,
    bridge_db: Option<&Path>,
    timeout: Duration,
) -> Result<WorktreeInfo, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    validate_branch_name(branch_name)?;
    if let Some(base) = base_ref { validate_base_ref(base)?; }

    let canonical_root = validate_worktree_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;

    with_lifecycle_workspace(&canonical_repo, &candidate, bridge_db, || {
        create_worktree_locked(
            &canonical_repo,
            &canonical_root,
            &candidate,
            worktree_id,
            branch_name,
            base_ref,
            timeout,
        )
    })
}

// Reserve the checkout before leasing the owning repo. All lifecycle callers
// use this order, and the diff-cache mutex is never held while waiting.
pub(super) fn with_lifecycle_workspace<R>(
    repo: &Path,
    target: &Path,
    bridge_db: Option<&Path>,
    mutate: impl FnOnce() -> Result<R, WorktreeError>,
) -> Result<R, WorktreeError> {
    let _guard = GLOBAL_COORDINATOR
        .reserve_paths(&[repo, target], ReservationKind::Restore, true)
        .ok_or_else(|| WorktreeError::Conflict("checkout in use by delegate".into()))?;
    let _leases = GLOBAL_COORDINATOR
        .acquire_pair(repo, target)
        .ok_or_else(|| WorktreeError::Conflict("workspace busy".into()))?;
    if let Some(db) = bridge_db {
        // Git updates shared metadata under the leases above, but only changes files in target.
        crate::t3_integration::check_idle(db, target, "", &["worktree"])
            .map_err(|reason| WorktreeError::Conflict(reason.into()))?;
    }
    mutate()
}

fn create_worktree_locked(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: Option<&str>,
    timeout: Duration,
) -> Result<WorktreeInfo, WorktreeError> {
    verify_repo_root(canonical_repo, timeout)?;

    match fs::symlink_metadata(candidate) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree target is a symlink or reparse point".into(),
                ));
            }
            return Err(WorktreeError::AlreadyExists(format!(
                "worktree '{worktree_id}' already exists"
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(WorktreeError::Io(err)),
    }

    // None attaches an existing local branch without creating or resetting a ref.
    let local_ref = format!("refs/heads/{branch_name}");
    let verify_ref = base_ref.unwrap_or(&local_ref);
    // Verify base_ref resolves to a commit before attempting worktree creation.
    let mut verify_cmd = git_command(canonical_repo);
    verify_cmd.args([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{verify_ref}^{{commit}}"),
    ]);
    let verify_out = run_git_bounded_with_timeout(verify_cmd, 1024, MAX_STDERR_BYTES, timeout)?;
    if !verify_out.status.success() {
        return Err(WorktreeError::InvalidInput(
            "base_ref does not resolve to a commit".into(),
        ));
    }

    // Phase 1: register the worktree without checking files out, with every content filter
    // visible from the owning repository disabled.
    let mut drivers = BTreeSet::new();
    collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
    let mut add_cmd = git_command(canonical_repo);
    neutralize_filter_drivers(&mut add_cmd, &drivers);
    add_cmd.args(["worktree", "add", "--no-checkout"]);
    if base_ref.is_some() {
        add_cmd.args(["-b", branch_name]);
    }
    add_cmd.arg("--")
        .arg(path_for_git(candidate))
        .arg(base_ref.unwrap_or(branch_name));
    let add_out =
        run_git_bounded_with_timeout(add_cmd, MAX_COMMAND_STDOUT_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !add_out.status.success() {
        let msg = sanitized_stderr_bounded(&add_out.stderr, add_out.stderr_truncated);
        let lower = msg.to_ascii_lowercase();
        if lower.contains("already exists") || lower.contains("already checked out") {
            return Err(WorktreeError::Conflict(msg));
        }
        return Err(WorktreeError::GitFailed {
            code: add_out.status.code(),
            message: msg,
        });
    }

    let post_meta = fs::symlink_metadata(candidate)?;
    if is_reparse_or_symlink(&post_meta) || !post_meta.is_dir() {
        return Err(WorktreeError::ForbiddenPath(
            "created worktree path failed containment check".into(),
        ));
    }
    let canonical_target = fs::canonicalize(candidate)?;
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;

    let wt_git_dir =
        resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?;

    // Phase 2: config that only applies inside the new worktree (`includeIf "gitdir:..."`,
    // worktree config) is visible only now, so collect again in the worktree's own context
    // and populate the files with the union of drivers disabled.
    collect_filter_drivers(
        git_command_with_dirs(&wt_git_dir, &canonical_target),
        &mut drivers,
        timeout,
    )?;
    let mut checkout_cmd = git_command_with_dirs(&wt_git_dir, &canonical_target);
    neutralize_filter_drivers(&mut checkout_cmd, &drivers);
    checkout_cmd.args([
        "reset",
        "--hard",
        "--no-recurse-submodules",
        "--quiet",
        "HEAD",
    ]);
    let checkout_out = run_git_bounded_with_timeout(
        checkout_cmd,
        MAX_COMMAND_STDOUT_BYTES,
        MAX_STDERR_BYTES,
        timeout,
    )?;
    if !checkout_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: checkout_out.status.code(),
            message: sanitized_stderr_bounded(&checkout_out.stderr, checkout_out.stderr_truncated),
        });
    }

    let mut head_cmd = git_command_with_dirs(&wt_git_dir, &canonical_target);
    head_cmd.args(["rev-parse", "HEAD"]);
    let head_out = run_git_bounded_with_timeout(head_cmd, 256, MAX_STDERR_BYTES, timeout)?;
    if !head_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: head_out.status.code(),
            message: sanitized_stderr_bounded(&head_out.stderr, head_out.stderr_truncated),
        });
    }
    let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_owned();
    if head_sha.is_empty() || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(WorktreeError::GitFailed {
            code: head_out.status.code(),
            message: "unexpected HEAD SHA output from git".into(),
        });
    }

    if let Some(pool) = CargoTargetPool::for_worktree_root(canonical_root) {
        let _ = pool.acquire(worktree_id, &canonical_target);
    }

    Ok(WorktreeInfo {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        branch: branch_name.to_owned(),
        head_sha,
    })
}

/// Number of reusable external `CARGO_TARGET_DIR` slots per host pool.
pub(crate) const CARGO_TARGET_POOL_SLOTS: usize = 2;
type LeaseCache = std::collections::HashMap<(PathBuf, usize), (String, PathBuf)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CargoTargetLease {
    pub(crate) slot: usize,
    pub(crate) target_dir: PathBuf,
    pub(crate) worktree_id: String,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotLeaseRecord {
    slot: usize,
    worktree_id: String,
    worktree_path: PathBuf,
    pid: u32,
    acquired_at_ms: i64,
}

/// Host-local 2-slot external `CARGO_TARGET_DIR` lease pool (`slot-0` / `slot-1`).
///
/// Worktrees lease a reusable slot on creation and release it on teardown so warm Cargo
/// artifacts are shared across worktrees instead of duplicating `rust/target/` per tree.
#[derive(Debug, Clone)]
pub(crate) struct CargoTargetPool {
    root: PathBuf,
}

impl CargoTargetPool {
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self { Self { root: root.into() } }

    pub(crate) fn for_worktree_root(worktree_root: &Path) -> Option<Self> {
        if let Some(override_dir) = std::env::var_os("ORBIS_CARGO_TARGET_POOL")
            && !override_dir.is_empty()
        {
            return Some(Self::new(PathBuf::from(override_dir)));
        }
        #[cfg(test)]
        {
            Self::normalize_path(worktree_root)
                .parent()
                .map(|parent| Self::new(parent.join(".orbis-cargo-target-pool")))
        }
        #[cfg(not(test))]
        {
            let _ = worktree_root;
            #[cfg(windows)]
            let base = std::env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            #[cfg(not(windows))]
            let base = std::env::var_os("XDG_CACHE_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .filter(|v| !v.is_empty())
                        .map(|h| PathBuf::from(h).join(".cache"))
                })
                .unwrap_or_else(std::env::temp_dir);
            Some(Self::new(base.join("orbis").join("cargo-target-pool")))
        }
    }

    fn normalize_path(path: &Path) -> PathBuf {
        #[cfg(windows)]
        if let Some(s) = path.to_str()
            && let Some(stripped) = s.strip_prefix(r"\\?\")
            && stripped.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(stripped);
        }
        path_for_git(&fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
    }
    fn slot_dir(&self, slot: usize) -> PathBuf { self.root.join(format!("slot-{slot}")) }
    fn lease_file(&self, slot: usize) -> PathBuf { self.root.join(format!("slot-{slot}.lease.json")) }
    fn worktree_confirmed_missing(path: &Path) -> bool {
        matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
    }

    fn with_pool_lock<T>(&self, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        static PROCESS_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        let _mem_guard = PROCESS_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(fs::symlink_metadata(&self.root), Ok(m) if m.is_dir() && !is_reparse_or_symlink(&m)) {
            crate::storage::ensure_dir_no_reparse(&self.root)?;
        }
        // `storage::lock` verifies `verify_parent_no_reparse(&lock_path)` (i.e. `self.root`).
        let lock_path = self.root.join("pool.lock");
        let mut file_lock = None;
        for _ in 0..40 {
            if let Some(guard) = crate::storage::lock(&lock_path)? {
                file_lock = Some(guard);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _file_guard = file_lock.ok_or_else(|| io::Error::other("cargo target pool busy"))?;
        action()
    }

    fn read_lease(&self, slot: usize) -> io::Result<Option<SlotLeaseRecord>> {
        let path = self.lease_file(slot);
        if matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return Ok(None);
        }
        let bytes = match crate::storage::read(&path, 8192) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let rec: SlotLeaseRecord = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if rec.slot != slot {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "slot mismatch"));
        }
        Ok(Some(rec))
    }

    fn lease_is_live(rec: &SlotLeaseRecord) -> bool {
        matches!(fs::symlink_metadata(&rec.worktree_path), Ok(m) if m.is_dir() && !is_reparse_or_symlink(&m))
    }

    fn mem_leases() -> &'static std::sync::Mutex<LeaseCache> {
        static MAP: std::sync::OnceLock<std::sync::Mutex<LeaseCache>> = std::sync::OnceLock::new();
        MAP.get_or_init(Default::default)
    }

    /// Acquire a free slot (`slot-0` or `slot-1`) for `worktree_id`. Returns `Ok(None)` when
    /// both slots are currently held by live worktrees.
    pub(crate) fn acquire(&self, worktree_id: &str, worktree_path: &Path) -> io::Result<Option<CargoTargetLease>> {
        if validate_worktree_id(worktree_id).is_err() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid worktree_id"));
        }
        let norm_path = Self::normalize_path(worktree_path);
        self.with_pool_lock(|| {
            for slot in 0..CARGO_TARGET_POOL_SLOTS {
                if let Ok(Some(rec)) = self.read_lease(slot)
                    && rec.worktree_id == worktree_id && rec.worktree_path == norm_path
                {
                    let dir = self.slot_dir(slot);
                    crate::storage::ensure_dir_no_reparse(&dir)?;
                    Self::mem_leases().lock().unwrap_or_else(|e| e.into_inner())
                        .insert((self.root.clone(), slot), (worktree_id.to_owned(), norm_path.clone()));
                    return Ok(Some(CargoTargetLease { slot, target_dir: dir, worktree_id: worktree_id.to_owned() }));
                }
            }
            for slot in 0..CARGO_TARGET_POOL_SLOTS {
                let slot_free = match self.read_lease(slot) {
                    Ok(None) => true,
                    Ok(Some(rec)) => Self::worktree_confirmed_missing(&rec.worktree_path),
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => true,
                    Err(_) => false,
                };
                if !slot_free { continue; }
                let dir = self.slot_dir(slot);
                crate::storage::ensure_dir_no_reparse(&dir)?;
                let record = SlotLeaseRecord {
                    slot, worktree_id: worktree_id.to_owned(), worktree_path: norm_path.clone(),
                    pid: std::process::id(), acquired_at_ms: chrono::Utc::now().timestamp_millis(),
                };
                let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
                crate::storage::atomic_with(&self.lease_file(slot), None, |f| {
                    use std::io::Write;
                    f.write_all(&bytes)
                })?;
                Self::mem_leases().lock().unwrap_or_else(|e| e.into_inner())
                    .insert((self.root.clone(), slot), (worktree_id.to_owned(), norm_path.clone()));
                return Ok(Some(CargoTargetLease { slot, target_dir: dir, worktree_id: worktree_id.to_owned() }));
            }
            Ok(None)
        })
    }

    /// Release any slot leased to `worktree_id`, preserving warm build artifacts in `slot-N`.
    pub(crate) fn release(&self, worktree_id: &str, worktree_path: Option<&Path>) -> io::Result<bool> {
        if Self::worktree_confirmed_missing(&self.root) { return Ok(false); }
        let norm_path = worktree_path.map(Self::normalize_path);
        self.with_pool_lock(|| {
            let mut released = false;
            let mut map = Self::mem_leases().lock().unwrap_or_else(|e| e.into_inner());
            for slot in 0..CARGO_TARGET_POOL_SLOTS {
                let key = (self.root.clone(), slot);
                match self.read_lease(slot) {
                    Ok(Some(rec))
                        if rec.worktree_id == worktree_id
                            && norm_path.as_deref().is_none_or(|p| rec.worktree_path == p) =>
                    {
                        crate::storage::remove_if_present(&self.lease_file(slot))?;
                        map.remove(&key);
                        released = true;
                    }
                    Ok(None)
                        if map.get(&key).is_some_and(|(id, p)| {
                            id == worktree_id && norm_path.as_deref().is_none_or(|np| p == np)
                        }) =>
                    {
                        map.remove(&key);
                    }
                    _ => {}
                }
            }
            Ok(released)
        })
    }

    /// Look up the active slot lease for `worktree_id` without modifying pool state.
    pub(crate) fn lookup(&self, worktree_id: &str, worktree_path: Option<&Path>) -> Option<CargoTargetLease> {
        if verify_dir_no_reparse(&self.root).is_err() { return None; }
        let norm_path = worktree_path.map(Self::normalize_path);
        for slot in 0..CARGO_TARGET_POOL_SLOTS {
            if let Ok(Some(rec)) = self.read_lease(slot)
                && rec.worktree_id == worktree_id
                && norm_path.as_deref().is_none_or(|p| rec.worktree_path == p)
                && Self::lease_is_live(&rec)
            {
                return Some(CargoTargetLease { slot, target_dir: self.slot_dir(slot), worktree_id: rec.worktree_id });
            }
        }
        None
    }

    /// Reclaim any slot whose owning worktree directory is confirmed `NotFound` (or corrupt lease).
    pub(crate) fn reclaim_stale(&self) -> io::Result<usize> {
        verify_dir_no_reparse(&self.root)?;
        if Self::worktree_confirmed_missing(&self.root) { return Ok(0); }
        self.with_pool_lock(|| {
            verify_dir_no_reparse(&self.root)?;
            let mut reclaimed = 0;
            let mut map = Self::mem_leases().lock().unwrap_or_else(|e| e.into_inner());
            for slot in 0..CARGO_TARGET_POOL_SLOTS {
                let path = self.lease_file(slot);
                let stale = match self.read_lease(slot) {
                    Ok(Some(rec)) => Self::worktree_confirmed_missing(&rec.worktree_path),
                    Ok(None) => false,
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => true,
                    Err(_) => false,
                };
                if stale {
                    crate::storage::remove_if_present(&path)?;
                    map.remove(&(self.root.clone(), slot));
                    reclaimed += 1;
                }
            }
            Ok(reclaimed)
        })
    }
}

pub(in crate::worktrees) fn release_cargo_target_slot(
    worktree_root: &Path, worktree_id: &str, worktree_path: Option<&Path>,
) {
    if let Some(pool) = CargoTargetPool::for_worktree_root(worktree_root) {
        let _ = pool.release(worktree_id, worktree_path);
    }
}

pub(in crate::worktrees) fn entry_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

pub(super) const ADMIN_MARKERS: &[&str] = &[
    "modules", "locked", "index.lock", "rebase-merge", "rebase-apply",
    "sequencer", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD",
    "BISECT_LOG", "AUTO_MERGE",
];

pub(super) fn is_admin_marker(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|s| ADMIN_MARKERS.iter().any(|m| s.eq_ignore_ascii_case(m)))
}

pub(in crate::worktrees) fn check_admin_markers(admin: &Path) -> Result<(), WorktreeError> {
    for entry in fs::read_dir(admin)? {
        if is_admin_marker(&entry?.file_name()) {
            return Err(WorktreeError::Conflict(
                "locked worktree, submodule or Git operation in progress".into(),
            ));
        }
    }
    Ok(())
}

type Inventory = BTreeSet<String>;

fn identity_of(file: &fs::File) -> io::Result<crate::tokens::FileIdentity> {
    crate::tokens::file_identity(file, &file.metadata()?)
        .ok_or_else(|| io::Error::other("missing file ID"))
}

// Hash the relative name, type, file ID and bytes. The record discloses
// neither file names nor file contents. A partial walk can only lose entries.
fn fingerprint(
    relative: &Path,
    mut file: &fs::File,
    directory: bool,
) -> Result<String, WorktreeError> {
    use std::io::Read;
    let meta = file.metadata()?;
    let expected_type = if directory { meta.is_dir() } else { meta.is_file() };
    if is_reparse_or_symlink(&meta) || !expected_type {
        return Err(io::Error::other("unsafe inventory entry").into());
    }
    let relative = relative.as_os_str().as_encoded_bytes();
    let mut hash = blake3::Hasher::new();
    hash.update(&(relative.len() as u64).to_le_bytes());
    hash.update(relative);
    hash.update(&[u8::from(directory)]);
    let id = identity_of(file)?;
    if !directory {
        let mut buf = [0; 4096];
        let mut left = meta.len();
        while left > 0 {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            let n = left.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n])?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        let after = file.metadata()?;
        if after.len() != meta.len() || after.modified()? != meta.modified()? {
            return Err(io::Error::other("file changed during inventory").into());
        }
    }
    hash.update(&serde_json::to_vec(&id).map_err(io::Error::other)?);
    Ok(hash.finalize().to_hex().to_string())
}

fn verify_entry(
    contents: Option<&Inventory>,
    relative: &Path,
    file: &fs::File,
    directory: bool,
) -> Result<(), WorktreeError> {
    if let Some(contents) = contents {
        if !contents.contains(&fingerprint(relative, file, directory)?) {
            return Err(WorktreeError::Conflict("quarantine entry changed".into()));
        }
    } else {
        // Handle-pinned FileIdentity check (zero file content reads).
        let meta = file.metadata()?;
        let expected_type = if directory { meta.is_dir() } else { meta.is_file() };
        if is_reparse_or_symlink(&meta) || !expected_type {
            return Err(WorktreeError::ForbiddenPath("unsafe quarantine entry".into()));
        }
        let _id = identity_of(file)?;
    }
    Ok(())
}

#[path = "removal.rs"]
mod removal;
#[cfg(test)]
pub(super) use removal::{SWAP_AT_RENAME, remove_tree};
pub(super) use removal::{
    Directory, GRAVEYARD_DIR, RECORD, Record, drain_graveyard_ticket, execute_quarantine_removal,
    inventory, quarantine, resume_quarantine,
};
pub(super) use super::service::remove_worktree_locked;
pub use super::service::{remove_worktree, remove_worktree_with_options};
