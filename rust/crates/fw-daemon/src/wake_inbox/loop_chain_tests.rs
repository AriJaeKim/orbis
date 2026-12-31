use super::*;
use crate::{
    storage::tests::TempDir,
    wake_inbox::{MessageKind, MessageUrgency, WakeInbox, mailbox::MailboxError},
};

const NOW: i64 = 1_800_000_000_000;
/// Address given to every local caller without a run ID.
const CONSOLE: &str = "orbis:main-console";

fn message(from: &str, body: &str, reply_to: Option<&str>) -> NewMessage {
    NewMessage {
        from: from.into(),
        to: "delegate:b".into(),
        kind: MessageKind::Note,
        urgency: MessageUrgency::Queue,
        subject: "status".into(),
        body: body.into(),
        refs: vec![],
        reply_to: reply_to.map(Into::into),
        ml_tainted: false,
        operator_originated: false,
        dedupe_key: None,
    }
}

fn send(
    guard: &mut ChainGuard,
    id: &str,
    msg: &NewMessage,
    settings: &LoopGuardSettings,
    now: i64,
) -> Result<(), (LoopReason, i64)> {
    let admitted = guard.check(msg, &msg.from, &msg.to, settings, now)?;
    guard.record(id, admitted, settings, now);
    Ok(())
}

#[test]
fn a_reply_chain_stops_at_its_limit_until_the_window_ends() {
    let settings = LoopGuardSettings { max_chain_hops: 3, ..Default::default() };
    let mut guard = ChainGuard::default();
    send(&mut guard, "m0", &message("delegate:a", "start", None), &settings, NOW).unwrap();
    for hop in 1..=3 {
        // Each hop comes from another bot, which the pair breaker cannot see.
        let parent = format!("m{}", hop - 1);
        let msg = message(&format!("delegate:{hop}"), &format!("hop {hop}"), Some(&parent));
        send(&mut guard, &format!("m{hop}"), &msg, &settings, NOW + hop).unwrap();
    }
    let next = message("delegate:4", "hop 4", Some("m3"));
    let before = guard.clone();
    let refused = send(&mut guard, "m4", &next, &settings, NOW + 100_000);
    assert_eq!(refused, Err((LoopReason::Chain, 500_000)));
    assert_eq!(guard, before, "a refused message leaves no trace");
    // The operator starts a fresh chain, and so does a message that is not a reply.
    let mut operator = message(CONSOLE, "continue", Some("m3"));
    let refused = send(&mut guard, "m5", &operator, &settings, NOW + 5);
    assert_eq!(refused, Err((LoopReason::Chain, 599_995)), "the address alone proves nothing");
    operator.operator_originated = true;
    send(&mut guard, "m5", &operator, &settings, NOW + 5).unwrap();
    send(&mut guard, "m6", &message("delegate:4", "new", None), &settings, NOW + 5).unwrap();
    send(&mut guard, "m4", &next, &settings, NOW + 600_000).unwrap();
}

#[test]
fn identical_payloads_are_limited_inside_the_window() {
    let settings = LoopGuardSettings::default();
    let mut guard = ChainGuard::default();
    let msg = message("delegate:a", "same  text", None);
    send(&mut guard, "m1", &msg, &settings, NOW).unwrap();
    // Spacing does not make a payload new.
    send(&mut guard, "m2", &message("delegate:a", " same text\n", None), &settings, NOW + 1_000).unwrap();
    let refused = send(&mut guard, "m3", &msg, &settings, NOW + 2_000);
    assert_eq!(refused, Err((LoopReason::Duplicate, 298_000)));
    let mut other = msg.clone();
    other.refs = vec!["pr:1".into()];
    send(&mut guard, "m4", &other, &settings, NOW + 2_000).unwrap();
    send(&mut guard, "m5", &message("delegate:c", "same text", None), &settings, NOW + 2_000).unwrap();
    let mut console = message(CONSOLE, "again", None);
    console.operator_originated = true;
    for id in ["o1", "o2", "o3"] {
        send(&mut guard, id, &console, &settings, NOW + 2_000).unwrap();
    }
    console.operator_originated = false;
    for id in ["b1", "b2"] {
        send(&mut guard, id, &console, &settings, NOW + 2_000).unwrap();
    }
    let refused = send(&mut guard, "b3", &console, &settings, NOW + 2_000);
    assert_eq!(refused, Err((LoopReason::Duplicate, 300_000)), "the address alone proves nothing");
    send(&mut guard, "m3", &msg, &settings, NOW + 300_000).unwrap();
}

#[test]
fn a_clock_set_back_does_not_keep_the_guard_closed() {
    let settings = LoopGuardSettings { max_chain_hops: 0, ..Default::default() };
    let mut guard = ChainGuard::default();
    let msg = message("delegate:a", "same", None);
    let reply = message("delegate:b", "reply", Some("m1"));
    send(&mut guard, "m1", &msg, &settings, NOW).unwrap();
    send(&mut guard, "m2", &msg, &settings, NOW).unwrap();
    assert!(send(&mut guard, "m3", &msg, &settings, NOW).is_err());
    assert!(send(&mut guard, "r1", &reply, &settings, NOW).is_err());
    let back = NOW - 86_400_000;
    send(&mut guard, "r1", &reply, &settings, back).unwrap();
    send(&mut guard, "m3", &msg, &settings, back).unwrap();
    send(&mut guard, "m4", &msg, &settings, back + 1).unwrap();
    let refused = send(&mut guard, "m5", &msg, &settings, back + 1);
    assert_eq!(refused, Err((LoopReason::Duplicate, 299_999)));
    assert!(!guard.chains.contains_key("m1"), "entries from the future are dropped");
}

#[test]
fn stored_guard_state_is_bounded() {
    let settings = LoopGuardSettings::default();
    let mut guard = ChainGuard::default();
    for index in 0..MAX_REPEATS + 5 {
        let msg = message("delegate:a", &format!("body {index}"), None);
        send(&mut guard, &format!("m{index}"), &msg, &settings, NOW + index as i64).unwrap();
    }
    assert_eq!(guard.repeats.len(), MAX_REPEATS);
    assert!(guard.chains.len() <= MAX_CHAINS);
    assert!(!serde_json::to_string(&guard).unwrap().contains("body"));
}

#[test]
fn mailbox_saves_the_guard_and_reads_files_without_it() {
    let dir = TempDir::new("loop-chain");
    let now = chrono::Utc::now();
    let msg = message("delegate:a", "same", None);
    let inbox = WakeInbox::open(dir.path()).unwrap();
    let first = inbox.send_message(msg.clone(), now).unwrap().message;
    inbox.send_message(msg.clone(), now).unwrap();
    drop(inbox);
    let inbox = WakeInbox::open(dir.path()).unwrap();
    let refused = inbox.send_message(msg.clone(), now).unwrap_err();
    assert!(matches!(refused, MailboxError::LoopBlocked { reason: LoopReason::Duplicate, .. }));
    assert_eq!(inbox.latest_sequence(), 2);
    assert!(inbox.lock_state().loop_chain.chains.contains_key(&first.id));
    drop(inbox);

    let path = dir.path().join(crate::wake_inbox::mailbox::FILE);
    let mut saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(saved.as_object_mut().unwrap().remove("loop_chain").is_some());
    std::fs::write(&path, saved.to_string()).unwrap();
    WakeInbox::open(dir.path()).unwrap().send_message(msg, now).unwrap();
}
