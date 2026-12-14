use super::*;
use crate::dispatch_ledger::validation::format_utc_iso;
use crate::storage::tests::create_dir_redirect;

#[test]
fn upsert_query_close_and_prune_round_trip() {
    let dir = temp_root("fw-dispatch-ledger");
    let store = DispatchLedgerStore::new(&dir);
    let now = sample_now();

    let created = store
        .upsert(
            UpsertDispatchRequest {
                id: "pr-1480".into(),
                owner: Some("neon".into()),
                task: Some("Port dispatch ledger to Rust".into()),
                state: None,
                next_check: Some(Some("wait for clippy".into())),
                repo: Some(Some("AriJaeKim/fleet-watch".into())),
                pr: Some(Some(1480)),
                head_sha: Some(Some("ABCDEF1234567".into())),
                thread_id: Some(Some("mcp:launch:abc-123".into())),
                dod_profile: Some(Some("fw_pr".into())),
            },
            now,
        )
        .expect("upsert new row");
    assert_eq!(created.state, DispatchState::InFlight);
    assert_eq!(created.head_sha.as_deref(), Some("abcdef1234567"));
    assert_eq!(created.dod_profile.as_deref(), Some("fw_pr"));

    let updated = store
        .upsert(
            UpsertDispatchRequest {
                id: "pr-1480".into(),
                state: Some(DispatchState::AwaitingReview),
                next_check: Some(Some(String::new())), // clears optional field
                ..Default::default()
            },
            now + chrono::Duration::seconds(10),
        )
        .expect("update existing row");
    assert_eq!(updated.state, DispatchState::AwaitingReview);
    assert_eq!(updated.next_check, None);
    assert_eq!(updated.owner, "neon");

    let doc = store.load().expect("load ledger");
    let rows = list_rows(&doc, true, Some("neon"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "pr-1480");

    let md = render_markdown(&doc, None).expect("render markdown");
    assert!(md.contains("# Dispatch ledger"));
    assert!(md.contains("`pr-1480` **awaiting_review** neon: Port dispatch ledger to Rust"));
    assert!(md.contains("AriJaeKim/fleet-watch #1480 @abcdef1"));

    let closed = store
        .close(
            CloseDispatchRequest {
                id: "pr-1480".into(),
                cancelled: false,
                next_check: Some(Some("merged".into())),
                gate_entry: None,
            },
            now + chrono::Duration::seconds(20),
        )
        .expect("close row");
    assert_eq!(closed.state, DispatchState::Done);
    assert_eq!(closed.next_check.as_deref(), Some("merged"));

    let removed = store
        .prune(Some(0), now + chrono::Duration::seconds(30))
        .expect("prune closed rows");
    assert_eq!(removed, 1);
    assert!(store.load().expect("load after prune").rows.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upsert_redacts_secrets_and_validates_fields() {
    let dir = temp_root("fw-dispatch-ledger-redact");
    let store = DispatchLedgerStore::new(&dir);
    let now = sample_now();

    let fake_openai_token = format!("{}{}", "sk-proj-", "abcdefghijklmnopqrstuvwxyz123456");
    let row = store
        .upsert(
            UpsertDispatchRequest {
                id: "sec-1".into(),
                owner: Some("worker".into()),
                task: Some(format!("Check token {fake_openai_token}")),
                next_check: Some(Some(
                    "Authorization: Bearer supersecretvalue1234567890".into(),
                )),
                ..Default::default()
            },
            now,
        )
        .expect("upsert with secret text");
    assert!(!row.task.contains("abcdefghijklmnopqrstuvwxyz123456"));
    assert!(
        !row.next_check
            .as_deref()
            .unwrap_or("")
            .contains("supersecretvalue")
    );

    let bad_id = store.upsert(
        UpsertDispatchRequest {
            id: "../escape".into(),
            owner: Some("worker".into()),
            task: Some("bad".into()),
            ..Default::default()
        },
        now,
    );
    assert_eq!(bad_id, Err(DispatchLedgerError::InvalidInput("invalid_id")));

    let bad_sha = store.upsert(
        UpsertDispatchRequest {
            id: "ok-id".into(),
            owner: Some("worker".into()),
            task: Some("bad sha".into()),
            head_sha: Some(Some("not-hex!".into())),
            ..Default::default()
        },
        now,
    );
    assert_eq!(
        bad_sha,
        Err(DispatchLedgerError::InvalidInput("invalid_head_sha"))
    );

    let missing_owner = store.upsert(
        UpsertDispatchRequest {
            id: "new-no-owner".into(),
            task: Some("task only".into()),
            ..Default::default()
        },
        now,
    );
    assert_eq!(
        missing_owner,
        Err(DispatchLedgerError::InvalidInput("missing_owner"))
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn active_row_cap_and_reparse_fail_closed() {
    let dir = temp_root("fw-dispatch-ledger-bounds");
    let store = DispatchLedgerStore::new(&dir);
    let now = sample_now();
    let mut doc = DispatchLedgerDocument::default();
    let stamp = format_utc_iso(now);
    for idx in 0..MAX_ACTIVE_ROWS {
        let id = format!("row-{idx:03}");
        doc.rows.insert(
            id.clone(),
            DispatchRow {
                id,
                owner: "neon".into(),
                task: "active".into(),
                repo: None,
                pr: None,
                head_sha: None,
                state: DispatchState::InFlight,
                next_check: None,
                thread_id: None,
                dod_profile: None,
                created_at: stamp.clone(),
                updated_at: stamp.clone(),
            },
        );
    }
    let bytes = serde_json::to_vec_pretty(&doc).unwrap();
    std::fs::write(store.path(), bytes).unwrap();

    let err = store.upsert(
        UpsertDispatchRequest {
            id: "row-overflow".into(),
            owner: Some("neon".into()),
            task: Some("too many".into()),
            ..Default::default()
        },
        now,
    );
    assert_eq!(err, Err(DispatchLedgerError::ActiveLimitReached));

    // Reparse / junction directory must fail closed.
    let target = temp_root("fw-dispatch-target");
    let link = dir.join("redirected");
    if create_dir_redirect(&link, &target).is_ok() {
        let redirected_store = DispatchLedgerStore::new(&link);
        assert_eq!(
            redirected_store.load(),
            Err(DispatchLedgerError::StoreUnavailable)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&target);
}

#[test]
fn dod_profiles_defaults_overrides_and_validation() {
    let defaults = resolve_dod_profiles(&json!({})).expect("default profiles");
    assert!(defaults.contains_key("fw_pr"));
    assert!(defaults.contains_key("fw_install"));
    assert!(defaults.contains_key("blind_review"));
    assert!(defaults.contains_key("research_spec"));

    let md = format_dod_markdown("blind_review", &defaults["blind_review"]);
    assert!(md.starts_with("**Definition of done (`blind_review`)**\n\n- [ ] "));

    let custom = resolve_dod_profiles(&json!({
        "dod_profiles": {
            "custom_gate": {
                "checklist": ["  Run targeted tests.  ", "Verify zero warnings."]
            }
        }
    }))
    .expect("custom profile");
    assert_eq!(
        custom["custom_gate"].checklist,
        vec!["Run targeted tests.", "Verify zero warnings."]
    );

    assert!(
        resolve_dod_profiles(&json!({
            "dod_profiles": { "BadName": { "checklist": ["ok"] } }
        }))
        .is_err()
    );
    assert!(
        resolve_dod_profiles(&json!({
            "dod_profiles": { "good_name": { "checklist": [] } }
        }))
        .is_err()
    );
    assert!(
        resolve_dod_profiles(&json!({
            "dod_profiles": { "good_name": { "checklist": ["line1\nline2"] } }
        }))
        .is_err()
    );
    assert!(
        resolve_dod_profiles(&json!({
            "dod_profiles": { "good_name": { "checklist": ["ok"], "extra": true } }
        }))
        .is_err()
    );
}

#[test]
fn read_skill_config_strips_utf8_bom() {
    let dir = temp_root("fw-dispatch-config-bom");
    let skill_dir = dir.join("skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let mut raw = vec![0xEF, 0xBB, 0xBF];
    raw.extend_from_slice(br#"{"dod_profiles":{"bom_profile":{"checklist":["Check BOM."]}}}"#);
    std::fs::write(skill_dir.join("config.json"), raw).unwrap();

    let store = DispatchLedgerStore::new(&dir).with_skill_dir(skill_dir);
    let profiles = store.load_dod_profiles(None).expect("load BOM config");
    assert_eq!(
        profiles.get("bom_profile").map(|p| p.checklist.as_slice()),
        Some(&["Check BOM.".to_owned()][..])
    );
    let _ = std::fs::remove_dir_all(&dir);
}
