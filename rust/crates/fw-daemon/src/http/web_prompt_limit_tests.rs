use super::*;
use crate::toggles::TogglePatch;

fn set_streams(store: &ToggleStore, streams: u32) {
    let mut patch = TogglePatch::default();
    patch.engine_settings.get_or_insert_default().parallel_streams =
        std::num::NonZeroU32::new(streams);
    store.apply_patch(&patch, 1).unwrap();
}

#[test]
fn prompt_admission_observes_parallel_streams_and_never_exceeds_thirty() {
    let root = crate::storage::tests::temp_root("prompt-admission");
    let threads = crate::threads::ThreadStore::open(&root).unwrap();
    let store = ToggleStore::new(&root);
    assert_eq!(web_prompt_limit(None), Ok(8));
    assert_eq!(web_prompt_limit(Some(&store)), Ok(8));
    set_streams(&store, 30);
    let limit = web_prompt_limit(Some(&store)).unwrap();
    assert_eq!(limit, 30);
    let counter = Arc::new(AtomicUsize::new(0));
    let mut held: Vec<_> = (0..30)
        .map(|_| {
            (
                try_acquire_slot(&counter, limit).unwrap(),
                threads.try_lock_console_slot(limit).unwrap().unwrap(),
            )
        })
        .collect();
    assert!(try_acquire_slot(&counter, limit).is_none());
    assert!(threads.try_lock_console_slot(limit).unwrap().is_none());
    held.pop();
    assert!(try_acquire_slot(&counter, limit).is_some());
    assert!(threads.try_lock_console_slot(limit).unwrap().is_some());
    set_streams(&store, 2);
    let lower = web_prompt_limit(Some(&store)).unwrap();
    assert_eq!(lower, 2);
    assert!(try_acquire_slot(&counter, lower).is_none());
    drop(held);
    assert_eq!(counter.load(Ordering::Acquire), 0);
    set_streams(&store, 100);
    assert_eq!(web_prompt_limit(Some(&store)), Ok(30));
    drop(threads);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn prompt_admission_never_guesses_the_limit_when_the_store_is_corrupt() {
    let root = crate::storage::tests::temp_root("prompt-admission-invalid");
    std::fs::create_dir_all(&root).unwrap();
    let store = ToggleStore::new(&root);
    std::fs::write(store.path(), b"bad").unwrap();
    assert_eq!(web_prompt_limit(Some(&store)), Err("pacing_settings_unavailable"));
    std::fs::remove_dir_all(root).unwrap();
}
