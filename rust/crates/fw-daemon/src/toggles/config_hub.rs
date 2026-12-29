//! Process-wide in-memory view of one toggle store.
//!
//! Every write runs `validate -> stage -> atomic_replace_checked -> swap -> notify` under
//! the store write lock, so a rejected write never reaches the active snapshot. Readers
//! clone one `Arc` and never touch the disk. [`ConfigHub::refresh`] picks up edits made
//! outside this process. The HTTP dispatcher calls it once per heartbeat.
use arc_swap::ArcSwap;
use super::{ToggleError, ToggleState, ToggleStore, context_mirror::ContextUndo,
    store::{WRITE_LOCK, WriteGuard}};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, LazyLock, PoisonError, Weak,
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
    context: Option<ContextUndo>,
    listeners: Vec<Weak<ConfigListener>>,
}

pub(crate) struct ConfigHub {
    store: ToggleStore,
    active: ArcSwap<ConfigSnapshot>,
    /// The last disk read failed. The active snapshot is then the last good one.
    degraded: AtomicBool,
    lifecycle: Mutex<Lifecycle>,
}

type HubKey = (PathBuf, PathBuf);
// Routes, workers and settings handles build their own `ToggleStore` for one directory.
// Sharing the hub lets a write through any of them reach every reader.
// Lock order: session thread store, toggle write guard, hub lifecycle.
// Only cold registration copies the map. WRITE_LOCK serializes insertions.
type Registry = BTreeMap<HubKey, Arc<ConfigHub>>;
static HUBS: LazyLock<ArcSwap<Registry>> = LazyLock::new(ArcSwap::default);

fn key(store: &ToggleStore) -> HubKey {
    let dir = std::path::absolute(store.state_dir());
    (
        dir.unwrap_or_else(|_| store.state_dir().to_owned()),
        store.policy_path.clone(),
    )
}

fn existing(key: &HubKey) -> Option<Arc<ConfigHub>> {
    HUBS.load().get(key).cloned()
}

/// Called by the store after each successful write, with a [`WriteGuard`] held.
pub(super) fn committed(store: &ToggleStore, state: &ToggleState, context: Option<ContextUndo>) {
    // Without a hub nobody has read a snapshot yet. The first reader loads this write.
    if let Some(hub) = existing(&key(store)) {
        hub.degraded.store(false, Ordering::Release);
        hub.swap(state.clone(), Instant::now(), context);
    }
}

/// `current` with only the settings a rollback may undo taken from `good`.
/// Anything not listed stays as the user left it, including fields added later. List a
/// field only if undoing it cannot spend, start work, loosen security or change a connection.
/// ESTOP is not a toggle: it lives in its own marker files, which rollback never touches.
fn revertible_from(current: &ToggleState, good: &ToggleState) -> ToggleState {
    ToggleState {
        auto_clear: good.auto_clear,
        auto_restore: good.auto_restore,
        token_cache_economics_enabled: good.token_cache_economics_enabled,
        ..current.clone()
    }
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
            active: ArcSwap::from_pointee(ConfigSnapshot {
                generation: 1,
                toggles: store.load()?,
            }),
            degraded: AtomicBool::new(false),
            lifecycle: Mutex::new(Lifecycle {
                last_known_good: VecDeque::new(),
                canary: Canary::Settled,
                context: None,
                listeners: Vec::new(),
            }),
        });
        let mut registered = (**HUBS.load()).clone();
        registered.insert(key, hub.clone());
        HUBS.store(Arc::new(registered));
        Ok(hub)
    }

    /// The active settings, from memory. Still the last good ones if the store broke later.
    pub(crate) fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.active.load_full()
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
            self.swap(state, Instant::now(), None);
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
    fn swap(&self, toggles: ToggleState, now: Instant, context: Option<ContextUndo>) {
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
                life.context = None;
            }
            if let Some(mut change) = context {
                if let Some(earlier) = life.context.take() {
                    change.chain(earlier);
                }
                life.context = Some(change);
            }
            life.canary = Canary::Watching {
                since: now,
                faults: 0,
            };
            self.active.store(next.clone());
            life.listeners
                .retain(|listener| listener.strong_count() > 0);
            life.listeners.iter().filter_map(Weak::upgrade).collect()
        };
        for listener in listeners {
            listener(&next);
        }
    }

    /// Record a handler panic. Repeated panics inside the canary window restore the
    /// [revertible](revertible_from) last known good settings. Returns whether any changed.
    pub(crate) fn report_fault(&self, now: Instant, now_ms: i64) -> Result<bool, ToggleError> {
        let suspect = {
            let mut life = self.lifecycle();
            let Canary::Watching { since, faults } = life.canary else {
                return Ok(false);
            };
            if now.duration_since(since) >= CANARY_WINDOW {
                life.canary = Canary::Settled;
                life.context = None;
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

    /// Persist and publish the revertible part of the newest last-known-good settings
    /// that still validate.
    /// A change made after the `suspect` generation wins over the rollback.
    fn roll_back(&self, suspect: u64, now_ms: i64) -> Result<bool, ToggleError> {
        // Release lifecycle before acquiring the same locks, in the same
        // order, as a PATCH. The generation check below rejects intervening edits.
        let context = self.lifecycle().context.clone();
        let threads = context.as_ref()
            .map(|c| c.threads.upgrade().ok_or(ToggleError::StoreUnavailable))
            .transpose()?;
        let session = threads.as_ref().map(|t| t.lock()).transpose()
            .map_err(|_| ToggleError::StoreUnavailable)?;
        let guard: WriteGuard = self.store.write_guard()?;
        let active = self.snapshot();
        if active.generation != suspect {
            return Ok(false);
        }
        let policy = self.store.policy()?;
        let current = self.store.load_with_policy(policy.as_ref())?;
        if current != active.toggles {
            self.swap(current, Instant::now(), None);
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
            let mut next = revertible_from(&current, &target.toggles);
            let rollback = match context.as_ref().zip(session.as_deref()) {
                Some((undo, store)) if undo.prepare_rollback(store, &mut next)? => Some((undo, store)),
                _ => None,
            };
            if next == current && rollback.is_none() {
                // The suspect change touched only protected settings, so there is nothing to undo.
                return Ok(false);
            }
            let saved = self.store.commit(&guard, next, policy.as_ref(), now_ms, |_| {
                rollback.map(|(undo, store)| undo.roll_back(store)).transpose()
            });
            if saved.is_ok() {
                let mut life = self.lifecycle();
                life.canary = Canary::Settled;
                life.context = None;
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
    fn readers_see_whole_generations_during_writes() {
        let dir = TempDir::new("hub-concurrent");
        let store = ToggleStore::new(dir.path());
        let hub = ConfigHub::for_store(&store).unwrap();
        let first = hub.snapshot();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                for n in 1..=10 {
                    apply(&store, json!({"auto_clear": if n % 2 == 1 {
                        !first.toggles.auto_clear
                    } else { first.toggles.auto_clear }})).unwrap();
                }
            });
            start.wait();
            for _ in 0..SNAPSHOT_READS {
                let snap = ConfigHub::for_store(&store).unwrap().confirmed().unwrap();
                assert_eq!(snap.toggles.auto_clear != first.toggles.auto_clear,
                           snap.generation.is_multiple_of(2));
            }
        });
        assert_eq!(hub.snapshot().generation, first.generation + 10);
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
            let patch = json!({"air_gap_mode": air_gap, "auto_clear": false});
            let changed = apply(&store, patch).unwrap();
            crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
            assert_eq!(fail_canary(&hub), Ok(true));
            let restored = hub.snapshot();
            assert!(restored.toggles.auto_clear);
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
    fn canary_rollback_keeps_every_setting_outside_the_allowlist() {
        let engine = |refill: bool| {
            json!({
                "disk_free_gb": null, "tailscale_enabled": false, "tailscale_hosts": "",
                "phone_https_bridge": false, "parallel_streams": null,
                "slot_refill": {"enabled": refill, "min_active_streams": 1},
                "limits": {"max_concurrent_agents": null, "max_open_prs": null, "max_backlog_items": null},
            })
        };
        let on = json!({
            "auto_delegation": {"enabled": true, "mode": "smart"},
            "engine_settings": engine(true),
            "burn_mode_models": {"model-a": true},
            "pq_tls": "standard",
            "peer_verify_mode": "observe",
            "safety_guardrails": {"signed_junit_merge_receipts": false},
            "provider_pacing": {"claude": {"mode": "burn"}},
        });
        let off = json!({
            "auto_delegation": {"enabled": false, "mode": "off"},
            "engine_settings": engine(false),
            "burn_mode_models": {"model-a": false},
            "pq_tls": "hybrid_required",
            "peer_verify_mode": "require",
            "safety_guardrails": {"signed_junit_merge_receipts": true},
            "provider_pacing": {"claude": {"mode": "hold"}},
        });
        for (name, before, after) in [("hub-off", &on, &off), ("hub-on", &off, &on)] {
            let dir = TempDir::new(name);
            let store = ToggleStore::new(dir.path());
            let good = json!(apply(&store, before.clone()).unwrap());
            let hub = ConfigHub::for_store(&store).unwrap();

            let mut patch = after.clone();
            patch["auto_clear"] = json!(false);
            let mut expected = json!(apply(&store, patch).unwrap());
            for key in after.as_object().unwrap().keys() {
                assert_ne!(
                    good[key], expected[key],
                    "{key} must change before the rollback"
                );
            }
            assert_eq!(fail_canary(&hub), Ok(true));
            let mut restored = json!(hub.snapshot().toggles);
            assert_eq!(restored["auto_clear"], json!(true));
            for key in ["auto_clear", "persisted_revision", "updated_at_ms"] {
                expected[key].take();
                restored[key].take();
            }
            assert_eq!(restored, expected);
            assert_eq!(json!(store.load().unwrap()), json!(hub.snapshot().toggles));
        }
    }

    #[test]
    fn a_failed_canary_with_only_protected_changes_restores_nothing() {
        let dir = TempDir::new("hub-protected");
        let store = ToggleStore::new(dir.path());
        let hub = ConfigHub::for_store(&store).unwrap();
        apply(&store, json!({"air_gap_mode": true})).unwrap();
        let before = hub.snapshot();
        assert_eq!(fail_canary(&hub), Ok(false));
        assert!(Arc::ptr_eq(&before, &hub.snapshot()));
        assert_eq!(store.load().unwrap(), before.toggles);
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
            hub.swap(ToggleState::default(), start + CANARY_WINDOW * step, None);
        }
        assert_eq!(good(), [3, 4]);
        // Generation 6 is replaced one second into its window.
        let fifth = start + CANARY_WINDOW * 4;
        hub.swap(ToggleState::default(), fifth, None);
        hub.swap(ToggleState::default(), fifth + Duration::from_secs(1), None);
        assert_eq!(good(), [4, 5]);
    }
}
