use super::*;

#[test]
fn pre_start_receipts_preserve_the_prior_bookmark_until_confirmed() {
    for action in [
        ThreadContextAction::ClearAndRestore,
        ThreadContextAction::ClearContext,
    ] {
        for status in ["preparing", "starting"] {
            for terminal in ["failed", "cancelled", "completed"] {
                let (dir, db, threads) = lost_setup();
                let key = ThreadKey::parse("t3:mcp:1").unwrap();
                let now = Utc::now();
                let store = ThreadStore::open(dir.path()).unwrap();
                let (before, prior) = store.load_bookmark_with_profile(&key).unwrap();
                let mut result = response(action);
                let pending = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
                    let mut data = started();
                    data["status"] = json!(status);
                    Ok(data)
                });
                assert_eq!(pending.unwrap_err().status, 409);
                assert!(result.run_id.is_none() && result.bookmark_sha256.is_none());
                let (profile, current) = store.load_bookmark_with_profile(&key).unwrap();
                assert_eq!(current, prior);
                assert_eq!(profile.runtime, before.runtime);
                assert_eq!(
                    profile.pending_t3_context.unwrap().run_id.as_deref(),
                    Some("r:1")
                );
                db.execute(
                    "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1',?1,4,'r:1','{}',2)",
                    [terminal],
                ).unwrap();
                let reopened = ThreadStore::open(dir.path()).unwrap();
                reconcile(dir.path(), "mcp:1", &reopened, &key, now).unwrap();
                let (profile, current) = reopened.load_bookmark_with_profile(&key).unwrap();
                assert!(profile.pending_t3_context.is_none());
                if terminal == "completed" {
                    assert_ne!(current, prior);
                    assert!(profile.runtime.last_clear.is_some());
                    assert_eq!(
                        profile.runtime.last_restore_sha.is_some(),
                        action == ThreadContextAction::ClearAndRestore
                    );
                } else {
                    assert_eq!(current, prior);
                    assert_eq!(profile.runtime, before.runtime);
                }
            }
        }
    }
}
