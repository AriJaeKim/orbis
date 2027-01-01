use super::*;

#[test]
fn delegate_scan_releases_session_store_before_visiting_files() {
    let root = crate::storage::tests::TempDir::new("burn-store");
    let store = crate::threads::ThreadStore::open(root.path()).unwrap();
    std::fs::write(root.path().join("sessions/delegates/.fw-test.tmp"), b"").unwrap();
    let svc = SessionService::without_runner(store);
    let mut visited = false;
    let complete = scan_workers(&svc, || {
        visited = true;
        assert!(svc.thread_store().try_lock().is_ok());
        true
    }, |_| true);
    assert!(visited);
    assert_eq!(complete, Some(true));
}
