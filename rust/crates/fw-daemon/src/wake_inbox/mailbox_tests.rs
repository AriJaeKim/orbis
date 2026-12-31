#![forbid(unsafe_code)]

use super::*;
use crate::storage::tests::TempDir;
use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use serde_json::json;

fn sample_msg(from: &str, to: &str, kind: MessageKind, body: &str) -> NewMessage {
    NewMessage {
        from: from.to_owned(),
        to: to.to_owned(),
        kind,
        urgency: MessageUrgency::Queue,
        subject: "handoff subject".to_owned(),
        body: body.to_owned(),
        refs: vec!["pr:567".to_owned()],
        reply_to: None,
        ml_tainted: false,
        operator_originated: false,
        dedupe_key: None,
    }
}

#[test]
fn send_poll_ack_roundtrip_persists_across_reopen_and_projects_to_wake_inbox() {
    let tmp = TempDir::new("fw-mailbox-roundtrip");
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let inbox = WakeInbox::open(tmp.path()).unwrap();

    let sent = inbox
        .send_message(
            sample_msg(
                "orbis:main-console",
                "orbis:worker-1",
                MessageKind::Handoff,
                "ready to review",
            ),
            now,
        )
        .unwrap();
    assert!(!sent.deduplicated);
    assert_eq!(sent.message.seq, 1);
    assert_eq!(sent.message.state, MessageState::Queued);
    assert!(tmp.path().join("thread-messages.json").exists());

    // Backward-compatible read-only view via /v1/wake/inbox sees the same sequence.
    let wake_page = inbox.poll(Some("worker-1"), 0, 10);
    assert_eq!(wake_page.events.len(), 1);
    assert_eq!(wake_page.events[0].sequence, 1);
    assert_eq!(wake_page.events[0].kind, KIND_MAILBOX_MESSAGE);
    assert_eq!(wake_page.events[0].payload["id"], sent.message.id);
    assert_eq!(wake_page.events[0].payload["kind"], "handoff");

    // Reopen from disk and poll via mailbox API.
    let reopened = WakeInbox::open(tmp.path()).unwrap();
    let page = reopened
        .poll_messages(Some("worker-1"), 0, 10, false, true)
        .unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0], sent.message);
    assert_eq!(page.next_since, 1);
    assert!(!page.has_more);

    // Pending for prompt includes queued message; ack clears pending state.
    assert_eq!(reopened.pending_for_prompt("worker-1").len(), 1);
    let acked = reopened
        .ack_message(&sent.message.id, Some("worker-1"), true)
        .unwrap();
    assert!(!acked.already_acked);
    assert_eq!(acked.message.state, MessageState::Acked);
    assert!(reopened.pending_for_prompt("worker-1").is_empty());

    // Repeated ack is idempotent and persists across reopen.
    let reopened2 = WakeInbox::open(tmp.path()).unwrap();
    let second = reopened2.ack_message(&sent.message.id, None, true).unwrap();
    assert!(second.already_acked);
    assert_eq!(second.message.state, MessageState::Acked);
}

#[test]
fn dedupe_key_is_idempotent_without_advancing_sequence_or_bot_loop() {
    let tmp = TempDir::new("fw-mailbox-dedupe");
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let inbox = WakeInbox::open(tmp.path()).unwrap();

    let mut msg = sample_msg("orbis:a", "orbis:b", MessageKind::Note, "first");
    msg.dedupe_key = Some("retry-key-1".to_owned());

    let first = inbox.send_message(msg.clone(), now).unwrap();
    assert!(!first.deduplicated);
    assert_eq!(first.message.seq, 1);

    let second = inbox
        .send_message(msg, now + ChronoDuration::seconds(1))
        .unwrap();
    assert!(second.deduplicated);
    assert_eq!(second.message, first.message);
    assert_eq!(inbox.latest_sequence(), 1);
    assert_eq!(
        inbox
            .poll_messages(Some("orbis:b"), 0, 10, false, true)
            .unwrap()
            .messages
            .len(),
        1
    );
}

#[test]
fn bot_loop_breaker_trips_across_all_message_kinds_and_persists_hold() {
    let tmp = TempDir::new("fw-mailbox-loop");
    let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let inbox = WakeInbox::open(tmp.path()).unwrap();

    let kinds = [
        MessageKind::Note,
        MessageKind::Handoff,
        MessageKind::BookmarkRef,
        MessageKind::Status,
        MessageKind::Completion,
        MessageKind::PrUpdate,
    ];
    // Alternating A -> B, B -> A across distinct kinds: 1 initial + 4 reversals admitted, 5th trips.
    for (idx, kind) in kinds.iter().take(5).enumerate() {
        let (from, to) = if idx % 2 == 0 {
            ("bot-a", "delegate:bot-b")
        } else {
            ("bot-b", "delegate:bot-a")
        };
        let res = inbox.send_message(
            sample_msg(from, to, *kind, &format!("turn {idx}")),
            t0 + ChronoDuration::seconds(idx as i64 * 5),
        );
        assert!(
            res.is_ok(),
            "turn {idx} ({kind:?}) should be admitted: {res:?}"
        );
    }
    let tripped = inbox.send_message(
        sample_msg(
            "delegate:bot-b",
            "delegate:bot-a",
            MessageKind::PrUpdate,
            "turn 5",
        ),
        t0 + ChronoDuration::seconds(25),
    );
    assert_eq!(tripped, Err(MailboxError::BotLoopBlocked));

    // Reopen from disk: active hold survives restart until the window expires.
    let reopened = WakeInbox::open(tmp.path()).unwrap();
    let still_held = reopened.send_message(
        sample_msg(
            "delegate:bot-a",
            "delegate:bot-b",
            MessageKind::Note,
            "during hold",
        ),
        t0 + ChronoDuration::seconds(30),
    );
    assert_eq!(still_held, Err(MailboxError::BotLoopBlocked));

    // After the 120s window expires, traffic resumes.
    let resumed = reopened.send_message(
        sample_msg(
            "delegate:bot-a",
            "delegate:bot-b",
            MessageKind::Note,
            "after cooldown",
        ),
        t0 + ChronoDuration::seconds(130),
    );
    assert!(resumed.is_ok());
}

#[test]
fn full_queue_rejection_preserves_bot_loop_state_across_reopen() {
    let tmp = TempDir::new("fw-mailbox-full-guard");
    let inbox = WakeInbox::open(tmp.path()).unwrap();
    let now = Utc::now();
    for i in 0..MAX_MESSAGES_PER_RECIPIENT {
        let msg = sample_msg("a", "b", MessageKind::Note, &format!("hi {i}"));
        inbox.send_message(msg, now).unwrap();
    }
    let path = tmp.path().join(mailbox::FILE);
    let before = std::fs::read(&path).unwrap();
    let guard = serde_json::to_value(&inbox.lock_state().bot_loops).unwrap();
    let rejected = sample_msg("c", "b", MessageKind::Note, "overflow");
    assert_eq!(
        inbox.send_message(rejected, now + ChronoDuration::seconds(130)),
        Err(MailboxError::RecipientQueueFull)
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
    for store in [inbox, WakeInbox::open(tmp.path()).unwrap()] {
        assert_eq!(
            serde_json::to_value(&store.lock_state().bot_loops).unwrap(),
            guard
        );
    }
}

#[test]
fn per_recipient_cap_and_acked_eviction_bound_storage() {
    let inbox = WakeInbox::new();
    let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let mut ids = Vec::new();
    for i in 0..MAX_MESSAGES_PER_RECIPIENT {
        let out = inbox
            .send_message(
                sample_msg(
                    "orbis:main-console",
                    "orbis:target",
                    MessageKind::Status,
                    &format!("m{i}"),
                ),
                t0 + ChronoDuration::seconds(i as i64),
            )
            .unwrap();
        ids.push(out.message.id);
    }
    // Queue full when all 64 messages are unacknowledged.
    let full = inbox.send_message(
        sample_msg(
            "orbis:main-console",
            "orbis:target",
            MessageKind::Status,
            "overflow",
        ),
        t0 + ChronoDuration::seconds(100),
    );
    assert_eq!(full, Err(MailboxError::RecipientQueueFull));

    // Acknowledging the oldest message frees capacity by evicting it on the next insert.
    inbox
        .ack_message(&ids[0], Some("orbis:target"), true)
        .unwrap();
    let admitted = inbox
        .send_message(
            sample_msg(
                "orbis:main-console",
                "orbis:target",
                MessageKind::Status,
                "admitted",
            ),
            t0 + ChronoDuration::seconds(101),
        )
        .unwrap();
    assert_eq!(admitted.message.body, "admitted");
    assert_eq!(
        inbox.messages_for("orbis:target", true).len(),
        MAX_MESSAGES_PER_RECIPIENT
    );
}

#[test]
fn refused_receipt_persists_without_waking_recipient_and_cannot_be_acked() {
    let tmp = TempDir::new("fw-mailbox-refused");
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let inbox = WakeInbox::open(tmp.path()).unwrap();

    let receipt = inbox
        .record_refused_message(
            "orbis:main-console",
            "orbis:claude-thread",
            MessageKind::Handoff,
            MessageUrgency::Steer,
            None,
            "claude_ml_context_excluded",
            now,
        )
        .unwrap();
    assert_eq!(receipt.state, MessageState::Refused);
    assert_eq!(
        receipt.refusal_reason.as_deref(),
        Some("claude_ml_context_excluded")
    );
    assert!(receipt.body.is_empty());
    assert!(receipt.refs.is_empty());

    // Default poll and wake inbox never deliver refused receipts.
    assert!(
        inbox
            .poll_messages(Some("orbis:claude-thread"), 0, 10, false, true)
            .unwrap()
            .messages
            .is_empty()
    );
    assert!(inbox.poll(Some("claude-thread"), 0, 10).events.is_empty());

    // Audit lookup / include_refused sees the persisted receipt after reopen.
    let reopened = WakeInbox::open(tmp.path()).unwrap();
    let found = reopened.message_by_id(&receipt.id).unwrap();
    assert_eq!(found.state, MessageState::Refused);
    assert_eq!(
        reopened
            .poll_messages(Some("orbis:claude-thread"), 0, 10, true, true)
            .unwrap()
            .messages
            .len(),
        1
    );
    assert_eq!(
        reopened.ack_message(&receipt.id, None, true),
        Err(MailboxError::Refused("message_refused"))
    );
}

#[test]
fn wake_events_and_mailbox_messages_share_monotonic_sequence_order() {
    let inbox = WakeInbox::new();
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();

    let s1 = inbox.push(
        "worker-1",
        KIND_PR_UPDATE,
        json!({"pr": 1}),
        "2026-12-20T10:00:00Z",
    );
    let m2 = inbox
        .send_message(
            sample_msg("orbis:main-console", "worker-1", MessageKind::Note, "hello"),
            now,
        )
        .unwrap();
    let s3 = inbox.push(
        "worker-1",
        KIND_DELEGATE_COMPLETION,
        json!({"ok": true}),
        "2026-12-20T10:00:02Z",
    );

    assert_eq!((s1, m2.message.seq, s3), (1, 2, 3));
    let page = inbox.poll(Some("worker-1"), 0, 10);
    assert_eq!(
        page.events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

#[test]
fn refusal_flood_preserves_full_queue_and_delivered_notice_until_explicit_ack() {
    let inbox = WakeInbox::new();
    let now = Utc::now();
    // Distinct full-size bodies, so the repeat guard does not refuse them.
    let body = |i: usize| format!("{i:x>MAX_MAILBOX_BODY_BYTES$}");
    for i in 0..MAX_MESSAGES_PER_RECIPIENT {
        inbox
            .send_message(sample_msg("a", "orbis:b", MessageKind::Note, &body(i)), now)
            .unwrap();
    }
    inbox.mark_applied_to_prompt(&HashSet::from([1]));
    let refuse = |reply| {
        inbox.record_refused_message(
            "a",
            "orbis:b",
            MessageKind::Note,
            MessageUrgency::Queue,
            reply,
            "claude_ml_context_excluded",
            now,
        )
    };
    assert_eq!(
        refuse(Some("bad/id".into())),
        Err(MailboxError::InvalidInput("invalid_reply_to"))
    );
    for _ in 0..=MAX_MESSAGES_PER_RECIPIENT {
        assert!(refuse(Some("untrusted".into())).unwrap().reply_to.is_none());
    }
    let active = inbox.messages_for("b", false);
    assert_eq!(active.len(), MAX_MESSAGES_PER_RECIPIENT);
    assert_eq!(active[0].state, MessageState::Delivered);
    assert_eq!(active[0].body, body(0));
    assert!(active[1..].iter().all(|m| m.state == MessageState::Queued));
    assert_eq!(
        inbox.pending_for_prompt("b").len(),
        MAX_MESSAGES_PER_RECIPIENT - 1
    );
    assert_eq!(
        inbox.messages_for("b", true).len(),
        2 * MAX_MESSAGES_PER_RECIPIENT
    );
    assert!(
        !inbox
            .ack_message(&active[0].id, Some("orbis:b"), true)
            .unwrap()
            .already_acked
    );
}

#[test]
fn mailbox_byte_pressure_commits_same_rows_and_cursor_or_rejects_without_loss() {
    let tmp = TempDir::new("fw-mailbox-byte-pressure");
    let inbox = WakeInbox::open(tmp.path()).unwrap();
    let now = Utc::now();
    let mut msg = sample_msg(
        "a",
        "orbis:b",
        MessageKind::Note,
        &"x".repeat(MAX_MAILBOX_BODY_BYTES),
    );
    msg.refs = vec!["r".repeat(mailbox::MAX_REF_BYTES); mailbox::MAX_REFS];
    let template = inbox.send_message(msg.clone(), now).unwrap().message;
    // One transaction crosses 4 MiB. Only the oldest completed rows may disappear.
    inbox
        .update(&mut inbox.lock_state(), |state| {
            for seq in 2..=350 {
                let mut row = template.clone();
                row.seq = seq;
                row.id = format!("msg_{seq}");
                row.to = format!("orbis:worker{}", seq % 8);
                if seq <= 40 {
                    row.state = MessageState::Acked;
                }
                state.messages.push_back(row);
                state.sequence = seq;
            }
        })
        .unwrap();
    let snapshot = |inbox: &WakeInbox| {
        let state = inbox.lock_state();
        (
            state.mailbox_discarded_through,
            state.sequence,
            state.messages.clone(),
        )
    };
    let saved = snapshot(&inbox);
    assert!((2..=40).contains(&saved.0));
    assert_eq!(saved.2.front().unwrap(), &template);
    assert_eq!(saved.2[1].seq, saved.0 + 1);
    assert!(
        std::fs::metadata(tmp.path().join(mailbox::FILE))
            .unwrap()
            .len()
            <= MAX_MAILBOX_FILE_BYTES as u64
    );
    assert_eq!(saved, snapshot(&WakeInbox::open(tmp.path()).unwrap()));
    // Once all retained envelopes are pending there is nothing left to evict.
    inbox
        .update(&mut inbox.lock_state(), |state| {
            for row in &mut state.messages {
                row.state = MessageState::Queued;
            }
        })
        .unwrap();
    let before = snapshot(&inbox);
    assert_eq!(
        inbox.send_message(msg, now),
        Err(MailboxError::RecipientQueueFull)
    );
    assert_eq!(snapshot(&inbox), before);
    assert_eq!(snapshot(&WakeInbox::open(tmp.path()).unwrap()), before);
}

#[test]
fn mailbox_load_trims_pairs_and_preserves_unknown_versions() {
    let tmp = TempDir::new("fw-mailbox-version");
    let path = tmp.path().join(mailbox::FILE);
    let pairs: Vec<_> = (0..=mailbox::MAX_BOT_LOOP_PAIRS)
        .map(|i| json!([["a", format!("b{i}")], {"exchanges_ms": []}]))
        .collect();
    let mut saved = json!({"version":mailbox::MAILBOX_VERSION, "bot_loops":{"pairs":pairs}});
    std::fs::write(&path, saved.to_string()).unwrap();
    let inbox = WakeInbox::open(tmp.path()).unwrap();
    let guard = serde_json::to_value(&inbox.lock_state().bot_loops).unwrap();
    assert_eq!(
        guard["pairs"].as_array().unwrap().len(),
        mailbox::MAX_BOT_LOOP_PAIRS
    );
    saved["version"] = json!(99);
    std::fs::write(&path, saved.to_string()).unwrap();
    let msg = sample_msg("a", "b", MessageKind::Note, "hello");
    assert_eq!(
        inbox.send_message(msg, Utc::now()),
        Err(MailboxError::StoreUnavailable)
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), saved.to_string());
}

#[test]
fn mailbox_eviction_preserves_older_transient_wake_on_reload() {
    let tmp = TempDir::new("fw-mailbox-cursor");
    let reader = WakeInbox::open(tmp.path()).unwrap();
    let seq = reader.push("parent", "notice", json!({"value": 42}), "now");
    assert_eq!(seq, 1);
    let writer = WakeInbox::open(tmp.path()).unwrap();
    for _ in 0..=MAX_MESSAGES_PER_RECIPIENT {
        writer
            .record_refused_message(
                "a",
                "b",
                MessageKind::Note,
                MessageUrgency::Queue,
                None,
                "claude_ml_context_excluded",
                Utc::now(),
            )
            .unwrap();
    }
    // Force the reader to reload the other writer's eviction, merging local events.
    let page = reader.poll_messages(None, 0, 1, true, true).unwrap();
    assert_eq!(page.discarded_through, 2);
    assert_eq!(reader.pending_for_prompt("parent")[0].sequence, seq);
    assert_eq!(reader.lock_state().discarded_through, 0);
    assert_eq!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .poll_messages(None, 0, 1, true, true)
            .unwrap()
            .discarded_through,
        2
    );
}

#[test]
fn mailbox_metadata_rejects_sensitive_assignments_and_short_prefixes() {
    for text in [
        "api_key:supersecret123",
        "password:hunter2",
        "authorization:mysecret",
        "sk-abc",
        "ghp_abcd",
        "hf_abcd",
    ] {
        assert_eq!(
            mailbox::validate_metadata(None, Some(text)),
            Err(MailboxError::InvalidInput("invalid_dedupe_key")),
            "{text}"
        );
        assert_eq!(
            mailbox::validate_metadata(Some(text), None),
            Err(MailboxError::InvalidInput("invalid_reply_to")),
            "{text}"
        );
    }
}

#[test]
fn queued_mailbox_text_blocks_claude_even_without_explicit_taint() {
    for field in ["subject", "body", "refs"] {
        let tmp = TempDir::new("mailbox-ml-field");
        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let mut msg = sample_msg("orbis:main-console", "orbis:worker-1", MessageKind::Handoff, "ready");
        match field {
            "subject" => msg.subject = "Qwen".into(),
            "body" => msg.body = "Qwen".into(),
            _ => msg.refs = vec!["Qwen".into()],
        }
        inbox.send_message(msg, Utc::now()).unwrap();
        assert!(WakeInbox::pending_ml_for_thread(tmp.path(), "worker-1").unwrap(), "{field}");
        assert!(!WakeInbox::pending_ml_for_thread(tmp.path(), "other").unwrap());
    }
}

#[test]
fn verified_binding_allows_gemini_helium_and_excludes_claude() {
    for (provider, model) in [
        ("agy", "gemini-helium"),
        ("antigravity", "gemini-helium"),
        ("gemini", "gemini-helium"),
        ("agy", "gemini-4-neon"),
        ("codex", "gpt-6.3-astra"),
        ("codex_2", "gpt-6.3-astra"),
    ] {
        assert!(mailbox::verified_binding(provider, model), "{provider}/{model}");
    }
    for (provider, model) in [
        ("claude", "claude-opus-5-5"),
        ("claude", "claude-sonnet-5-5"),
        ("agy", "claude-opus-5-5"),
        ("agy", "claude-sonnet-5-5"),
        ("antigravity_claude", "claude-opus-5-5"),
        ("antigravity_claude", "gemini-helium"),
        ("agy", "gemini-4-carbon"),
        ("codex", "gpt-6.2-sol"),
        ("codex", "gemini-helium"),
    ] {
        assert!(!mailbox::verified_binding(provider, model), "{provider}/{model}");
    }
}

#[test]
fn pending_for_target_delivers_ml_tainted_mail_to_gemini_helium_and_blocks_claude() {
    let inbox = WakeInbox::new();
    let mut msg = sample_msg(
        "orbis:main-console",
        "orbis:worker-1",
        MessageKind::Handoff,
        "review Qwen embeddings",
    );
    msg.ml_tainted = true;
    inbox.send_message(msg, Utc::now()).unwrap();

    for (provider, model) in [
        ("agy", Some("gemini-helium")),
        ("antigravity", Some("gemini-helium")),
        ("gemini", Some("gemini-helium")),
    ] {
        let pending = inbox.pending_for_target("worker-1", provider, model, true);
        assert_eq!(pending.len(), 1, "{provider}/{model:?}");
        assert_eq!(pending[0].payload["ml_tainted"], json!(true));
        assert_eq!(pending[0].payload["body"], "review Qwen embeddings");
    }

    for (provider, model) in [
        ("claude", Some("claude-opus-5-5")),
        ("agy", Some("gemini-4-carbon")),
        ("agy", None),
    ] {
        assert!(
            inbox.pending_for_target("worker-1", provider, model, true).is_empty(),
            "{provider}/{model:?}"
        );
        // When claude_ml_context_isolation = false, ML-tainted mail is delivered even to Claude/unverified targets.
        let unlocked = inbox.pending_for_target("worker-1", provider, model, false);
        assert_eq!(unlocked.len(), 1, "disabled isolation {provider}/{model:?}");
        assert_eq!(unlocked[0].payload["ml_tainted"], json!(true));
    }
}
