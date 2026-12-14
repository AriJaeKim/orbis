//! Conservative garbage collection. Never force removal or recursively erase orphans.
use super::{git::*, lifecycle::*, validation::*, *};
use crate::{runner::SessionService, slot_refill_publisher as slots, storage};
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Instant,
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
pub(super) use guard::local;
use guard::*;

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
    pub(crate) fn last_prune(&self) -> Option<Summary> {
        self.cleanup.last.lock().ok()?.clone()
    }
    pub(crate) fn prune(&self, req: Request) -> Result<Summary, WorktreeError> {
        let c = &self.cleanup;
        let mut cursor = c.cursor.try_lock().map_err(|_| conflict())?;
        let ttl = Duration::from_secs(valid_idle(req.min_idle_secs.unwrap_or(c.ttl))?);
        END.set(Some(Instant::now() + Duration::from_secs(60)));
        let _budget = Budget;
        local(self.worktree_root())?;
        let root = validate_worktree_root(self.worktree_root())?;
        local(&root)?;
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
        ids.sort();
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
                if !req.dry_run && resume_quarantine(&root, &id).is_err() {
                    result.skipped_unknown += 1;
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
        if let Some(rt) = c.runtime.get() {
            storage::atomic(
                &rt.dir.join(SUMMARY),
                &serde_json::to_vec(&result).map_err(io::Error::other)?,
                None,
            )?;
        }
        *c.last.lock().map_err(|_| conflict())? = Some(result.clone());
        Ok(result)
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
        let identity = fs::symlink_metadata(&target)?;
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
                if key(&path).as_ref() == Some(&target_key) {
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
                if !idle(&dir, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES })
                    || dir.join("locked").try_exists()?
                    || dir.join("index.lock").try_exists()?
                {
                    return Err(conflict());
                }
                let mut drivers = BTreeSet::new();
                collect_filter_drivers(
                    git_command_with_dirs(&dir, &target),
                    &mut drivers,
                    timeout,
                )?;
                let git = |args: &[&str]| -> Result<String, WorktreeError> {
                    let mut cmd = git_command_with_dirs(&dir, &target);
                    neutralize_filter_drivers(&mut cmd, &drivers);
                    cmd.arg("--no-replace-objects").args(args);
                    let out = run_git_bounded_with_timeout(
                        cmd,
                        MAX_STATUS_BYTES,
                        MAX_STDERR_BYTES,
                        timeout,
                    )?;
                    if !out.status.success() || out.stdout_truncated {
                        return Err(WorktreeError::LimitExceeded(
                            "cleanup probe incomplete".into(),
                        ));
                    }
                    String::from_utf8(out.stdout)
                        .map_err(|_| WorktreeError::InvalidInput("invalid Git output".into()))
                };
                let head = git(&["rev-parse", "HEAD"])?;
                if !git(&["ls-files", "--", ":(top).gitmodules"])?.is_empty() {
                    return Err(conflict());
                }
                if !git(&[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=all",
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
                metadata = Some(dir);
            }
            if !idle(&target, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES })
                || metadata
                    .as_ref()
                    .is_some_and(|d| !idle(d, ttl, 0, &mut { MAX_REMOVE_WALK_ENTRIES }))
            {
                return Err(conflict());
            }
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
                && store
                    .list_delegates()
                    .map_err(|_| conflict())?
                    .iter()
                    .any(|d| {
                        !d.state.is_terminal()
                            && d.worktree.as_deref().is_some_and(|w| overlaps(&target, w))
                    })
            {
                return Err(conflict());
            }
            if runtime.is_some_and(|r| r.shared) {
                return Err(conflict());
            }
            if sessions
                .as_ref()
                .and_then(|s| s.active_delegate_count())
                .is_some_and(|n| n > 0)
            {
                return Err(conflict());
            }
            if let Some(db) = &self.bridge_db {
                crate::t3_integration::check_idle(db, &target, "", &["worktree"])
                    .map_err(|_| conflict())?;
            }
            if runtime.is_some_and(|r| claimed(&r.dir, &target)) {
                return Err(conflict());
            }
            remaining(ttl)?;
            if !s.dry_run {
                let _mutation = diff::DiffCacheMutation::begin(&self.diff_cache);
                quarantine(root, &target, id, metadata.is_none(), &identity)?;
                if owner.is_some() {
                    let mut cmd = git_command(repo);
                    cmd.args([
                        "worktree",
                        "prune",
                        "--expire",
                        &format!("{} seconds ago", ttl.as_secs()),
                    ]);
                    if !run_git_bounded_with_timeout(
                        cmd,
                        MAX_STATUS_BYTES,
                        MAX_STDERR_BYTES,
                        self.git_timeout(),
                    )
                    .is_ok_and(|o| o.status.success())
                    {
                        s.skipped_unknown += 1
                    }
                }
            }
            s.candidates.push(id.into());
            if !s.dry_run {
                s.removed_count += 1
            }
            Ok(())
        })
    }
}
#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
