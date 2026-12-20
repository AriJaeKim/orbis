//! A worker owns its timeout flag and observes its parent's timeout too.
//! Install only on fresh, single-use worker threads. Synchronous retriever
//! traits and SQLite callbacks can then check cancellation without API changes.
use std::{
    cell::OnceCell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

thread_local! {
    static FLAGS: OnceCell<Vec<Arc<AtomicBool>>> = const { OnceCell::new() };
}

pub(crate) fn cancelled() -> bool {
    FLAGS.with(|flags| {
        flags
            .get()
            .is_some_and(|v| v.iter().any(|flag| flag.load(Ordering::Relaxed)))
    })
}

#[derive(Default)]
pub(super) struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub(super) fn worker(&self) -> impl FnOnce() + use<> {
        let mut inherited = FLAGS.with(|flags| flags.get().cloned().unwrap_or_default());
        inherited.push(self.0.clone());
        move || {
            FLAGS.with(|flags| {
                let _ = flags.set(inherited);
            })
        }
    }

    pub(super) fn signal(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn parent_timeout_interrupts_child_sqlite_without_cancelling_caller() {
    use std::time::{Duration, Instant};
    let parent = Cancel::default();
    let install = parent.worker();
    let child = std::thread::spawn(move || {
        install();
        let child = Cancel::default();
        child.worker()
    })
    .join()
    .unwrap();
    parent.signal();
    std::thread::spawn(move || {
        child();
        assert!(cancelled());
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        crate::rag_sqlite::reset_deadline(&mut db, Instant::now() + Duration::from_secs(5))
            .unwrap();
        let error = db
            .execute_batch(
                "WITH RECURSIVE r(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM r WHERE x<100000)
            SELECT sum(x) FROM r",
            )
            .unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted)
        );
    })
    .join()
    .unwrap();
    assert!(!cancelled());
}
