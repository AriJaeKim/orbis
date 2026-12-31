use crate::{
    context_policy::{ContextPolicy, POLICY_SCHEMA},
    threads::{STORE_SCHEMA_VERSION, StoreError, ThreadKey, ThreadStore},
};
use chrono::Utc;
use serde_json::{Value, json};
use std::fs;

fn write_legacy_v2_policy(dir: &std::path::Path) -> std::path::PathBuf {
    let sessions = dir.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let policy_path = sessions.join("context-policy.json");
    let doc = json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "context_policy": {
            "schema_version": 2,
            "auto_compact_enabled": true,
            "auto_compact_threshold_pct": 85,
            "auto_clear_enabled": true,
            "auto_clear_trigger": "after_task_handoff",
            "auto_clear_threshold_pct": 95,
            "compact_rearm_pct": 60,
            "auto_compact_threshold_tokens": 150_000,
            "auto_clear_threshold_tokens": 180_000,
            "context_window_k_tokens": null
        }
    });
    fs::write(&policy_path, serde_json::to_vec(&doc).unwrap()).unwrap();
    policy_path
}

fn seed_legacy_profile(store: &ThreadStore, name: &str, clear_tok: u64, compact_tok: u64) -> (ThreadKey, std::path::PathBuf, Vec<u8>, u64) {
    let key = ThreadKey::parse(name).unwrap();
    let base = store.update_thread_runtime(&key, Utc::now(), |_| {}).unwrap();
    let mut raw = json!(base);
    raw["overrides"] = json!({
        "auto_compact_threshold_tokens": compact_tok,
        "auto_clear_threshold_tokens": clear_tok,
    });
    let path = store
        .state_dir()
        .join("sessions/profiles")
        .join(format!("{}.json", key.storage_key()));
    let bytes = serde_json::to_vec(&raw).unwrap();
    fs::write(&path, &bytes).unwrap();
    (key, path, bytes, base.revision)
}

#[test]
fn migrate_legacy_policy_leaves_current_and_future_schema_unchanged() {
    let mut current = ContextPolicy {
        schema_version: POLICY_SCHEMA,
        auto_compact_threshold_pct: 80,
        auto_clear_threshold_pct: Some(95),
        ..Default::default()
    };
    let (after_v3, changed_v3) = current.clone().migrate_legacy();
    assert!(!changed_v3);
    assert_eq!(after_v3, current);

    current.schema_version = POLICY_SCHEMA + 1;
    let (after_v4, changed_v4) = current.clone().migrate_legacy();
    assert!(!changed_v4);
    assert_eq!(after_v4, current);
}

#[test]
fn set_context_policy_preserves_newer_schema_and_fields_without_migrating_profiles() {
    let cases = [
        (
            "future-envelope",
            json!({
                "schema_version": STORE_SCHEMA_VERSION + 1,
                "context_policy": ContextPolicy::default(),
            }),
            "newer",
        ),
        (
            "future-policy-schema",
            json!({
                "schema_version": STORE_SCHEMA_VERSION,
                "context_policy": {
                    "schema_version": POLICY_SCHEMA + 1,
                    "auto_compact_enabled": true,
                    "auto_compact_threshold_pct": 85,
                    "auto_clear_enabled": true,
                    "auto_clear_trigger": "after_task_handoff",
                    "context_window_k_tokens": null,
                    "future_flag": true
                }
            }),
            "newer",
        ),
        (
            "unknown-envelope-field",
            json!({
                "schema_version": STORE_SCHEMA_VERSION,
                "context_policy": ContextPolicy::default(),
                "future_meta": { "source": "v4" }
            }),
            "newer",
        ),
        (
            "unknown-policy-field",
            json!({
                "schema_version": STORE_SCHEMA_VERSION,
                "context_policy": {
                    "schema_version": POLICY_SCHEMA,
                    "auto_compact_enabled": true,
                    "auto_compact_threshold_pct": 85,
                    "auto_clear_enabled": true,
                    "auto_clear_trigger": "after_task_handoff",
                    "context_window_k_tokens": null,
                    "future_policy_setting": 42
                }
            }),
            "unknown field",
        ),
    ];

    for (label, doc, expected_msg) in cases {
        let dir = crate::storage::tests::TempDir::new(label);
        let store = ThreadStore::open(dir.path()).unwrap();
        let (_, profile_path, profile_bytes, _) =
            seed_legacy_profile(&store, "legacy-thread", 190_000, 150_000);
        let policy_path = dir.path().join("sessions/context-policy.json");
        let saved_bytes = serde_json::to_vec(&doc).unwrap();
        fs::write(&policy_path, &saved_bytes).unwrap();

        let err = store.set_context_policy(ContextPolicy::default()).unwrap_err();
        assert!(matches!(err, StoreError::Corrupt(_)), "{label}: {err:?}");
        assert!(err.to_string().contains(expected_msg), "{label}: {err}");
        assert_eq!(fs::read(&policy_path).unwrap(), saved_bytes, "{label}");
        assert_eq!(fs::read(&profile_path).unwrap(), profile_bytes, "{label}");
        assert!(!store.v3_upgrade_journal_path().exists(), "{label}");
    }
}

#[test]
fn thread_profile_does_not_rewrite_overrides_when_global_policy_is_newer() {
    let dir = crate::storage::tests::TempDir::new("newer-global-profile-read");
    let store = ThreadStore::open(dir.path()).unwrap();
    let (key, _, _, _) = seed_legacy_profile(&store, "keep-overrides", 190_000, 150_000);
    let doc = json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "context_policy": {
            "schema_version": POLICY_SCHEMA + 1,
            "auto_compact_enabled": true,
            "auto_compact_threshold_pct": 85,
            "auto_clear_enabled": true,
            "auto_clear_trigger": "after_task_handoff",
            "context_window_k_tokens": null
        }
    });
    fs::write(
        dir.path().join("sessions/context-policy.json"),
        serde_json::to_vec(&doc).unwrap(),
    )
    .unwrap();

    let loaded = store.thread_profile(&key).unwrap();
    assert_eq!(loaded.overrides.auto_clear_threshold_tokens, Some(190_000));
    assert_eq!(loaded.overrides.auto_compact_threshold_tokens, Some(150_000));
}

#[test]
fn multi_profile_oversized_legacy_upgrade_leaves_all_files_unchanged() {
    let dir = crate::storage::tests::TempDir::new("multi-oversized-v3");
    let store = ThreadStore::open(dir.path()).unwrap();
    let policy_path = write_legacy_v2_policy(dir.path());
    let policy_before = fs::read(&policy_path).unwrap();

    let (_, p1_path, p1_bytes, _) = seed_legacy_profile(&store, "aaa-fits", 190_000, 150_000);
    let (p2_key, p2_path, _, _) = seed_legacy_profile(&store, "zzz-oversized", 190_000, 150_000);
    let mut raw: Value = serde_json::from_slice(&fs::read(&p2_path).unwrap()).unwrap();
    raw["overrides"] = json!({ "auto_clear_threshold_tokens": 190_000 });
    raw["bindings"]["role"] = json!("");
    let padding = 64 * 1024 - raw.to_string().len();
    raw["bindings"]["role"] = json!("r".repeat(padding));
    let p2_bytes = raw.to_string().into_bytes();
    fs::write(&p2_path, &p2_bytes).unwrap();
    assert!(store.thread_profile(&p2_key).is_ok());

    let first_v3 = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };
    let err = store.set_context_policy(first_v3).unwrap_err();
    assert!(err.to_string().contains("profile too large"), "{err}");
    assert_eq!(fs::read(&p1_path).unwrap(), p1_bytes);
    assert_eq!(fs::read(&p2_path).unwrap(), p2_bytes);
    assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
    assert!(!store.v3_upgrade_journal_path().exists());
}

#[test]
fn interrupted_v3_upgrade_recovers_atomically_on_reopen_without_split_state() {
    use crate::threads::V3UpgradeFailAt;

    for stage in [
        V3UpgradeFailAt::AfterJournal,
        V3UpgradeFailAt::AfterFirstProfile,
        V3UpgradeFailAt::BeforePolicy,
    ] {
        let dir = crate::storage::tests::TempDir::new("interrupted-v3-upgrade");
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        let policy_before = fs::read(&policy_path).unwrap();
        let (k1, _, _, rev1) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);
        let (k2, _, _, rev2) = seed_legacy_profile(&store, "beta", 185_000, 150_000);
        let updated1 = store.thread_profile(&k1).unwrap().updated_at;
        let updated2 = store.thread_profile(&k2).unwrap().updated_at;

        let first_v3 = ContextPolicy {
            auto_clear_threshold_tokens: Some(120_000),
            auto_compact_threshold_tokens: Some(175_000),
            ..Default::default()
        };

        crate::threads::V3_UPGRADE_FAIL_AT.set(Some(stage));
        let err = store.set_context_policy(first_v3.clone());
        crate::threads::V3_UPGRADE_FAIL_AT.set(None);
        assert!(err.is_err(), "{stage:?} must fail");
        assert!(store.v3_upgrade_journal_path().exists(), "{stage:?}");
        // Global policy file was not yet replaced when the crash hit.
        assert_eq!(fs::read(&policy_path).unwrap(), policy_before, "{stage:?}");

        // Reopening recovers atomically to consistent v3 global + all profiles.
        let reopened = ThreadStore::open(dir.path()).unwrap();
        assert!(!reopened.v3_upgrade_journal_path().exists(), "{stage:?}");
        let loaded_policy = reopened.context_policy().unwrap();
        assert_eq!(loaded_policy.schema_version, POLICY_SCHEMA, "{stage:?}");
        assert_eq!(loaded_policy.auto_clear_threshold_tokens, Some(120_000));
        assert_eq!(loaded_policy.auto_compact_threshold_tokens, Some(175_000));

        for (key, orig_rev, orig_updated) in [(&k1, rev1, updated1), (&k2, rev2, updated2)] {
            let p = reopened.thread_profile(key).unwrap();
            assert_eq!(p.revision, orig_rev + 1, "{stage:?} {key:?}");
            assert_eq!(p.updated_at, orig_updated, "{stage:?} {key:?}");
            assert!(
                p.overrides.auto_clear_threshold_tokens.unwrap()
                    + crate::context_policy::MIN_CLEAR_COMPACT_HEADROOM_TOKENS
                    <= p.overrides.auto_compact_threshold_tokens.unwrap(),
                "{stage:?} {key:?}: {:?}",
                p.overrides
            );
        }
    }
}

#[test]
fn future_and_invalid_v3_upgrade_journals_fail_closed() {
    let dir = crate::storage::tests::TempDir::new("bad-v3-journal");
    let store = ThreadStore::open(dir.path()).unwrap();
    let policy_path = write_legacy_v2_policy(dir.path());
    let policy_before = fs::read(&policy_path).unwrap();
    let (_, p_path, p_bytes, _) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);
    let journal_path = store.v3_upgrade_journal_path();

    for target in [Value::Null, json!("malformed")] {
        let invalid = json!({
            "schema_version": 1,
            "kind": "rollback",
            "policy_preimage_sha256": null,
            "policy_json": target,
            "profiles": []
        });
        fs::write(&journal_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(matches!(ThreadStore::open(dir.path()), Err(StoreError::Corrupt(_))));
        assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
        assert!(journal_path.exists());
    }

    let future = json!({
        "schema_version": 2,
        "kind": "upgrade",
        "policy_preimage_sha256": null,
        "policy_json": serde_json::to_string(&json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "context_policy": ContextPolicy::default(),
        })).unwrap(),
        "profiles": []
    });
    fs::write(&journal_path, serde_json::to_vec(&future).unwrap()).unwrap();
    assert!(matches!(ThreadStore::open(dir.path()), Err(StoreError::Corrupt(_))));
    assert!(matches!(store.context_policy(), Err(StoreError::Corrupt(_))));
    assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
    assert_eq!(fs::read(&p_path).unwrap(), p_bytes);
    assert!(journal_path.exists());

    let traversal = json!({
        "schema_version": 1,
        "kind": "upgrade",
        "policy_preimage_sha256": null,
        "policy_json": serde_json::to_string(&json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "context_policy": ContextPolicy::default(),
        })).unwrap(),
        "profiles": [{
            "file_name": "../escape.json",
            "preimage_sha256": "0".repeat(64),
            "contents": "{}"
        }]
    });
    fs::write(&journal_path, serde_json::to_vec(&traversal).unwrap()).unwrap();
    assert!(matches!(ThreadStore::open(dir.path()), Err(StoreError::Corrupt(_))));
    assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
    assert_eq!(fs::read(&p_path).unwrap(), p_bytes);
    assert!(journal_path.exists());

    let missing_preimage = json!({
        "schema_version": 1,
        "kind": "upgrade",
        "policy_json": serde_json::to_string(&json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "context_policy": ContextPolicy::default(),
        })).unwrap(),
        "profiles": []
    });
    fs::write(&journal_path, serde_json::to_vec(&missing_preimage).unwrap()).unwrap();
    assert!(matches!(ThreadStore::open(dir.path()), Err(StoreError::Corrupt(_))));
    assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
    assert!(journal_path.exists());
}

fn run_with_timeout<T: Send + 'static>(
    secs: u64,
    label: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(secs))
        .unwrap_or_else(|_| panic!("{label} deadlocked or exceeded {secs}s timeout"))
}

#[test]
fn locked_entry_points_recover_pending_v3_journal_without_deadlock() {
    use crate::threads::V3UpgradeFailAt;

    let first_v3 = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };

    for label in ["load_bookmark", "begin_t3_reset", "restore_bookmark", "reconcile_takeover"] {
        let dir = crate::storage::tests::TempDir::new(label);
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        let policy_before = fs::read(&policy_path).unwrap();
        let (k1, _, _, rev1) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);
        let (k2, _, _, rev2) = seed_legacy_profile(&store, "beta", 185_000, 150_000);
        if label == "restore_bookmark" {
            let input = crate::threads::bookmark::BookmarkInput {
                source: crate::threads::bookmark::BookmarkSource::Manual,
                summary: "saved".into(),
                message_id: None,
                active_goals: vec![],
                pending_tasks: vec![],
                open_files: vec![],
                key_decisions: vec![],
                next_step: None,
                generation: None,
            };
            store.save_bookmark(&k1, input, Utc::now()).unwrap();
        }
        // Reset policy back to legacy v2 after save_bookmark so upgrade triggers.
        fs::write(&policy_path, &policy_before).unwrap();

        crate::threads::V3_UPGRADE_FAIL_AT.set(Some(V3UpgradeFailAt::AfterFirstProfile));
        let err = store.set_context_policy(first_v3.clone());
        crate::threads::V3_UPGRADE_FAIL_AT.set(None);
        assert!(err.is_err(), "{label}");
        assert!(store.v3_upgrade_journal_path().exists(), "{label}");

        let store_clone = store.clone();
        let key_clone = k1.clone();
        run_with_timeout(10, label, move || {
            match label {
                "load_bookmark" => assert!(store_clone.load_bookmark(&key_clone).unwrap().is_none()),
                "begin_t3_reset" => {
                    store_clone.begin_t3_reset(&key_clone, None, "test", Utc::now()).unwrap();
                }
                "restore_bookmark" => {
                    store_clone.restore_bookmark(&key_clone, None, Utc::now()).unwrap();
                }
                "reconcile_takeover" => {
                    store_clone.reconcile_takeover("t1", None, true).unwrap();
                }
                _ => unreachable!(),
            }
        });

        assert!(!store.v3_upgrade_journal_path().exists(), "{label}");
        assert_eq!(store.context_policy().unwrap().schema_version, POLICY_SCHEMA, "{label}");
        let p2 = store.thread_profile(&k2).unwrap();
        assert!(
            p2.revision > rev2
                && p2.overrides.auto_clear_threshold_tokens.unwrap()
                    + crate::context_policy::MIN_CLEAR_COMPACT_HEADROOM_TOKENS
                    <= p2.overrides.auto_compact_threshold_tokens.unwrap(),
            "{label}: {p2:?}"
        );
        let p1 = store.thread_profile(&k1).unwrap();
        assert!(p1.revision > rev1, "{label}: {p1:?}");
    }
}

#[test]
fn stale_v3_upgrade_journal_fails_closed_when_files_diverged() {
    use crate::threads::V3UpgradeFailAt;

    let first_v3 = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };

    // Case A: global policy modified after rollback while journal is pending.
    {
        let dir = crate::storage::tests::TempDir::new("stale-journal-policy");
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        seed_legacy_profile(&store, "alpha", 190_000, 155_000);
        let (_, p2_path, p2_before, _) = seed_legacy_profile(&store, "beta", 185_000, 150_000);

        crate::threads::V3_UPGRADE_FAIL_AT.set(Some(V3UpgradeFailAt::AfterFirstProfile));
        assert!(store.set_context_policy(first_v3.clone()).is_err());
        crate::threads::V3_UPGRADE_FAIL_AT.set(None);
        assert!(store.v3_upgrade_journal_path().exists());

        let newer_v2 = json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "context_policy": {
                "schema_version": 2,
                "auto_compact_enabled": false,
                "auto_compact_threshold_pct": 70,
                "auto_clear_enabled": true,
                "auto_clear_trigger": "after_task_handoff",
                "auto_clear_threshold_pct": 90,
                "compact_rearm_pct": 50,
                "auto_compact_threshold_tokens": 140_000,
                "auto_clear_threshold_tokens": 160_000,
                "context_window_k_tokens": null
            }
        });
        let newer_v2_bytes = serde_json::to_vec(&newer_v2).unwrap();
        fs::write(&policy_path, &newer_v2_bytes).unwrap();

        assert!(matches!(ThreadStore::open(dir.path()), Err(StoreError::Corrupt(_))));
        assert!(matches!(store.context_policy(), Err(StoreError::Corrupt(_))));
        assert_eq!(fs::read(&policy_path).unwrap(), newer_v2_bytes);
        assert_eq!(fs::read(&p2_path).unwrap(), p2_before);
        assert!(store.v3_upgrade_journal_path().exists());
    }

    // Case B: profile modified after rollback while journal is pending.
    {
        let dir = crate::storage::tests::TempDir::new("stale-journal-profile");
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        let policy_before = fs::read(&policy_path).unwrap();
        seed_legacy_profile(&store, "alpha", 190_000, 155_000);
        let (_, p2_path, p2_before, _) = seed_legacy_profile(&store, "beta", 185_000, 150_000);

        crate::threads::V3_UPGRADE_FAIL_AT.set(Some(V3UpgradeFailAt::AfterFirstProfile));
        assert!(store.set_context_policy(first_v3.clone()).is_err());
        crate::threads::V3_UPGRADE_FAIL_AT.set(None);

        let mut modified: Value = serde_json::from_slice(&p2_before).unwrap();
        modified["overrides"]["auto_clear_threshold_tokens"] = json!(111_000);
        let modified_bytes = serde_json::to_vec(&modified).unwrap();
        fs::write(&p2_path, &modified_bytes).unwrap();

        assert!(matches!(ThreadStore::open(dir.path()), Err(StoreError::Corrupt(_))));
        assert_eq!(fs::read(&p2_path).unwrap(), modified_bytes);
        assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
        assert!(store.v3_upgrade_journal_path().exists());
    }

    // Case C: profile deleted while journal is pending (must not resurrect).
    {
        let dir = crate::storage::tests::TempDir::new("stale-journal-missing-profile");
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        let policy_before = fs::read(&policy_path).unwrap();
        seed_legacy_profile(&store, "alpha", 190_000, 155_000);
        let (_, p2_path, _, _) = seed_legacy_profile(&store, "beta", 185_000, 150_000);

        crate::threads::V3_UPGRADE_FAIL_AT.set(Some(V3UpgradeFailAt::AfterFirstProfile));
        assert!(store.set_context_policy(first_v3).is_err());
        crate::threads::V3_UPGRADE_FAIL_AT.set(None);
        fs::remove_file(&p2_path).unwrap();

        assert!(matches!(ThreadStore::open(dir.path()), Err(StoreError::Corrupt(_))));
        assert!(!p2_path.exists());
        assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
        assert!(store.v3_upgrade_journal_path().exists());
    }
}

#[test]
fn canary_rollback_can_redo_first_policy_and_legacy_profile_migration() {
    let dir = crate::storage::tests::TempDir::new("canary-redo-first-policy");
    let store = ThreadStore::open(dir.path()).unwrap();
    let policy_path = dir.path().join("sessions/context-policy.json");
    let (_, path, legacy, _) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);
    assert!(!policy_path.exists());

    let (_, policy, mut profiles) = store
        .commit_context_policy_checked(ContextPolicy::default(), None, false)
        .unwrap();
    let upgraded = fs::read(&path).unwrap();
    assert_ne!(upgraded, legacy);
    store
        .restore_context_policy_with_profiles(Some(&policy), None, &profiles)
        .unwrap();
    assert!(!policy_path.exists());
    assert_eq!(fs::read(&path).unwrap(), legacy);

    // ContextUndo::roll_back reverses each snapshot for compensation.
    for snap in &mut profiles {
        std::mem::swap(&mut snap.before_bytes, &mut snap.after_bytes);
    }
    store
        .restore_context_policy_with_profiles(None, Some(&policy), &profiles)
        .unwrap();
    assert_eq!(fs::read(policy_path).unwrap(), policy);
    assert_eq!(fs::read(path).unwrap(), upgraded);
    assert!(!store.v3_upgrade_journal_path().exists());
}

#[test]
fn toggle_compensation_rolls_back_policy_and_migrated_profiles_atomically() {
    use crate::threads::V3UpgradeFailAt;

    let first_v3 = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };

    // Normal full compensation restores both global policy and pre-image profiles.
    {
        let dir = crate::storage::tests::TempDir::new("toggle-comp-atomic");
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        let policy_before = fs::read(&policy_path).unwrap();
        let (_, p1_path, p1_before, _) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);
        let (_, p2_path, p2_before, _) = seed_legacy_profile(&store, "beta", 185_000, 150_000);

        let (_, after_bytes, migrated) = store
            .commit_context_policy_checked(first_v3.clone(), None, false)
            .unwrap();
        assert_eq!(migrated.len(), 2);
        assert_ne!(fs::read(&p1_path).unwrap(), p1_before);
        assert_ne!(fs::read(&p2_path).unwrap(), p2_before);
        assert!(store.context_policy_matches_snapshot(Some(&after_bytes), &migrated));

        store
            .restore_context_policy_with_profiles(
                Some(&after_bytes),
                Some(&policy_before),
                &migrated,
            )
            .unwrap();
        assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
        assert_eq!(fs::read(&p1_path).unwrap(), p1_before);
        assert_eq!(fs::read(&p2_path).unwrap(), p2_before);
        assert!(!store.v3_upgrade_journal_path().exists());
    }

    // Crash after rolling back policy recovers profiles cleanly on reopen.
    {
        let dir = crate::storage::tests::TempDir::new("toggle-comp-crash");
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        let policy_before = fs::read(&policy_path).unwrap();
        let (_, p1_path, p1_before, _) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);
        let (_, p2_path, p2_before, _) = seed_legacy_profile(&store, "beta", 185_000, 150_000);

        let (_, after_bytes, migrated) = store
            .commit_context_policy_checked(first_v3.clone(), None, false)
            .unwrap();

        crate::threads::V3_UPGRADE_FAIL_AT.set(Some(V3UpgradeFailAt::AfterRollbackPolicy));
        let err = store.restore_context_policy_with_profiles(
            Some(&after_bytes),
            Some(&policy_before),
            &migrated,
        );
        crate::threads::V3_UPGRADE_FAIL_AT.set(None);
        assert!(err.is_err());
        assert!(store.v3_upgrade_journal_path().exists());
        assert_eq!(fs::read(&policy_path).unwrap(), policy_before);

        let reopened = ThreadStore::open(dir.path()).unwrap();
        assert!(!reopened.v3_upgrade_journal_path().exists());
        assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
        assert_eq!(fs::read(&p1_path).unwrap(), p1_before);
        assert_eq!(fs::read(&p2_path).unwrap(), p2_before);
    }

    // Diverged profile aborts compensation instead of creating split state.
    {
        let dir = crate::storage::tests::TempDir::new("toggle-comp-diverged");
        let store = ThreadStore::open(dir.path()).unwrap();
        let policy_path = write_legacy_v2_policy(dir.path());
        let policy_before = fs::read(&policy_path).unwrap();
        let (k1, p1_path, _, _) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);

        let (_, after_bytes, migrated) = store
            .commit_context_policy_checked(first_v3, None, false)
            .unwrap();
        store.update_thread_runtime(&k1, Utc::now(), |_| {}).unwrap();
        let p1_newer = fs::read(&p1_path).unwrap();
        assert!(!store.context_policy_matches_snapshot(Some(&after_bytes), &migrated));

        let err = store
            .restore_context_policy_with_profiles(
                Some(&after_bytes),
                Some(&policy_before),
                &migrated,
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::HistoryChanged), "{err:?}");
        assert_eq!(fs::read(&policy_path).unwrap(), after_bytes);
        assert_eq!(fs::read(&p1_path).unwrap(), p1_newer);
        assert!(!store.v3_upgrade_journal_path().exists());
    }
}

#[test]
fn v3_upgrade_rejects_profile_count_above_cap_before_writing_journal() {
    let dir = crate::storage::tests::TempDir::new("v3-profile-cap");
    let store = ThreadStore::open(dir.path()).unwrap();
    let policy_path = write_legacy_v2_policy(dir.path());
    let policy_before = fs::read(&policy_path).unwrap();
    let (_, p1_path, p1_before, _) = seed_legacy_profile(&store, "alpha", 190_000, 155_000);
    let (_, p2_path, p2_before, _) = seed_legacy_profile(&store, "beta", 185_000, 150_000);

    let first_v3 = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };

    crate::threads::V3_MAX_PROFILES_OVERRIDE.set(Some(1));
    let err = store.set_context_policy(first_v3).unwrap_err();
    crate::threads::V3_MAX_PROFILES_OVERRIDE.set(None);

    assert!(matches!(err, StoreError::InvalidInput(_)), "{err:?}");
    assert!(err.to_string().contains("profile limit"), "{err}");
    assert!(!store.v3_upgrade_journal_path().exists());
    assert_eq!(fs::read(&policy_path).unwrap(), policy_before);
    assert_eq!(fs::read(&p1_path).unwrap(), p1_before);
    assert_eq!(fs::read(&p2_path).unwrap(), p2_before);
    assert!(ThreadStore::open(dir.path()).is_ok());
}
