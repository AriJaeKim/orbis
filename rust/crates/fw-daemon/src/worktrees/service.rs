//! Allowlisted worktree operations and Git preflight verification.

#[cfg(test)]
use super::BEFORE_DIFF_METADATA_HOOK;
use super::diff::{
    CachedDiff, DiffCache, DiffCacheMutation, DiffMetadata, parse_review_metadata,
    run_worktree_diff_commands,
};
use super::git::{
    git_command_with_dirs, git_timed_out, parse_worktree_list_z, read_worktree_registry,
    registered_worktree_head, resolve_repo_git_dir, run_git_bounded_with_timeout, verify_repo_root,
};
use super::lifecycle::{
    create_worktree_with_timeout, registered_worktree_metadata,
    resolve_registered_worktree_git_dir,
};
use super::redaction::redact_output_bytes;
use super::validation::{
    validate_git_ref, validate_repo_path, validate_worktree_id, validate_worktree_root,
    verify_direct_child,
};
use super::{
    DEFAULT_DIFF_MAX_BYTES, DEFAULT_GIT_TIMEOUT, DIFF_CACHE_TTL, GIT_PREFLIGHT_CHECK_ID,
    GIT_PREFLIGHT_CHECK_SCOPE, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES, REDACTION_READ_MARGIN_BYTES,
    ReviewDiff, VERIFY_MAX_BYTES, VERIFY_TIMEOUT_MS, VerifyBackend, VerifyReceipt, WorktreeConfig,
    WorktreeDiff, WorktreeError, WorktreeInfo, WorktreeListEntry, WorktreeRemoval,
};
use crate::{storage::is_reparse_or_symlink, subprocess_runner::truncate_utf8_str};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Stateful service backing the loopback `/v1/worktrees` HTTP endpoints.
///
/// Enforces an explicit, validated `worktree_root` and an allowlist of Git repositories.
#[derive(Debug, Clone)]
pub struct WorktreeService {
    pub(super) cleanup: Arc<super::cleanup::Cleanup>,
    worktree_root: PathBuf,
    default_repo: Option<PathBuf>,
    allowed_repos: Vec<PathBuf>,
    repo_ids: HashMap<PathBuf, String>,
    default_diff_max_bytes: usize,
    git_timeout: Duration,
    pub(super) diff_cache: Arc<Mutex<DiffCache>>,
    pub(crate) bridge_db: Option<PathBuf>,
    pub(crate) reviews: Option<std::sync::Arc<crate::reviews::ReviewReceipts>>,
}

impl WorktreeService {
    pub(crate) fn project_paths(&self) -> &[PathBuf] {
        &self.allowed_repos
    }

    /// Construct an opt-in [`WorktreeService`] bound to one `worktree_root` and one
    /// allowlisted repository `default_repo`.
    pub fn new(
        worktree_root: impl Into<PathBuf>,
        default_repo: impl Into<PathBuf>,
    ) -> Result<Self, WorktreeError> {
        let repo = default_repo.into();
        Self::with_allowed_repos(worktree_root, vec![repo.clone()], Some(repo))
    }

    /// Construct an opt-in [`WorktreeService`] with an explicit allowlist of Git repos.
    pub fn with_allowed_repos(
        worktree_root: impl Into<PathBuf>,
        allowed_repos: Vec<PathBuf>,
        default_repo: Option<PathBuf>,
    ) -> Result<Self, WorktreeError> {
        let canonical_root = validate_worktree_root(&worktree_root.into())?;
        if allowed_repos.is_empty() {
            return Err(WorktreeError::InvalidInput(
                "at least one allowed repository must be configured".into(),
            ));
        }
        let mut canonical_allowed = Vec::with_capacity(allowed_repos.len());
        for repo in allowed_repos {
            let canon = validate_repo_path(&repo, &canonical_root)?;
            verify_repo_root(&canon, DEFAULT_GIT_TIMEOUT)?;
            if !canonical_allowed.contains(&canon) {
                canonical_allowed.push(canon);
            }
        }
        let mut repo_ids = HashMap::with_capacity(canonical_allowed.len());
        for repo in &canonical_allowed {
            let mut random = [0; 32];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("repository ID generation failed"))?;
            repo_ids.insert(repo.clone(), hex::encode(random));
        }
        let canonical_default = match default_repo {
            Some(repo) => {
                let canon = validate_repo_path(&repo, &canonical_root)?;
                if !canonical_allowed.contains(&canon) {
                    return Err(WorktreeError::ForbiddenPath(
                        "default_repo must be included in allowed_repos".into(),
                    ));
                }
                Some(canon)
            }
            None => (canonical_allowed.len() == 1).then(|| canonical_allowed[0].clone()),
        };
        Ok(Self {
            worktree_root: canonical_root,
            default_repo: canonical_default,
            allowed_repos: canonical_allowed,
            repo_ids,
            default_diff_max_bytes: DEFAULT_DIFF_MAX_BYTES,
            git_timeout: DEFAULT_GIT_TIMEOUT,
            diff_cache: Arc::default(),
            cleanup: Default::default(),
            bridge_db: None,
            reviews: None,
        })
    }

    /// Build a [`WorktreeService`] from [`WorktreeConfig`], returning `Ok(None)` when
    /// `worktree_root` is not configured (disabled by default).
    pub fn from_config(config: &WorktreeConfig) -> Result<Option<Self>, WorktreeError> {
        let Some(root) = &config.worktree_root else {
            return Ok(None);
        };
        let mut repos = config.allowed_repos.clone();
        if repos.is_empty()
            && let Some(default_repo) = &config.default_repo
        {
            repos.push(default_repo.clone());
        }
        let mut svc = Self::with_allowed_repos(root.clone(), repos, config.default_repo.clone())?;
        if let Some(cap) = config.default_diff_max_bytes {
            if cap == 0 || cap > MAX_DIFF_MAX_BYTES {
                return Err(WorktreeError::InvalidInput(format!(
                    "default_diff_max_bytes must be in 1..={MAX_DIFF_MAX_BYTES}"
                )));
            }
            svc.default_diff_max_bytes = cap;
        }
        if let Some(timeout) = config.git_timeout {
            svc = svc.with_git_timeout(timeout)?;
        }
        svc.cleanup = Arc::new(super::cleanup::Cleanup::new(config));
        if config.reviews_enabled {
            svc.reviews = Some(Default::default());
        }
        Ok(Some(svc))
    }

    /// Override the per-command Git subprocess timeout (must be non-zero).
    pub fn with_git_timeout(mut self, timeout: Duration) -> Result<Self, WorktreeError> {
        if timeout.is_zero() {
            return Err(WorktreeError::InvalidInput(
                "git_timeout must be greater than zero".into(),
            ));
        }
        self.git_timeout = timeout;
        Ok(self)
    }

    pub fn worktree_root(&self) -> &Path {
        &self.worktree_root
    }

    pub fn default_diff_max_bytes(&self) -> usize {
        self.default_diff_max_bytes
    }

    pub fn git_timeout(&self) -> Duration {
        self.git_timeout
    }

    /// List only registered direct children of the managed root from allowlisted repositories.
    pub fn list(&self) -> Result<Vec<WorktreeListEntry>, WorktreeError> {
        let root = validate_worktree_root(&self.worktree_root)?;
        let started = Instant::now();
        let mut entries = std::collections::BTreeMap::new();
        for repo in &self.allowed_repos {
            let remaining = self
                .git_timeout
                .checked_sub(started.elapsed())
                .filter(|duration| !duration.is_zero())
                .ok_or_else(|| git_timed_out(self.git_timeout))?;
            let registry = read_worktree_registry(repo, remaining)?;
            if registry.stdout_truncated {
                return Err(WorktreeError::LimitExceeded(
                    "worktree registry exceeds its byte limit".into(),
                ));
            }
            for (path, head_sha, branch) in parse_worktree_list_z(&registry.stdout, false) {
                let Some(id) = path.file_name().and_then(OsStr::to_str) else {
                    continue;
                };
                if repo == &path || validate_worktree_id(id).is_err() {
                    continue;
                }
                let Ok(target) = self.resolve_target(id) else {
                    continue;
                };
                if target.parent() == Some(root.as_path())
                    && fs::canonicalize(&path).is_ok_and(|registered| registered == target)
                {
                    entries.insert(
                        id.to_owned(),
                        WorktreeListEntry {
                            id: id.to_owned(),
                            branch,
                            head_sha,
                        },
                    );
                }
            }
        }
        Ok(entries.into_values().collect())
    }

    /// Resolve the same allowlisted root for project matching and provisioning.
    pub(crate) fn resolve_repository(
        &self,
        repo_path: Option<&Path>,
    ) -> Result<(PathBuf, PathBuf), WorktreeError> {
        let canonical_root = validate_worktree_root(&self.worktree_root)?;
        let resolved_repo = match repo_path {
            Some(requested) => {
                let canon = validate_repo_path(requested, &canonical_root)?;
                if !self.allowed_repos.contains(&canon) {
                    return Err(WorktreeError::ForbiddenPath(
                        "requested repo_path is not in allowed_repos".into(),
                    ));
                }
                canon
            }
            None => self.default_repo.clone().ok_or_else(|| {
                WorktreeError::InvalidInput(
                    "repo_path is required when no default_repo is configured".into(),
                )
            })?,
        };
        Ok((canonical_root, resolved_repo))
    }

    /// Create a new worktree under `self.worktree_root` for an allowlisted repository.
    pub fn create(
        &self, worktree_id: &str, branch_name: &str, base_ref: Option<&str>, repo_path: Option<&Path>,
    ) -> Result<WorktreeInfo, WorktreeError> {
        self.create_with_options(worktree_id, branch_name, Some(base_ref.unwrap_or("HEAD")), repo_path, true)
    }

    pub(super) fn checkout_branch(
        &self, worktree_id: &str, branch_name: &str, base_ref: Option<&str>, repo_path: Option<&Path>,
    ) -> Result<WorktreeInfo, WorktreeError> {
        self.create_with_options(worktree_id, branch_name, base_ref, repo_path, false)
    }

    fn create_with_options(
        &self, worktree_id: &str, branch_name: &str, base_ref: Option<&str>, repo_path: Option<&Path>,
        acquire_cargo_target_slot: bool,
    ) -> Result<WorktreeInfo, WorktreeError> {
        let (canonical_root, resolved_repo) = self.resolve_repository(repo_path)?;
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        create_worktree_with_timeout(
            &resolved_repo, &canonical_root, worktree_id, branch_name, base_ref,
            self.bridge_db.as_deref(), self.git_timeout, acquire_cargo_target_slot,
        )
    }

    /// Quarantine the selected checkout, unregister its verified Git admin metadata,
    /// and drain the quarantined checkout asynchronously via the graveyard pool.
    pub fn remove(&self, worktree_id: &str, force: bool) -> Result<WorktreeRemoval, WorktreeError> {
        #[cfg(test)]
        let force_registry_probe = super::LIST_BYTES_OVERRIDE.with(std::cell::Cell::get).is_some();
        #[cfg(not(test))]
        let force_registry_probe = false;

        if !force_registry_probe {
            return self.remove_fast(worktree_id, force);
        }

        if self.cleanup.shared() {
            return Err(WorktreeError::Conflict(
                "only the primary daemon can remove worktrees".into(),
            ));
        }
        validate_worktree_id(worktree_id)?;
        let canonical_root = validate_worktree_root(&self.worktree_root)?;
        let candidate = canonical_root.join(worktree_id);
        verify_direct_child(&canonical_root, &candidate, worktree_id)?;

        let meta = match fs::symlink_metadata(&candidate) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(WorktreeError::NotFound(format!(
                    "worktree '{worktree_id}' does not exist"
                )));
            }
            Err(err) => return Err(WorktreeError::Io(err)),
        };
        if is_reparse_or_symlink(&meta) {
            return Err(WorktreeError::ForbiddenPath(
                "worktree target is a symlink or reparse point".into(),
            ));
        }
        if !meta.is_dir() {
            return Err(WorktreeError::InvalidInput(
                "worktree target is not a directory".into(),
            ));
        }
        let canonical_target = fs::canonicalize(&candidate)?;
        verify_direct_child(&canonical_root, &canonical_target, worktree_id)?;

        let (owner_repo, _) = self.find_owning_repo(&canonical_target, || Ok(self.git_timeout))?;
        let _mutation = DiffCacheMutation::begin(&self.diff_cache);
        remove_worktree_with_options_and_timeout(
            &owner_repo,
            &canonical_root,
            worktree_id,
            force,
            self.bridge_db.as_deref(),
            self.git_timeout,
        )
    }

    fn find_owning_repo(
        &self,
        canonical_target: &Path,
        remaining: impl Fn() -> Result<Duration, WorktreeError>,
    ) -> Result<(PathBuf, String), WorktreeError> {
        // A truncated listing elsewhere must not turn into "not registered": report the
        // limit unless another allowed repository confirms ownership.
        let mut limit_error = None;
        for repo in &self.allowed_repos {
            match registered_worktree_head(repo, canonical_target, remaining()?) {
                Ok(Some(head)) => return Ok((repo.clone(), head)),
                Ok(None) => {}
                Err(err @ WorktreeError::LimitExceeded(_)) => {
                    limit_error.get_or_insert(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(limit_error.unwrap_or_else(|| {
            WorktreeError::NotFound("worktree is not registered in any allowed repository".into())
        }))
    }
}

impl VerifyBackend for WorktreeService {
    fn verify(
        &self,
        worktree_id: &str,
        head_sha: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<VerifyReceipt, WorktreeError> {
        WorktreeService::verify(self, worktree_id, head_sha, max_bytes, timeout)
    }
}

/// Remove a clean linked checkout under the managed root.
pub fn remove_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options(repo_path, worktree_root, worktree_id, false)
}

/// Allow dirty files only on explicit request, after containment verification.
pub fn remove_worktree_with_options(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options_and_timeout(
        repo_path,
        worktree_root,
        worktree_id,
        force,
        None,
        DEFAULT_GIT_TIMEOUT,
    )
}

pub(in crate::worktrees) fn remove_worktree_with_options_and_timeout(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
    bridge_db: Option<&Path>,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    let canonical_root = crate::worktrees::validation::validate_removal_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;
    crate::worktrees::lifecycle::with_lifecycle_workspace(
        &canonical_repo,
        &candidate,
        bridge_db,
        || {
            remove_worktree_locked(
                &canonical_repo,
                &canonical_root,
                &candidate,
                worktree_id,
                force,
                timeout,
            )
        },
    )
}

pub(in crate::worktrees) fn remove_worktree_locked(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    force: bool,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    inspection::remove_worktree_locked_with_admin(
        canonical_repo,
        canonical_root,
        candidate,
        worktree_id,
        force,
        timeout,
        None,
    )
}

/// Fast single-pass reparse/symlink check.
/// On Windows uses `FindFirstFileExW(FindExInfoBasic, LARGE_FETCH)` for zero per-file syscalls.
/// When `sync_budget` is `Some(limit)`, returns `Ok(false)` once `limit` clean entries have been
/// verified so huge forced teardowns stay O(1) synchronously while `remove_tree` unlinks any
/// deeper nested symlinks/junctions safely without following their targets.
pub(in crate::worktrees) fn verify_tree_no_reparse_fast(
    root: &Path,
    max_entries: usize,
    max_depth: usize,
    force: bool,
    sync_budget: Option<usize>,
) -> Result<bool, WorktreeError> {
    let root_meta = fs::symlink_metadata(root)?;
    if is_reparse_or_symlink(&root_meta) {
        return Err(WorktreeError::ForbiddenPath(
            "worktree root entry is a symlink or reparse point".into(),
        ));
    }
    if !root_meta.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "worktree target is not a directory".into(),
        ));
    }
    #[cfg(windows)]
    {
        crate::volume::verify_tree_no_reparse_win32(
            root, max_entries, max_depth, !force, sync_budget,
        )
        .map_err(|err| match err {
            crate::volume::ReparseScanFailure::Forbidden(msg) => WorktreeError::ForbiddenPath(msg),
            crate::volume::ReparseScanFailure::NestedGit => {
                WorktreeError::Conflict("nested Git metadata".into())
            }
            crate::volume::ReparseScanFailure::Io(e) => WorktreeError::Io(e),
        })
    }
    #[cfg(not(windows))]
    {
        let mut stack = vec![(root.to_path_buf(), 0usize)];
        let mut seen = 0usize;
        while let Some((dir, depth)) = stack.pop() {
            #[cfg(unix)]
            {
                let parent = dir
                    .parent()
                    .ok_or_else(|| io::Error::other("missing directory parent"))?;
                crate::unix_dir::same_mount(
                    &crate::unix_dir::probe(parent)?,
                    &crate::unix_dir::probe(&dir)?,
                )?;
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                seen += 1;
                if seen > max_entries {
                    return Err(WorktreeError::ForbiddenPath(format!(
                        "worktree exceeds maximum safe entry count ({max_entries})"
                    )));
                }
                if sync_budget.is_some_and(|limit| seen > limit) {
                    return Ok(false);
                }
                let ft = entry.file_type()?;
                if ft.is_symlink() {
                    return Err(WorktreeError::ForbiddenPath(
                        "worktree contains a symlink or reparse point".into(),
                    ));
                }
                if !force && depth > 0 && entry.file_name().eq_ignore_ascii_case(".git") {
                    return Err(WorktreeError::Conflict("nested Git metadata".into()));
                }
                if ft.is_dir() {
                    if depth >= max_depth {
                        return Err(WorktreeError::ForbiddenPath(format!(
                            "worktree exceeds maximum safe directory depth ({max_depth})"
                        )));
                    }
                    stack.push((entry.path(), depth + 1));
                }
            }
        }
        Ok(true)
    }
}

#[cfg(unix)]
pub(in crate::worktrees) enum UnixEntryKind {
    Dir,
    File,
    Symlink,
}

#[cfg(unix)]
pub(in crate::worktrees) fn graveyard_unix_entries<E: From<io::Error>>(
    dir: &fs::File,
    mut charge: impl FnMut() -> Result<(), E>,
) -> Result<Vec<(std::ffi::OsString, UnixEntryKind)>, E> {
    use std::ffi::CStr;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    struct DirStream(*mut libc::DIR);
    impl Drop for DirStream {
        fn drop(&mut self) {
            // SAFETY: exclusively owns a live `fdopendir` stream.
            unsafe { libc::closedir(self.0); }
        }
    }
    let copy = dir.try_clone()?;
    // SAFETY: transfers ownership of duplicated fd to `fdopendir` on success.
    let raw = unsafe { libc::fdopendir(copy.as_raw_fd()) };
    if raw.is_null() { return Err(io::Error::last_os_error().into()); }
    std::mem::forget(copy);
    let stream = DirStream(raw);
    let mut children = Vec::new();
    loop {
        // SAFETY: exclusive stream; `d_name` is used only until next `readdir`.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() { return Ok(children); }
        // SAFETY: `entry` is non-null and `d_name` is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if matches!(name.to_bytes(), b"." | b"..") { continue; }
        charge()?;
        let mut stat = std::mem::MaybeUninit::uninit();
        // SAFETY: `dir` and `name` are live for the synchronous `fstatat` call.
        if unsafe {
            libc::fstatat(dir.as_raw_fd(), name.as_ptr(), stat.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW)
        } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: `fstatat` succeeded.
        let kind = match unsafe { stat.assume_init() }.st_mode & libc::S_IFMT {
            libc::S_IFDIR => UnixEntryKind::Dir,
            libc::S_IFREG => UnixEntryKind::File,
            libc::S_IFLNK => UnixEntryKind::Symlink,
            _ => return Err(io::Error::other("unsafe quarantine entry").into()),
        };
        children.push((OsStr::from_bytes(name.to_bytes()).to_owned(), kind));
    }
}

#[cfg(unix)]
pub(in crate::worktrees) fn unlink_unix_symlink(dir: &fs::File, name: &OsStr) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let bytes = name.as_bytes();
    if bytes.contains(&b'/') || matches!(bytes, b"." | b"..") {
        return Err(io::Error::other("invalid child"));
    }
    let cname = CString::new(bytes).map_err(io::Error::other)?;
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: `dir` owns a live fd and `cname` is NUL-terminated for the synchronous call.
    if unsafe {
        libc::fstatat(dir.as_raw_fd(), cname.as_ptr(), stat.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW)
    } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatat` succeeded and initialized `stat`.
    if unsafe { stat.assume_init() }.st_mode & libc::S_IFMT != libc::S_IFLNK {
        return Err(io::Error::other("symlink entry changed"));
    }
    // SAFETY: `dir` and `cname` are live; flags=0 unlinks only non-directory entries without following.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(in crate::worktrees) const GRAVEYARD_WORKERS: usize = 4;
const GRAVEYARD_QUEUE_BOUND: usize = 64;

struct GraveyardJob {
    root: PathBuf,
    record: crate::worktrees::lifecycle::Record,
    ticket: Option<PathBuf>,
    admin_removed: bool,
    _guard: crate::worktrees::cleanup::QuarantineGuard,
}

struct GraveyardState {
    queue: std::collections::VecDeque<GraveyardJob>,
    in_flight: usize,
    workers: usize,
}

struct GraveyardPool {
    state: Mutex<GraveyardState>,
    cvar: std::sync::Condvar,
}

struct InFlightGuard<'a>(&'a GraveyardPool);
impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight = state.in_flight.saturating_sub(1);
        self.0.cvar.notify_all();
    }
}

struct WorkerGuard<'a>(&'a GraveyardPool);
impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.workers = state.workers.saturating_sub(1);
        self.0.cvar.notify_all();
    }
}

fn graveyard_pool() -> &'static std::sync::Arc<GraveyardPool> {
    static POOL: std::sync::OnceLock<std::sync::Arc<GraveyardPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let pool = std::sync::Arc::new(GraveyardPool {
            state: Mutex::new(GraveyardState {
                queue: std::collections::VecDeque::new(),
                in_flight: 0,
                workers: 0,
            }),
            cvar: std::sync::Condvar::new(),
        });
        {
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            for idx in 0..GRAVEYARD_WORKERS {
                let worker_pool = std::sync::Arc::clone(&pool);
                match std::thread::Builder::new()
                    .name(format!("fw-worktree-graveyard-{idx}"))
                    .spawn(move || graveyard_worker(worker_pool))
                {
                    Ok(_) => state.workers += 1,
                    Err(err) => eprintln!("fw-worktree-graveyard-{idx} spawn failed: {err}"),
                }
            }
        }
        pool
    })
}

fn run_graveyard_job(job: GraveyardJob) {
    let res = match &job.ticket {
        Some(ticket) => crate::worktrees::lifecycle::drain_graveyard_ticket(
            &job.root,
            &job.record,
            ticket,
            job.admin_removed,
        ),
        None => crate::worktrees::lifecycle::resume_quarantine(&job.root, &job.record),
    };
    if let Err(err) = res {
        eprintln!(
            "fw-worktree-graveyard failed for {}: {err}",
            job.record.hidden.display()
        );
    }
    drop(job);
}

fn graveyard_worker(pool: std::sync::Arc<GraveyardPool>) {
    let _worker = WorkerGuard(&pool);
    loop {
        let job = {
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.queue.is_empty() {
                state = pool.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.in_flight += 1;
            state.queue.pop_front().expect("non-empty graveyard queue")
        };
        let _in_flight = InFlightGuard(&pool);
        let hidden = job.record.hidden.clone();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_graveyard_job(job))).is_err()
        {
            eprintln!("fw-worktree-graveyard panicked for {}", hidden.display());
        }
    }
}

/// Enqueue a quarantined worktree onto the bounded 4-worker `fw-worktree-graveyard` pool.
/// Falls back synchronously if no workers spawned or the queue is at its hard bound.
pub(in crate::worktrees) fn enqueue_graveyard_ticket(
    root: PathBuf,
    record: crate::worktrees::lifecycle::Record,
    ticket: Option<PathBuf>,
    admin_removed: bool,
    guard: crate::worktrees::cleanup::QuarantineGuard,
) {
    let pool = graveyard_pool();
    let job = GraveyardJob {
        root,
        record,
        ticket,
        admin_removed,
        _guard: guard,
    };
    let fallback = {
        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.workers > 0 && state.queue.len() < GRAVEYARD_QUEUE_BOUND {
            state.queue.push_back(job);
            pool.cvar.notify_one();
            None
        } else {
            Some(job)
        }
    };
    if let Some(job) = fallback {
        run_graveyard_job(job);
    }
}

#[cfg(test)]
pub(in crate::worktrees) fn wait_for_graveyard_idle(timeout: Duration) -> bool {
    let pool = graveyard_pool();
    let deadline = Instant::now() + timeout;
    let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
    while !state.queue.is_empty() || state.in_flight > 0 {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if left.is_zero() {
            return false;
        }
        let (next, res) = pool
            .cvar
            .wait_timeout(state, left)
            .unwrap_or_else(|e| e.into_inner());
        state = next;
        if res.timed_out() && (!state.queue.is_empty() || state.in_flight > 0) {
            return false;
        }
    }
    true
}

#[cfg(test)]
pub(in crate::worktrees) fn graveyard_worker_count() -> usize {
    let pool = graveyard_pool();
    pool.state.lock().unwrap_or_else(|e| e.into_inner()).workers
}

#[path = "inspection.rs"]
mod inspection;
