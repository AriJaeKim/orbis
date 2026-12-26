use super::*;
use crate::{runner::SessionService, storage::tests::TempDir, threads::ThreadStore};

fn services(dir: &TempDir) -> (ToggleStore, SessionService) {
    let mut store = ToggleStore::new(dir.path());
    store.policy_path = dir.path().join("managed.json");
    let mut threads = ThreadStore::open(dir.path()).unwrap();
    threads.managed_policy_path = store.policy_path.clone();
    let sessions =
        SessionService::without_runner(threads).with_policy_host_home(dir.path().to_owned());
    (store, sessions)
}

fn call(store: &ToggleStore, sessions: &SessionService, body: &str) -> Response {
    let headers = format!(
        "Content-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    let raw = req_bytes(
        if body.is_empty() { "GET" } else { "PATCH" },
        TOGGLES_PATH,
        &headers,
        body.as_bytes(),
    );
    let head = crate::http::parse_head(&raw).unwrap();
    respond_toggles(&head, Some(store), Some(sessions), at_now(), None)
}

fn fail_canary(hub: &ConfigHub) -> bool {
    (0..3).any(|_| hub.report_fault(Instant::now(), 2).unwrap())
}

fn conflict(dir: &TempDir) {
    fs::create_dir_all(dir.path().join(".claude")).unwrap();
    fs::write(
        dir.path().join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"155000"}}"#,
    )
    .unwrap();
}

#[test]
fn context_policy_mirror_uses_explicit_home_and_maps_validation_to_bad_request() {
    let dir = TempDir::new("context-mirror-home");
    let (store, svc) = services(&dir);
    conflict(&dir);
    let result = call(&store, &svc, r#"{"auto_restore":false}"#);
    assert_eq!(result.status, 400, "{:?}", parsed_body(&result));
    assert!(svc.context_policy().unwrap().auto_restore_enabled);
    assert!(!store.path().exists());
}

#[test]
fn context_policy_failed_toggle_write_restores_exact_bytes_or_absence() {
    for existing in [false, true] {
        let dir = TempDir::new("context-mirror-failed-commit");
        let (store, svc) = services(&dir);
        let path = dir.path().join("sessions/context-policy.json");
        if existing {
            svc.set_context_policy(Default::default()).unwrap();
            let mut raw = fs::read(&path).unwrap();
            raw.extend_from_slice(b"\n  ");
            fs::write(&path, raw).unwrap();
        }
        let before = fs::read(&path).ok();
        let threads = svc.thread_store();
        let guard = threads.lock().unwrap();
        let policy = guard.context_policy().unwrap();
        let patch = parse_toggle_patch(br#"{"auto_restore":false}"#).unwrap();
        let result = store.apply_patch_with_mirror(&patch, 1, |next| {
            let written = ContextWrite::apply(&guard, &svc, policy, next)?;
            assert!(!guard.context_policy().unwrap().auto_restore_enabled);
            // Another writer changes the revision, and the old policy would
            // now fail validation. Restoring it is a byte-for-byte undo.
            conflict(&dir);
            fs::write(store.path(), serde_json::to_vec(next).unwrap()).unwrap();
            Ok(Some(written))
        });
        assert_eq!(result, Err(ToggleError::StoreUnavailable));
        assert_eq!(fs::read(&path).ok(), before);
        assert!(guard.context_policy().unwrap().auto_restore_enabled);
    }
}

#[test]
fn context_policy_canary_undo_spans_unproven_patches_and_preserves_later_edits() {
    for edited in [false, true] {
        let dir = TempDir::new("context-mirror-canary");
        let (store, svc) = services(&dir);
        let hub = ConfigHub::for_store(&store).unwrap();
        let path = dir.path().join("sessions/context-policy.json");
        assert_eq!(call(&store, &svc, r#"{"auto_restore":false}"#).status, 200);
        assert_eq!(call(&store, &svc, r#"{"auto_clear":false}"#).status, 200);
        assert_eq!(call(&store, &svc, r#"{"air_gap_mode":true}"#).status, 200);
        if edited {
            let mut current = svc.context_policy().unwrap();
            current.auto_restore_enabled = true;
            current.auto_clear_threshold_pct = Some(50);
            svc.set_context_policy(current).unwrap();
        }
        conflict(&dir);
        assert!(fail_canary(&hub));
        let restored = svc.context_policy().unwrap();
        assert!(restored.auto_restore_enabled);
        assert_eq!(restored.auto_clear_enabled, !edited);
        assert_eq!(path.exists(), edited);
        if edited {
            assert_eq!(restored.auto_clear_threshold_pct, Some(50));
        }
        let disk = store.load().unwrap();
        assert_eq!(hub.snapshot().toggles, disk);
        assert_eq!(disk.auto_clear, restored.auto_clear_enabled);
        assert_eq!(disk.auto_restore, restored.auto_restore_enabled);
        assert!(disk.air_gap_mode);
    }
}

#[test]
fn context_policy_managed_flags_control_get_runtime_and_locked_sibling() {
    let dir = TempDir::new("context-mirror-managed");
    let (store, svc) = services(&dir);
    svc.set_context_policy(Default::default()).unwrap();
    fs::write(
        &store.policy_path,
        json!({
            "schema_version":1, "organization":"Example",
            "settings":{"toggles.auto_restore":{"value":false,"locked":true}}
        })
        .to_string(),
    )
    .unwrap();
    assert!(!svc.context_policy().unwrap().auto_restore_enabled);
    assert_eq!(
        parsed_body(&call(&store, &svc, ""))["toggles"]["auto_restore"],
        false
    );
    assert_eq!(call(&store, &svc, r#"{"auto_restore":true}"#).status, 403);
    assert!(svc.set_context_policy(Default::default()).is_err());
    assert_eq!(call(&store, &svc, r#"{"auto_clear":false}"#).status, 200);
    assert!(!store.load().unwrap().auto_restore);
    let effective = svc.context_policy().unwrap();
    assert!(!effective.auto_clear_enabled && !effective.auto_restore_enabled);
}

#[test]
fn context_policy_get_never_splits_a_concurrent_patch() {
    let dir = TempDir::new("context-mirror-concurrent");
    let (store, svc) = services(&dir);
    let write = |enabled| {
        let patch = json!({"auto_restore":enabled, "air_gap_mode":enabled}).to_string();
        assert_eq!(call(&store, &svc, &patch).status, 200);
    };
    write(true);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            for index in 0..16 {
                write(index % 2 == 1);
            }
        });
        for _ in 0..32 {
            let snapshot = call(&store, &svc, "");
            assert_eq!(snapshot.status, 200);
            let toggles = &parsed_body(&snapshot)["toggles"];
            assert_eq!(toggles["auto_restore"], toggles["air_gap_mode"]);
        }
        writer.join().unwrap();
    });
}

#[test]
fn context_policy_repeated_choice_does_not_revive_stale_toggles_on_panic() {
    let dir = TempDir::new("context-mirror-repeat");
    let (store, svc) = services(&dir);
    let hub = ConfigHub::for_store(&store).unwrap();
    assert!(svc.context_policy().unwrap().auto_restore_enabled);
    let patch = r#"{"auto_restore":true,"token_cache_economics_enabled":true}"#;
    assert_eq!(call(&store, &svc, patch).status, 200);
    assert!(fail_canary(&hub));
    assert!(!hub.snapshot().toggles.token_cache_economics_enabled);
    assert!(hub.snapshot().toggles.auto_restore);
    assert!(store.load().unwrap().auto_restore);
    assert!(!dir.path().join("sessions/context-policy.json").exists());
}
