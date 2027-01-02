//! Synchronous concurrency primitives for daemon threads.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.).
//! The file mutation queue is inspired by earendil-works/pi (MIT License, see NOTICE).

#![forbid(unsafe_code)]

use fw_core::shared_checkout_guard::{canonicalize_nearest_ancestor, workspace_path_components};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::hash::Hash;
use std::io;
use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::{self, JoinHandle};

/// Acquires a mutex, recovering the inner value if a previous holder panicked.
pub(crate) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A FIFO lock per key. Acquiring a key you already hold blocks indefinitely.
/// FIFO order starts when each caller registers under the slot mutex.
pub struct KeyedLock<K> {
    slots: Mutex<HashMap<K, VecDeque<mpsc::Sender<()>>>>,
}

impl<K> Default for KeyedLock<K> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Clone + Eq + Hash> KeyedLock<K> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lock(&self, key: K) -> KeyedLockGuard<'_, K> {
        use std::collections::hash_map::Entry;

        let mut slots = lock_unpoisoned(&self.slots);
        let receiver = match slots.entry(key.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(VecDeque::new());
                None
            }
            Entry::Occupied(mut slot) => {
                let (sender, receiver) = mpsc::channel();
                slot.get_mut().push_back(sender);
                Some(receiver)
            }
        };
        drop(slots);
        if let Some(receiver) = receiver {
            receiver.recv().expect("a registered waiter has a sender");
        }
        KeyedLockGuard { lock: self, key }
    }

    fn try_lock(&self, key: K) -> Option<KeyedLockGuard<'_, K>> {
        let mut slots = lock_unpoisoned(&self.slots);
        let std::collections::hash_map::Entry::Vacant(slot) = slots.entry(key.clone()) else {
            return None;
        };
        slot.insert(VecDeque::new());
        Some(KeyedLockGuard { lock: self, key })
    }

    /// Returns the held keys, including keys with callers waiting.
    pub fn active_keys(&self) -> Vec<K> {
        lock_unpoisoned(&self.slots).keys().cloned().collect()
    }
}

/// Releases the key when dropped, including during unwinding.
#[must_use = "dropping the guard releases the key"]
pub struct KeyedLockGuard<'a, K: Eq + Hash> {
    lock: &'a KeyedLock<K>,
    key: K,
}

impl<K: Eq + Hash> Drop for KeyedLockGuard<'_, K> {
    fn drop(&mut self) {
        let mut slots = lock_unpoisoned(&self.lock.slots);
        let waiters = slots.get_mut(&self.key).expect("the guard owns a slot");
        if let Some(waiter) = waiters.pop_front() {
            waiter.send(()).expect("a registered waiter is listening");
        } else {
            slots.remove(&self.key);
        }
    }
}

/// Serializes in-process mutations targeting the same canonical file.
#[derive(Default)]
pub struct FileMutationQueue {
    files: KeyedLock<Vec<OsString>>,
}

impl FileMutationQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolves the nearest existing ancestor for a file that has yet to be created.
    /// Resolution errors leave the mutation unexecuted. Do not reenter for the same file.
    pub fn with_file_mutation_lock<T>(
        &self,
        path: &Path,
        mutate: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let _guard = self.lock_file(path)?;
        mutate()
    }

    /// Acquire the canonical file lock until the returned guard is dropped.
    pub fn lock_file(&self, path: &Path) -> io::Result<KeyedLockGuard<'_, Vec<OsString>>> {
        let resolved = canonicalize_nearest_ancestor(path)?;
        Ok(self.files.lock(workspace_path_components(&resolved)))
    }

    /// Return None on deadline expiry without leaving a queued waiter.
    pub(crate) fn lock_file_until(
        &self,
        path: &Path,
        deadline: std::time::Instant,
    ) -> io::Result<Option<KeyedLockGuard<'_, Vec<OsString>>>> {
        use std::time::{Duration, Instant};
        let key = workspace_path_components(&canonicalize_nearest_ancestor(path)?);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            if let Some(guard) = self.files.try_lock(key.clone()) {
                return Ok(Some(guard));
            }
            thread::sleep(left.min(Duration::from_millis(1)));
        }
    }
}

/// A nonblocking enqueue failure. The caller retains ownership of the item.
#[derive(Debug, PartialEq, Eq)]
pub enum EnqueueError<T> {
    Full(T),
    Closed(T),
}

trait WorkQueue: Send + 'static {
    type Key: Clone + Send;
    type Value;

    fn pop(&mut self) -> Option<(Self::Key, Self::Value)>;
    fn is_empty(&self) -> bool;

    fn complete(&mut self, _key: Self::Key) {}
}

struct WorkerState<Q: WorkQueue> {
    queue: Q,
    active: Option<Q::Key>,
    closed: bool,
    failures: usize,
}

struct WorkerShared<Q: WorkQueue> {
    state: Mutex<WorkerState<Q>>,
    changed: Condvar,
}

struct Worker<Q: WorkQueue> {
    shared: Arc<WorkerShared<Q>>,
    thread: Option<JoinHandle<()>>,
}

impl<Q: WorkQueue> Worker<Q> {
    fn new<E>(
        name: &str,
        queue: Q,
        mut process: impl FnMut(&Q::Key, Q::Value) -> Result<(), E> + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(WorkerShared {
            state: Mutex::new(WorkerState {
                queue,
                active: None,
                closed: false,
                failures: 0,
            }),
            changed: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new().name(name.into()).spawn(move || {
            let mut state = lock_unpoisoned(&worker.state);
            loop {
                if let Some((key, value)) = state.queue.pop() {
                    state.active = Some(key.clone());
                    drop(state);
                    let failed = match catch_unwind(AssertUnwindSafe(|| {
                        process(&key, value).is_err()
                    })) {
                        Ok(failed) => failed,
                        Err(payload) => {
                            // A custom panic payload can itself panic when dropped.
                            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
                                std::mem::forget(payload);
                            }
                            true
                        }
                    };
                    state = lock_unpoisoned(&worker.state);
                    state.failures = state.failures.saturating_add(usize::from(failed));
                    state.queue.complete(key);
                    state.active = None;
                    worker.changed.notify_all();
                    continue;
                }
                if state.closed {
                    return;
                }
                state = worker.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    fn wait_while(&self, mut pending: impl FnMut(&WorkerState<Q>) -> bool) {
        let WorkerShared { state, changed } = &*self.shared;
        let mut state = lock_unpoisoned(state);
        while pending(&state) {
            state = changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn drain(&self) {
        self.wait_while(|state| state.active.is_some() || !state.queue.is_empty());
    }

    fn failure_count(&self) -> usize {
        lock_unpoisoned(&self.shared.state).failures
    }

    fn shutdown(&mut self) -> thread::Result<()> {
        let Some(worker) = self.thread.take() else {
            return Ok(());
        };
        let WorkerShared { state, changed } = &*self.shared;
        lock_unpoisoned(state).closed = true;
        changed.notify_all();
        // A callback can indirectly drop the last owner. It cannot join itself.
        if worker.thread().id() == thread::current().id() {
            return Ok(());
        }
        worker.join()
    }
}

impl<Q: WorkQueue> Drop for Worker<Q> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

impl<T: Send + 'static> WorkQueue for VecDeque<T> {
    type Key = ();
    type Value = T;

    fn pop(&mut self) -> Option<((), T)> {
        self.pop_front().map(|value| ((), value))
    }

    fn is_empty(&self) -> bool {
        VecDeque::is_empty(self)
    }
}

/// A bounded FIFO queue with one background thread.
///
/// Capacity counts queued items. The running callback occupies no queue slot.
/// Returning an error or unwinding records a failed item and processing continues.
/// Callbacks must not drain their own worker.
pub struct DrainableWorker<T: Send + 'static> {
    worker: Worker<VecDeque<T>>,
    capacity: NonZeroUsize,
}

impl<T: Send + 'static> DrainableWorker<T> {
    pub fn new<E>(
        capacity: NonZeroUsize,
        mut process: impl FnMut(T) -> Result<(), E> + Send + 'static,
    ) -> io::Result<Self> {
        Ok(Self {
            worker: Worker::new("drainable-worker", VecDeque::new(), move |(), item| {
                process(item)
            })?,
            capacity,
        })
    }

    pub fn enqueue(&self, item: T) -> Result<(), EnqueueError<T>> {
        let WorkerShared { state, changed } = &*self.worker.shared;
        let mut state = lock_unpoisoned(state);
        if state.closed {
            return Err(EnqueueError::Closed(item));
        }
        if state.queue.len() == self.capacity.get() {
            return Err(EnqueueError::Full(item));
        }
        state.queue.push_back(item);
        changed.notify_all();
        Ok(())
    }

    /// Waits until the queue is empty and the running item has finished.
    pub fn drain(&self) {
        self.worker.drain();
    }

    /// Number of items whose callbacks returned an error or unwound.
    pub fn failure_count(&self) -> usize {
        self.worker.failure_count()
    }

    /// Closes admission and joins after all accepted items finish. Drop also shuts down.
    pub fn shutdown(&mut self) -> thread::Result<()> {
        self.worker.shutdown()
    }
}

struct CoalescingQueue<K, V> {
    pending: HashMap<K, V>,
    ready: VecDeque<K>,
}

impl<K: Clone + Eq + Hash + Send + 'static, V: Send + 'static> WorkQueue for CoalescingQueue<K, V> {
    type Key = K;
    type Value = V;

    fn pop(&mut self) -> Option<(K, V)> {
        self.ready.pop_front().map(|key| {
            let value = self.pending.remove(&key).expect("ready key has a value");
            (key, value)
        })
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn complete(&mut self, key: K) {
        if self.pending.contains_key(&key) {
            self.ready.push_back(key);
        }
    }
}

/// Runs one callback at a time and keeps the latest pending value per key.
///
/// If updates arrive during a callback, its key re-enters the queue behind other
/// ready keys when the callback finishes. Callbacks must not drain their own worker.
pub struct KeyedCoalescingWorker<K: Clone + Eq + Hash + Send + 'static, V: Send + 'static> {
    worker: Worker<CoalescingQueue<K, V>>,
}

impl<K: Clone + Eq + Hash + Send + 'static, V: Send + 'static> KeyedCoalescingWorker<K, V> {
    pub fn new<E>(
        process: impl FnMut(&K, V) -> Result<(), E> + Send + 'static,
    ) -> io::Result<Self> {
        let queue = CoalescingQueue {
            pending: HashMap::new(),
            ready: VecDeque::new(),
        };
        Ok(Self {
            worker: Worker::new("keyed-coalescing-worker", queue, process)?,
        })
    }

    pub fn enqueue(&self, key: K, value: V) -> Result<(), EnqueueError<(K, V)>> {
        let WorkerShared { state, changed } = &*self.worker.shared;
        let mut state = lock_unpoisoned(state);
        if state.closed {
            return Err(EnqueueError::Closed((key, value)));
        }
        if state.active.as_ref() != Some(&key) && !state.queue.pending.contains_key(&key) {
            state.queue.ready.push_back(key.clone());
        }
        let replaced = state.queue.pending.insert(key, value);
        changed.notify_all();
        drop(state);
        drop(replaced);
        Ok(())
    }

    /// Waits for this key's running and pending values to finish.
    pub fn drain_key(&self, key: &K) {
        self.worker.wait_while(|state| {
            state.active.as_ref() == Some(key) || state.queue.pending.contains_key(key)
        });
    }

    /// Waits until every key is idle.
    pub fn drain(&self) {
        self.worker.drain();
    }

    /// Number of batches whose callbacks returned an error or unwound.
    pub fn failure_count(&self) -> usize {
        self.worker.failure_count()
    }

    /// Closes admission and joins after all pending values finish. Drop also shuts down.
    pub fn shutdown(&mut self) -> thread::Result<()> {
        self.worker.shutdown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(5);
    const BLOCKED_CHECK: Duration = Duration::from_millis(30);
    const WAITERS: usize = 8;
    const UPDATES: usize = 1_000;
    const BUSY: &str = "busy";
    const OTHER: &str = "other";

    #[test]
    fn keyed_lock_hands_off_in_registration_order_and_cleans_up() {
        let lock = KeyedLock::new();
        let (entered, observed) = mpsc::channel();
        thread::scope(|scope| {
            let held = lock.lock(BUSY);
            for index in 0..WAITERS {
                let (lock, entered) = (&lock, entered.clone());
                scope.spawn(move || {
                    let _guard = lock.lock(BUSY);
                    entered.send(index).unwrap();
                });
                let deadline = Instant::now() + WAIT;
                while lock.slots.lock().unwrap()[BUSY].len() != index + 1 {
                    assert!(Instant::now() < deadline, "waiter did not register");
                    thread::yield_now();
                }
            }
            let (other_entered, other_observed) = mpsc::channel();
            let other_lock = &lock;
            scope.spawn(move || {
                let _other = other_lock.lock(OTHER);
                other_entered.send(()).unwrap();
            });
            other_observed.recv_timeout(WAIT).unwrap();
            assert!(observed.try_recv().is_err());
            drop(held);
            for expected in 0..WAITERS {
                assert_eq!(observed.recv_timeout(WAIT).unwrap(), expected);
            }
        });
        assert!(lock.active_keys().is_empty());
    }

    #[test]
    fn keyed_lock_releases_during_unwind_and_can_reuse_key() {
        let lock = KeyedLock::new();
        assert!(catch_unwind(|| {
            let _held = lock.lock(BUSY);
            panic!("unwind while holding the key");
        }).is_err());
        assert!(lock.active_keys().is_empty());
        let guard = lock.lock(BUSY);
        assert_eq!(lock.active_keys(), [BUSY]);
        drop(guard);
        assert!(lock.active_keys().is_empty());
    }

    #[test]
    fn file_mutations_serialize_aliases_and_allow_distinct_files() {
        let fixture = crate::storage::tests::RedirectFixture::new("fw-file-mutation");
        let target = fixture.target.join("missing");
        let alias = fixture.link.join(".").join("missing");
        let distinct = fixture.target.join("other");
        let queue = FileMutationQueue::new();
        let key = workspace_path_components(&canonicalize_nearest_ancestor(&target).unwrap());
        let (entered, observed) = mpsc::channel();
        thread::scope(|scope| {
            let held = queue.lock_file(&target).unwrap();
            let entered_alias = entered.clone();
            let queue = &queue;
            scope.spawn(move || {
                queue.with_file_mutation_lock(&alias, || entered_alias.send("alias").map_err(io::Error::other)).unwrap()
            });
            let deadline = Instant::now() + WAIT;
            while queue.files.slots.lock().unwrap()[&key].is_empty() {
                assert!(Instant::now() < deadline, "alias did not register for the held file");
                thread::yield_now();
            }
            scope.spawn(move || {
                queue.with_file_mutation_lock(&distinct, || entered.send("distinct").map_err(io::Error::other)).unwrap()
            });
            assert_eq!(observed.recv_timeout(WAIT).unwrap(), "distinct");
            assert!(observed.try_recv().is_err());
            drop(held);
            assert_eq!(observed.recv_timeout(WAIT).unwrap(), "alias");
        });
        assert!(queue.files.active_keys().is_empty());
    }

    #[test]
    fn file_mutation_keys_normalize_relative_paths() {
        let path = Path::new("future-dir/../future-file");
        let queue = FileMutationQueue::new();
        let held = queue.lock_file(path).unwrap();
        let absolute = std::env::current_dir().unwrap().join("future-file");
        let expected =
            workspace_path_components(&canonicalize_nearest_ancestor(&absolute).unwrap());
        assert_eq!(queue.files.active_keys(), [expected]);
        drop(held);
        assert!(queue.files.active_keys().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_mutation_keys_ignore_case_for_missing_files() {
        let queue = FileMutationQueue::new();
        let expected = {
            let _held = queue.lock_file(Path::new("future-\u{00c9}")).unwrap();
            queue.files.active_keys()
        };
        let _held = queue.lock_file(Path::new("FUTURE-\u{00e9}")).unwrap();
        assert_eq!(queue.files.active_keys(), expected);
    }

    #[test]
    fn file_mutation_lock_releases_on_errors_and_unwind() {
        let queue = FileMutationQueue::new();
        let path = Path::new("future-file");
        assert_eq!(
            queue.with_file_mutation_lock(path, || Err::<(), _>(io::Error::other("error"))).unwrap_err().kind(),
            io::ErrorKind::Other
        );
        assert!(queue.files.active_keys().is_empty());
        assert!(catch_unwind(|| {
            let _ = queue.with_file_mutation_lock::<()>(path, || panic!("mutation unwound"));
        }).is_err());
        assert!(queue.files.active_keys().is_empty());
        assert_eq!(queue.with_file_mutation_lock(path, || Ok("retried")).unwrap(), "retried");
        assert!(queue.files.active_keys().is_empty());
        assert!(
            queue
                .with_file_mutation_lock::<()>(Path::new(""), || panic!("unresolved path"))
                .is_err_and(|err| err.kind() == io::ErrorKind::InvalidInput)
        );
    }

    #[test]
    fn coalescing_worker_replaces_queued_and_active_key_updates() {
        let (processed, seen) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let mut worker = KeyedCoalescingWorker::new(move |&key, value| {
            processed.send((key, value)).unwrap();
            if (key, value) == (BUSY, 0) {
                gate.recv_timeout(WAIT).unwrap();
            }
            Ok::<(), ()>(())
        }).unwrap();
        worker.enqueue(BUSY, 0).unwrap();
        assert_eq!(seen.recv_timeout(WAIT).unwrap(), (BUSY, 0));
        worker.enqueue(OTHER, 0).unwrap();
        thread::scope(|scope| {
            for offset in 0..WAITERS {
                let worker = &worker;
                // Multiple producers contend while the first callback holds the worker.
                scope.spawn(move || {
                    for value in (offset..UPDATES).step_by(WAITERS) {
                        worker.enqueue(BUSY, value).unwrap();
                    }
                });
            }
        });
        worker.enqueue(BUSY, UPDATES).unwrap();
        worker.enqueue(OTHER, UPDATES).unwrap();
        release.send(()).unwrap();
        worker.drain();
        assert_eq!(
            seen.try_iter().collect::<Vec<_>>(),
            [(OTHER, UPDATES), (BUSY, UPDATES)]
        );
        assert_eq!(worker.failure_count(), 0);
        worker.shutdown().unwrap();
        assert_eq!(
            worker.enqueue(BUSY, UPDATES),
            Err(EnqueueError::Closed((BUSY, UPDATES)))
        );
    }

    #[test]
    fn coalescing_drain_key_waits_through_failure_and_pending_value() {
        let (started, seen) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let worker = KeyedCoalescingWorker::new(move |_, value| {
            started.send(value).unwrap();
            gate.recv_timeout(WAIT).unwrap();
            if value == 0 { Err(()) } else { Ok(()) }
        })
        .unwrap();
        worker.enqueue(BUSY, 0).unwrap();
        assert_eq!(seen.recv_timeout(WAIT).unwrap(), 0);
        worker.enqueue(BUSY, 1).unwrap();
        thread::scope(|scope| {
            let (drained, done) = mpsc::channel();
            let worker = &worker;
            scope.spawn(move || {
                worker.drain_key(&BUSY);
                drained.send(()).unwrap();
            });
            assert_eq!(done.recv_timeout(BLOCKED_CHECK), Err(mpsc::RecvTimeoutError::Timeout));
            release.send(()).unwrap();
            assert_eq!(seen.recv_timeout(WAIT).unwrap(), 1);
            assert_eq!(done.recv_timeout(BLOCKED_CHECK), Err(mpsc::RecvTimeoutError::Timeout));
            release.send(()).unwrap();
            done.recv_timeout(WAIT).unwrap();
        });
        worker.drain_key(&OTHER);
        assert_eq!(worker.failure_count(), 1);
    }

    #[test]
    fn bounded_worker_returns_full_item_and_finishes_accepted_work_on_shutdown() {
        let (processed, seen) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let mut worker = DrainableWorker::new(NonZeroUsize::MIN, move |value| {
            processed.send(value).unwrap();
            if value == 0 {
                gate.recv_timeout(WAIT).unwrap();
            }
            Ok::<(), ()>(())
        }).unwrap();
        worker.enqueue(0).unwrap();
        assert_eq!(seen.recv_timeout(WAIT).unwrap(), 0);
        worker.enqueue(1).unwrap();
        assert_eq!(worker.enqueue(2), Err(EnqueueError::Full(2)));
        thread::scope(|scope| {
            let (stopped, done) = mpsc::channel();
            let worker = &mut worker;
            scope.spawn(move || {
                worker.shutdown().unwrap();
                stopped.send(()).unwrap();
            });
            assert_eq!(done.recv_timeout(BLOCKED_CHECK), Err(mpsc::RecvTimeoutError::Timeout));
            release.send(()).unwrap();
            done.recv_timeout(WAIT).unwrap();
        });
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [1]);
        assert_eq!(worker.enqueue(2), Err(EnqueueError::Closed(2)));
        worker.drain();
        worker.shutdown().unwrap();
    }

    #[test]
    fn drainable_worker_skips_errors_and_panics_in_fifo_order() {
        const ERROR: &str = "error";
        const PANIC: &str = "panic";
        const HEALTHY: &str = "healthy";
        let (processed, seen) = mpsc::channel();
        let mut worker = DrainableWorker::new(NonZeroUsize::new(3).unwrap(), move |item| {
            processed.send(item).unwrap();
            match item {
                ERROR => Err(()),
                PANIC => panic!("poison item"),
                _ => Ok(()),
            }
        })
        .unwrap();
        for item in [ERROR, PANIC, HEALTHY] {
            worker.enqueue(item).unwrap();
        }
        worker.drain();
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [ERROR, PANIC, HEALTHY]);
        assert_eq!(worker.failure_count(), 2);
        worker.enqueue(HEALTHY).unwrap();
        worker.shutdown().unwrap();
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [HEALTHY]);
    }

    #[test]
    fn dropping_worker_finishes_work_and_releases_callback() {
        let (processed, seen) = mpsc::channel();
        let worker =
            DrainableWorker::new(NonZeroUsize::MIN, move |value| processed.send(value)).unwrap();
        worker.enqueue(BUSY).unwrap();
        drop(worker);
        assert_eq!(seen.recv_timeout(WAIT).unwrap(), BUSY);
        assert_eq!(seen.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn keyed_lock_and_drop_recover_from_poisoned_slots() {
        let lock = KeyedLock::new();
        let (entered, observed) = mpsc::channel();
        thread::scope(|scope| {
            let held = lock.lock(BUSY);
            scope.spawn(|| {
                let _g = lock.lock(BUSY);
                entered.send(BUSY).unwrap();
            });
            let deadline = Instant::now() + WAIT;
            while lock_unpoisoned(&lock.slots)[BUSY].is_empty() {
                assert!(Instant::now() < deadline, "waiter did not register");
                thread::yield_now();
            }
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _guard = lock_unpoisoned(&lock.slots);
                panic!("poison keyed lock");
            }));
            assert!(lock.slots.is_poisoned());
            assert!(catch_unwind(AssertUnwindSafe(|| drop(held))).is_ok());
            assert_eq!(observed.recv_timeout(WAIT).unwrap(), BUSY);
        });
        assert!(lock.active_keys().is_empty());
        assert!(lock.try_lock(OTHER).is_some());
    }

    fn assert_poisoned_wait<Q: WorkQueue>(
        shared: &WorkerShared<Q>,
        entered: mpsc::Receiver<()>,
        release: mpsc::Sender<()>,
        wait: impl FnOnce() + Send,
    ) {
        entered.recv_timeout(WAIT).unwrap();
        thread::scope(|s| {
            let (tx, done) = mpsc::channel();
            s.spawn(move || {
                wait();
                tx.send(()).unwrap();
            });
            assert!(done.recv_timeout(BLOCKED_CHECK).is_err());
            shared.changed.notify_all();
            assert!(done.recv_timeout(BLOCKED_CHECK).is_err());
            release.send(()).unwrap();
            done.recv_timeout(WAIT).unwrap();
        });
    }

    #[test]
    fn workers_recover_from_poisoned_state_including_drop() {
        let (started, entered) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let drainable = DrainableWorker::new(NonZeroUsize::MIN, move |_| {
            started.send(()).unwrap();
            gate.recv_timeout(WAIT)
        }).unwrap();
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _g = lock_unpoisoned(&drainable.worker.shared.state);
            panic!("poison worker state");
        }));
        assert!(drainable.worker.shared.state.is_poisoned());
        assert_eq!(drainable.failure_count(), 0);
        drainable.enqueue(BUSY).unwrap();
        assert_poisoned_wait(&drainable.worker.shared, entered, release, || drainable.drain());
        assert!(catch_unwind(AssertUnwindSafe(|| drop(drainable))).is_ok());

        let (kstarted, kentered) = mpsc::channel();
        let (krelease, kgate) = mpsc::channel();
        let coalescing = KeyedCoalescingWorker::new(move |_, _| {
            kstarted.send(()).unwrap();
            kgate.recv_timeout(WAIT)
        }).unwrap();
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _g = lock_unpoisoned(&coalescing.worker.shared.state);
            panic!("poison coalescing state");
        }));
        assert!(coalescing.worker.shared.state.is_poisoned());
        coalescing.enqueue(BUSY, 1).unwrap();
        assert_poisoned_wait(&coalescing.worker.shared, kentered, krelease, || {
            coalescing.drain_key(&BUSY);
        });
        assert!(catch_unwind(AssertUnwindSafe(|| drop(coalescing))).is_ok());
    }
}
