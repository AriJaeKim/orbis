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
    respond_toggles(&head, Some(store), Some(sessions), at_now(), None, &serde_json::Value::Null)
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
            let written = ContextWrite::apply(&guard, &svc, policy, next, (false, true))?;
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
    fs::remove_file(&store.policy_path).unwrap();
    assert!(svc.context_policy().unwrap().auto_restore_enabled);
}

#[test]
fn context_policy_choice_matching_an_unlocked_managed_default_outlives_it() {
    for (flag, value) in [("auto_restore", false), ("auto_clear", false)] {
        for locked in [false, true] {
            let dir = TempDir::new("context-mirror-default");
            let (store, svc) = services(&dir);
            let path = dir.path().join("sessions/context-policy.json");
            let managed = json!({
                "schema_version": 1, "organization": "Example",
                "settings": {(format!("toggles.{flag}")): {"value":value, "locked":locked}}
            });
            fs::write(&store.policy_path, managed.to_string()).unwrap();
            assert_eq!(parsed_body(&call(&store, &svc, ""))["toggles"][flag], value);
            // An unrelated change records no choice.
            assert_eq!(call(&store, &svc, r#"{"air_gap_mode":true}"#).status, 200);
            assert!(!path.exists());

            let change = json!({(flag): value}).to_string();
            assert_eq!(call(&store, &svc, &change).status, 200, "{flag} locked={locked}");
            // A locked value belongs to the organization, not the user.
            assert_eq!(path.exists(), !locked, "{flag}");
            fs::remove_file(&store.policy_path).unwrap();
            let policy = svc.context_policy().unwrap();
            let kept = if flag == "auto_clear" {
                policy.auto_clear_enabled
            } else {
                policy.auto_restore_enabled
            };
            assert_eq!(kept, locked, "{flag}");
            assert_eq!(parsed_body(&call(&store, &svc, ""))["toggles"][flag], kept);
        }
    }
}

#[test]
fn context_policy_corruption_only_blocks_context_flags() {
    let dir = TempDir::new("context-mirror-corrupt");
    let (store, svc) = services(&dir);
    let hub = ConfigHub::for_store(&store).unwrap();
    // Leave a context change unproven, so its undo is pending at the rollback.
    assert_eq!(call(&store, &svc, r#"{"auto_restore":false}"#).status, 200);
    let path = dir.path().join("sessions/context-policy.json");
    let corrupt = b"{ not json";
    fs::write(&path, corrupt).unwrap();

    let unavailable = |response: Response| {
        let body = parsed_body(&response);
        assert_eq!(response.status, 200, "{body}");
        for flag in ["auto_clear", "auto_restore"] {
            assert_eq!(body["toggles"].get(flag), Some(&Value::Null), "{flag}");
        }
        body
    };
    unavailable(call(&store, &svc, ""));
    let body = unavailable(call(
        &store,
        &svc,
        r#"{"air_gap_mode":true,"provider_pacing":{"claude":{"mode":"burn"}}}"#,
    ));
    assert_eq!(body["toggles"]["air_gap_mode"], true);
    let saved = store.load().unwrap();
    assert!(saved.air_gap_mode && saved.provider_pacing.contains_key("claude"));

    let before = fs::read(store.path()).unwrap();
    for change in [
        r#"{"auto_clear":true}"#,
        r#"{"auto_restore":true}"#,
        r#"{"auto_restore":true,"air_gap_mode":false}"#,
    ] {
        let response = call(&store, &svc, change);
        assert_eq!(response.status, 503, "{change}");
        assert_eq!(parsed_body(&response)["error"]["code"], "context_policy_unavailable");
    }
    assert_eq!(fs::read(store.path()).unwrap(), before);
    assert_eq!(call(&store, &svc, r#"{"token_cache_economics_enabled":true}"#).status, 200);
    assert!(fail_canary(&hub), "a corrupt policy must not block the safety rollback");
    assert!(!store.load().unwrap().token_cache_economics_enabled);
    assert_eq!(fs::read(&path).unwrap(), corrupt);
}

#[test]
fn context_policy_locked_sibling_preserves_legacy_opt_out_after_unlock() {
    for (locked, initial_clear, change, expected_restore) in [
        ("auto_restore", true, r#"{"auto_clear":false}"#, false),
        ("auto_clear", false, r#"{"auto_restore":true}"#, true),
    ] {
        let dir = TempDir::new("context-mirror-legacy-lock");
        let (store, svc) = services(&dir);
        let path = dir.path().join("sessions/context-policy.json");
        let old = json!({
            "schema_version": 1,
            "context_policy": {
                "auto_compact_enabled": false, "auto_compact_threshold_pct": 85,
                "auto_clear_enabled": initial_clear, "auto_clear_trigger": "after_task_handoff",
                "context_window_k_tokens": null
            }
        });
        fs::write(&path, old.to_string()).unwrap();
        let managed = json!({
            "schema_version": 1, "organization": "Example",
            "settings": {(format!("toggles.{locked}")): {"value":true, "locked":true}}
        });
        fs::write(&store.policy_path, managed.to_string()).unwrap();
        let result = call(&store, &svc, change);
        assert_eq!(result.status, 200, "{:?}", parsed_body(&result));
        let toggles = &parsed_body(&result)["toggles"];
        assert_eq!(toggles["auto_clear"], locked == "auto_clear");
        assert_eq!(toggles["auto_restore"], true);

        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let local = &saved["context_policy"];
        assert_eq!(local["auto_clear_enabled"], false);
        assert_eq!(local["auto_restore_enabled"], expected_restore);
        assert_eq!(local["auto_bookmark_enabled"], false);
        assert!(local.get("managed_auto_restore").is_none());
        assert!(local.get("managed_auto_clear").is_none());
        fs::remove_file(&store.policy_path).unwrap();
        let policy = svc.context_policy().unwrap();
        assert!(!policy.auto_clear_enabled);
        assert_eq!(policy.auto_restore_enabled, expected_restore);
        let toggles = &parsed_body(&call(&store, &svc, ""))["toggles"];
        assert_eq!(toggles["auto_clear"], false);
        assert_eq!(toggles["auto_restore"], expected_restore);
    }
}

#[test]
fn context_policy_managed_locks_mask_thread_overrides_and_reject_conflicting_edits() {
    use crate::threads::{StoreError, ThreadKey, profile::effective_policy};

    let dir = TempDir::new("context-mirror-thread-lock");
    let (store, svc) = services(&dir);
    let threads = svc.thread_store();
    let guard = threads.lock().unwrap();
    let key = ThreadKey::parse("main-console").unwrap();
    let patch = |overrides: Value| {
        let update = serde_json::from_value(json!({"overrides": overrides})).unwrap();
        guard.patch_thread_profile(&key, update, at_now())
    };
    let saved = patch(json!({"auto_clear_enabled":true, "auto_restore_enabled":false})).unwrap();
    let managed = json!({
        "schema_version": 1, "organization": "Example",
        "settings": {
            "toggles.auto_clear": {"value":false, "locked":true},
            "toggles.auto_restore": {"value":true, "locked":true}
        }
    });
    fs::write(&store.policy_path, managed.to_string()).unwrap();
    let global = guard.context_policy().unwrap();
    let resolved = effective_policy(&global, Some(&saved));
    assert!(resolved.overridden_fields.is_empty());
    let active = guard.thread_context_policy(key.as_str()).unwrap();
    assert!(!active.auto_clear_enabled && active.auto_restore_enabled);
    for change in [
        json!({"auto_clear_enabled":true}),
        json!({"auto_restore_enabled":false}),
    ] {
        assert!(matches!(
            patch(change),
            Err(StoreError::InvalidInput(message)) if message == "managed_setting_locked"
        ));
    }
    assert_eq!(guard.thread_profile(&key).unwrap().revision, saved.revision);
    patch(json!({"auto_bookmark_enabled":false})).unwrap();
    fs::remove_file(&store.policy_path).unwrap();
    let local = guard.thread_context_policy(key.as_str()).unwrap();
    assert!(local.auto_clear_enabled && !local.auto_restore_enabled);
    assert!(!local.auto_bookmark_enabled);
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
