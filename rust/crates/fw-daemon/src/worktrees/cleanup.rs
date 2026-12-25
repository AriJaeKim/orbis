//! Conservative garbage collection. Never force removal or recursively erase orphans.
use super::{git::*, lifecycle::*, validation::*, *};
use crate::{runner::SessionService, slot_refill_publisher as slots, storage};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Instant,
};

pub(in crate::worktrees) const QUARANTINE_PREFIX: &str = ".orbis-gc-deleting-";

pub(in crate::worktrees) fn quarantine_name() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("randomness unavailable"))?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!(
        "{QUARANTINE_PREFIX}{}-{}-{}-{}-{}",
        &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]
    ))
}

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

pub(in crate::worktrees) use super::service::enqueue_graveyard_ticket;
#[cfg(test)]
pub(in crate::worktrees) use super::service::{
    GRAVEYARD_WORKERS, graveyard_worker_count, wait_for_graveyard_idle,
};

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
        if !shared
            && let Err(err) = self.recover_graveyard()
        {
            eprintln!("worktree graveyard recovery skipped: {err}");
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
    /// Crash-resumable startup sweep: discover interrupted graveyard tickets and pinned
    /// quarantine records left by a prior crash and enqueue them onto `fw-worktree-graveyard`.
    pub(crate) fn recover_graveyard(&self) -> Result<usize, WorktreeError> {
        if self.cleanup.shared() {
            return Ok(0);
        }
        let root = validate_removal_root(self.worktree_root())?;
        if let Some(pool) = CargoTargetPool::for_worktree_root(&root) {
            let _ = pool.reclaim_stale();
        }
        let mut enqueued = self.recover_graveyard_tickets(&root)?;
        let records = self.recovery_records(&root, self.git_timeout())?;
        for (name, (_repo, admin)) in records {
            let hidden = root.join(&name);
            if verify_direct_child(&root, &hidden, &name).is_err() { continue; }
            let Ok(record) = Record::read(&admin) else { continue; };
            if !record.is_graveyard() || record.hidden != hidden || record.admin != admin {
                continue;
            }
            let Some(id) = record.original.file_name().and_then(|n| n.to_str()) else { continue; };
            if validate_worktree_id(id).is_err()
                || verify_direct_child(&root, &record.original, id).is_err()
                || verify_worktree_absent(&record.original, id).is_err()
                || self.while_idle(&[&record.original, &hidden], || Ok(())).is_err()
            {
                continue;
            }
            let Some(guard) = QuarantineGuard::acquire(&hidden) else { continue; };
            release_cargo_target_slot(&root, id, Some(&record.original));
            enqueue_graveyard_ticket(root.clone(), record, None, false, guard);
            enqueued += 1;
        }
        Ok(enqueued)
    }

    fn recover_graveyard_tickets(&self, root: &Path) -> Result<usize, WorktreeError> {
        let mut enqueued = 0usize;
        for (_name, (_repo, ticket)) in self.graveyard_tickets(root, self.git_timeout())? {
            let Ok(record) = Record::read_file(&ticket) else { continue; };
            let Some(id) = record.original.file_name().and_then(|n| n.to_str()) else { continue; };
            let Some(guard) = QuarantineGuard::acquire(&record.hidden) else { continue; };
            let hidden_present = entry_present(&record.hidden)?;
            let Ok(admin_same) = record.admin_matches_identity() else { continue; };
            if !hidden_present {
                if !admin_same || entry_present(&record.original)? {
                    let _ = storage::remove_if_present(&ticket);
                    continue;
                }
                if self.while_idle(&[&record.original, &record.hidden], || Ok(())).is_err() {
                    continue;
                }
            } else {
                if record.pin_hidden().is_err() { continue; }
                if admin_same
                    && (verify_worktree_absent(&record.original, id).is_err()
                        || self.while_idle(&[&record.original, &record.hidden], || Ok(())).is_err())
                {
                    continue;
                }
                if !admin_same && self.while_idle(&[&record.hidden], || Ok(())).is_err() {
                    continue;
                }
            }
            if admin_same {
                release_cargo_target_slot(root, id, Some(&record.original));
            }
            enqueue_graveyard_ticket(root.to_path_buf(), record, Some(ticket), !admin_same, guard);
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
        // A crash or transient background failure can leave a record or graveyard ticket.
        let records = self.recovery_records(&root, ttl)?;
        let tickets = self.graveyard_tickets(&root, ttl)?;
        ids.extend(records.keys().cloned());
        ids.extend(tickets.keys().cloned());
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
                let outcome = if let Some((repo, ticket)) = tickets.get(&id) {
                    self.recover_ticket(&root, &id, repo, ticket, ttl, req.dry_run)
                } else {
                    self.recover(&root, &id, records.get(&id), ttl, req.dry_run)
                };
                match outcome {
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
    fn graveyard_tickets(
        &self, root: &Path, ttl: Duration,
    ) -> Result<BTreeMap<String, (&Path, PathBuf)>, WorktreeError> {
        let mut tickets = BTreeMap::new();
        if self.cleanup.shared() { return Ok(tickets); }
        let timeout = self.git_timeout();
        for repo in self.project_paths() {
            verify_repo_root(repo, timeout)?;
            let common = resolve_repo_common_git_dir_fast(repo, timeout)?;
            let graveyard = common.join(GRAVEYARD_DIR);
            storage::verify_dir_no_reparse(&graveyard)?;
            if !entry_present(&graveyard)? { continue; }
            let registrations = common.join("worktrees");
            for (i, entry) in fs::read_dir(&graveyard)?.enumerate() {
                remaining(ttl)?;
                if i >= MAX_REMOVE_WALK_ENTRIES { return Err(conflict()); }
                let ticket = entry?.path();
                if ticket.extension().and_then(|e| e.to_str()) != Some("json")
                    || !matches!(storage::regular_exists_no_follow(&ticket), Ok(true))
                { continue; }
                let Ok(record) = Record::read_file(&ticket) else { continue; };
                let Some(name) = record.hidden.file_name().and_then(|n| n.to_str()) else { continue; };
                let Some(id) = record.original.file_name().and_then(|n| n.to_str()) else { continue; };
                if !name.starts_with(QUARANTINE_PREFIX)
                    || record.hidden != root.join(name)
                    || validate_worktree_id(id).is_err()
                    || verify_direct_child(root, &record.original, id).is_err()
                    || record.admin.parent() != Some(registrations.as_path())
                { continue; }
                if tickets.len() >= MAX_REMOVE_WALK_ENTRIES
                    || tickets.insert(name.to_owned(), (repo.as_path(), ticket)).is_some()
                { return Err(conflict()); }
            }
        }
        Ok(tickets)
    }
    fn recover_ticket(
        &self, root: &Path, name: &str, repo: &Path, ticket: &Path, ttl: Duration, dry_run: bool,
    ) -> Result<bool, WorktreeError> {
        use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind};
        if self.cleanup.shared() { return Err(conflict()); }
        let hidden = root.join(name);
        verify_direct_child(root, &hidden, name)?;
        let Some(_guard) = QuarantineGuard::acquire(&hidden) else { return Ok(false); };
        let record = Record::read_file(ticket)?;
        let id = record.original.file_name().and_then(|n| n.to_str()).ok_or_else(conflict)?;
        if record.hidden != hidden { return Err(conflict()); }
        validate_worktree_id(id)?;
        verify_direct_child(root, &record.original, id)?;
        let hidden_present = entry_present(&hidden)?;
        let admin_same = record.admin_matches_identity()?;
        if !hidden_present && (!admin_same || entry_present(&record.original)?) {
            if !dry_run { let _ = storage::remove_if_present(ticket); }
            return Ok(false);
        }
        let finish = || -> Result<bool, WorktreeError> {
            let _h = GLOBAL_COORDINATOR
                .reserve_paths(&[&hidden], ReservationKind::Restore, true)
                .ok_or_else(conflict)?;
            let _lease = GLOBAL_COORDINATOR.try_acquire_lease(&hidden).ok_or_else(conflict)?;
            if admin_same {
                verify_worktree_absent(&record.original, id)?;
                self.while_idle(&[&record.original, &hidden], || remaining(ttl))?;
            } else {
                self.while_idle(&[&hidden], || remaining(ttl))?;
            }
            if dry_run {
                record.preflight_hidden()?;
                if admin_same {
                    storage::verify_dir_no_reparse(&record.admin)?;
                    check_admin_markers(&record.admin)?;
                }
                return Ok(true);
            }
            if hidden_present { let _pin = record.pin_hidden()?; }
            let _mutation = admin_same.then(|| diff::DiffCacheMutation::begin(&self.diff_cache));
            drain_graveyard_ticket(root, &record, ticket, !admin_same)?;
            if admin_same {
                release_cargo_target_slot(root, id, Some(&record.original));
            }
            Ok(true)
        };
        if admin_same {
            with_lifecycle_workspace(repo, &record.original, self.bridge_db.as_deref(), finish)
        } else {
            finish()
        }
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
