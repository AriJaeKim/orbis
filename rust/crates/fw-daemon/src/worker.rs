//! Background reads that must never hold up the heartbeat: a slow or hung source
//! only leaves its last result to age.
use crate::clock::epoch_now;
use std::{
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

/// The latest result of a repeating job, with the Unix time it finished.
type Slot<T> = Arc<(Mutex<Option<(f64, Arc<T>)>>, Condvar)>;

/// Stop latch paired with a condvar so idle workers sleep with zero periodic
/// wakeups and exit immediately when dropped.
type StopGate = Arc<(Mutex<bool>, Condvar)>;

pub(crate) struct Worker<T> {
    slot: Slot<T>,
    stop: StopGate,
}

impl<T: Send + Sync + 'static> Worker<T> {
    /// Run `job` on its own thread, again `every` after each start, until dropped.
    /// If the thread cannot start, no result ever arrives.
    pub(crate) fn spawn(
        name: &str,
        every: Duration,
        mut job: impl FnMut() -> T + Send + 'static,
    ) -> Self {
        let slot: Slot<T> = Arc::new((Mutex::new(None), Condvar::new()));
        let stop: StopGate = Arc::new((Mutex::new(false), Condvar::new()));
        let (out, gate) = (slot.clone(), stop.clone());
        let _ = thread::Builder::new().name(name.to_owned()).spawn(move || {
            loop {
                if gate.0.lock().is_ok_and(|stopped| *stopped) {
                    break;
                }
                let started = Instant::now();
                let value = job();
                if let Ok(mut guard) = out.0.lock() {
                    *guard = Some((epoch_now(), Arc::new(value)));
                    out.1.notify_all();
                }
                let Ok(mut stopped) = gate.0.lock() else {
                    break;
                };
                while !*stopped {
                    let Some(remaining) = every.checked_sub(started.elapsed()) else {
                        break;
                    };
                    if remaining.is_zero() {
                        break;
                    }
                    match gate.1.wait_timeout(stopped, remaining) {
                        Ok((guard, _)) => stopped = guard,
                        Err(_) => return,
                    }
                }
                if *stopped {
                    break;
                }
            }
        });
        Self { slot, stop }
    }

    /// The most recent result and when it finished; `None` before the first one.
    pub(crate) fn latest(&self) -> Option<(f64, Arc<T>)> {
        self.slot.0.lock().ok()?.clone()
    }

    /// [`Self::latest`], waiting up to `timeout` for the first result.
    pub(crate) fn wait_first(&self, timeout: Duration) -> Option<(f64, Arc<T>)> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.slot.0.lock().ok()?;
        loop {
            if let Some(found) = guard.clone() {
                return Some(found);
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            if remaining.is_zero() {
                return None;
            }
            guard = self.slot.1.wait_timeout(guard, remaining).ok()?.0;
        }
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        if let Ok(mut stopped) = self.stop.0.lock() {
            *stopped = true;
            self.stop.1.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn repeats_the_job_and_keeps_the_latest_result() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let worker = Worker::spawn("fw-test-worker", Duration::from_millis(5), move || {
            counter.fetch_add(1, Ordering::Relaxed) + 1
        });
        let (at, first) = worker
            .wait_first(Duration::from_secs(5))
            .expect("first result");
        assert!(*first >= 1 && at > 0.0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.latest().is_some_and(|(_, n)| *n < 3) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(worker.latest().is_some_and(|(_, n)| *n >= 3));
        drop(worker);
        // Dropped: the job stops being scheduled.
        thread::sleep(Duration::from_millis(100));
        let settled = runs.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(runs.load(Ordering::Relaxed), settled);
    }

    #[test]
    fn a_slow_job_leaves_no_result_instead_of_blocking() {
        let worker = Worker::spawn("fw-test-slow", Duration::from_secs(60), || {
            thread::sleep(Duration::from_millis(300));
            7
        });
        assert!(worker.latest().is_none());
        assert!(worker.wait_first(Duration::from_millis(20)).is_none());
        assert_eq!(*worker.wait_first(Duration::from_secs(5)).unwrap().1, 7);
    }

    #[test]
    fn drop_wakes_sleeping_worker_immediately() {
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        let exited_worker = exited.clone();
        struct SignalOnDrop(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for SignalOnDrop {
            fn drop(&mut self) {
                if let Ok(mut done) = self.0.0.lock() {
                    *done = true;
                    self.0.1.notify_all();
                }
            }
        }
        let guard = SignalOnDrop(exited_worker);
        let worker = Worker::spawn("fw-test-drop-wake", Duration::from_secs(60), move || {
            let _keep_alive = &guard;
            1usize
        });
        assert_eq!(*worker.wait_first(Duration::from_secs(5)).unwrap().1, 1);
        let dropped_at = Instant::now();
        drop(worker);
        let (lock, cvar) = &*exited;
        let done = lock.lock().unwrap();
        let (done, _) = cvar
            .wait_timeout_while(done, Duration::from_secs(2), |finished| !*finished)
            .unwrap();
        assert!(*done, "worker thread did not exit promptly after drop");
        assert!(
            dropped_at.elapsed() < Duration::from_secs(2),
            "worker thread should wake immediately on drop"
        );
    }
}
