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
            sample_msg("orbis:main-console", "orbis:worker-1", MessageKind::Handoff, "ready to review"),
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
    let page = reopened.poll_messages(Some("worker-1"), 0, 10, false);
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0], sent.message);
    assert_eq!(page.next_since, 1);
    assert!(!page.has_more);

    // Pending for prompt includes queued message; ack clears pending state.
    assert_eq!(reopened.pending_for_prompt("worker-1").len(), 1);
    let acked = reopened.ack_message(&sent.message.id, Some("worker-1")).unwrap();
    assert!(!acked.already_acked);
    assert_eq!(acked.message.state, MessageState::Acked);
    assert!(reopened.pending_for_prompt("worker-1").is_empty());

    // Repeated ack is idempotent and persists across reopen.
    let reopened2 = WakeInbox::open(tmp.path()).unwrap();
    let second = reopened2.ack_message(&sent.message.id, None).unwrap();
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

    let second = inbox.send_message(msg, now + ChronoDuration::seconds(1)).unwrap();
    assert!(second.deduplicated);
    assert_eq!(second.message, first.message);
    assert_eq!(inbox.latest_sequence(), 1);
    assert_eq!(inbox.poll_messages(Some("orbis:b"), 0, 10, false).messages.len(), 1);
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
            ("delegate:bot-a", "delegate:bot-b")
        } else {
            ("delegate:bot-b", "delegate:bot-a")
        };
        let res = inbox.send_message(
            sample_msg(from, to, *kind, &format!("turn {idx}")),
            t0 + ChronoDuration::seconds(idx as i64 * 5),
        );
        assert!(res.is_ok(), "turn {idx} ({kind:?}) should be admitted: {res:?}");
    }
    let tripped = inbox.send_message(
        sample_msg("delegate:bot-b", "delegate:bot-a", MessageKind::PrUpdate, "turn 5"),
        t0 + ChronoDuration::seconds(25),
    );
    assert_eq!(tripped, Err(MailboxError::BotLoopBlocked));

    // Reopen from disk: active hold survives restart until the window expires.
    let reopened = WakeInbox::open(tmp.path()).unwrap();
    let still_held = reopened.send_message(
        sample_msg("delegate:bot-a", "delegate:bot-b", MessageKind::Note, "during hold"),
        t0 + ChronoDuration::seconds(30),
    );
    assert_eq!(still_held, Err(MailboxError::BotLoopBlocked));

    // After the 120s window expires, traffic resumes.
    let resumed = reopened.send_message(
        sample_msg("delegate:bot-a", "delegate:bot-b", MessageKind::Note, "after cooldown"),
        t0 + ChronoDuration::seconds(130),
    );
    assert!(resumed.is_ok());
}

#[test]
fn per_recipient_cap_and_acked_eviction_bound_storage() {
    let inbox = WakeInbox::new();
    let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let mut ids = Vec::new();
    for i in 0..MAX_MESSAGES_PER_RECIPIENT {
        let out = inbox
            .send_message(
                sample_msg("orbis:main-console", "orbis:target", MessageKind::Status, &format!("m{i}")),
                t0 + ChronoDuration::seconds(i as i64),
            )
            .unwrap();
        ids.push(out.message.id);
    }
    // Queue full when all 64 messages are unacknowledged.
    let full = inbox.send_message(
        sample_msg("orbis:main-console", "orbis:target", MessageKind::Status, "overflow"),
        t0 + ChronoDuration::seconds(100),
    );
    assert_eq!(full, Err(MailboxError::RecipientQueueFull));

    // Acknowledging the oldest message frees capacity by evicting it on the next insert.
    inbox.ack_message(&ids[0], Some("orbis:target")).unwrap();
    let admitted = inbox
        .send_message(
            sample_msg("orbis:main-console", "orbis:target", MessageKind::Status, "admitted"),
            t0 + ChronoDuration::seconds(101),
        )
        .unwrap();
    assert_eq!(admitted.message.body, "admitted");
    assert_eq!(inbox.messages_for("orbis:target", true).len(), MAX_MESSAGES_PER_RECIPIENT);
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
    assert_eq!(receipt.refusal_reason.as_deref(), Some("claude_ml_context_excluded"));
    assert!(receipt.body.is_empty());
    assert!(receipt.refs.is_empty());

    // Default poll and wake inbox never deliver refused receipts.
    assert!(inbox.poll_messages(Some("orbis:claude-thread"), 0, 10, false).messages.is_empty());
    assert!(inbox.poll(Some("claude-thread"), 0, 10).events.is_empty());

    // Audit lookup / include_refused sees the persisted receipt after reopen.
    let reopened = WakeInbox::open(tmp.path()).unwrap();
    let found = reopened.message_by_id(&receipt.id).unwrap();
    assert_eq!(found.state, MessageState::Refused);
    assert_eq!(
        reopened.poll_messages(Some("orbis:claude-thread"), 0, 10, true).messages.len(),
        1
    );
    assert_eq!(
        reopened.ack_message(&receipt.id, None),
        Err(MailboxError::Refused("message_refused"))
    );
}

#[test]
fn wake_events_and_mailbox_messages_share_monotonic_sequence_order() {
    let inbox = WakeInbox::new();
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();

    let s1 = inbox.push("worker-1", KIND_PR_UPDATE, json!({"pr": 1}), "2026-12-20T10:00:00Z");
    let m2 = inbox
        .send_message(
            sample_msg("orbis:main-console", "worker-1", MessageKind::Note, "hello"),
            now,
        )
        .unwrap();
    let s3 = inbox.push("worker-1", KIND_DELEGATE_COMPLETION, json!({"ok": true}), "2026-12-20T10:00:02Z");

    assert_eq!((s1, m2.message.seq, s3), (1, 2, 3));
    let page = inbox.poll(Some("worker-1"), 0, 10);
    assert_eq!(
        page.events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}
