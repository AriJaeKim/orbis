use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

#[test]
fn expires_without_another_request_and_retries_a_failed_cold_load() {
    assert_eq!(ONNX_IDLE_UNLOAD_SECS, 120);
    struct Model(usize, mpsc::Sender<usize>);
    impl Drop for Model {
        fn drop(&mut self) {
            let _ = self.1.send(self.0);
        }
    }
    let (tx, rx) = mpsc::channel();
    let count = AtomicUsize::new(0);
    let idle = Idle::new(Duration::from_millis(35), move || {
        let n = count.fetch_add(1, Ordering::SeqCst);
        (n != 1).then(|| Model(n, tx.clone()))
    })
    .unwrap();
    assert!(!idle.needs_reload());
    idle.with(|m| {
        assert!(!idle.needs_reload());
        std::thread::sleep(Duration::from_millis(55));
        assert_eq!(m.0, 0);
        assert!(rx.try_recv().is_err());
    })
    .unwrap();
    assert_eq!(idle.with(|m| m.0), Some(0));
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    // Drop sends while the eviction thread still holds the lock.
    drop(idle.slot.lock().unwrap());
    assert!(idle.needs_reload());
    assert_eq!(idle.with(|m| m.0), None);
    assert!(idle.needs_reload());
    assert_eq!(idle.with(|m| m.0), Some(2));
}

#[test]
fn try_with_reports_busy_while_locked_and_reloads_after_eviction() {
    let (tx, rx) = mpsc::channel();
    let count = AtomicUsize::new(0);
    struct Model(usize, mpsc::Sender<usize>);
    impl Drop for Model {
        fn drop(&mut self) {
            let _ = self.1.send(self.0);
        }
    }
    let idle = Idle::new(Duration::from_millis(35), move || {
        Some(Model(count.fetch_add(1, Ordering::SeqCst), tx.clone()))
    })
    .unwrap();
    idle.with_lock_held_for_test(|| {
        assert_eq!(idle.try_with(|m| m.0), Err(TryWithError::Busy));
    });
    assert_eq!(idle.try_with(|m| m.0), Ok(0));
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    drop(idle.slot.lock().unwrap());
    assert!(idle.needs_reload());
    assert_eq!(idle.try_with(|m| m.0), Ok(1));
}
