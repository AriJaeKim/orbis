use super::*;

#[test]
fn restart_after_projection_marker_only_restores_bounded_tail() {
    check_interrupted_projection_tail("marker-only", b"");
}

#[test]
fn restart_after_truncated_projection_restores_bounded_tail() {
    check_interrupted_projection_tail("truncated-row", br#"{"id":"pending","role":"user""#);
}

fn check_interrupted_projection_tail(label: &str, fragment: &[u8]) {
    let root = temp_root(label);
    let store = ThreadStore::open(&root).unwrap();
    let id = "thr_pending_tail";
    new_thread(&store, id);
    let base = fixed_time("2026-12-09T10:00:00Z");
    for i in 0..12 {
        store
            .append_message(
                id,
                input(&format!("msg_{i}"), "x".repeat(4096)),
                base + chrono::Duration::seconds(i + 1),
            )
            .unwrap();
    }
    let marker = store.projection_pending_path(id);
    let log = store.messages_path(id);
    drop(store);
    crate::storage::atomic_private(&marker, b"pending").unwrap();
    let mut bytes = fs::read(&log).unwrap();
    bytes.extend_from_slice(fragment);
    crate::storage::atomic_private(&log, &bytes).unwrap();

    let reopened = ThreadStore::open(&root).unwrap();
    let first = reopened.get_thread_tail_limited(id, 8192, 1, None).unwrap();
    assert_eq!(first.thread.messages[0].id, "msg_11");
    assert!(!marker.exists());
    let second = reopened.get_thread_tail_limited(id, 8192, 1, None).unwrap();
    assert_eq!(second.thread.messages, first.thread.messages);
    assert!(second.bytes_scanned <= TAIL_SEEK_CHUNK_BYTES as u64);
    assert!(second.bytes_scanned < bytes.len() as u64);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tail_page_seeks_from_eof_across_multi_chunk_jsonl_and_walks_without_gaps() {
    const MESSAGE_COUNT: usize = 36;
    const MEDIUM_PAYLOAD_BYTES: usize = 2 * 1024;
    const OVERSIZED_CHUNK_PAYLOAD_BYTES: usize = TAIL_SEEK_CHUNK_BYTES + 4 * 1024;
    const SMALL_PAGE_MAX_BYTES: usize = 5 * 1024;
    const LARGE_PAGE_MAX_BYTES: usize = TAIL_SEEK_CHUNK_BYTES + 8 * 1024;
    const OVERSIZED_MSG_INDEX: usize = 12;

    let root = temp_root("fw-threads-reverse-tail-multi");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-09T10:00:00Z");
    store
        .create_thread(
            NewThread {
                id: Some("thr_tail_multi".into()),
                title: "Multi-chunk tail seek".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            base,
        )
        .unwrap();

    for idx in 0..MESSAGE_COUNT {
        let payload_len = if idx == OVERSIZED_MSG_INDEX {
            OVERSIZED_CHUNK_PAYLOAD_BYTES
        } else {
            MEDIUM_PAYLOAD_BYTES
        };
        let content = format!("entry-{idx:02}-{}", "a".repeat(payload_len));
        let ts = base + chrono::Duration::seconds(idx as i64 + 1);
        store
            .append_message(
                "thr_tail_multi",
                NewMessage {
                    id: Some(format!("msg_{idx:02}")),
                    role: if idx % 2 == 0 { "user" } else { "assistant" }.into(),
                    content,
                    finish_reason: None,
                    partial: false,
                },
                ts,
            )
            .unwrap();
    }

    let log_len = fs::metadata(store.messages_path("thr_tail_multi"))
        .unwrap()
        .len();
    assert!(
        log_len > (TAIL_SEEK_CHUNK_BYTES as u64) * 4,
        "fixture log must span multiple 16 KiB chunks, got {log_len} bytes"
    );

    // Cold newest-page read must seek from EOF and scan strictly less than the full log.
    let newest = store
        .get_thread_tail_page("thr_tail_multi", SMALL_PAGE_MAX_BYTES, None)
        .unwrap();
    assert!(newest.has_more);
    assert!(
        newest.bytes_scanned < log_len,
        "expected bounded EOF scan (< {log_len}), scanned {} bytes",
        newest.bytes_scanned
    );
    assert!(
        newest.bytes_scanned <= TAIL_SEEK_CHUNK_BYTES as u64,
        "newest small page should finish within one 16 KiB chunk, scanned {}",
        newest.bytes_scanned
    );
    assert_eq!(newest.thread.messages.len(), 2);
    assert_eq!(newest.thread.messages[0].id, "msg_34");
    assert_eq!(newest.thread.messages[1].id, "msg_35");
    assert_eq!(newest.oldest_message_id.as_deref(), Some("msg_34"));
    assert!(newest.page_bytes <= SMALL_PAGE_MAX_BYTES);

    // Walk backward all the way to BOF across chunk boundaries and the >16 KiB message.
    let full = store.get_thread("thr_tail_multi").unwrap();
    let mut collected_rev_pages: Vec<Vec<ThreadMessage>> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = store
            .get_thread_tail_page(
                "thr_tail_multi",
                LARGE_PAGE_MAX_BYTES,
                cursor.as_deref(),
            )
            .unwrap();
        assert!(page.page_bytes <= LARGE_PAGE_MAX_BYTES);
        assert!(!page.thread.messages.is_empty());
        let next_cursor = page.oldest_message_id.clone();
        let has_more = page.has_more;
        collected_rev_pages.push(page.thread.messages);
        if !has_more {
            break;
        }
        cursor = next_cursor;
    }
    collected_rev_pages.reverse();
    let reconstructed: Vec<ThreadMessage> = collected_rev_pages.into_iter().flatten().collect();
    assert_eq!(reconstructed, full.messages);

    // Requesting before the very first message yields an empty page with has_more=false.
    let before_first = store
        .get_thread_tail_page("thr_tail_multi", SMALL_PAGE_MAX_BYTES, Some("msg_00"))
        .unwrap();
    assert!(before_first.thread.messages.is_empty());
    assert!(!before_first.has_more);
    assert_eq!(before_first.oldest_message_id, None);
    assert_eq!(before_first.page_bytes, 0);

    // Error boundaries: zero max_bytes, oversized single message, unknown cursor.
    assert!(matches!(
        store.get_thread_tail_page("thr_tail_multi", 0, None),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        store.get_thread_tail_page("thr_tail_multi", 16, None),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        store.get_thread_tail_page("thr_tail_multi", SMALL_PAGE_MAX_BYTES, Some("msg_missing")),
        Err(StoreError::NotFound(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tail_page_handles_partial_eof_uncommitted_corrupt_tail_and_legacy_inline_threads() {
    const PAGE_BUDGET_BYTES: usize = 8 * 1024;
    let root = temp_root("fw-threads-reverse-tail-recovery");
    let store = ThreadStore::open(&root).unwrap();
    let base = fixed_time("2026-12-09T11:00:00Z");
    store
        .create_thread(
            NewThread {
                id: Some("thr_rec".into()),
                title: "Recovery parity".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            base,
        )
        .unwrap();
    for idx in 0..3 {
        let ts = base + chrono::Duration::seconds(idx as i64 + 1);
        store
            .append_message(
                "thr_rec",
                NewMessage {
                    id: Some(format!("msg_{idx}")),
                    role: "user".into(),
                    content: format!("hello-{idx}"),
                    finish_reason: None,
                    partial: false,
                },
                ts,
            )
            .unwrap();
    }

    // 1. Trailing unterminated partial line after a crash is ignored cleanly.
    let log_path = store.messages_path("thr_rec");
    let clean_log_bytes = fs::read(&log_path).unwrap();
    {
        let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
        f.write_all(br#"{"id":"msg_partial","role":"user""#).unwrap();
    }
    let page = store
        .get_thread_tail_page("thr_rec", PAGE_BUDGET_BYTES, None)
        .unwrap();
    let ids: Vec<&str> = page.thread.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["msg_0", "msg_1", "msg_2"]);
    assert!(!page.has_more);

    // 2. Single corrupt uncommitted newline-terminated tail line recovers via full fallback.
    fs::write(&log_path, &clean_log_bytes).unwrap();
    {
        let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
        f.write_all(b"{corrupt_uncommitted_line}\n").unwrap();
    }
    let recovered = store
        .get_thread_tail_page("thr_rec", PAGE_BUDGET_BYTES, None)
        .unwrap();
    let full = store.get_thread("thr_rec").unwrap();
    assert_eq!(recovered.thread.messages, full.messages);

    // 3. Corrupt line followed by another line fails closed identically to get_thread.
    {
        let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
        f.write_all(b"{second_corrupt_line}\n").unwrap();
    }
    assert!(matches!(
        store.get_thread_tail_page("thr_rec", PAGE_BUDGET_BYTES, None),
        Err(StoreError::Corrupt(_))
    ));

    // 4. Legacy inline thread (message_count = None) slices cleanly from tail.
    let legacy_path = store.threads_dir().join("thr_legacy_tail.json");
    let legacy_json = serde_json::json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "thread": {
            "id": "thr_legacy_tail",
            "title": "Legacy inline",
            "provider": "claude",
            "model": "claude-opus-4-6",
            "created_at": base.to_rfc3339(),
            "updated_at": base.to_rfc3339(),
            "messages": [
                {
                    "id": "leg_0",
                    "role": "user",
                    "content": "legacy-zero",
                    "created_at": base.to_rfc3339()
                },
                {
                    "id": "leg_1",
                    "role": "assistant",
                    "content": "legacy-one",
                    "created_at": (base + chrono::Duration::seconds(1)).to_rfc3339()
                }
            ]
        }
    });
    fs::write(&legacy_path, serde_json::to_vec(&legacy_json).unwrap()).unwrap();
    let legacy_page = store
        .get_thread_tail_page("thr_legacy_tail", PAGE_BUDGET_BYTES, None)
        .unwrap();
    assert_eq!(legacy_page.thread.messages.len(), 2);
    assert_eq!(legacy_page.oldest_message_id.as_deref(), Some("leg_0"));
    assert!(!legacy_page.has_more);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn wake_lane_sorting_and_unread_steer_reopening_are_deterministic() {
    let mut queue = vec![
        WakeQueueItem {
            id: "u_early".into(),
            lane: WakeLane::UserMessage,
            requested_at_ms: 100,
            sequence: 1,
            run_id: None,
            state: WakeDeliveryState::Pending,
        },
        WakeQueueItem {
            id: "w_late".into(),
            lane: WakeLane::WakeNotification,
            requested_at_ms: 250,
            sequence: 5,
            run_id: None,
            state: WakeDeliveryState::Pending,
        },
        WakeQueueItem {
            id: "d_tie_b".into(),
            lane: WakeLane::DelegatedCompletion,
            requested_at_ms: 200,
            sequence: 4,
            run_id: Some("del_b".into()),
            state: WakeDeliveryState::SteeredQueued,
        },
        WakeQueueItem {
            id: "d_tie_a".into(),
            lane: WakeLane::DelegatedCompletion,
            requested_at_ms: 200,
            sequence: 3,
            run_id: Some("del_a".into()),
            state: WakeDeliveryState::SteeredQueued,
        },
        WakeQueueItem {
            id: "w_early".into(),
            lane: WakeLane::WakeNotification,
            requested_at_ms: 150,
            sequence: 2,
            run_id: None,
            state: WakeDeliveryState::Consumed,
        },
        WakeQueueItem {
            id: "u_same_ts_b".into(),
            lane: WakeLane::UserMessage,
            requested_at_ms: 100,
            sequence: 1,
            run_id: None,
            state: WakeDeliveryState::Interrupted,
        },
    ];

    sort_wake_queue(&mut queue);

    // DelegatedCompletion drains before WakeNotification before UserMessage,
    // even when UserMessage had an earlier timestamp.
    let ordered_ids: Vec<&str> = queue.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ordered_ids,
        vec![
            "d_tie_a",
            "d_tie_b",
            "w_early",
            "w_late",
            "u_early",
            "u_same_ts_b",
        ]
    );
    assert!(WakeLane::DelegatedCompletion < WakeLane::WakeNotification);
    assert!(WakeLane::WakeNotification < WakeLane::UserMessage);

    // Unread SteeredQueued wakes are atomically reopened to Pending at turn end.
    let reopened = reopen_unread_steered_wakes(&mut queue);
    assert_eq!(reopened, 2);
    assert_eq!(queue[0].state, WakeDeliveryState::Pending);
    assert_eq!(queue[1].state, WakeDeliveryState::Pending);
    assert_eq!(queue[2].state, WakeDeliveryState::Consumed);
    assert_eq!(queue[5].state, WakeDeliveryState::Interrupted);
    assert_eq!(reopen_unread_steered_wakes(&mut queue), 0);
}

#[test]
fn run_message_index_groups_messages_in_linear_pass_with_direct_lookup() {
    const TOTAL_RUNS: usize = 250;
    const MESSAGES_PER_RUN: usize = 4;

    let mut messages = Vec::with_capacity(TOTAL_RUNS * MESSAGES_PER_RUN + 3);
    for step in 0..MESSAGES_PER_RUN {
        for run_idx in 0..TOTAL_RUNS {
            let run_id = format!("del_{run_idx:04}");
            // Mix `run_id` primary key and `delegate_id` fallback key.
            let metadata = if run_idx % 2 == 0 {
                serde_json::json!({"run_id": run_id, "step": step})
            } else {
                serde_json::json!({"delegate_id": run_id, "step": step})
            };
            messages.push(ThreadMessage {
                id: format!("msg_{run_idx:04}_{step}"),
                role: "delegate".into(),
                content: format!("output {step}"),
                created_at: "2026-12-09T12:00:00Z".into(),
                finish_reason: None,
                partial: false,
                kind: None,
                metadata: Some(metadata),
            });
        }
    }
    // Messages with no metadata, empty run_id, or run_id taking precedence over delegate_id.
    messages.push(ThreadMessage {
        id: "msg_no_meta".into(),
        role: "user".into(),
        content: "plain user message".into(),
        created_at: "2026-12-09T12:00:01Z".into(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: None,
    });
    messages.push(ThreadMessage {
        id: "msg_empty_run".into(),
        role: "delegate".into(),
        content: "ignored".into(),
        created_at: "2026-12-09T12:00:02Z".into(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: Some(serde_json::json!({"run_id": ""})),
    });
    messages.push(ThreadMessage {
        id: "msg_precedence".into(),
        role: "delegate".into(),
        content: "prefers run_id".into(),
        created_at: "2026-12-09T12:00:03Z".into(),
        finish_reason: None,
        partial: false,
        kind: None,
        metadata: Some(serde_json::json!({
            "run_id": "del_primary",
            "delegate_id": "del_secondary"
        })),
    });

    let index = RunMessageIndex::from_messages(&messages);
    assert_eq!(index.run_count(), TOTAL_RUNS + 1);
    assert!(index.has_messages_for_run("del_0000"));
    assert!(index.has_messages_for_run("del_0249"));
    assert!(index.has_messages_for_run("del_primary"));
    assert!(!index.has_messages_for_run("del_secondary"));
    assert!(!index.has_messages_for_run("del_missing"));
    assert!(index.messages_for_run("del_missing").is_empty());
    assert_eq!(index.latest_for_run("del_missing"), None);

    // Chronological order per run is preserved across all 250 runs (1,000 messages).
    for run_idx in [0usize, 1, 127, 249] {
        let run_id = format!("del_{run_idx:04}");
        let grouped = index.messages_for_run(&run_id);
        assert_eq!(grouped.len(), MESSAGES_PER_RUN);
        let ids: Vec<&str> = grouped.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                format!("msg_{run_idx:04}_0"),
                format!("msg_{run_idx:04}_1"),
                format!("msg_{run_idx:04}_2"),
                format!("msg_{run_idx:04}_3"),
            ]
        );
        assert_eq!(
            index.latest_for_run(&run_id).map(|m| m.id.as_str()),
            Some(format!("msg_{run_idx:04}_3").as_str())
        );
    }

    // Convenience HashMap helper matches RunMessageIndex.
    let map = group_messages_by_run_id(&messages);
    assert_eq!(map.len(), TOTAL_RUNS + 1);
    assert_eq!(map["del_primary"].len(), 1);
    assert_eq!(map["del_primary"][0].id, "msg_precedence");
}
