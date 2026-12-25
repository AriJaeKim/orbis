//! Conservative garbage collection. Never force removal or recursively erase orphans.
use super::{git::*, lifecycle::*, validation::*, *};
use crate::{runner::SessionService, slot_refill_publisher as slots, storage};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::Path,
    sync::{Arc, Condvar, Mutex, OnceLock, Weak},
    time::Instant,
};

/// Write a small JSON state/quarantine record atomically without synchronous
/// `FlushFileBuffers` / `MOVEFILE_WRITE_THROUGH` disk barriers so interactive
/// worktree operations stay well below the 15ms latency budget.
pub(in crate::worktrees) fn write_record_fast(path: &Path, bytes: &[u8]) -> io::Result<()> {
    crate::storage::verify_parent_no_reparse(path)?;
    write_record_fast_verified(path, bytes)
}

pub(in crate::worktrees) fn write_record_fast_verified(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    match fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(bytes)?;
            return Ok(());
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing record parent"))?;
    let tmp = parent.join(format!(".orbis-qrec-{}.tmp", crate::storage::nonce()?));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let guard = Cleanup(tmp.clone());
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    file.write_all(bytes)?;
    drop(file);
    fs::rename(&tmp, path)?;
    std::mem::forget(guard);
    Ok(())
}

pub(in crate::worktrees) const QUARANTINE_PREFIX: &str = ".orbis-gc-deleting-";

/// Process-wide set of quarantine directories currently being deleted by a live owner.
fn in_flight() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static SET: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    SET.get_or_init(Default::default)
}

/// RAII registration of one quarantine path. Whoever holds it owns the deletion; a concurrent
/// manual removal or cleanup pass must skip the path instead of racing its file handles.
#[derive(Debug)]
pub(in crate::worktrees) struct QuarantineGuard(PathBuf);
impl QuarantineGuard {
    /// `None` when another owner already registered this path.
    pub(in crate::worktrees) fn acquire(path: &Path) -> Option<Self> {
        let key = match (path.parent().map(fs::canonicalize), path.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        };
        Self::acquire_canonical(&key)
    }

    pub(in crate::worktrees) fn acquire_canonical(key: &Path) -> Option<Self> {
        let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        set.insert(key.to_path_buf())
            .then(|| Self(key.to_path_buf()))
    }
}
impl Drop for QuarantineGuard {
    fn drop(&mut self) {
        in_flight()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub(in crate::worktrees) const GRAVEYARD_WORKERS: usize = 4;
const GRAVEYARD_QUEUE_BOUND: usize = 64;

struct GraveyardJob {
    root: PathBuf,
    record: Record,
    _guard: QuarantineGuard,
}

struct GraveyardState {
    queue: VecDeque<GraveyardJob>,
    in_flight: usize,
}

struct GraveyardPool {
    state: Mutex<GraveyardState>,
    cvar: Condvar,
}

fn graveyard_pool() -> &'static Arc<GraveyardPool> {
    static POOL: OnceLock<Arc<GraveyardPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let pool = Arc::new(GraveyardPool {
            state: Mutex::new(GraveyardState {
                queue: VecDeque::new(),
                in_flight: 0,
            }),
            cvar: Condvar::new(),
        });
        for idx in 0..GRAVEYARD_WORKERS {
            let worker_pool = Arc::clone(&pool);
            let _ = std::thread::Builder::new()
                .name(format!("fw-worktree-graveyard-{idx}"))
                .spawn(move || graveyard_worker(worker_pool));
        }
        pool
    })
}

fn graveyard_worker(pool: Arc<GraveyardPool>) {
    loop {
        let job = {
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.queue.is_empty() {
                state = pool.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.in_flight += 1;
            state.queue.pop_front().expect("non-empty graveyard queue")
        };
        let _ = resume_quarantine(&job.root, &job.record);
        drop(job);
        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight -= 1;
        pool.cvar.notify_all();
    }
}

/// Enqueue a quarantined worktree onto the bounded 4-worker `fw-worktree-graveyard` pool.
/// If the queue is at its hard bound, drains synchronously on the caller thread so work is
/// never dropped and memory remains bounded.
pub(in crate::worktrees) fn enqueue_graveyard(
    root: PathBuf,
    record: Record,
    guard: QuarantineGuard,
) {
    let pool = graveyard_pool();
    let overflow = {
        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.queue.len() < GRAVEYARD_QUEUE_BOUND {
            state.queue.push_back(GraveyardJob {
                root,
                record,
                _guard: guard,
            });
            pool.cvar.notify_one();
            None
        } else {
            Some((root, record, guard))
        }
    };
    if let Some((root, record, _guard)) = overflow {
        let _ = resume_quarantine(&root, &record);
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
    let _ = graveyard_pool();
    GRAVEYARD_WORKERS
}

const DEFAULT_MIN_IDLE_SECS: u64 = 1800;
const DEFAULT_INTERVAL_SECS: u64 = 900;
const BATCH: usize = 64;
const SUMMARY: &str = "worktree_prune.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub dry_run: bool,
    #[serde(default, deserialize_with = "parse_idle")]
    pub min_idle_secs: Option<u64>,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct Summary {
    last_run_ms: i64,
    removed_count: usize,
    skipped_active: usize,
    skipped_dirty: usize,
    skipped_unpushed: usize,
    skipped_unknown: usize,
    dry_run: bool,
    candidates: Vec<String>,
}
#[derive(Debug)]
struct Runtime {
    dir: PathBuf,
    sessions: Weak<SessionService>,
    shared: bool,
}
#[derive(Debug)]
pub(super) struct Cleanup {
    enabled: bool,
    interval: Duration,
    ttl: u64,
    runtime: OnceLock<Runtime>,
    last: Mutex<Option<Summary>>,
    cursor: Mutex<String>,
}
impl Default for Cleanup {
    fn default() -> Self {
        Self::new(&WorktreeConfig::default())
    }
}
impl Cleanup {
    pub(super) fn shared(&self) -> bool {
        self.runtime.get().is_some_and(|rt| rt.shared)
    }
    pub(super) fn new(c: &WorktreeConfig) -> Self {
        Self {
            enabled: c.auto_prune.unwrap_or(true),
            interval: Duration::from_secs(
                c.prune_interval_secs
                    .unwrap_or(DEFAULT_INTERVAL_SECS)
                    .clamp(1, 86400 * 365),
            ),
            ttl: c.min_idle_secs.unwrap_or(DEFAULT_MIN_IDLE_SECS),
            runtime: OnceLock::new(),
            last: Mutex::default(),
            cursor: Mutex::default(),
        }
    }
}
#[path = "cleanup_guard.rs"]
mod guard;
use guard::*;
pub(super) use guard::{local, verify_backlink, verify_registration};

thread_local! {static END: std::cell::Cell<Option<Instant>> = const {std::cell::Cell::new(None)};}
pub(crate) fn running() -> bool {
    END.get().is_some()
}
struct Budget;
impl Drop for Budget {
    fn drop(&mut self) {
        END.set(None)
    }
}
fn cancelled() -> bool {
    crate::runtime::shutdown_requested()
}
pub(super) fn remaining(timeout: Duration) -> Result<Duration, WorktreeError> {
    let Some(end) = END.get() else {
        return Ok(timeout);
    };
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() || cancelled() {
        return Err(conflict());
    }
    Ok(timeout.min(left))
}
const MIN_IDLE_SECS_FLOOR: u64 = 60;
const MAX_IDLE_SECS: u64 = 30 * 86400;
pub(super) fn valid_idle(n: u64) -> Result<u64, WorktreeError> {
    if !(MIN_IDLE_SECS_FLOOR..=MAX_IDLE_SECS).contains(&n) {
        return Err(WorktreeError::InvalidInput(
            "min_idle_secs outside 60..=2592000".into(),
        ));
    }
    Ok(n)
}
fn parse_idle<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    valid_idle(u64::deserialize(d)?)
        .map(Some)
        .map_err(serde::de::Error::custom)
}
impl WorktreeService {
    pub(crate) fn start_cleanup(
        self: &Arc<Self>,
        dir: &Path,
        sessions: &Arc<SessionService>,
        shared: bool,
    ) -> io::Result<()> {
        let c = &self.cleanup;
        c.runtime
            .set(Runtime {
                dir: dir.into(),
                sessions: Arc::downgrade(sessions),
                shared,
            })
            .map_err(|_| io::Error::other("cleanup already started"))?;
        *c.last.lock().unwrap() = storage::read(&dir.join(SUMMARY), 65536)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if !shared {
            let _ = self.recover_graveyard();
        }
        if c.enabled && !shared {
            let weak = Arc::downgrade(self);
            let interval = c.interval;
            std::thread::Builder::new()
                .name("worktree-prune".into())
                .spawn(move || {
                    loop {
                        let wake = Instant::now() + interval;
                        while Instant::now() < wake {
                            if cancelled() || weak.strong_count() == 0 {
                                return;
                            }
                            std::thread::sleep(
                                Duration::from_millis(200)
                                    .min(wake.saturating_duration_since(Instant::now())),
                            );
                        }
                        if cancelled() {
                            break;
                        }
                        let Some(svc) = weak.upgrade() else { break };
                        if let Err(e) = svc.prune(Request {
                            dry_run: false,
                            min_idle_secs: None,
                        }) {
                            eprintln!("worktree cleanup skipped: {e}")
                        }
                    }
                })?;
        }
        Ok(())
    }
    /// Crash-resumable startup sweep: discover interrupted graveyard quarantine records
    /// left by a prior crash and enqueue them onto the bounded `fw-worktree-graveyard` pool.
    pub(crate) fn recover_graveyard(&self) -> Result<usize, WorktreeError> {
        if self.cleanup.shared() {
            return Ok(0);
        }
        let root = validate_removal_root(self.worktree_root())?;
        if let Some(pool) = CargoTargetPool::for_worktree_root(&root) {
            let _ = pool.reclaim_stale();
        }
        let records = self.recovery_records(&root, self.git_timeout())?;
        let mut enqueued = 0usize;
        for (name, (_repo, admin)) in records {
            let hidden = root.join(&name);
            if verify_direct_child(&root, &hidden, &name).is_err() {
                continue;
            }
            let Ok(record) = Record::read(&admin) else {
                continue;
            };
            if !record.is_graveyard() || record.hidden != hidden || record.admin != admin {
                continue;
            }
            let Some(id) = record.original.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if validate_worktree_id(id).is_err()
                || verify_direct_child(&root, &record.original, id).is_err()
                || verify_worktree_absent(&record.original, id).is_err()
            {
                continue;
            }
            if self
                .while_idle(&[&record.original, &hidden], || Ok(()))
                .is_err()
            {
                continue;
            }
            let Some(guard) = QuarantineGuard::acquire(&hidden) else {
                continue;
            };
            release_cargo_target_slot(&root, id, Some(&record.original));
            enqueue_graveyard(root.clone(), record, guard);
            enqueued += 1;
        }
        Ok(enqueued)
    }

    pub(crate) fn last_prune(&self) -> Option<Summary> {
        self.cleanup.last.lock().ok()?.clone()
    }
    pub(crate) fn prune(&self, req: Request) -> Result<Summary, WorktreeError> {
        let c = &self.cleanup;
        let mut cursor = c.cursor.try_lock().map_err(|_| conflict())?;
        let ttl = Duration::from_secs(valid_idle(req.min_idle_secs.unwrap_or(c.ttl))?);
        END.set(Some(Instant::now() + Duration::from_secs(60)));
        let _budget = Budget;
        let root = validate_removal_root(self.worktree_root())?;
        if !req.dry_run
            && let Some(pool) = CargoTargetPool::for_worktree_root(&root)
        {
            let _ = pool.reclaim_stale();
        }
        let mut result = Summary {
            dry_run: req.dry_run,
            ..Default::default()
        };
        let mut ids = Vec::new();
        for (i, e) in fs::read_dir(&root)?.enumerate() {
            remaining(ttl)?;
            if i >= MAX_REMOVE_WALK_ENTRIES {
                return Err(conflict());
            }
            if let Ok(id) = e?.file_name().into_string()
                && (id.starts_with(QUARANTINE_PREFIX) || validate_worktree_id(&id).is_ok())
            {
                ids.push(id)
            }
        }
        // A crash can leave only the registration after the last unlink.
        let records = self.recovery_records(&root, ttl)?;
        ids.extend(records.keys().cloned());
        ids.sort();
        ids.dedup();
        let offset = ids.partition_point(|id| id <= &*cursor);
        ids.rotate_left(offset);

        for id in ids.into_iter().take(BATCH) {
            if remaining(ttl).is_err() {
                break;
            }
            if !req.dry_run {
                cursor.clone_from(&id)
            }
            // The cursor mutex covers both fresh and interrupted deletions.
            if id.starts_with(QUARANTINE_PREFIX) {
                match self.recover(&root, &id, records.get(&id), ttl, req.dry_run) {
                    Ok(true) => {
                        result.candidates.push(id);
                        if !req.dry_run {
                            result.removed_count += 1;
                        }
                    }
                    Ok(false) => {}
                    Err(WorktreeError::Conflict(_)) => result.skipped_active += 1,
                    Err(_) => result.skipped_unknown += 1,
                }
                continue;
            }
            let target = root.join(&id);
            if !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                continue;
            }
            let outcome = self.inspect(&root, &id, ttl, &mut result);
            match outcome {
                Err(WorktreeError::Conflict(_)) => result.skipped_active += 1,
                Err(_) => result.skipped_unknown += 1,
                Ok(()) => {}
            }
        }
        result.last_run_ms = chrono::Utc::now().timestamp_millis();
        if let Some(rt) = c.runtime.get().filter(|rt| !rt.shared) {
            storage::atomic(
                &rt.dir.join(SUMMARY),
                &serde_json::to_vec(&result).map_err(io::Error::other)?,
                None,
            )?;
        }
        *c.last.lock().map_err(|_| conflict())? = Some(result.clone());
        Ok(result)
    }
    fn recovery_records(
        &self,
        root: &Path,
        ttl: Duration,
    ) -> Result<BTreeMap<String, (&Path, PathBuf)>, WorktreeError> {
        let mut records = BTreeMap::new();
        if self.cleanup.shared() {
            return Ok(records);
        }
        let timeout = self.git_timeout();
        for repo in self.project_paths() {
            verify_repo_root(repo, timeout)?;
            let registrations = resolve_repo_common_git_dir(repo, timeout)?.join("worktrees");
            storage::verify_dir_no_reparse(&registrations)?;
            if !entry_present(&registrations)? {
                continue;
            }
            for (i, entry) in fs::read_dir(registrations)?.enumerate() {
                remaining(ttl)?;
                if i >= MAX_REMOVE_WALK_ENTRIES {
                    return Err(conflict());
                }
                let admin = entry?.path();
                if !matches!(fs::symlink_metadata(&admin), Ok(m) if m.is_dir() && !storage::is_reparse_or_symlink(&m))
                    || !matches!(
                        storage::regular_exists_no_follow(&admin.join(RECORD)),
                        Ok(true)
                    )
                {
                    continue;
                }
                let Ok(record) = Record::read(&admin) else {
                    continue;
                };
                let Some(name) = record.hidden.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if record.admin != admin
                    || !name.starts_with(QUARANTINE_PREFIX)
                    || record.hidden != root.join(name)
                {
                    continue;
                }
                if records.len() >= MAX_REMOVE_WALK_ENTRIES
                    || records
                        .insert(name.to_owned(), (repo.as_path(), admin))
                        .is_some()
                {
                    return Err(conflict());
                }
            }
        }
        Ok(records)
    }
    fn recover(
        &self,
        root: &Path,
        name: &str,
        registration: Option<&(&Path, PathBuf)>,
        ttl: Duration,
        dry_run: bool,
    ) -> Result<bool, WorktreeError> {
        if self.cleanup.shared() {
            return Err(conflict());
        }
        let hidden = root.join(name);
        verify_direct_child(root, &hidden, name)?;
        let Some(_guard) = QuarantineGuard::acquire(&hidden) else {
            return Ok(false);
        };
        let (repo, admin) = registration
            .ok_or_else(|| WorktreeError::NotFound("unrecognized quarantine".into()))?;
        let record = Record::read(admin)?;
        if record.hidden != hidden || record.admin != *admin {
            return Err(conflict());
        }
        let original = &record.original;
        let id = original
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(conflict)?;
        validate_worktree_id(id)?;
        verify_direct_child(root, original, id)?;
        with_lifecycle_workspace(repo, original, self.bridge_db.as_deref(), || {
            use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind};
            let _hidden = GLOBAL_COORDINATOR
                .reserve_paths(&[&hidden], ReservationKind::Restore, true)
                .ok_or_else(conflict)?;
            let _lease = GLOBAL_COORDINATOR
                .try_acquire_lease(&hidden)
                .ok_or_else(conflict)?;
            verify_worktree_absent(original, id)?;
            if !idle(admin, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                return Err(conflict());
            }
            if entry_present(&hidden)? {
                let _pin = record.pin_hidden()?;
                if !idle(&hidden, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                    return Err(conflict());
                }
            }
            self.while_idle(&[original, &hidden], || remaining(ttl))?;
            if dry_run {
                record.preflight()?;
            } else {
                let _mutation = diff::DiffCacheMutation::begin(&self.diff_cache);
                release_cargo_target_slot(root, id, Some(original));
                resume_quarantine(root, &record)?;
            }
            Ok(true)
        })
    }
    fn inspect(
        &self,
        root: &Path,
        id: &str,
        ttl: Duration,
        s: &mut Summary,
    ) -> Result<(), WorktreeError> {
        let target = root.join(id);
        verify_direct_child(root, &target, id)?;
        let identity = Directory::capture(&target)?;
        let target_key = key(&target).ok_or_else(conflict)?;
        let mut owner = None;
        for repo in self.project_paths() {
            verify_repo_root(repo, self.git_timeout())?;
            let registry = read_worktree_registry(repo, self.git_timeout())?;
            if registry.stdout_truncated {
                return Err(conflict());
            }
            for (idx, (path, _, _)) in parse_worktree_list_z(&registry.stdout, false)
                .into_iter()
                .enumerate()
            {
                if key(&path).ok_or_else(conflict)? == target_key {
                    if idx == 0 || owner.is_some() {
                        return Err(conflict());
                    }
                    owner = Some(repo);
                }
            }
        }
        let repo = owner
            .or_else(|| self.project_paths().first())
            .ok_or_else(conflict)?;
        with_lifecycle_workspace(repo, &target, self.bridge_db.as_deref(), || {
            let mut metadata = None;
            let mut drivers = BTreeSet::new();
            if validate_worktree_root(root)? != root
                || !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES })
            {
                return Ok(());
            }
            verify_direct_child(root, &fs::canonicalize(&target)?, id)?;
            if owner.is_none() {
                if fs::read_dir(&target)?.next().is_some() {
                    s.skipped_dirty += 1;
                    return Ok(());
                }
            } else {
                let timeout = self.git_timeout();
                let dir = resolve_registered_worktree_git_dir(repo, &target, timeout)?;
                verify_registration(&target, &dir)?;
                if !idle(&dir, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }) {
                    return Err(conflict());
                }
                collect_filter_drivers(removal_command(&dir, &target), &mut drivers, timeout)?;
                let git = |args: &[&str]| removal_probe(&dir, &target, &drivers, timeout, args);
                let head = git(&["rev-parse", "HEAD"])?;
                check_removal_index(&dir, &target, &drivers, timeout)?;
                check_admin_markers(&dir)?;
                if entry_present(&target.join(".gitmodules"))? {
                    return Err(conflict());
                }
                if !git(&[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ])?
                .is_empty()
                    || check_ignored_untracked(&dir, &target, timeout).is_err()
                {
                    s.skipped_dirty += 1;
                    return Ok(());
                }
                let upstream = git(&[
                    "for-each-ref",
                    "--format=%(if)%(HEAD)%(then)%(upstream)%(end)",
                    "refs/heads",
                ])?;
                let pushed = if upstream.trim().starts_with("refs/remotes/") {
                    git(&["rev-parse", "--symbolic-full-name", "@{u}"])?
                        .trim()
                        .starts_with("refs/remotes/")
                        && git(&["rev-list", "--count", "@{u}..HEAD"])?.trim() == "0"
                } else {
                    git(&["branch", "-r", "--contains", "HEAD", "--format=%(refname)"])?
                        .lines()
                        .any(|r| r.starts_with("refs/remotes/"))
                };
                if !pushed {
                    s.skipped_unpushed += 1;
                    return Ok(());
                }
                if git(&["rev-parse", "HEAD"])? != head {
                    return Err(conflict());
                }
                let inv = inventory(&target)?;
                metadata = Some((dir, inv));
            }
            if !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES })
                || metadata
                    .as_ref()
                    .is_some_and(|(d, _)| !idle(d, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }))
            {
                return Err(conflict());
            }
            if s.dry_run {
                self.while_idle(&[&target], || remaining(ttl))?;
            } else {
                let _mutation = diff::DiffCacheMutation::begin(&self.diff_cache);
                let pending = self.while_idle(&[&target], || {
                    remaining(ttl)?;
                    if let Some((admin, _)) = &metadata {
                        verify_registration(&target, admin)?;
                    }
                    quarantine(root, &target, id, metadata, &identity)
                })?;
                // Keep the quarantine guard and workspace leases through unregister,
                // but let unrelated sessions use the store during the file walk.
                if let Some((record, _guard)) = pending {
                    release_cargo_target_slot(root, id, Some(&target));
                    resume_quarantine(root, &record)?;
                }
                s.removed_count += 1;
            }
            s.candidates.push(id.into());
            Ok(())
        })
    }
    fn while_idle<T>(
        &self,
        targets: &[&Path],
        action: impl FnOnce() -> Result<T, WorktreeError>,
    ) -> Result<T, WorktreeError> {
        let runtime = self.cleanup.runtime.get();
        let sessions = runtime
            .map(|r| r.sessions.upgrade().ok_or_else(conflict))
            .transpose()?;
        let store = sessions.as_ref().map(|s| s.thread_store());
        let guard = store
            .as_ref()
            .map(|s| s.try_lock().map_err(|_| conflict()))
            .transpose()?;
        if let Some(store) = guard.as_ref()
            && !store
                .all_delegates(
                    || remaining(Duration::from_secs(1)).is_ok(),
                    |d| {
                        let pending_handover = d.state == crate::threads::DelegateState::Continued
                            && (store.delivery_pending(&d.id).unwrap_or(true)
                                || d.checkpoint
                                    .as_ref()
                                    .and_then(|c| c.relaunched_as.as_deref())
                                    .is_some_and(|next| store.get_delegate(next).is_err()));
                        (d.state.is_terminal() && !pending_handover)
                            || !d
                                .worktree
                                .as_deref()
                                .is_some_and(|w| targets.iter().any(|target| overlaps(target, w)))
                    },
                )
                .map_err(|_| conflict())?
        {
            return Err(conflict());
        }
        if self.cleanup.shared() {
            return Err(conflict());
        }
        if sessions
            .as_ref()
            .is_some_and(|s| s.has_live_or_unknown_delegates())
        {
            return Err(conflict());
        }
        for &target in targets {
            if let Some(db) = &self.bridge_db {
                crate::t3_integration::check_idle(db, target, "", &["worktree"])
                    .map_err(|_| conflict())?;
            }
            if runtime.is_some_and(|r| claimed(&r.dir, target)) {
                return Err(conflict());
            }
        }
        action()
    }
}
#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
