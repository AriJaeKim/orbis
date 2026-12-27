use super::*;
use runtime::{outbox, wake};

#[test]
fn restart_retries_all_256_cancels_and_keeps_unacknowledged_entries() {
    let dir = TempDir::new("cancel-outbox");
    let root = dir.path();
    for n in 0..256 {
        let mut mirror = record();
        mirror.originated_here = true;
        mirror.checkpoint.source_thread_id = format!("thread-{n}");
        persist(root, mirror.clone());
        outbox::enqueue(root, A, &mirror).unwrap();
    }
    assert!(load(root).unwrap().is_empty());
    assert!(!outbox::deliver(root, A, None, |_, _| false).unwrap());
    assert_eq!(outbox::read(root).unwrap().len(), 256);
    assert!(!outbox::deliver(root, C, None, |_, _| panic!()).unwrap());
    let mut delivered = std::collections::HashSet::new();
    assert!(
        outbox::deliver(root, A, None, |peer, cancel| {
            assert_eq!(peer, B);
            assert_eq!(cancel.epoch, 7);
            if cancel.source_thread_id == "thread-0" {
                return false;
            }
            delivered.insert(cancel.source_thread_id)
        })
        .unwrap()
    );
    assert_eq!(delivered.len(), 255);
    assert_eq!(outbox::read(root).unwrap().len(), 1);
    assert!(
        outbox::deliver(root, A, None, |_, c| {
            assert_eq!(c.source_thread_id, "thread-0");
            true
        })
        .unwrap()
    );
    assert!(outbox::read(root).unwrap().is_empty());
}

#[test]
fn interrupted_forget_never_cancels_an_active_source() {
    let dir = TempDir::new("cancel-interrupted");
    let root = dir.path();
    let mut r = record();
    r.originated_here = true;
    persist(root, r.clone());
    outbox::enqueue(root, A, &r).unwrap();
    persist(root, r);
    assert!(!outbox::deliver(root, A, None, |_, _| panic!()).unwrap());
    assert_eq!(outbox::read(root).unwrap().len(), 1);
}

#[test]
fn release_wakes_resume_worker_within_three_seconds_even_before_wait() {
    let before = wake::generation();
    let started = std::time::Instant::now();
    wake::signal();
    assert_ne!(wake::wait(before), before);
    let before = wake::generation();
    let worker = std::thread::spawn(move || wake::wait(before));
    wake::signal();
    assert_ne!(worker.join().unwrap(), before);
    assert!(started.elapsed() <= std::time::Duration::from_secs(3));
}
