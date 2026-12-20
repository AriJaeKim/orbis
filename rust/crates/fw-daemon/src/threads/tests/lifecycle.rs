use super::*;

#[test]
fn main_console_is_created_on_open_and_listed_first() {
    let root = temp_root("fw-threads-main-console");
    let store = ThreadStore::open(&root).unwrap();
    let listed = store.list_threads().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, MAIN_CONSOLE_THREAD_ID);
    assert_eq!(listed[0].title, MAIN_CONSOLE_THREAD_TITLE);
    assert_eq!(listed[0].role.as_deref(), Some(MAIN_CONSOLE_ROLE));
    assert!(is_main_console(&listed[0]));
    assert_eq!(listed[0].provider, "auto");
    assert_eq!(listed[0].model, "auto");
    assert!(validate_model(&listed[0].model).is_ok());

    // A newer thread must still sort after the Main Console.
    let later = Utc::now() + chrono::Duration::hours(1);
    store
        .create_thread(
            NewThread {
                id: Some("thr_newer".into()),
                title: "Newer".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            later,
        )
        .unwrap();
    let listed = store.list_threads().unwrap();
    assert_eq!(listed[0].id, MAIN_CONSOLE_THREAD_ID);
    assert_eq!(listed[1].id, "thr_newer");
}

#[test]
fn main_console_is_recreated_and_cannot_be_duplicated() {
    let root = temp_root("fw-threads-main-console-heal");
    let store = ThreadStore::open(&root).unwrap();
    let first = store.ensure_main_console().unwrap();
    let again = ThreadStore::open(&root).unwrap().ensure_main_console().unwrap();
    assert_eq!(first.created_at, again.created_at);
    let err = store
        .create_thread(
            NewThread {
                id: Some(MAIN_CONSOLE_THREAD_ID.into()),
                title: "Imposter".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::AlreadyExists(_)));
    // Self-heal when the file is removed behind the store's back.
    std::fs::remove_file(root.join("sessions/threads/main-console.json")).unwrap();
    let listed = store.list_threads().unwrap();
    assert_eq!(listed[0].id, MAIN_CONSOLE_THREAD_ID);
}

#[test]
fn main_console_is_protected_from_removal() {
    assert!(ThreadStore::ensure_removable(MAIN_CONSOLE_THREAD_ID).is_err());
    assert!(ThreadStore::ensure_removable("thr_other").is_ok());
}

#[test]
fn validate_id_accepts_safe_ids_and_rejects_traversal_and_reserved_names() {
    for ok in [
        "thr_0123456789abcdef",
        "A",
        "task-1_foo",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    ] {
        assert!(validate_id(ok).is_ok(), "{ok}");
    }
    let too_long = "a".repeat(MAX_ID_LEN + 1);
    for bad in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "a..b",
        "foo.json",
        "-leading-dash",
        "_leading_underscore",
        "space here",
        "colon:stream",
        "null\0byte",
        "CON",
        "nul",
        "Com1",
        "LPT9",
        &too_long,
    ] {
        assert!(
            matches!(validate_id(bad), Err(StoreError::InvalidInput(_))),
            "{bad:?}"
        );
    }
}

#[test]
fn thread_and_message_lifecycle_persists_across_reopen() {
    let root = temp_root("fw-threads-lifecycle");
    let store = ThreadStore::open(&root).unwrap();
    let t1 = fixed_time("2026-12-06T10:00:00Z");
    let t2 = fixed_time("2026-12-06T10:05:00Z");
    let t3 = fixed_time("2026-12-06T10:10:00Z");

    let first = store
        .create_thread(
            NewThread {
                id: Some("thread-alpha".into()),
                title: "  Phase 1A  ".into(),
                provider: "Claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            t1,
        )
        .unwrap();
    assert_eq!(first.id, "thread-alpha");
    assert_eq!(first.title, "Phase 1A");
    assert_eq!(first.provider, "claude");
    assert!(first.messages.is_empty());

    let second = store
        .create_thread(
            NewThread {
                id: None,
                title: "Second thread".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                project_id: None,
            },
            t2,
        )
        .unwrap();
    assert!(second.id.starts_with("thr_"));

    // Duplicate explicit ID fails cleanly.
    assert!(matches!(
        store.create_thread(
            NewThread {
                id: Some("thread-alpha".into()),
                title: "Dup".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            t2
        ),
        Err(StoreError::AlreadyExists(_))
    ));

    let (msg, updated) = store
        .append_message(
            "thread-alpha",
            NewMessage {
                id: Some("msg-1".into()),
                role: "user".into(),
                content: "Start cutover".into(),
                finish_reason: None,
                partial: false,
            },
            t3,
        )
        .unwrap();
    assert_eq!(msg.id, "msg-1");
    assert_eq!(updated.messages.len(), 1);
    assert_eq!(updated.updated_at, t3.to_rfc3339());

    // Reopen from disk and confirm ordering (newest updated first) + schema envelope.
    let reopened = ThreadStore::open(&root).unwrap();
    let list = reopened.list_threads().unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].id, MAIN_CONSOLE_THREAD_ID);
    assert_eq!(list[1].id, "thread-alpha");
    assert_eq!(list[2].id, second.id);
    assert_eq!(reopened.get_thread("thread-alpha").unwrap(), updated);

    let raw: serde_json::Value = serde_json::from_slice(
        &fs::read(reopened.threads_dir().join("thread-alpha.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(raw["schema_version"], STORE_SCHEMA_VERSION);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hundred_appends_write_under_ten_percent_of_full_rewrites() {
    let root = temp_root("fw-threads-write-volume");
    let store = ThreadStore::open(&root).unwrap();
    let mut thread = new_thread(&store, "volume");
    let log = store.messages_path(&thread.id);
    let metadata = store.thread_path(&thread.id).unwrap();
    let mut previous_log_size = 0;
    let mut written = 0;
    let mut rewrite_bytes = 0;
    for i in 0..100 {
        let (_, updated) = store
            .append_message(
                "volume",
                input(&format!("msg-{i}"), "x".repeat(32 * 1024)),
                fixed_time("2026-12-06T10:05:00Z"),
            )
            .unwrap();
        thread = updated;
        let log_size = fs::metadata(&log).unwrap().len();
        // Each atomic replacement writes this metadata payload once.
        written += log_size - previous_log_size + fs::metadata(&metadata).unwrap().len();
        previous_log_size = log_size;
        rewrite_bytes += serde_json::to_vec(&serde_json::json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "thread": thread,
        }))
        .unwrap()
        .len() as u64;
    }
    println!("append bytes: {written}; full rewrite bytes: {rewrite_bytes}");
    assert!(written * 10 <= rewrite_bytes);
    // Previously 0 + 1 + ... + 99 old records were parsed.
    assert_eq!(store.logs.lock().unwrap().parsed, 0);
    drop(store);
    let reopened = ThreadStore::open(&root).unwrap();
    assert_eq!(thread.messages.len(), 100);
    assert_eq!(reopened.get_thread("volume").unwrap(), thread);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn maximum_size_messages_round_trip_beyond_legacy_limit() {
    let root = temp_root("fw-threads-large");
    let store = ThreadStore::open(&root).unwrap();
    let mut thread = new_thread(&store, "large");
    for i in 0..33 {
        // NUL exercises the maximum JSON escape expansion as well.
        let content = if i == 0 { '\0' } else { 'x' }.to_string();
        (_, thread) = store
            .append_message(
                "large",
                input(
                    &format!("msg-{i}"),
                    content.repeat(MAX_MESSAGE_CONTENT_BYTES),
                ),
                fixed_time("2026-12-06T10:05:00Z"),
            )
            .unwrap();
    }
    assert_eq!(thread.messages.len(), 33);
    assert!(
        fs::metadata(store.messages_path("large")).unwrap().len()
            > MAX_THREAD_FILE_BYTES as u64
    );
    drop(store);
    assert_eq!(
        ThreadStore::open(&root)
            .unwrap()
            .get_thread("large")
            .unwrap(),
        thread
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn legacy_migration_and_restart_recover_complete_lines_and_discard_partial_tail() {
    let root = temp_root("fw-threads-recovery");
    let store = ThreadStore::open(&root).unwrap();
    let mut legacy = new_thread(&store, "recovery");
    let first = ThreadMessage {
        id: "first".into(),
        role: "user".into(),
        content: "legacy body".into(),
        created_at: legacy.created_at.clone(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: None,
    };
    legacy.messages.push(first.clone());
    let path = store.thread_path("recovery").unwrap();
    atomic(
        &path,
        &serde_json::to_vec(&StoredThread {
            schema_version: STORE_SCHEMA_VERSION,
            thread: StoredThreadBody::from(&legacy),
            message_count: None,
        })
        .unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(store.get_thread("recovery").unwrap(), legacy);
    let now = fixed_time("2026-12-06T10:05:00Z");
    let (second, _) = store
        .append_message("recovery", input("second", "new body".into()), now)
        .unwrap();
    let third = ThreadMessage {
        id: "third".into(),
        role: "assistant".into(),
        content: "synced before metadata".into(),
        created_at: fixed_time("2026-12-06T10:10:00Z").to_rfc3339(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: None,
    };
    let mut log = OpenOptions::new()
        .append(true)
        .open(store.messages_path("recovery"))
        .unwrap();
    serde_json::to_writer(&mut log, &third).unwrap();
    log.write_all(b"\n{\"id\":\"partial").unwrap();
    log.sync_all().unwrap();
    drop(log);
    drop(store);

    let reopened = ThreadStore::open(&root).unwrap();
    let recovered = reopened.get_thread("recovery").unwrap();
    assert_eq!(recovered.updated_at, third.created_at);
    assert_eq!(recovered.messages, [first, second, third]);
    assert!(matches!(
        reopened.append_message("recovery", input("third", "duplicate".into()), now),
        Err(StoreError::AlreadyExists(_))
    ));
    let (fourth, updated) = reopened
        .append_message("recovery", input("fourth", "after repair".into()), now)
        .unwrap();
    assert_eq!(&updated.messages[..3], recovered.messages.as_slice());
    assert_eq!(updated.messages[3], fourth);
    new_thread(&reopened, "other");
    reopened
        .append_message("other", input("third", "allowed".into()), now)
        .unwrap();
    drop(reopened);
    assert_eq!(
        ThreadStore::open(&root)
            .unwrap()
            .get_thread("recovery")
            .unwrap(),
        updated
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn synced_message_survives_metadata_write_failure_without_duplicate() {
    let root = temp_root("fw-threads-metadata-failure");
    let mut store = ThreadStore::open(&root).unwrap();
    new_thread(&store, "committed");
    let now = fixed_time("2026-12-06T10:05:00Z");
    store.fail_metadata_write = true;
    let (_, updated) = store
        .append_message("committed", input("first", "durable".into()), now)
        .unwrap();
    let reopened = ThreadStore::open(&root).unwrap();
    let path = reopened.thread_path("committed").unwrap();
    assert_eq!(
        reopened
            .read_thread_file("committed", &path)
            .unwrap()
            .message_count,
        Some(0)
    );
    assert_eq!(reopened.get_thread("committed").unwrap(), updated);
    assert!(matches!(
        reopened.append_message("committed", input("first", "durable".into()), now),
        Err(StoreError::AlreadyExists(_))
    ));
    assert_eq!(reopened.get_thread("committed").unwrap().messages.len(), 1);
    reopened
        .append_message("committed", input("second", "next".into()), now)
        .unwrap();
    assert_eq!(
        reopened
            .read_thread_file("committed", &path)
            .unwrap()
            .message_count,
        Some(2)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn thread_log_cap_bounds_appends_and_reads() {
    let root = temp_root("fw-threads-log-cap");
    let mut store = ThreadStore::open(&root).unwrap();
    new_thread(&store, "bounded");
    let now = fixed_time("2026-12-06T10:05:00Z");
    let (_, updated) = store
        .append_message("bounded", input("first", "body".into()), now)
        .unwrap();
    let path = store.messages_path("bounded");
    let original = fs::read(&path).unwrap();
    store.max_thread_log_bytes = original.len() as u64;
    assert!(matches!(
        store.append_message("bounded", input("second", "body".into()), now),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(store.get_thread("bounded").unwrap(), updated);
    store.max_thread_log_bytes -= 1;
    assert!(matches!(
        store.get_thread("bounded"),
        Err(StoreError::Corrupt(_))
    ));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn only_an_uncommitted_final_invalid_line_is_recoverable() {
    let root = temp_root("fw-threads-invalid-tail");
    let store = ThreadStore::open(&root).unwrap();
    new_thread(&store, "recover");
    let now = fixed_time("2026-12-06T10:05:00Z");
    let (_, committed) = store
        .append_message("recover", input("first", "body".into()), now)
        .unwrap();
    let path = store.messages_path("recover");
    let original = fs::read(&path).unwrap();
    let mut invalid_role = committed.messages[0].clone();
    invalid_role.role = "invalid".into();
    let mut invalid_role_line = serde_json::to_vec(&invalid_role).unwrap();
    invalid_role_line.push(b'\n');
    for bad_line in [b"{invalid}\n".as_slice(), invalid_role_line.as_slice()] {
        fs::write(&path, bad_line).unwrap();
        assert!(matches!(
            store.get_thread("recover"),
            Err(StoreError::Corrupt(_))
        ));
        fs::write(&path, [&original[..], bad_line, b"partial"].concat()).unwrap();
        assert!(matches!(
            store.get_thread("recover"),
            Err(StoreError::Corrupt(_))
        ));
        fs::write(&path, [&original[..], bad_line].concat()).unwrap();
        assert_eq!(store.get_thread("recover").unwrap(), committed);
        let (_, repaired) = store
            .append_message("recover", input("second", "body".into()), now)
            .unwrap();
        assert_eq!(store.get_thread("recover").unwrap(), repaired);
        fs::write(&path, &original).unwrap();
        store.write_thread_metadata(&committed).unwrap();
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn missing_new_format_log_is_corrupt() {
    let root = temp_root("fw-threads-missing-log");
    let store = ThreadStore::open(&root).unwrap();
    new_thread(&store, "missing");
    fs::remove_file(store.messages_path("missing")).unwrap();
    assert!(matches!(
        store.get_thread("missing"),
        Err(StoreError::Corrupt(message)) if message == "message log missing"
    ));
    assert!(matches!(
        store.append_message(
            "missing",
            input("first", "body".into()),
            fixed_time("2026-12-06T10:05:00Z"),
        ),
        Err(StoreError::Corrupt(message)) if message == "message log missing"
    ));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn open_rejects_redirected_state_dir() {
    let f = RedirectFixture::new("fw-threads-reparse");
    assert!(ThreadStore::open(&f.link).is_err());
    assert!(fs::read_dir(&f.target).unwrap().next().is_none());
}

#[test]
fn message_finish_reason_and_partial_round_trip_and_stay_legacy_compatible() {
    let root = temp_root("fw-threads-partial-status");
    let store = ThreadStore::open(&root).unwrap();
    let now = fixed_time("2026-12-07T19:30:00Z");
    new_thread(&store, "thr_partial");

    // Legacy JSONL line without finish_reason or partial fields.
    let mut log = OpenOptions::new()
        .append(true)
        .open(store.messages_path("thr_partial"))
        .unwrap();
    writeln!(
        log,
        r#"{{"id":"msg_legacy","role":"assistant","content":"legacy complete","created_at":"2026-12-07T19:29:00Z"}}"#
    )
    .unwrap();
    log.sync_all().unwrap();
    drop(log);
    let thread = store.get_thread("thr_partial").unwrap();
    assert_eq!(thread.messages.len(), 1);
    assert_eq!(thread.messages[0].finish_reason, None);
    assert!(!thread.messages[0].partial);

    // Append a token-limited partial reply and an ordinary stop reply.
    let (partial_msg, _) = store
        .append_message(
            "thr_partial",
            NewMessage {
                id: Some("msg_partial".into()),
                role: "assistant".into(),
                content: "Cut off mid-sentence".into(),
                finish_reason: Some("length".into()),
                partial: true,
            },
            now,
        )
        .unwrap();
    assert!(partial_msg.partial);
    assert_eq!(partial_msg.finish_reason.as_deref(), Some("length"));

    let (max_tokens_msg, _) = store
        .append_message(
            "thr_partial",
            NewMessage {
                id: Some("msg_max_tokens".into()),
                role: "assistant".into(),
                content: "Also cut off".into(),
                finish_reason: Some("max_tokens".into()),
                partial: false,
            },
            now + chrono::Duration::seconds(1),
        )
        .unwrap();
    assert!(max_tokens_msg.partial);
    assert_eq!(max_tokens_msg.finish_reason.as_deref(), Some("max_tokens"));

    let (stop_msg, _) = store
        .append_message(
            "thr_partial",
            NewMessage {
                id: Some("msg_stop".into()),
                role: "assistant".into(),
                content: "Complete reply".into(),
                finish_reason: Some("stop".into()),
                partial: false,
            },
            now + chrono::Duration::seconds(2),
        )
        .unwrap();
    assert!(!stop_msg.partial);
    assert_eq!(stop_msg.finish_reason.as_deref(), Some("stop"));

    // Reopen store and verify round-trip across reload.
    drop(store);
    let reopened = ThreadStore::open(&root).unwrap();
    let loaded = reopened.get_thread("thr_partial").unwrap();
    assert_eq!(loaded.messages.len(), 4);
    assert_eq!(loaded.messages[0].id, "msg_legacy");
    assert!(!loaded.messages[0].partial);
    assert_eq!(loaded.messages[0].finish_reason, None);

    assert_eq!(loaded.messages[1].id, "msg_partial");
    assert_eq!(loaded.messages[1].content, "Cut off mid-sentence");
    assert!(loaded.messages[1].partial);
    assert_eq!(loaded.messages[1].finish_reason.as_deref(), Some("length"));

    assert_eq!(loaded.messages[2].id, "msg_max_tokens");
    assert!(loaded.messages[2].partial);
    assert_eq!(loaded.messages[2].finish_reason.as_deref(), Some("max_tokens"));

    assert_eq!(loaded.messages[3].id, "msg_stop");
    assert!(!loaded.messages[3].partial);
    assert_eq!(loaded.messages[3].finish_reason.as_deref(), Some("stop"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn delete_removes_projection_marker_before_thread_id_reuse() {
    let root = crate::storage::tests::TempDir::new("delete-projection");
    let store = ThreadStore::open(root.path()).unwrap();
    let id = "thr_reused";
    new_thread(&store, id);
    let marker = store.projection_pending_path(id);
    crate::storage::atomic_private(&marker, b"msg_pending").unwrap();
    store.delete_thread(id).unwrap();
    assert!(!marker.exists());
    new_thread(&store, id);
    assert!(store.get_thread(id).unwrap().messages.is_empty());
}
