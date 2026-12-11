//! Per-workspace non-reentrant leases and overlapping-path restore/turn-start reservations.
//!
//! Portions derived from `pingdotgg/t3code` (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! — `apps/server/src/workspace/workspaceLease.ts`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex};

/// Distinguishes exclusive checkpoint/worktree restore operations from shared turn startups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationKind {
    /// Exclusive over every overlapping workspace (same path, parent, child, or symlink alias).
    Restore,
    /// Shared with other turn startups; waits out overlapping restores.
    TurnStart,
}

#[derive(Debug, Clone)]
struct Reservation {
    id: u64,
    cwd: PathBuf,
    kind: ReservationKind,
}

#[derive(Default)]
struct LeaseSlot {
    held: bool,
    users: usize,
}

struct LeaseEntry {
    state: Mutex<LeaseSlot>,
    cv: Condvar,
}

#[derive(Default)]
struct ReservationState {
    next_id: u64,
    active: Vec<Reservation>,
}

/// Coordinates per-directory exclusive leases and overlapping-path restore/turn-start reservations.
pub struct WorkspaceCoordinator {
    leases: Mutex<HashMap<PathBuf, Arc<LeaseEntry>>>,
    reservations: Mutex<ReservationState>,
    reservation_cv: Condvar,
}

impl Default for WorkspaceCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceCoordinator {
    /// Creates an isolated coordinator (useful for deterministic concurrency tests).
    pub fn new() -> Self {
        Self {
            leases: Mutex::new(HashMap::new()),
            reservations: Mutex::new(ReservationState::default()),
            reservation_cv: Condvar::new(),
        }
    }

    /// Acquires a per-`cwd` non-reentrant exclusive lease and returns an RAII guard.
    pub fn acquire_lease<'a>(&'a self, cwd: impl AsRef<Path>) -> WorkspaceLeaseGuard<'a> {
        let key = cwd.as_ref().to_path_buf();
        let entry = {
            let mut map = self.leases.lock().unwrap_or_else(|e| e.into_inner());
            let entry = map
                .entry(key.clone())
                .or_insert_with(|| {
                    Arc::new(LeaseEntry {
                        state: Mutex::new(LeaseSlot::default()),
                        cv: Condvar::new(),
                    })
                })
                .clone();
            let mut slot = entry.state.lock().unwrap_or_else(|e| e.into_inner());
            slot.users += 1;
            drop(slot);
            entry
        };

        let mut slot = entry.state.lock().unwrap_or_else(|e| e.into_inner());
        while slot.held {
            slot = entry.cv.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
        slot.held = true;
        drop(slot);

        WorkspaceLeaseGuard {
            coordinator: self,
            key,
            entry,
        }
    }

    /// Runs `f` while holding the per-`cwd` non-reentrant lease.
    pub fn with_lease<R>(&self, cwd: impl AsRef<Path>, f: impl FnOnce() -> R) -> R {
        let _guard = self.acquire_lease(cwd);
        f()
    }

    /// Acquires a restore or turn-start reservation over `cwd` (canonicalized through its nearest
    /// existing ancestor so symlink aliases and recreated worktrees match).
    pub fn reserve<'a>(
        &'a self,
        cwd: impl AsRef<Path>,
        kind: ReservationKind,
    ) -> WorkspaceReservationGuard<'a> {
        let canonical = canonicalize_nearest_ancestor(cwd.as_ref());
        let mut state = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        let id = loop {
            let probe = Reservation {
                id: 0,
                cwd: canonical.clone(),
                kind,
            };
            let has_conflict = state
                .active
                .iter()
                .any(|held| reservations_conflict(held, &probe));
            if !has_conflict {
                state.next_id = state.next_id.wrapping_add(1);
                let id = state.next_id;
                state.active.push(Reservation {
                    id,
                    cwd: canonical,
                    kind,
                });
                break id;
            }
            state = self
                .reservation_cv
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        };
        drop(state);

        WorkspaceReservationGuard {
            coordinator: self,
            id,
        }
    }

    /// Runs `f` exclusively over every overlapping workspace while checkpoint files are restored.
    pub fn with_checkpoint_restore<R>(&self, cwd: impl AsRef<Path>, f: impl FnOnce() -> R) -> R {
        let _guard = self.reserve(cwd, ReservationKind::Restore);
        f()
    }

    /// Runs `f` after waiting out overlapping restores; turn startups never wait on each other.
    pub fn with_turn_start<R>(&self, cwd: impl AsRef<Path>, f: impl FnOnce() -> R) -> R {
        let _guard = self.reserve(cwd, ReservationKind::TurnStart);
        f()
    }

    fn release_lease(&self, key: &Path, entry: &Arc<LeaseEntry>) {
        let mut map = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let mut slot = entry.state.lock().unwrap_or_else(|e| e.into_inner());
        slot.held = false;
        slot.users = slot.users.saturating_sub(1);
        let should_remove = slot.users == 0;
        entry.cv.notify_one();
        drop(slot);
        if should_remove {
            map.remove(key);
        }
    }

    fn release_reservation(&self, id: u64) {
        let mut state = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        let before = state.active.len();
        state.active.retain(|r| r.id != id);
        if state.active.len() != before {
            self.reservation_cv.notify_all();
        }
    }
}

/// RAII guard for a per-workspace lease.
pub struct WorkspaceLeaseGuard<'a> {
    coordinator: &'a WorkspaceCoordinator,
    key: PathBuf,
    entry: Arc<LeaseEntry>,
}

impl Drop for WorkspaceLeaseGuard<'_> {
    fn drop(&mut self) {
        self.coordinator.release_lease(&self.key, &self.entry);
    }
}

/// RAII guard for a workspace restore or turn-start reservation.
pub struct WorkspaceReservationGuard<'a> {
    coordinator: &'a WorkspaceCoordinator,
    id: u64,
}

impl Drop for WorkspaceReservationGuard<'_> {
    fn drop(&mut self) {
        self.coordinator.release_reservation(self.id);
    }
}

static GLOBAL_COORDINATOR: LazyLock<WorkspaceCoordinator> =
    LazyLock::new(WorkspaceCoordinator::new);

/// Runs `f` while holding the global per-`cwd` non-reentrant workspace lease.
pub fn with_workspace_lease<R>(cwd: impl AsRef<Path>, f: impl FnOnce() -> R) -> R {
    GLOBAL_COORDINATOR.with_lease(cwd, f)
}

/// Runs `f` with an exclusive global checkpoint-restore reservation over `cwd` and overlaps.
pub fn with_checkpoint_restore_reservation<R>(cwd: impl AsRef<Path>, f: impl FnOnce() -> R) -> R {
    GLOBAL_COORDINATOR.with_checkpoint_restore(cwd, f)
}

/// Runs `f` with a shared global turn-start reservation over `cwd` (waits out overlapping restores).
pub fn with_turn_start_reservation<R>(cwd: impl AsRef<Path>, f: impl FnOnce() -> R) -> R {
    GLOBAL_COORDINATOR.with_turn_start(cwd, f)
}

/// Canonicalizes `target` or, if it does not yet exist (e.g. a cleaned-up worktree about to be
/// recreated), resolves its nearest existing ancestor and re-appends the remaining suffix.
fn canonicalize_nearest_ancestor(target: &Path) -> PathBuf {
    if let Ok(resolved) = fs::canonicalize(target) {
        return resolved;
    }
    let mut missing_suffix = Vec::new();
    let mut cur = target;
    while let Some(name) = cur.file_name() {
        missing_suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent;
        if let Ok(mut resolved) = fs::canonicalize(cur) {
            for part in missing_suffix.into_iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
    }
    target.to_path_buf()
}

fn normalize_component(comp: Component<'_>) -> String {
    let raw = comp.as_os_str().to_string_lossy();
    #[cfg(windows)]
    {
        raw.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

fn normalized_components(path: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(normalize_component(other)),
        }
    }
    out
}

/// Returns `true` if `parent` equals `child` or is an ancestor directory of `child`.
fn path_contains(parent: &Path, child: &Path) -> bool {
    let parent_parts = normalized_components(parent);
    let child_parts = normalized_components(child);
    if parent_parts.is_empty() || parent_parts.len() > child_parts.len() {
        return false;
    }
    parent_parts
        .iter()
        .zip(child_parts.iter())
        .all(|(a, b)| a == b)
}

fn reservations_conflict(a: &Reservation, b: &Reservation) -> bool {
    (a.kind == ReservationKind::Restore || b.kind == ReservationKind::Restore)
        && (path_contains(&a.cwd, &b.cwd) || path_contains(&b.cwd, &a.cwd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    const WAIT_STEP_MS: u64 = 15;
    const MAX_WAIT_POLLS: usize = 200;

    fn wait_until(cond: impl Fn() -> bool) {
        for _ in 0..MAX_WAIT_POLLS {
            if cond() {
                return;
            }
            thread::sleep(Duration::from_millis(WAIT_STEP_MS));
        }
        panic!("condition not met within timeout");
    }

    #[test]
    fn workspace_lease_serializes_same_cwd_and_cleans_up_slot() {
        let coord = Arc::new(WorkspaceCoordinator::new());
        let active = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let cwd = PathBuf::from("same-workspace");

        let mut handles = Vec::new();
        for _ in 0..4 {
            let c = Arc::clone(&coord);
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_concurrent);
            let p = cwd.clone();
            handles.push(thread::spawn(move || {
                c.with_lease(&p, || {
                    let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(now, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(WAIT_STEP_MS));
                    a.fetch_sub(1, Ordering::SeqCst);
                });
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
        assert!(coord.leases.lock().unwrap().is_empty());
    }

    #[test]
    fn turn_start_reservations_run_concurrently() {
        let coord = Arc::new(WorkspaceCoordinator::new());
        let barrier = Arc::new(Barrier::new(2));
        let dir = std::env::temp_dir();

        let c1 = Arc::clone(&coord);
        let b1 = Arc::clone(&barrier);
        let d1 = dir.clone();
        let t1 = thread::spawn(move || {
            c1.with_turn_start(&d1, || {
                b1.wait();
            });
        });

        let c2 = Arc::clone(&coord);
        let b2 = Arc::clone(&barrier);
        let d2 = dir;
        let t2 = thread::spawn(move || {
            c2.with_turn_start(&d2, || {
                b2.wait();
            });
        });

        t1.join().unwrap();
        t2.join().unwrap();
    }

    #[test]
    fn restore_blocks_overlapping_child_turn_start_until_released() {
        let coord = Arc::new(WorkspaceCoordinator::new());
        let root = std::env::temp_dir().join("fw-ws-lease-overlap-test");
        let child = root.join("nested").join("worktree");
        fs::create_dir_all(&root).unwrap();

        let entered_turn = Arc::new(AtomicUsize::new(0));
        let restore_guard = coord.reserve(&root, ReservationKind::Restore);

        let c = Arc::clone(&coord);
        let e = Arc::clone(&entered_turn);
        let child_clone = child.clone();
        let t = thread::spawn(move || {
            c.with_turn_start(&child_clone, || {
                e.store(1, Ordering::SeqCst);
            });
        });

        // Give the child thread time to attempt reservation; it must stay blocked.
        thread::sleep(Duration::from_millis(WAIT_STEP_MS * 3));
        assert_eq!(entered_turn.load(Ordering::SeqCst), 0);

        drop(restore_guard);
        wait_until(|| entered_turn.load(Ordering::SeqCst) == 1);
        t.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn disjoint_workspaces_do_not_conflict_during_restore() {
        let coord = Arc::new(WorkspaceCoordinator::new());
        let root = std::env::temp_dir().join("fw-ws-lease-disjoint-test");
        let dir_a = root.join("alpha");
        let dir_b = root.join("beta");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let _restore_a = coord.reserve(&dir_a, ReservationKind::Restore);
        let ran_b = coord.with_turn_start(&dir_b, || true);
        assert!(ran_b);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn path_contains_handles_siblings_with_shared_prefix() {
        let a = Path::new("/tmp/repo");
        let b = Path::new("/tmp/repo-2");
        let child = Path::new("/tmp/repo/sub");
        assert!(path_contains(a, a));
        assert!(path_contains(a, child));
        assert!(!path_contains(a, b));
        assert!(!path_contains(child, a));
    }
}
