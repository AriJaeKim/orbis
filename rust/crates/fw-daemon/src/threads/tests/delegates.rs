use super::*;

#[test]
fn delegate_lifecycle_and_state_transitions_are_enforced() {
    let root = temp_root("fw-delegates-lifecycle");
    let store = ThreadStore::open(&root).unwrap();
    let t1 = fixed_time("2026-12-06T10:00:00Z");
    let t2 = fixed_time("2026-12-06T10:01:00Z");
    let t3 = fixed_time("2026-12-06T10:02:00Z");

    // Creating a delegate for a missing parent thread fails closed.
    assert!(matches!(
        store.create_delegate(
            NewDelegate {
                id: None,
                parent_thread_id: "missing-parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: None,
            },
            t1
        ),
        Err(StoreError::NotFound(_))
    ));

    let parent = store
        .create_thread(
            NewThread {
                id: Some("parent-1".into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            t1,
        )
        .unwrap();

    let run = store
        .create_delegate(
            NewDelegate {
                id: Some("del-1".into()),
                parent_thread_id: parent.id,
                provider: "agy".into(),
                model: "gemini-3-pro".into(),
                worktree: Some("C:/wt/task-1".into()),
            },
            t1,
        )
        .unwrap();
    assert_eq!(run.state, DelegateState::Starting);
    assert_eq!(run.worktree.as_deref(), Some("C:/wt/task-1"));
    assert!(run.summary.is_none());

    let working = store
        .transition_delegate("del-1", DelegateState::Working, None, t2)
        .unwrap();
    assert_eq!(working.state, DelegateState::Working);

    let done = store
        .transition_delegate(
            "del-1",
            DelegateState::Completed,
            Some("all tests green".into()),
            t3,
        )
        .unwrap();
    assert_eq!(done.state, DelegateState::Completed);
    assert_eq!(done.summary.as_deref(), Some("all tests green"));
    assert_eq!(done.started_at, Some(t1.to_rfc3339()));
    assert_eq!(done.updated_at, t3.to_rfc3339());
    assert_eq!(store.get_delegate("del-1").unwrap(), done);

    // Terminal states reject further transitions.
    for next in [
        DelegateState::Working,
        DelegateState::Failed,
        DelegateState::Cancelled,
    ] {
        assert!(matches!(
            store.transition_delegate("del-1", next, None, t3),
            Err(StoreError::InvalidTransition {
                from: DelegateState::Completed,
                ..
            })
        ));
    }

    let _ = fs::remove_dir_all(&root);
}

fn complete_delegate(store: &ThreadStore, parent: &str, now: DateTime<Utc>) -> DelegateRun {
    let run = store
        .create_delegate(
            NewDelegate {
                id: None,
                parent_thread_id: parent.into(),
                provider: "codex".into(),
                model: "m".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    store
        .transition_delegate(&run.id, DelegateState::Completed, None, now)
        .unwrap()
}

#[test]
fn retained_delegate_reserves_deleted_parent_id_even_at_the_same_timestamp() {
    let root = temp_root("fw-delegate-retained-parent");
    let store = ThreadStore::open(&root).unwrap();
    let now = fixed_time("2026-12-06T10:00:00Z");
    let input = NewThread {
        id: Some(canonical_project_thread_id("demo").unwrap()),
        title: "Parent".into(),
        provider: "codex".into(),
        model: "m".into(),
        project_id: None,
    };
    let parent = store.create_thread(input.clone(), now).unwrap();
    let done = complete_delegate(&store, &parent.id, now);
    store.acknowledge_delivery(&done).unwrap();
    store.delete_thread(&parent.id).unwrap();
    drop(store);

    let store = ThreadStore::open(&root).unwrap();
    for result in [
        store.create_thread(input.clone(), now),
        store.create_thread_with_user_message(input, "replacement", false, now),
        store.ensure_project_thread_at("demo", None, now),
    ] {
        assert!(matches!(
            result,
            Err(StoreError::AlreadyExists(reason))
                if reason.contains("delegate history") && reason.contains(&parent.id)
        ));
    }
    assert!(matches!(
        store.get_thread(&parent.id),
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(store.get_delegate(&done.id).unwrap(), done);
    assert_eq!(store.list_delegates().unwrap(), [done]);

    new_thread(&store, "unrelated");
    store.delete_thread("unrelated").unwrap();
    new_thread(&store, "unrelated");
    assert_eq!(store.delegate_index().unwrap().counts("unrelated"), (0, 0));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn scheduled_work_reuses_the_existing_parent_but_cannot_replace_it_with_history() {
    let root = temp_root("fw-delegate-scheduled-parent");
    let store = ThreadStore::open(&root).unwrap();
    let now = fixed_time("2026-12-06T10:00:00Z");
    let ensure = || ensure_scheduled_work_thread(&store, "daily", "Daily", None, None, now);
    let id = ensure().unwrap();
    let done = complete_delegate(&store, &id, now);
    assert_eq!(ensure().unwrap(), id);
    let index = store.delegate_index().unwrap();
    assert_eq!(index.children(&id, None, 1, 1).rows[0].id, done.id);
    store.delete_thread(&id).unwrap();
    assert!(matches!(ensure(), Err(StoreError::AlreadyExists(_))));
    assert!(matches!(
        store.get_thread(&id),
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(store.get_delegate(&done.id).unwrap(), done);
    assert!(store.delivery_pending(&done.id).unwrap());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn generated_thread_ids_do_not_scan_delegate_records() {
    let root = temp_root("fw-delegate-generated-parent");
    let store = ThreadStore::open(&root).unwrap();
    let now = fixed_time("2026-12-06T10:00:00Z");
    fs::write(store.delegates_dir().join("broken.json"), b"{").unwrap();
    let mut input = NewThread {
        id: None,
        title: "Generated".into(),
        provider: "codex".into(),
        model: "m".into(),
        project_id: None,
    };
    store.create_thread(input.clone(), now).unwrap();
    input.id = Some("explicit".into());
    assert!(matches!(
        store.create_thread(input, now),
        Err(StoreError::Corrupt(_))
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn malformed_json_wrong_schema_and_id_mismatch_fail_closed() {
    let root = temp_root("fw-threads-corrupt");
    let store = ThreadStore::open(&root).unwrap();

    // Malformed JSON
    fs::write(store.threads_dir().join("bad.json"), b"{not valid json").unwrap();
    assert!(matches!(
        store.get_thread("bad"),
        Err(StoreError::Corrupt(_))
    ));
    assert!(matches!(store.list_threads(), Err(StoreError::Corrupt(_))));
    fs::remove_file(store.threads_dir().join("bad.json")).unwrap();

    // Duplicate JSON keys rejected by strict parser
    fs::write(
        store.threads_dir().join("dup.json"),
        br#"{"schema_version":1,"schema_version":1,"thread":{}}"#,
    )
    .unwrap();
    assert!(matches!(
        store.get_thread("dup"),
        Err(StoreError::Corrupt(_))
    ));
    fs::remove_file(store.threads_dir().join("dup.json")).unwrap();

    // Unsupported schema version
    fs::write(
        store.threads_dir().join("v2.json"),
        br#"{"schema_version":2,"thread":{"id":"v2","title":"T","provider":"claude","model":"m","created_at":"2026-12-06T10:00:00Z","updated_at":"2026-12-06T10:00:00Z","messages":[]}}"#,
    )
    .unwrap();
    assert!(matches!(
        store.get_thread("v2"),
        Err(StoreError::Corrupt(_))
    ));
    fs::remove_file(store.threads_dir().join("v2.json")).unwrap();

    // Filename / embedded ID mismatch
    fs::write(
        store.threads_dir().join("real-id.json"),
        br#"{"schema_version":1,"thread":{"id":"other-id","title":"T","provider":"claude","model":"m","created_at":"2026-12-06T10:00:00Z","updated_at":"2026-12-06T10:00:00Z","messages":[]}}"#,
    )
    .unwrap();
    assert!(matches!(
        store.get_thread("real-id"),
        Err(StoreError::Corrupt(_))
    ));
    fs::remove_file(store.threads_dir().join("real-id.json")).unwrap();

    // New envelope fields are compatible. Known delivery flags still require a terminal run.
    fs::write(
        store.delegates_dir().join("del-bad.json"),
        concat!(
            r#"{"schema_version":1,"extra":true,"delegate":{"id":"del-bad","#,
            r#""parent_thread_id":"p1","provider":"claude","model":"m","#,
            r#""worktree":null,"state":"working","summary":null,"#,
            r#""updated_at":"2026-12-06T10:00:00Z"}}"#,
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(
        store.get_delegate("del-bad").unwrap().state,
        DelegateState::Working
    );
    let path = store.delegates_dir().join("del-bad.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["pending_delivery"] = serde_json::json!(true);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(matches!(
        store.get_delegate("del-bad"),
        Err(StoreError::Corrupt(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn compact_settled_delegate_preview_preserves_failed_diagnostics_and_compacts_settled() {
    const LONG_SUMMARY_REPEAT: usize = 600;
    const TINY_MAX_CHARS: usize = 10;
    const SUB_ELLIPSIS_MAX_CHARS: usize = 2;

    let make_delegate = |state: DelegateState, summary: Option<String>| DelegateRun {
        restart_continuation: None,
        id: "del_preview_test".into(),
        parent_thread_id: "thr_parent".into(),
        provider: "claude".into(),
        model: "claude-opus-4-6".into(),
        worktree: None,
        state,
        summary,
        started_at: None,
        updated_at: "2026-12-09T12:00:00Z".into(),
        execution_role: fw_contract::delegation_contract::ExecutionRole::Worker,
        seat_id: None,
        root_task_id: None,
        parent_run_id: None,
        delegation_depth: fw_contract::delegation_contract::MAX_DELEGATION_DEPTH,
        capability_grant: fw_contract::delegation_contract::CapabilityGrant::WORKER_DEFAULT,
        task_packet: None,
        prompt_fingerprint: None,
        result_receipt: None,
        checkpoint: None,
    };

    // 1. Completed delegate with long ASCII summary is compacted to <= SETTLED_PREVIEW_MAX_CHARS.
    let completed_long = make_delegate(
        DelegateState::Completed,
        Some(format!("Summary: {}", "x".repeat(LONG_SUMMARY_REPEAT))),
    );
    let compacted = compact_settled_delegate_preview(&completed_long, SETTLED_PREVIEW_MAX_CHARS);
    let text = compacted.summary.as_deref().unwrap();
    assert!(text.chars().count() <= SETTLED_PREVIEW_MAX_CHARS);
    assert!(text.ends_with(COMPACTED_PREVIEW_ELLIPSIS));
    // Idempotent when applied again.
    assert_eq!(
        compact_settled_delegate_preview(&compacted, SETTLED_PREVIEW_MAX_CHARS),
        compacted
    );

    // 2. Cancelled delegate with multi-byte UTF-8 summary compacts cleanly without splitting chars.
    let utf8_summary = "日本語テスト🚀—".repeat(80);
    let cancelled_utf8 = make_delegate(DelegateState::Cancelled, Some(utf8_summary));
    let compacted_utf8 =
        compact_settled_delegate_preview(&cancelled_utf8, SETTLED_PREVIEW_MAX_CHARS);
    let utf8_text = compacted_utf8.summary.as_deref().unwrap();
    assert!(utf8_text.chars().count() <= SETTLED_PREVIEW_MAX_CHARS);
    assert!(utf8_text.ends_with(COMPACTED_PREVIEW_ELLIPSIS));

    // 3. Short settled summary and None summary stay untouched.
    let short_completed = make_delegate(DelegateState::Completed, Some("Done cleanly.".into()));
    assert_eq!(
        compact_settled_delegate_preview(&short_completed, SETTLED_PREVIEW_MAX_CHARS),
        short_completed
    );
    let none_completed = make_delegate(DelegateState::Completed, None);
    assert_eq!(
        compact_settled_delegate_preview(&none_completed, SETTLED_PREVIEW_MAX_CHARS),
        none_completed
    );

    // 4. Tiny and zero max_chars bounds on Completed.
    let tiny = compact_settled_delegate_preview(&completed_long, SUB_ELLIPSIS_MAX_CHARS);
    assert_eq!(
        tiny.summary.as_deref().unwrap().chars().count(),
        SUB_ELLIPSIS_MAX_CHARS
    );
    let zero = compact_settled_delegate_preview(&completed_long, 0);
    assert_eq!(zero.summary.as_deref(), Some(""));

    // 5. CRITICAL INVARIANT (#48506): DelegateState::Failed diagnostics are NEVER truncated!
    let full_error = format!(
        "FATAL: build failed at crate::threads:42\n{}",
        "backtrace frame -> ".repeat(250)
    );
    for state in [DelegateState::Failed, DelegateState::Blocked] {
        let diagnostic = make_delegate(state, Some(full_error.clone()));
        for limit in [SETTLED_PREVIEW_MAX_CHARS, TINY_MAX_CHARS, 0] {
            assert_eq!(compact_settled_delegate_preview(&diagnostic, limit), diagnostic);
        }
    }

    // 6. Non-settled runs (Starting, Working) are not truncated.
    for active_state in [DelegateState::Starting, DelegateState::Working] {
        let active = make_delegate(active_state, Some("w".repeat(LONG_SUMMARY_REPEAT)));
        assert_eq!(
            compact_settled_delegate_preview(&active, SETTLED_PREVIEW_MAX_CHARS),
            active
        );
    }
}

#[test]
fn checkpointed_and_continued_delegates_deserialize_on_base_bb4a0497_rollback() {
    use fw_contract::delegation_contract::{
        CapabilityGrant, ExecutionRole, MAX_DELEGATION_DEPTH, ResultReceipt, TaskPacket,
    };
    use fw_contract::work::DelegateCheckpoint;

    /// Frozen copy of base `bb4a0497`'s `DelegateState` (7 variants, no `Continued`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum BaseBb4a0497DelegateState {
        Starting,
        Working,
        Completed,
        Blocked,
        NoChange,
        Failed,
        Cancelled,
    }

    const fn legacy_depth() -> u8 {
        MAX_DELEGATION_DEPTH
    }

    /// Frozen copy of base `bb4a0497`'s `#[serde(deny_unknown_fields)]` `DelegateRun`
    /// (no `checkpoint` field).
    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
    struct BaseBb4a0497DelegateRun {
        id: String,
        parent_thread_id: String,
        provider: String,
        model: String,
        #[serde(default)]
        worktree: Option<String>,
        state: BaseBb4a0497DelegateState,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        started_at: Option<String>,
        updated_at: String,
        #[serde(default)]
        restart_continuation: Option<crate::restart_continuation::ContinuationPlan>,
        #[serde(default)]
        execution_role: ExecutionRole,
        #[serde(default)]
        seat_id: Option<String>,
        #[serde(default)]
        root_task_id: Option<String>,
        #[serde(default)]
        parent_run_id: Option<String>,
        #[serde(default = "legacy_depth")]
        delegation_depth: u8,
        #[serde(default)]
        capability_grant: CapabilityGrant,
        #[serde(default)]
        task_packet: Option<TaskPacket>,
        #[serde(default)]
        result_receipt: Option<ResultReceipt>,
        #[serde(default)]
        prompt_fingerprint: Option<String>,
    }

    /// Frozen copy of base `bb4a0497`'s `StoredDelegate` envelope.
    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code, reason = "frozen legacy envelope: unread fields pin the stored shape for rollback compatibility")]
    struct BaseBb4a0497StoredDelegate {
        #[serde(default)]
        pending_delivery: bool,
        #[serde(default)]
        cancel_intent: Option<CancelIntent>,
        schema_version: u8,
        delegate: BaseBb4a0497DelegateRun,
    }

    let root = temp_root("fw-delegates-rollback-compat");
    let store = ThreadStore::open(&root).unwrap();
    let t1 = fixed_time("2026-12-06T10:00:00Z");
    let t2 = fixed_time("2026-12-06T10:01:00Z");
    store
        .create_thread(
            NewThread {
                id: Some("parent-rb".into()),
                title: "Parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                project_id: None,
            },
            t1,
        )
        .unwrap();

    // 1. Predecessor transitions to Continued with a populated checkpoint.
    store
        .create_delegate(
            NewDelegate {
                id: Some("del-first".into()),
                parent_thread_id: "parent-rb".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: Some("C:/wt/rb".into()),
            },
            t1,
        )
        .unwrap();
    let view = DelegateCheckpoint {
        relaunch_count: 0,
        continued_from: None,
        relaunched_as: Some("del-second".into()),
        latest_checkpoint_path: Some("C:/state/child-checkpoints/del-first.json".into()),
        checkpoint_sequence: Some(1),
        checkpoint_tokens: Some(102_000),
        terminal_reason: None,
    };
    let continued = store
        .transition_with_checkpoint(
            "del-first",
            DelegateState::Continued,
            Some("CONTINUE: handed over".into()),
            Some(view.clone()),
            t2,
        )
        .unwrap();
    assert_eq!(continued.state, DelegateState::Continued);
    assert_eq!(continued.checkpoint.as_ref(), Some(&view));

    // 2. Successor created with checkpoint lineage.
    let next_view = DelegateCheckpoint {
        relaunch_count: 1,
        continued_from: Some("del-first".into()),
        relaunched_as: None,
        latest_checkpoint_path: view.latest_checkpoint_path.clone(),
        checkpoint_sequence: Some(1),
        checkpoint_tokens: Some(102_000),
        terminal_reason: None,
    };
    let lineage = DelegateLineage {
        prompt_fingerprint: None,
        seat_id: None,
        root_task_id: Some("del-first".into()),
        parent_run_id: None,
        delegation_depth: MAX_DELEGATION_DEPTH,
        capability_grant: CapabilityGrant::WORKER_DEFAULT,
        task_packet: None,
        checkpoint: Some(next_view.clone()),
    };
    let second = store
        .create_delegate_with_lineage(
            NewDelegate {
                id: Some("del-second".into()),
                parent_thread_id: "parent-rb".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: Some("C:/wt/rb".into()),
            },
            Some(lineage),
            t2,
        )
        .unwrap();
    assert_eq!(second.checkpoint.as_ref(), Some(&next_view));

    // Saved bytes for BOTH runs parse cleanly with frozen base bb4a0497 types.
    let first_bytes = fs::read(root.join("sessions/delegates/del-first.json")).unwrap();
    let legacy_first: BaseBb4a0497StoredDelegate = serde_json::from_slice(&first_bytes).unwrap();
    assert_eq!(legacy_first.delegate.id, "del-first");
    assert_eq!(legacy_first.delegate.state, BaseBb4a0497DelegateState::Blocked);

    let second_bytes = fs::read(root.join("sessions/delegates/del-second.json")).unwrap();
    let legacy_second: BaseBb4a0497StoredDelegate = serde_json::from_slice(&second_bytes).unwrap();
    assert_eq!(legacy_second.delegate.id, "del-second");
    assert_eq!(legacy_second.delegate.state, BaseBb4a0497DelegateState::Starting);

    // Current binary projects Continued and checkpoint back cleanly.
    let reopened = ThreadStore::open(&root).unwrap();
    let loaded_first = reopened.get_delegate("del-first").unwrap();
    assert_eq!(loaded_first.state, DelegateState::Continued);
    assert_eq!(loaded_first.checkpoint.as_ref(), Some(&view));
    let loaded_second = reopened.get_delegate("del-second").unwrap();
    assert_eq!(loaded_second.state, DelegateState::Starting);
    assert_eq!(loaded_second.checkpoint.as_ref(), Some(&next_view));

    // Mismatched continued envelope + non-blocked on-disk state fails closed.
    let mut bad: serde_json::Value = serde_json::from_slice(&first_bytes).unwrap();
    bad["delegate"]["state"] = serde_json::json!("completed");
    fs::write(
        root.join("sessions/delegates/del-first.json"),
        serde_json::to_vec(&bad).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        reopened.get_delegate("del-first"),
        Err(StoreError::Corrupt(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_pending_handover_keeps_the_parent_thread() {
    let root = temp_root("fw-delegates-pending-handover");
    let store = ThreadStore::open(&root).unwrap();
    let now = fixed_time("2026-12-06T10:00:00Z");
    let parent = store
        .create_thread(
            NewThread {
                id: Some("parent-1".into()),
                title: "Parent".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    store
        .create_delegate(
            NewDelegate {
                id: Some("del-1".into()),
                parent_thread_id: parent.id.clone(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    let view = fw_contract::work::DelegateCheckpoint {
        relaunched_as: Some("del-2".into()),
        ..Default::default()
    };
    store
        .transition_with_checkpoint("del-1", DelegateState::Continued, None, Some(view), now)
        .unwrap();

    assert!(matches!(
        store.delete_with_unlink("parent-1", false, || Ok(())),
        Err(StoreError::AlreadyExists(msg)) if msg == "thread has active delegates"
    ));
    let thread = store.get_thread("parent-1").unwrap();
    let profile = store.thread_profile(&ThreadKey::parse("parent-1").unwrap()).unwrap();
    assert!(store.clear_blockers(&thread, &profile).1);
}
