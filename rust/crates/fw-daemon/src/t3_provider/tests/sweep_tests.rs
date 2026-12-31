use super::*;
use std::time::{Duration, Instant};

#[test]
fn a_home_orphaned_after_startup_is_swept_while_a_locked_one_stays() {
    assert!(SWEEP_EVERY >= Duration::from_secs(10 * 60));
    assert!(SWEEP_EVERY <= Duration::from_secs(15 * 60));
    let tmp = TempDir::new("t3-periodic-sweep");
    let active = PrivateHome::create(tmp.path(), "agy").unwrap();
    put(&active.path().join("auth.json"), CODEX);
    let sweep = sweep_periodically(tmp.path().to_owned(), Duration::from_millis(50));
    sweep.wait_first(Duration::from_secs(10)).unwrap();

    // What a killed run leaves behind, after the startup sweep already finished.
    let parent = active.path().parent().unwrap();
    let orphan = parent.join(format!(".orbis-cli-{}", storage::nonce().unwrap()));
    put(&orphan.join("antigravity-oauth-token"), b"fixture");
    let deadline = Instant::now() + Duration::from_secs(10);
    while orphan.exists() {
        assert!(Instant::now() < deadline, "the orphan was never swept");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(active.path().join("auth.json").exists());
    assert!(storage::is_locked(&active.path().with_extension("lock")).unwrap());
}
