use super::*;
use crate::storage::tests::TempDir;
use fw_contract::delivery::{DeliveryHoldReason, LoopGuardSettings};

const NOW: i64 = 1_800_000_000_000;
const TARGET: &str = "t3:one";

fn attempt(ledger: &Ledger, me: &Owner, outcome: SendOutcome, now: i64) -> Obligation {
    let row = ledger.ensure("m1", TARGET, NOW, now).unwrap();
    assert!(ledger.claim(&row.record.id, me, now).unwrap());
    assert!(ledger.settle(&row, me, outcome, now).unwrap().is_some());
    ledger.ensure("m1", TARGET, NOW, now).unwrap()
}

#[test]
fn ids_and_request_keys_are_stable() {
    let expected = Sha256::digest(b"v1\0t3\0m1\0t3:one\x002");
    assert_eq!(obligation_id("m1", TARGET, 2), hex::encode(expected));
    assert_eq!(request_key("m1", 0), "mbx:m1");
    assert_eq!(request_key("m1", 2), "mbx:m1:r2");
}

#[test]
fn schema_is_strict_and_a_newer_layout_is_refused() {
    let dir = TempDir::new("ledger-schema");
    assert!(Ledger::open_existing(dir.path()).unwrap().is_none());
    assert!(!dir.path().join(DATABASE).exists());
    let ledger = Ledger::open(dir.path()).unwrap();
    let loose: i64 = ledger
        .db
        .query_row(
            "SELECT count(*) FROM pragma_table_list WHERE schema='main' AND type='table'
             AND name NOT LIKE 'sqlite_%' AND strict=0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(loose, 0);
    ledger.db.pragma_update(None, "user_version", schema::USER_VERSION + 1).unwrap();
    let journal = |db: &Connection, sql: &str| -> String { db.query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(journal(&ledger.db, "PRAGMA journal_mode=DELETE"), "delete");
    drop(ledger);
    assert!(Ledger::open(dir.path()).is_err());
    let db = Connection::open(dir.path().join(DATABASE)).unwrap();
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(version, schema::USER_VERSION + 1);
    assert_eq!(journal(&db, "PRAGMA journal_mode"), "delete", "a newer file is left as it was");
}

#[test]
fn a_redirected_folder_is_refused() {
    let redirect = crate::storage::tests::RedirectFixture::new("ledger-redirect");
    drop(Ledger::open(&redirect.target).unwrap());
    assert!(schema::exists(&redirect.target).unwrap());
    assert!(schema::exists(&redirect.link).is_err());
    assert!(Ledger::open_existing(&redirect.link).is_err());
}

#[test]
fn a_clock_set_back_leaves_no_hold_or_wait_stuck() {
    let dir = TempDir::new("ledger-clock");
    let auth = Some(DeliveryHoldReason::Authentication);
    let ledger = Ledger::open(dir.path()).unwrap();
    let back = NOW - 86_400_000;
    let row = ledger.ensure("m1", TARGET, back, NOW).unwrap().record;
    report(dir.path(), ANY_TARGET, "claude", auth, NOW).unwrap();
    ledger.defer(&row.id, DeliveryCode::AuthHold, NOW + 900_000, NOW).unwrap();

    assert_eq!(ledger.held_until(TARGET, Some("claude"), back).unwrap(), None);
    assert!(active_holds(dir.path(), back).unwrap().is_empty());
    assert_eq!(ledger.expire(back).unwrap(), 0);
    assert_eq!(ledger.next_due_ms().unwrap(), Some(back));

    // A new report starts over from the current time, and a success clears it.
    report(dir.path(), ANY_TARGET, "claude", auth, back).unwrap();
    assert_eq!(ledger.held_until(TARGET, Some("claude"), back).unwrap(), Some(back + 900_000));
    report(dir.path(), ANY_TARGET, "codex", auth, NOW).unwrap();
    report(dir.path(), ANY_TARGET, "codex", None, back).unwrap();
    assert_eq!(ledger.held_until(TARGET, Some("codex"), NOW).unwrap(), None);
    ledger.defer(&row.id, DeliveryCode::AuthHold, back + 900_000, back).unwrap();
    ledger.expire(back).unwrap();
    assert_eq!(ledger.next_due_ms().unwrap(), Some(back + 900_000), "a real wait is kept");
}

#[test]
fn failures_back_off_then_stop_while_waits_cost_nothing() {
    let dir = TempDir::new("ledger-retry");
    let ledger = Ledger::open(dir.path()).unwrap();
    let me = Owner::new().unwrap();
    let mut now = NOW;
    for outcome in [SendOutcome::Offline, SendOutcome::WaitingForAnswer, SendOutcome::NotAuthorized] {
        let row = attempt(&ledger, &me, outcome, now).record;
        assert_eq!((row.state, row.attempts), (DeliveryState::RetryWait, 0));
        assert_eq!(row.next_attempt_ms, Some(now + OFFLINE_RECHECK_MS));
        now += OFFLINE_RECHECK_MS;
    }
    for (index, delay) in [15_000, 30_000, 60_000, 120_000, 240_000].into_iter().enumerate() {
        let row = attempt(&ledger, &me, SendOutcome::Failed, now).record;
        assert_eq!(row.attempts, index as u32 + 1);
        assert_eq!(row.next_attempt_ms, Some(now + delay));
        assert!(!ledger.claim(&row.id, &me, now + delay - 1).unwrap(), "not due yet");
        now += delay;
    }
    let row = attempt(&ledger, &me, SendOutcome::Failed, now).record;
    assert_eq!((row.state, row.attempts), (DeliveryState::DeadLetter, MAX_DELIVERY_ATTEMPTS));
    assert_eq!(row.last_code, Some(DeliveryCode::SendFailed));
    assert_eq!(ledger.next_due_ms().unwrap(), None);
}

#[test]
fn only_the_claiming_worker_can_settle_and_an_ended_one_is_recovered() {
    let dir = TempDir::new("ledger-claim");
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let (first, second) = (Owner::new().unwrap(), Owner::new().unwrap());
    let row = ledger.ensure("m1", TARGET, NOW, NOW).unwrap();
    assert!(ledger.claim(&row.record.id, &first, NOW).unwrap());
    assert!(!ledger.claim(&row.record.id, &second, NOW).unwrap());
    let sent = SendOutcome::Delivered { replayed: false };
    assert_eq!(ledger.settle(&row, &second, sent, NOW).unwrap(), None);
    assert!(matches!(ledger.discard(&row.record.id, NOW), Err(ActionError::InvalidState)));

    assert_eq!(ledger.recover(&first, NOW).unwrap(), 0, "a live claim stays");
    assert_eq!(ledger.recover(&second, NOW).unwrap(), 1);
    assert_eq!(ledger.settle(&row, &first, sent, NOW).unwrap(), None);
    let probe = ledger.ensure("m1", TARGET, NOW, NOW).unwrap();
    assert!(probe.probe);
    assert_eq!(probe.record.attempts, 0);
    assert_eq!(probe.record.last_code, Some(DeliveryCode::OwnerLost));

    // No receipt means no send happened, so an ordinary attempt may follow.
    assert!(!attempt(&ledger, &second, SendOutcome::ReceiptMissing, NOW).probe);
}

#[test]
fn a_live_foreign_process_keeps_its_claim() {
    let dir = TempDir::new("ledger-foreign");
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let me = Owner::new().unwrap();
    let row = ledger.ensure("m1", TARGET, NOW, NOW).unwrap();
    // A different recorded start time marks a reused process ID.
    let reused = Owner { start_s: me.start_s.map(|s| s + 10_000), epoch: "old".into(), ..me.clone() };
    assert!(ledger.claim(&row.record.id, &reused, NOW).unwrap());
    let recovered = ledger.recover(&me, NOW).unwrap();
    assert_eq!(recovered, usize::from(me.start_s.is_some()));
}

#[test]
fn old_messages_expire_but_a_possible_send_stays_open() {
    let dir = TempDir::new("ledger-expire");
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let me = Owner::new().unwrap();
    let late = NOW + OBLIGATION_MAX_AGE_MS;
    let row = ledger.ensure("m1", TARGET, NOW, NOW).unwrap();
    assert!(ledger.claim(&row.record.id, &me, NOW).unwrap());
    ledger.recover(&Owner::new().unwrap(), NOW).unwrap();
    ledger.ensure("m2", TARGET, NOW, NOW).unwrap();
    assert_eq!(ledger.expire(late - 1).unwrap(), 0);
    assert_eq!(ledger.expire(late).unwrap(), 2);
    let state = |id| ledger.ensure(id, TARGET, NOW, late).unwrap().record;
    assert_eq!(state("m1").state, DeliveryState::Unconfirmed);
    assert_eq!(state("m2").last_code, Some(DeliveryCode::Expired));
    // A message first seen after the limit is never sent.
    assert_eq!(state("m3").state, DeliveryState::DeadLetter);
}

#[test]
fn replay_needs_consent_and_supersedes_the_old_row() {
    let dir = TempDir::new("ledger-replay");
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let me = Owner::new().unwrap();
    let old = attempt(&ledger, &me, SendOutcome::Unconfirmed, NOW).record;
    assert_eq!(old.state, DeliveryState::Unconfirmed);
    assert!(matches!(ledger.replay(&old.id, false, NOW), Err(ActionError::DuplicateRisk)));
    let next = ledger.replay(&old.id, true, NOW).unwrap();
    assert_eq!((next.generation, next.possible_duplicate), (1, true));
    assert_eq!(next.state, DeliveryState::Pending);
    assert!(matches!(ledger.replay(&old.id, true, NOW), Err(ActionError::Superseded)));
    assert!(matches!(ledger.replay(&next.id, true, NOW), Err(ActionError::InvalidState)));
    assert!(matches!(ledger.replay("missing", true, NOW), Err(ActionError::NotFound)));
    assert_eq!(ledger.replayed().unwrap(), [("m1".to_owned(), 1)]);

    // A refused send never arrived, so its replay is not a duplicate.
    let conflict = ledger.ensure("m2", TARGET, NOW, NOW).unwrap();
    assert!(ledger.claim(&conflict.record.id, &me, NOW).unwrap());
    ledger.settle(&conflict, &me, SendOutcome::Conflict, NOW).unwrap();
    assert!(!ledger.replay(&conflict.record.id, false, NOW).unwrap().possible_duplicate);
}

#[test]
fn missing_messages_cancel_open_rows_only() {
    let dir = TempDir::new("ledger-missing");
    let mut ledger = Ledger::open(dir.path()).unwrap();
    for id in ["gone", "queued"] {
        ledger.ensure(id, TARGET, NOW, NOW).unwrap();
    }
    ledger.ensure("newer", TARGET, NOW, NOW + 5).unwrap();
    let queued = HashSet::from(["queued"]);
    assert_eq!(ledger.cancel_missing(&queued, NOW + 5, NOW + 5).unwrap(), 1);
    let gone = ledger.get(&obligation_id("gone", TARGET, 0)).unwrap().unwrap();
    assert_eq!(gone.state, DeliveryState::Cancelled);
    assert_eq!(gone.last_code, Some(DeliveryCode::MessageGone));
}

#[test]
fn a_row_updated_after_the_queue_read_is_not_cancelled() {
    let dir = TempDir::new("ledger-missing-race");
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let mut other = Ledger::open(dir.path()).unwrap();
    let read_ms = NOW + 5;
    let row = ledger.ensure("m1", TARGET, NOW, NOW).unwrap().record;
    // Another daemon holds the write lock and touches the row after the queue was read.
    let tx = other.write().unwrap();
    std::thread::scope(|scope| {
        let cancel = scope.spawn(|| ledger.cancel_missing(&HashSet::new(), read_ms, NOW + 20));
        std::thread::sleep(std::time::Duration::from_millis(200));
        tx.execute(
            "UPDATE delivery_obligations SET updated_ms=?2 WHERE obligation_id=?1",
            params![row.id, read_ms],
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(cancel.join().unwrap().unwrap(), 0);
    });
    assert_eq!(other.get(&row.id).unwrap().unwrap().state, DeliveryState::Pending);
    assert_eq!(other.cancel_missing(&HashSet::new(), read_ms + 1, NOW + 20).unwrap(), 1);
}

#[test]
fn concurrent_replays_start_one_generation() {
    let dir = TempDir::new("ledger-replay-race");
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let mut other = Ledger::open(dir.path()).unwrap();
    let old = attempt(&ledger, &Owner::new().unwrap(), SendOutcome::Conflict, NOW).record;
    assert_eq!(old.state, DeliveryState::DeadLetter);
    // The other daemon replays while this one waits for the write lock.
    let tx = other.write().unwrap();
    std::thread::scope(|scope| {
        let late = scope.spawn(|| ledger.replay(&old.id, true, NOW));
        std::thread::sleep(std::time::Duration::from_millis(200));
        tx.execute(
            "INSERT INTO delivery_obligations(obligation_id, transport, message_id, target,
                generation, state, created_ms, updated_ms)
             VALUES(?1, ?2, 'm1', ?3, 1, 'pending', ?4, ?4)",
            params![obligation_id("m1", TARGET, 1), TRANSPORT, TARGET, NOW],
        )
        .unwrap();
        tx.commit().unwrap();
        // The old row still says dead_letter. Only a check under the lock sees the new one.
        assert!(matches!(late.join().unwrap(), Err(ActionError::Superseded)));
    });
    assert_eq!(other.replayed().unwrap(), [("m1".to_owned(), 1)]);
}

#[test]
fn deleted_rows_are_overwritten() {
    let dir = TempDir::new("ledger-secure-delete");
    let ledger = Ledger::open(dir.path()).unwrap();
    let on: i64 = ledger.db.query_row("PRAGMA secure_delete", [], |row| row.get(0)).unwrap();
    assert_eq!(on, 1);
}

#[test]
fn pages_filter_and_count_rows() {
    let dir = TempDir::new("ledger-list");
    let ledger = Ledger::open(dir.path()).unwrap();
    for index in 0..5 {
        ledger.ensure(&format!("m{index}"), TARGET, NOW, NOW).unwrap();
    }
    ledger.ensure("other", "t3:two", NOW, NOW).unwrap();
    let (first, next) = ledger.list(None, Some(TARGET), None, 3).unwrap();
    assert_eq!(first.iter().map(|r| r.message_id.as_str()).collect::<Vec<_>>(), ["m4", "m3", "m2"]);
    let (rest, end) = ledger.list(None, Some(TARGET), next, 3).unwrap();
    assert_eq!((rest.len(), end), (2, None));
    assert!(ledger.list(Some(DeliveryState::Delivered), None, None, 3).unwrap().0.is_empty());
    let counts = ledger.counts().unwrap();
    assert_eq!((counts.pending, counts.delivered), (Some(6), Some(0)));
}

#[test]
fn holds_expire_and_never_extend_themselves() {
    let dir = TempDir::new("ledger-hold");
    let auth = Some(DeliveryHoldReason::Authentication);
    report(dir.path(), ANY_TARGET, "claudeAgent", auth, NOW).unwrap();
    report(dir.path(), ANY_TARGET, "claude", auth, NOW + 60_000).unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let until = NOW + 900_000;
    assert_eq!(ledger.held_until(TARGET, Some("claude"), NOW).unwrap(), Some(until));
    assert_eq!(ledger.held_until(TARGET, Some("codex"), NOW).unwrap(), None);
    assert_eq!(ledger.held_until(TARGET, None, NOW).unwrap(), None);
    assert_eq!(ledger.held_until(TARGET, Some("claude"), until).unwrap(), None);

    let row = ledger.ensure("m1", TARGET, NOW, NOW).unwrap().record;
    ledger.defer(&row.id, DeliveryCode::AuthHold, until, NOW).unwrap();
    let held = ledger.get(&row.id).unwrap().unwrap();
    assert_eq!((held.state, held.attempts), (DeliveryState::Pending, 0));
    assert!(ledger.clear_hold(ANY_TARGET, "claude", NOW + 1).unwrap());
    assert_eq!(ledger.next_due_ms().unwrap(), Some(NOW + 1));
}

#[test]
fn settings_survive_reopen_and_default_when_unreadable() {
    let dir = TempDir::new("ledger-settings");
    let custom = LoopGuardSettings { max_chain_hops: 4, ..LoopGuardSettings::default() };
    Ledger::open(dir.path()).unwrap().save_settings(&custom).unwrap();
    assert_eq!(settings_or_default(Some(dir.path())), custom);
    assert_eq!(settings_or_default(None), LoopGuardSettings::default());
    let blocked = TempDir::new("ledger-settings-bad");
    std::fs::write(blocked.path().join(DATABASE), b"not a database").unwrap();
    assert_eq!(settings_or_default(Some(blocked.path())), LoopGuardSettings::default());
}

#[test]
fn pruning_keeps_open_rows_and_bounds_settled_ones() {
    let dir = TempDir::new("ledger-prune");
    let ledger = Ledger::open(dir.path()).unwrap();
    ledger.ensure("open", TARGET, NOW, NOW).unwrap();
    ledger
        .db
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < ?1)
             INSERT INTO delivery_obligations(obligation_id, transport, message_id, target,
                generation, state, created_ms, updated_ms, settled_ms)
             SELECT 'o'||i, 't3', 's'||i, 't3:one', 0, 'delivered', ?2, ?2, ?2+i FROM n",
            params![MAX_SETTLED_ROWS + 10, NOW],
        )
        .unwrap();
    assert_eq!(schema::prune(&ledger.db, NOW + OBLIGATION_MAX_AGE_MS).unwrap(), 10);
    assert!(ledger.get("o10").unwrap().is_none() && ledger.get("o11").unwrap().is_some());
    let later = NOW + SETTLED_RETENTION_MS + MAX_SETTLED_ROWS + 100;
    schema::prune(&ledger.db, later).unwrap();
    let counts = ledger.counts().unwrap();
    assert_eq!((counts.pending, counts.delivered), (Some(1), Some(0)));
}

#[test]
fn the_row_cap_never_revives_a_delivered_message() {
    let dir = TempDir::new("ledger-cap-delivered");
    let ledger = Ledger::open(dir.path()).unwrap();
    ledger
        .db
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < ?1)
             INSERT INTO delivery_obligations(obligation_id, transport, message_id, target,
                generation, state, created_ms, updated_ms, settled_ms)
             SELECT 'o'||i, 't3', 's'||i, 't3:one', 0, 'delivered', ?2, ?2, ?2+i FROM n",
            params![MAX_SETTLED_ROWS + 10, NOW],
        )
        .unwrap();
    let young = NOW + OBLIGATION_MAX_AGE_MS - 1;
    assert_eq!(schema::prune(&ledger.db, NOW).unwrap(), 0);
    assert_eq!(schema::prune(&ledger.db, young).unwrap(), 0);
    let oldest = ledger.ensure("s1", TARGET, NOW, young).unwrap().record;
    assert_eq!(oldest.state, DeliveryState::Delivered);
}

#[test]
fn the_row_cap_never_revives_a_stopped_message() {
    let dir = TempDir::new("ledger-cap");
    let ledger = Ledger::open(dir.path()).unwrap();
    let me = Owner::new().unwrap();
    for id in ["dead", "discarded"] {
        let row = ledger.ensure(id, TARGET, NOW, NOW).unwrap();
        if id == "dead" {
            assert!(ledger.claim(&row.record.id, &me, NOW).unwrap());
            ledger.settle(&row, &me, SendOutcome::Conflict, NOW).unwrap();
        } else {
            ledger.discard(&row.record.id, NOW).unwrap();
        }
    }
    ledger
        .db
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < ?1)
             INSERT INTO delivery_obligations(obligation_id, transport, message_id, target,
                generation, state, created_ms, updated_ms, settled_ms)
             SELECT 'o'||i, 't3', 's'||i, 't3:one', 0, 'delivered', ?2, ?2, ?2+i FROM n",
            params![MAX_SETTLED_ROWS, NOW],
        )
        .unwrap();
    let state = |id, now| ledger.ensure(id, TARGET, NOW, now).unwrap().record;
    let young = NOW + OBLIGATION_MAX_AGE_MS - 1;
    assert_eq!(schema::prune(&ledger.db, young).unwrap(), 0);
    assert_eq!(state("dead", young).last_code, Some(DeliveryCode::RequestConflict));
    assert_eq!(state("discarded", young).state, DeliveryState::Cancelled);
    // Past that age `ensure` refuses the message without its old row.
    assert_eq!(schema::prune(&ledger.db, young + 1).unwrap(), 2);
    assert_eq!(state("dead", young + 1).last_code, Some(DeliveryCode::Expired));
    assert_eq!(state("discarded", young + 1).state, DeliveryState::DeadLetter);
}
