//! Process-wide in-memory view of one toggle store.
//!
//! Every write runs `validate -> stage -> atomic_replace_checked -> swap -> notify` under
//! the store write lock, so a rejected write never reaches the active snapshot. Readers
//! clone one `Arc` and never touch the disk. [`ConfigHub::refresh`] picks up edits made
//! outside this process. The HTTP dispatcher calls it once per heartbeat.
use super::{ToggleError, ToggleState, ToggleStore, store::WRITE_LOCK};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Superseded settings kept as rollback targets, newest last.
const LAST_KNOWN_GOOD_DEPTH: usize = 2;
/// How long new settings are watched before they count as good.
const CANARY_WINDOW: Duration = Duration::from_secs(30);
/// Handler panics inside one canary window that undo the change.
const CANARY_FAULT_LIMIT: u32 = 3;

/// One immutable generation of the settings.
#[derive(Debug)]
pub(crate) struct ConfigSnapshot {
    /// Counts swaps in this process. Unlike `persisted_revision`, it also moves on outside edits.
    pub(crate) generation: u64,
    pub(crate) toggles: ToggleState,
}

/// Runs under the store write lock: it must not read or write a toggle store.
pub(crate) type ConfigListener = dyn Fn(&ConfigSnapshot) + Send + Sync;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Canary {
    Settled,
    Watching { since: Instant, faults: u32 },
    Failed,
}

struct Lifecycle {
    last_known_good: VecDeque<Arc<ConfigSnapshot>>,
    canary: Canary,
    listeners: Vec<Weak<ConfigListener>>,
}

pub(crate) struct ConfigHub {
    store: ToggleStore,
    active: RwLock<Arc<ConfigSnapshot>>,
    /// The last disk read failed. The active snapshot is then the last good one.
    degraded: AtomicBool,
    lifecycle: Mutex<Lifecycle>,
}

type HubKey = (PathBuf, PathBuf);
// Routes, workers and settings handles build their own `ToggleStore` for one directory.
// Sharing the hub lets a write through any of them reach every reader.
// Lock order: WRITE_LOCK, HUBS, lifecycle, active.
static HUBS: RwLock<BTreeMap<HubKey, Arc<ConfigHub>>> = RwLock::new(BTreeMap::new());

fn key(store: &ToggleStore) -> HubKey {
    let dir = std::path::absolute(store.state_dir());
    (
        dir.unwrap_or_else(|_| store.state_dir().to_owned()),
        store.policy_path.clone(),
    )
}

fn existing(key: &HubKey) -> Option<Arc<ConfigHub>> {
    HUBS.read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key)
        .cloned()
}

/// Called by the store after each successful write, with [`WRITE_LOCK`] held.
pub(super) fn committed(store: &ToggleStore, state: &ToggleState) {
    // Without a hub nobody has read a snapshot yet. The first reader loads this write.
    if let Some(hub) = existing(&key(store)) {
        hub.degraded.store(false, Ordering::Release);
        hub.swap(state.clone(), Instant::now());
    }
}

/// Copy the settings a rollback must never undo from `current` into `target`.
/// ESTOP is not a toggle: it lives in its own marker files, which rollback never touches.
fn keep_protected(target: &mut ToggleState, current: &ToggleState) {
    target.air_gap_mode = current.air_gap_mode;
    // Reverting these could loosen security, resume sharing or restart paused spending.
    target.pq_tls = current.pq_tls;
    target.peer_verify_mode = current.peer_verify_mode;
    target.safety_guardrails = current.safety_guardrails;
    target.multi_family_approval = current.multi_family_approval.clone();
    target.fleet_sharing = current.fleet_sharing.clone();
    target.share_tailscale_local_llms = current.share_tailscale_local_llms;
    target.auto_dispatch_feature_requests = current.auto_dispatch_feature_requests;
    // Pacing modes are mirrored in config.json, so reverting only this copy would split them.
    target.provider_pacing = current.provider_pacing.clone();
    target.providers = current.providers.clone();
    target.persisted_revision = current.persisted_revision;
}

impl ConfigHub {
    /// Return the shared hub for `store`, reading the disk only on first use.
    /// A store that cannot be read gets no hub, so the next call tries again.
    pub(crate) fn for_store(store: &ToggleStore) -> Result<Arc<Self>, ToggleError> {
        let key = key(store);
        if let Some(hub) = existing(&key) {
            return Ok(hub);
        }
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hub) = existing(&key) {
            return Ok(hub);
        }
        let hub = Arc::new(Self {
            store: store.clone(),
            active: RwLock::new(Arc::new(ConfigSnapshot {
                generation: 1,
                toggles: store.load()?,
            })),
            degraded: AtomicBool::new(false),
            lifecycle: Mutex::new(Lifecycle {
                last_known_good: VecDeque::new(),
                canary: Canary::Settled,
                listeners: Vec::new(),
            }),
        });
        HUBS.write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, hub.clone());
        Ok(hub)
    }

    /// The active settings, from memory. Still the last good ones if the store broke later.
    pub(crate) fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.active
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Like [`Self::snapshot`], but fails while the store on disk is unreadable.
    /// For callers that must not start work on settings nobody can confirm.
    pub(crate) fn confirmed(&self) -> Result<Arc<ConfigSnapshot>, ToggleError> {
        if self.degraded.load(Ordering::Acquire) {
            return Err(ToggleError::StoreUnavailable);
        }
        Ok(self.snapshot())
    }

    /// Read the store again. An unreadable or invalid file leaves the active snapshot alone.
    pub(crate) fn refresh(&self) -> Result<Arc<ConfigSnapshot>, ToggleError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let loaded = self.store.load();
        self.degraded.store(loaded.is_err(), Ordering::Release);
        let state = loaded?;
        if state != self.snapshot().toggles {
            self.swap(state, Instant::now());
        }
        Ok(self.snapshot())
    }

    /// Call `listener` after each swap, for as long as the caller keeps the `Arc`.
    pub(crate) fn subscribe(&self, listener: &Arc<ConfigListener>) {
        self.lifecycle().listeners.push(Arc::downgrade(listener));
    }

    fn lifecycle(&self) -> MutexGuard<'_, Lifecycle> {
        self.lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Publish `toggles` and start its canary. The caller holds [`WRITE_LOCK`].
    fn swap(&self, toggles: ToggleState, now: Instant) {
        let previous = self.snapshot();
        let next = Arc::new(ConfigSnapshot {
            generation: previous.generation + 1,
            toggles,
        });
        let listeners: Vec<_> = {
            let mut life = self.lifecycle();
            // Settings replaced inside their own window were never proven good.
            let proven = match life.canary {
                Canary::Settled => true,
                Canary::Watching { since, .. } => now.duration_since(since) >= CANARY_WINDOW,
                Canary::Failed => false,
            };
            if proven {
                if life.last_known_good.len() == LAST_KNOWN_GOOD_DEPTH {
                    life.last_known_good.pop_front();
                }
                life.last_known_good.push_back(previous);
            }
            life.canary = Canary::Watching {
                since: now,
                faults: 0,
            };
            *self.active.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
            life.listeners
                .retain(|listener| listener.strong_count() > 0);
            life.listeners.iter().filter_map(Weak::upgrade).collect()
        };
        for listener in listeners {
            listener(&next);
        }
    }

    /// Record a handler panic. Repeated panics inside the canary window restore the
    /// last known good settings. Returns whether they were restored.
    pub(crate) fn report_fault(&self, now: Instant, now_ms: i64) -> Result<bool, ToggleError> {
        let suspect = {
            let mut life = self.lifecycle();
            let Canary::Watching { since, faults } = life.canary else {
                return Ok(false);
            };
            if now.duration_since(since) >= CANARY_WINDOW {
                life.canary = Canary::Settled;
                return Ok(false);
            }
            let faults = faults + 1;
            if faults < CANARY_FAULT_LIMIT {
                life.canary = Canary::Watching { since, faults };
                return Ok(false);
            }
            life.canary = Canary::Failed;
            self.snapshot().generation
        };
        self.roll_back(suspect, now_ms)
    }

    /// Persist and publish the newest last-known-good settings that still validate.
    /// A change made after the `suspect` generation wins over the rollback.
    fn roll_back(&self, suspect: u64, now_ms: i64) -> Result<bool, ToggleError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let active = self.snapshot();
        if active.generation != suspect {
            return Ok(false);
        }
        let policy = self.store.policy()?;
        let current = self.store.load_with_policy(policy.as_ref())?;
        if current != active.toggles {
            self.swap(current, Instant::now());
            return Ok(false);
        }
        let targets: Vec<_> = self
            .lifecycle()
            .last_known_good
            .iter()
            .rev()
            .cloned()
            .collect();
        for target in targets {
            let mut next = target.toggles.clone();
            keep_protected(&mut next, &current);
            let saved = self.store.commit(next, policy.as_ref(), now_ms, |_| Ok(()));
            if saved.is_ok() {
                self.lifecycle().canary = Canary::Settled;
                return Ok(true);
            }
        }
        Err(ToggleError::StoreUnavailable)
    }
}

#[cfg(test)]
thread_local! {
    /// Store reads made by this thread, so parallel tests cannot disturb the count.
    pub(crate) static DISK_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use serde_json::json;
    use std::sync::atomic::AtomicU64;

    const SNAPSHOT_READS: usize = 1_000;

    fn apply(store: &ToggleStore, patch: serde_json::Value) -> Result<ToggleState, ToggleError> {
        store.apply_patch(&serde_json::from_value(patch).unwrap(), 1)
    }

    fn fail_canary(hub: &ConfigHub) -> Result<bool, ToggleError> {
        for _ in 1..CANARY_FAULT_LIMIT {
            assert_eq!(hub.report_fault(Instant::now(), 2), Ok(false));
        }
        hub.report_fault(Instant::now(), 2)
    }

    #[test]
    fn warm_snapshots_never_read_the_disk() {
        let dir = TempDir::new("hub-warm");
        let store = ToggleStore::new(dir.path());
        let cold = DISK_READS.get();
        ConfigHub::for_store(&store).unwrap();
        let warm = DISK_READS.get();
        assert!(warm > cold, "the first load must be counted");
        for _ in 0..SNAPSHOT_READS {
            ConfigHub::for_store(&store).unwrap().snapshot();
        }
        assert_eq!(DISK_READS.get(), warm);
    }

    #[test]
    fn writes_through_any_store_swap_once_and_notify() {
        let dir = TempDir::new("hub-notify");
        let hub = ConfigHub::for_store(&ToggleStore::new(dir.path())).unwrap();
        let seen = Arc::new(AtomicU64::new(0));
        let sink = seen.clone();
        let listener: Arc<ConfigListener> =
            Arc::new(move |s: &ConfigSnapshot| sink.store(s.generation, Ordering::Relaxed));
        hub.subscribe(&listener);
        let saved = apply(&ToggleStore::new(dir.path()), json!({"auto_clear": true})).unwrap();
        let snap = hub.snapshot();
        assert_eq!((snap.generation, &snap.toggles), (2, &saved));
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        let same = hub.refresh().unwrap();
        assert_eq!(same.generation, 2, "an unchanged file must not swap");
        drop(listener);
        apply(&ToggleStore::new(dir.path()), json!({"auto_clear": false})).unwrap();
        assert_eq!(seen.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn invalid_settings_leave_the_active_generation_unchanged() {
        let dir = TempDir::new("hub-invalid");
        let store = ToggleStore::new(dir.path());
        let hub = ConfigHub::for_store(&store).unwrap();
        apply(&store, json!({"auto_clear": true})).unwrap();
        let before = hub.snapshot();
        let bad = json!({"providers": {"BAD KEY": {"burn_mode": true}}});
        assert!(matches!(
            apply(&store, bad),
            Err(ToggleError::InvalidInput(_))
        ));
        assert!(Arc::ptr_eq(&before, &hub.snapshot()));

        std::fs::write(store.path(), b"{corrupt").unwrap();
        assert_eq!(hub.refresh().unwrap_err(), ToggleError::StoreUnavailable);
        assert_eq!(hub.confirmed().unwrap_err(), ToggleError::StoreUnavailable);
        assert!(Arc::ptr_eq(&before, &hub.snapshot()));

        std::fs::write(store.path(), serde_json::to_vec(&before.toggles).unwrap()).unwrap();
        hub.refresh().unwrap();
        assert!(Arc::ptr_eq(&before, &hub.confirmed().unwrap()));
    }

    #[test]
    fn canary_rollback_never_reverts_air_gap_or_estop() {
        let dir = TempDir::new("hub-canary");
        let store = ToggleStore::new(dir.path());
        let hub = ConfigHub::for_store(&store).unwrap();
        for air_gap in [true, false] {
            let patch = json!({"air_gap_mode": air_gap, "auto_clear": true});
            let changed = apply(&store, patch).unwrap();
            crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
            assert_eq!(fail_canary(&hub), Ok(true));
            let restored = hub.snapshot();
            assert!(!restored.toggles.auto_clear);
            assert_eq!(restored.toggles.air_gap_mode, air_gap);
            assert!(crate::estop::active(dir.path()));
            assert_eq!(
                restored.toggles.persisted_revision,
                changed.persisted_revision + 1
            );
            assert_eq!(store.load().unwrap(), restored.toggles);
            assert_eq!(
                fail_canary(&hub),
                Ok(false),
                "restored settings are not on trial"
            );
        }
    }

    #[test]
    fn faults_after_the_window_or_a_newer_edit_do_not_roll_back() {
        let dir = TempDir::new("hub-window");
        let store = ToggleStore::new(dir.path());
        let hub = ConfigHub::for_store(&store).unwrap();
        apply(&store, json!({"auto_clear": true})).unwrap();
        let late = Instant::now() + CANARY_WINDOW;
        for _ in 0..=CANARY_FAULT_LIMIT {
            assert_eq!(hub.report_fault(late, 2), Ok(false));
        }
        assert!(hub.snapshot().toggles.auto_clear);

        apply(&store, json!({"auto_restore": true})).unwrap();
        let mut edited = store.load().unwrap();
        edited.ad_hoc_mode = !edited.ad_hoc_mode;
        std::fs::write(store.path(), serde_json::to_vec(&edited).unwrap()).unwrap();
        assert_eq!(fail_canary(&hub), Ok(false));
        assert_eq!(hub.snapshot().toggles, edited);
    }

    #[test]
    fn last_known_good_keeps_two_proven_generations() {
        let dir = TempDir::new("hub-depth");
        let hub = ConfigHub::for_store(&ToggleStore::new(dir.path())).unwrap();
        let start = Instant::now();
        let good = || -> Vec<u64> {
            let life = hub.lifecycle();
            life.last_known_good.iter().map(|s| s.generation).collect()
        };
        for step in 0..4 {
            hub.swap(ToggleState::default(), start + CANARY_WINDOW * step);
        }
        assert_eq!(good(), [3, 4]);
        // Generation 6 is replaced one second into its window.
        let fifth = start + CANARY_WINDOW * 4;
        hub.swap(ToggleState::default(), fifth);
        hub.swap(ToggleState::default(), fifth + Duration::from_secs(1));
        assert_eq!(good(), [4, 5]);
    }
}
