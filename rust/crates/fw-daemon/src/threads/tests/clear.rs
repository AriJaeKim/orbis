use super::*;

#[test]
fn clear_events_are_capped_and_stored_in_rollback_compatible_sidecar() {
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyStoredThread {
        schema_version: u8,
        thread: LegacyThreadRecord,
        #[serde(default)]
        message_count: Option<usize>,
    }
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyThreadRecord {
        id: String,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        title: String,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        provider: String,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        model: String,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        created_at: String,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        updated_at: String,
        messages: Vec<ThreadMessage>,
    }

    let root = temp_root("fw-threads-clear-cap");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-06T10:00:00Z");
    store
        .create_thread(
            NewThread {
                id: Some("thr_cap".into()),
                title: "Capped Clears".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            base,
        )
        .unwrap();
    let (first_msg, _) = store
        .append_message(
            "thr_cap",
            NewMessage {
                id: Some("msg_init".into()),
                role: "user".into(),
                content: "initial".into(),
                finish_reason: None,
                partial: false,
            },
            base,
        )
        .unwrap();

    let mut last_id = first_msg.id;
    let total_clears = MAX_CLEAR_EVENTS + 6;
    let mut expected_handoff_ids = Vec::new();
    for idx in 1..=total_clears {
        let ts = base + chrono::Duration::seconds(idx as i64);
        let cleared = store
            .clear_with_handoff("thr_cap", &last_id, &format!("Handoff #{idx}"), ts)
            .unwrap();
        last_id = cleared.messages[0].id.clone();
        expected_handoff_ids.push(last_id.clone());
    }

    // Only the last MAX_CLEAR_EVENTS (64) entries are retained, in chronological order.
    let reopened = ThreadStore::open(&root).unwrap();
    let loaded = reopened.get_thread("thr_cap").unwrap();
    assert_eq!(loaded.clear_events.len(), MAX_CLEAR_EVENTS);
    let retained_ids: Vec<&str> = loaded
        .clear_events
        .iter()
        .map(|e| e.handoff_message_id.as_str())
        .collect();
    let expected_tail: Vec<&str> = expected_handoff_ids[6..]
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(retained_ids, expected_tail);

    // Older `deny_unknown_fields` ThreadRecord parser can still read the thread file on rollback.
    let raw_thread = fs::read(reopened.threads_dir().join("thr_cap.json")).unwrap();
    let legacy: LegacyStoredThread = parse_strict_record(&raw_thread, MAX_THREAD_FILE_BYTES)
        .expect("thread file must stay compatible with older deny_unknown_fields parsers");
    assert_eq!(legacy.schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(legacy.thread.id, "thr_cap");
    assert!(legacy.thread.messages.is_empty());
    assert_eq!(legacy.message_count, Some(1));

    // Sidecar audit file exists separately and fails closed if corrupted.
    let sidecar_path = reopened.clear_events_dir().join("thr_cap.json");
    assert!(sidecar_path.is_file());
    fs::write(&sidecar_path, b"{not valid json").unwrap();
    assert!(matches!(
        reopened.get_thread("thr_cap"),
        Err(StoreError::Corrupt(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

/// Strict model of the base (pre-clear) on-disk thread format: unknown fields fail.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseThreadRecord {
    id: String,
    title: String,
    provider: String,
    model: String,
    created_at: String,
    updated_at: String,
    messages: Vec<ThreadMessage>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseStoredThread {
    schema_version: u8,
    thread: BaseThreadRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_count: Option<usize>,
}

// Read a thread the way the base reader does: strict metadata plus `<id>.messages.jsonl`.
fn base_read(threads_dir: &Path, id: &str) -> (BaseStoredThread, Vec<ThreadMessage>) {
    let raw = fs::read(threads_dir.join(format!("{id}.json"))).unwrap();
    let stored: BaseStoredThread = parse_strict_record(&raw, MAX_THREAD_FILE_BYTES)
        .expect("metadata must parse with the strict base-format reader");
    assert_eq!(stored.schema_version, STORE_SCHEMA_VERSION);
    assert!(stored.thread.messages.is_empty());
    let log = fs::read_to_string(threads_dir.join(format!("{id}.messages.jsonl"))).unwrap();
    let messages: Vec<ThreadMessage> = log
        .lines()
        .map(|line| parse_strict_record(line.as_bytes(), MAX_THREAD_FILE_BYTES).unwrap())
        .collect();
    assert!(messages.len() >= stored.message_count.expect("log-backed thread"));
    (stored, messages)
}

// Append the way the base writer does: log line first, then metadata count.
fn base_append(threads_dir: &Path, id: &str, message: &ThreadMessage) {
    let (mut stored, messages) = base_read(threads_dir, id);
    let mut log = OpenOptions::new()
        .append(true)
        .open(threads_dir.join(format!("{id}.messages.jsonl")))
        .unwrap();
    serde_json::to_writer(&mut log, message).unwrap();
    log.write_all(b"\n").unwrap();
    log.sync_all().unwrap();
    stored.message_count = Some(messages.len() + 1);
    stored.thread.updated_at.clone_from(&message.created_at);
    fs::write(
        threads_dir.join(format!("{id}.json")),
        serde_json::to_vec(&stored).unwrap(),
    )
    .unwrap();
}

fn message_ids(thread: &ThreadRecord) -> Vec<&str> {
    thread.messages.iter().map(|m| m.id.as_str()).collect()
}

#[test]
fn clear_with_handoff_publishes_audit_only_after_log_commit() {
    let root = temp_root("fw-threads-audit-staged");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-06T10:00:00Z");
    new_thread(&store, "thr_order");
    store
        .append_message("thr_order", input("msg_1", "original history".into()), base)
        .unwrap();

    let audit = store.clear_events_dir().join("thr_order.json");
    let pending = store.clear_events_dir().join("thr_order.json.pending");
    let backup = store
        .threads_dir()
        .join("thr_order.messages.jsonl.pre-clear");
    let log = store.messages_path("thr_order");
    let metadata = store.thread_path("thr_order").unwrap();
    let steps = [pending.clone(), metadata.clone(), log.clone()];

    // Fail each pre-commit step, before and after its rename lands. A failed clear
    // must never surface as a completed clear in the audit history.
    for (fail_at, lands) in [(0, false), (0, true), (1, false), (1, true), (2, false)] {
        let mut seen = Vec::new();
        let err = store.clear_with_handoff_with_writer(
            "thr_order",
            "msg_1",
            "Handoff summary",
            base + chrono::Duration::seconds(1),
            |path, bytes| {
                let step = seen.len();
                seen.push(path.to_path_buf());
                if step != fail_at {
                    return atomic(path, bytes, None);
                }
                if lands {
                    atomic(path, bytes, None)?;
                }
                Err(io::Error::other("injected write failure"))
            },
        );
        assert!(
            matches!(err, Err(StoreError::Io(_))),
            "step {fail_at} lands={lands}"
        );
        assert_eq!(seen, steps[..=fail_at], "step {fail_at} lands={lands}");
        assert!(!audit.exists(), "phantom audit at step {fail_at}");
        if fail_at == 2 {
            // A commit-step failure is ambiguous: staged state waits for reconciliation.
            assert!(pending.is_file() && backup.is_file());
        }
        let loaded = store.get_thread("thr_order").unwrap();
        assert_eq!(
            message_ids(&loaded),
            ["msg_1"],
            "step {fail_at} lands={lands}"
        );
        assert!(
            loaded.clear_events.is_empty(),
            "phantom event at step {fail_at}"
        );
        assert!(!audit.exists() && !pending.exists() && !backup.exists());
        let (stored, _) = base_read(store.threads_dir(), "thr_order");
        assert_eq!(stored.message_count, Some(1));
    }

    // A retry commits and publishes exactly one audit entry for the handoff.
    let mut seen = Vec::new();
    let cleared = store
        .clear_with_handoff_with_writer(
            "thr_order",
            "msg_1",
            "Final handoff",
            base + chrono::Duration::seconds(3),
            |path, bytes| {
                seen.push(path.to_path_buf());
                atomic(path, bytes, None)
            },
        )
        .unwrap();
    assert_eq!(seen, vec![pending.clone(), metadata, log, audit.clone()]);
    assert!(audit.is_file() && !pending.exists() && !backup.exists());
    assert_eq!(cleared.messages.len(), 1);
    assert_eq!(cleared.messages[0].content, "Final handoff");
    let loaded = ThreadStore::open(&root)
        .unwrap()
        .get_thread("thr_order")
        .unwrap();
    assert_eq!(loaded, cleared);
    assert_eq!(loaded.clear_events.len(), 1);
    assert_eq!(
        loaded.clear_events[0].handoff_message_id,
        cleared.messages[0].id
    );
    assert_eq!(loaded.clear_events[0].cleared_count, 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ambiguous_clear_commit_retains_both_logs_and_reconciles_under_lock() {
    let root = temp_root("fw-threads-clear-ambiguous");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-06T10:00:00Z");
    new_thread(&store, "thr_multi");
    for (idx, msg_id) in ["msg_1", "msg_2", "msg_3"].into_iter().enumerate() {
        store
            .append_message(
                "thr_multi",
                input(msg_id, format!("message {}", idx + 1)),
                base + chrono::Duration::seconds(idx as i64 + 1),
            )
            .unwrap();
    }
    let log = store.messages_path("thr_multi");
    let metadata = store.thread_path("thr_multi").unwrap();
    let backup = store
        .threads_dir()
        .join("thr_multi.messages.jsonl.pre-clear");
    let pending = store.clear_events_dir().join("thr_multi.json.pending");
    let audit = store.clear_events_dir().join("thr_multi.json");
    let original_log_bytes = fs::read(&log).unwrap();

    // The metadata rename lands, then its directory sync fails. The log is untouched,
    // so the thread keeps its full history and records no clear.
    let err = store.clear_with_handoff_with_writer(
        "thr_multi",
        "msg_3",
        "Handoff summary",
        base + chrono::Duration::seconds(10),
        |path, bytes| {
            atomic(path, bytes, None)?;
            if path == metadata {
                return Err(io::Error::other("directory sync failed after rename"));
            }
            Ok(())
        },
    );
    assert!(matches!(err, Err(StoreError::Io(_))));
    assert_eq!(fs::read(&log).unwrap(), original_log_bytes);
    assert!(!backup.exists() && !pending.exists() && !audit.exists());
    let loaded = store.get_thread("thr_multi").unwrap();
    assert_eq!(message_ids(&loaded), ["msg_1", "msg_2", "msg_3"]);
    assert!(loaded.clear_events.is_empty());

    // The log rename (the commit) lands, then its directory sync fails. Nothing is
    // deleted: both logs and the staged audit survive for reconciliation.
    let err = store.clear_with_handoff_with_writer(
        "thr_multi",
        "msg_3",
        "Handoff summary",
        base + chrono::Duration::seconds(11),
        |path, bytes| {
            atomic(path, bytes, None)?;
            if path == log {
                return Err(io::Error::other("directory sync failed after rename"));
            }
            Ok(())
        },
    );
    assert!(matches!(err, Err(StoreError::Io(_))));
    assert_eq!(fs::read(&backup).unwrap(), original_log_bytes);
    assert!(pending.is_file());
    assert!(!audit.exists());
    let (_, base_messages) = base_read(store.threads_dir(), "thr_multi");
    assert_eq!(base_messages.len(), 1);
    let handoff = base_messages[0].clone();
    assert_eq!(handoff.content, "Handoff summary");

    // The next locked access sees the committed handoff and publishes its audit.
    let reopened = ThreadStore::open(&root).unwrap();
    let loaded = reopened.get_thread("thr_multi").unwrap();
    assert_eq!(loaded.messages, vec![handoff.clone()]);
    assert_eq!(loaded.clear_events.len(), 1);
    assert_eq!(loaded.clear_events[0].handoff_message_id, handoff.id);
    assert_eq!(loaded.clear_events[0].cleared_count, 3);
    assert!(audit.is_file() && !pending.exists() && !backup.exists());

    let (_, appended) = reopened
        .append_message(
            "thr_multi",
            input("msg_4", "after clear".into()),
            base + chrono::Duration::seconds(12),
        )
        .unwrap();
    assert_eq!(message_ids(&appended), [handoff.id.as_str(), "msg_4"]);
    assert_eq!(appended.clear_events.len(), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn thread_proxy_history_keeps_post_clear_rows_beyond_both_tail_limits() {
    let root = temp_root("fw-peer-clear-tail");
    let store = ThreadStore::open(&root).unwrap();
    let now = fixed_time("2026-12-06T10:00:00Z");
    new_thread(&store, "thr_peer");
    store.append_message("thr_peer", input("msg_old", "private".into()), now).unwrap();
    store.clear_with_handoff("thr_peer", "msg_old", "handoff", now).unwrap();
    for i in 0..24 {
        let id = format!("msg_{i}");
        store.append_message("thr_peer", input(&id, "x".repeat(3500)), now).unwrap();
    }
    for (bytes, rows) in [(65536, 20), (131072, 20), (65536, 100)] {
        let page = store.peer_history("thr_peer", bytes, rows).unwrap();
        assert!(page.has_more);
        assert_eq!(page.thread.messages.last().unwrap().id, "msg_23");
        assert!(page.thread.messages.len() <= rows && page.page_bytes <= bytes);
        assert!(page.thread.messages.iter().all(|m| m.content.starts_with('x')));
    }
}

#[test]
fn cleared_thread_stays_readable_and_appendable_by_base_format_reader() {
    let root = temp_root("fw-threads-clear-base-format");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-06T10:00:00Z");
    new_thread(&store, "thr_base");
    store
        .append_message("thr_base", input("msg_1", "first".into()), base)
        .unwrap();
    store
        .append_message(
            "thr_base",
            input("msg_2", "second".into()),
            base + chrono::Duration::seconds(1),
        )
        .unwrap();

    let cleared = store
        .clear_with_handoff(
            "thr_base",
            "msg_2",
            "First handoff",
            base + chrono::Duration::seconds(2),
        )
        .unwrap();
    let handoff = cleared.messages[0].clone();

    // Only base-format files remain in the threads directory.
    let mut names: Vec<String> = fs::read_dir(store.threads_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != ".threads.lock")
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "main-console.json",
            "main-console.messages.jsonl",
            "thr_base.json",
            "thr_base.messages.jsonl"
        ]
    );

    // A rolled-back base reader reads the cleared thread from the original log path.
    let (stored, messages) = base_read(store.threads_dir(), "thr_base");
    assert_eq!(stored.message_count, Some(1));
    assert_eq!(messages, vec![handoff.clone()]);

    // A rolled-back base writer appends; the current store reads it back.
    let base_msg = ThreadMessage {
        id: "msg_base".into(),
        role: "user".into(),
        content: "written by base".into(),
        created_at: (base + chrono::Duration::seconds(3)).to_rfc3339(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: None,
    };
    base_append(store.threads_dir(), "thr_base", &base_msg);
    let reopened = ThreadStore::open(&root).unwrap();
    let loaded = reopened.get_thread("thr_base").unwrap();
    assert_eq!(loaded.messages, vec![handoff.clone(), base_msg.clone()]);
    assert_eq!(loaded.clear_events.len(), 1);

    // The current store appends and clears again; the base reader still follows.
    let (appended, _) = reopened
        .append_message(
            "thr_base",
            input("msg_3", "follow-up".into()),
            base + chrono::Duration::seconds(4),
        )
        .unwrap();
    let (_, messages) = base_read(reopened.threads_dir(), "thr_base");
    assert_eq!(messages, vec![handoff, base_msg, appended]);
    let cleared2 = reopened
        .clear_with_handoff(
            "thr_base",
            "msg_3",
            "Second handoff",
            base + chrono::Duration::seconds(5),
        )
        .unwrap();
    let (stored, messages) = base_read(reopened.threads_dir(), "thr_base");
    assert_eq!(stored.message_count, Some(1));
    assert_eq!(messages, cleared2.messages);
    assert_eq!(
        reopened.get_thread("thr_base").unwrap().clear_events.len(),
        2
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clear_with_handoff_migrates_legacy_inline_thread_first() {
    let root = temp_root("fw-threads-clear-legacy");
    let store = ThreadStore::open(&root).unwrap();
    let mut legacy = new_thread(&store, "thr_legacy");
    legacy.messages.push(ThreadMessage {
        id: "legacy_1".into(),
        role: "user".into(),
        content: "inline body".into(),
        created_at: legacy.created_at.clone(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: None,
    });
    atomic(
        &store.thread_path("thr_legacy").unwrap(),
        &serde_json::to_vec(&StoredThread {
            schema_version: STORE_SCHEMA_VERSION,
            thread: StoredThreadBody::from(&legacy),
            message_count: None,
        })
        .unwrap(),
        None,
    )
    .unwrap();
    fs::remove_file(store.messages_path("thr_legacy")).unwrap();

    let cleared = store
        .clear_with_handoff(
            "thr_legacy",
            "legacy_1",
            "Legacy handoff",
            fixed_time("2026-12-06T10:00:00Z"),
        )
        .unwrap();
    let (stored, messages) = base_read(store.threads_dir(), "thr_legacy");
    assert_eq!(stored.message_count, Some(1));
    assert_eq!(messages, cleared.messages);
    assert_eq!(store.get_thread("thr_legacy").unwrap(), cleared);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clear_with_handoff_holds_lock_across_read_validate_and_persist() {
    let root = temp_root("fw-threads-clear-lock");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-06T10:00:00Z");
    new_thread(&store, "thr_lock");
    let (_, mut thread) = store
        .append_message("thr_lock", input("msg_1", "first".into()), base)
        .unwrap();

    // Hold the thread lock while spawning a concurrent clear that expects `msg_1`.
    let lock = store.thread_lock().unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let worker_store = store.clone();
    let handle = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        worker_store.clear_with_handoff(
            "thr_lock",
            "msg_1",
            "Stale handoff",
            base + chrono::Duration::seconds(5),
        )
    });
    started_rx.recv().unwrap();
    // Give the worker a moment to enter `clear_with_handoff` and block on `thread_lock()`.
    std::thread::sleep(std::time::Duration::from_millis(50));

    // Simulate an in-flight append committing `msg_2` before releasing the lock.
    let msg_2 = ThreadMessage {
        id: "msg_2".into(),
        role: "user".into(),
        content: "concurrent append".into(),
        created_at: (base + chrono::Duration::seconds(2)).to_rfc3339(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: None,
    };
    let mut log = OpenOptions::new()
        .append(true)
        .open(store.messages_path("thr_lock"))
        .unwrap();
    serde_json::to_writer(&mut log, &msg_2).unwrap();
    log.write_all(b"\n").unwrap();
    log.sync_all().unwrap();
    drop(log);
    thread.messages.push(msg_2);
    thread.updated_at = (base + chrono::Duration::seconds(2)).to_rfc3339();
    store.write_thread_metadata(&thread).unwrap();
    drop(lock);

    let result = handle.join().unwrap();
    assert!(matches!(result, Err(StoreError::HistoryChanged)));
    let final_thread = store.get_thread("thr_lock").unwrap();
    let ids: Vec<&str> = final_thread
        .messages
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, vec!["msg_1", "msg_2"]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn context_policy_uses_versioned_envelope_and_fails_closed() {
    let root = temp_root("fw-context-policy-envelope");
    let store = ThreadStore::open(&root).unwrap();
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 90,
        auto_clear_enabled: true,
        auto_clear_trigger: crate::context_policy::AutoClearTrigger::At95PctFull,
        context_window_k_tokens: Some(128),
        ..ContextPolicy::default()
    };
    store.set_context_policy(policy.clone()).unwrap();

    let policy_path = root.join(SESSIONS_DIR).join("context-policy.json");
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(&policy_path).unwrap()).unwrap();
    assert_eq!(raw["schema_version"], STORE_SCHEMA_VERSION);
    assert_eq!(
        raw["context_policy"]["auto_compact_threshold_pct"],
        serde_json::json!(90)
    );
    assert_eq!(store.context_policy().unwrap(), policy);

    // Unknown schema_version must fail closed.
    for bad_version in [0u8, STORE_SCHEMA_VERSION + 1] {
        let bad = serde_json::json!({
            "schema_version": bad_version,
            "context_policy": policy,
        });
        fs::write(&policy_path, bad.to_string()).unwrap();
        assert!(matches!(
            store.context_policy(),
            Err(StoreError::Corrupt(_))
        ));
    }

    // Unwrapped flat ContextPolicy without envelope must fail closed.
    fs::write(&policy_path, serde_json::to_vec(&policy).unwrap()).unwrap();
    assert!(matches!(
        store.context_policy(),
        Err(StoreError::Corrupt(_))
    ));

    // Unknown top-level field in envelope must fail closed.
    let extra = serde_json::json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "context_policy": policy,
        "unexpected": true,
    });
    fs::write(&policy_path, extra.to_string()).unwrap();
    assert!(matches!(
        store.context_policy(),
        Err(StoreError::Corrupt(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn create_thread_cleans_up_orphan_clear_events_sidecar() {
    let root = temp_root("fw-threads-orphan-sidecar");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-06T10:00:00Z");

    let orphan_path = store.clear_events_dir().join("thr_orphan.json");
    let stale = StoredClearEvents {
        schema_version: STORE_SCHEMA_VERSION,
        thread_id: "thr_orphan".into(),
        clear_events: vec![ThreadClearEvent {
            cleared_at: base.to_rfc3339(),
            cleared_count: 5,
            handoff_message_id: "msg_stale".into(),
        }],
    };
    fs::write(&orphan_path, serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(orphan_path.is_file());
    let orphan_pending = store.clear_events_dir().join("thr_orphan.json.pending");
    fs::write(&orphan_pending, serde_json::to_vec(&stale).unwrap()).unwrap();
    let orphan_backup = store
        .threads_dir()
        .join("thr_orphan.messages.jsonl.pre-clear");
    fs::write(&orphan_backup, b"{\"stale\":true}\n").unwrap();

    let created = store
        .create_thread(
            NewThread {
                id: Some("thr_orphan".into()),
                title: "Fresh Thread".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            base,
        )
        .unwrap();
    assert!(created.clear_events.is_empty());
    assert!(!orphan_path.exists());
    assert!(!orphan_pending.exists() && !orphan_backup.exists());

    let loaded = store.get_thread("thr_orphan").unwrap();
    assert!(loaded.clear_events.is_empty());

    let _ = fs::remove_dir_all(&root);
}
