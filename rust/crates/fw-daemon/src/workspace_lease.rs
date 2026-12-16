//! Per-workspace non-reentrant leases and overlapping-path restore/turn-start reservations.
//!
//! Portions derived from `pingdotgg/t3code` (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! — `apps/server/src/workspace/workspaceLease.ts`.

#![forbid(unsafe_code)]

use fw_core::shared_checkout_guard::{canonicalize_nearest_ancestor, workspace_path_components};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Condvar, LazyLock, Mutex};

/// Distinguishes exclusive checkpoint/worktree restore operations from shared turn startups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationKind {
    /// Exclusive over every overlapping workspace (same path, parent, child, or symlink alias).
    Restore,
    /// Shared with other turn startups; waits out overlapping restores.
    TurnStart,
    /// A running child. Lifecycle requests must refuse rather than wait for cancellation.
    Delegate,
}

#[derive(Debug, Clone)]
struct Reservation {
    id: u64,
    cwd: Vec<OsString>,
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
    leases: Mutex<HashMap<Vec<OsString>, Arc<LeaseEntry>>>,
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
        self.acquire_key(workspace_key(cwd.as_ref()), true)
            .expect("blocking lease")
    }

    pub(crate) fn try_acquire_lease(&self, path: &Path) -> Option<WorkspaceLeaseGuard<'_>> {
        self.acquire_key(workspace_key(path), false)
    }

    // Resolve once and deduplicate aliases before taking non-reentrant locks.
    pub(crate) fn acquire_pair(
        &self,
        repo: &Path,
        target: &Path,
    ) -> Option<(WorkspaceLeaseGuard<'_>, Option<WorkspaceLeaseGuard<'_>>)> {
        let repo = workspace_key(repo);
        let target = workspace_key(target);
        let distinct = repo != target;
        let wait = !crate::worktrees::cleanup::running();
        let first = self.acquire_key(repo, wait)?;
        let second = if distinct {
            Some(self.acquire_key(target, wait)?)
        } else {
            None
        };
        Some((first, second))
    }

    fn acquire_key(&self, key: Vec<OsString>, wait: bool) -> Option<WorkspaceLeaseGuard<'_>> {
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
            if !wait && slot.users != 0 {
                return None;
            }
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

        Some(WorkspaceLeaseGuard {
            coordinator: self,
            key,
            entry,
        })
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
        self.reserve_paths(&[cwd.as_ref()], kind, false)
            .expect("blocking reservation")
    }

    // Acquire the complete set atomically so reversed repo/target pairs cannot deadlock.
    pub(crate) fn reserve_paths(
        &self,
        paths: &[&Path],
        kind: ReservationKind,
        reject_delegate: bool,
    ) -> Option<WorkspaceReservationGuard<'_>> {
        let probes: Vec<_> = paths
            .iter()
            .map(|path| Reservation {
                id: 0,
                cwd: workspace_key(path),
                kind,
            })
            .collect();
        let mut state = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let mut wait = false;
            for held in &state.active {
                if probes
                    .iter()
                    .any(|probe| reservations_conflict(held, probe))
                {
                    if reject_delegate
                        && (kind == ReservationKind::Delegate
                            || held.kind == ReservationKind::Delegate
                            || crate::worktrees::cleanup::running())
                    {
                        return None;
                    }
                    wait = true;
                }
            }
            if !wait {
                break;
            }
            state = self
                .reservation_cv
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        state
            .active
            .extend(probes.into_iter().map(|probe| Reservation { id, ..probe }));
        drop(state);

        Some(WorkspaceReservationGuard {
            coordinator: self,
            id,
        })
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

    pub(crate) fn snapshot(&self) -> Vec<serde_json::Value> {
        use serde_json::json;
        // Report canonical paths only, never thread metadata or pending waiters.
        let path = |parts: &[OsString]| parts.iter().collect::<std::path::PathBuf>();
        let leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<_> = leases
            .iter()
            .filter(|(_, entry)| entry.state.lock().unwrap_or_else(|e| e.into_inner()).held)
            .map(|(key, _)| json!({"path":path(key).to_string_lossy(),"mode":"exclusive"}))
            .collect();
        let reservations = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        entries.extend(reservations.active.iter().map(|r| {
            json!({
                "path":path(&r.cwd).to_string_lossy(),
                "mode":if r.kind == ReservationKind::Restore {"exclusive"} else {"shared"}
            })
        }));
        entries
    }

    fn release_lease(&self, key: &[OsString], entry: &Arc<LeaseEntry>) {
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
    key: Vec<OsString>,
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

pub(crate) static GLOBAL_COORDINATOR: LazyLock<WorkspaceCoordinator> =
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

pub(crate) fn workspace_key(cwd: &Path) -> Vec<OsString> {
    canonicalize_nearest_ancestor(cwd)
        .map(|canonical| workspace_path_components(&canonical))
        .unwrap_or_default()
}

fn path_contains(parent: &[OsString], child: &[OsString]) -> bool {
    // An unresolvable empty key conservatively overlaps every workspace.
    child.starts_with(parent)
}

pub(crate) fn workspace_keys_overlap(a: &[OsString], b: &[OsString]) -> bool {
    path_contains(a, b) || path_contains(b, a)
}

fn reservations_conflict(a: &Reservation, b: &Reservation) -> bool {
    (a.kind == ReservationKind::Restore || b.kind == ReservationKind::Restore)
        && workspace_keys_overlap(&a.cwd, &b.cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;
    use std::{fs, path::PathBuf};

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
        let a = workspace_path_components(Path::new("/tmp/repo"));
        let b = workspace_path_components(Path::new("/tmp/repo-2"));
        let child = workspace_path_components(Path::new("/tmp/repo/sub"));
        assert!(path_contains(&a, &a));
        assert!(path_contains(&a, &child));
        assert!(!path_contains(&a, &b));
        assert!(!path_contains(&child, &a));
    }
}
