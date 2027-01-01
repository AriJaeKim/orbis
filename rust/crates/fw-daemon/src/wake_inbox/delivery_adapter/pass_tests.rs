use super::*;
use crate::{
    delivery_ledger::{self, ANY_TARGET, DATABASE},
    storage::tests::TempDir,
    wake_inbox::{MessageKind, MessageState, MessageUrgency, NewMessage},
};
use fw_contract::delivery::{DeliveryHoldReason, DeliveryRecord};
use std::cell::Cell;

const SENT: SendOutcome = SendOutcome::Delivered { replayed: false };

/// One recorded send: request key, whether it was a receipt lookup, and the text.
type Sent = (String, bool, String);

struct Fixture {
    dir: TempDir,
    inbox: WakeInbox,
    profiles: Mutex<ThreadStore>,
    live: LiveServices,
    gate: AdmissionGate,
    worker: Worker,
    now: Cell<i64>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let mut live = LiveServices::new();
        live.bridge_userdata = Some(dir.path().to_owned());
        live.daemon_dir = Some(dir.path().to_owned());
        let fixture = Self {
            inbox: WakeInbox::open(dir.path()).unwrap(),
            profiles: Mutex::new(ThreadStore::open(dir.path()).unwrap()),
            live,
            gate: AdmissionGate::default(),
            worker: Worker::default(),
            now: Cell::new(chrono::Utc::now().timestamp_millis() + 1_000),
            dir,
        };
        fixture.t3(r#"CREATE TABLE projection_projects(project_id, archived_at, deleted_at);
            INSERT INTO projection_projects VALUES ('p',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_threads(thread_id, project_id, archived_at, deleted_at, payload_json);
            INSERT INTO orchestration_v2_projection_threads VALUES ('one','p',NULL,NULL,
                '{"modelSelection":{"instanceId":"claudeAgent"}}');"#);
        fixture
    }

    fn t3(&self, sql: &str) {
        let db = rusqlite::Connection::open(self.dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch(sql).unwrap();
    }

    fn queue(&self, from: &str, body: &str) -> MessageEnvelope {
        self.queue_as(from, body, false)
    }

    fn queue_as(&self, from: &str, body: &str, operator_originated: bool) -> MessageEnvelope {
        let message = NewMessage {
            from: from.into(),
            to: "t3:one".into(),
            kind: MessageKind::Note,
            urgency: MessageUrgency::Queue,
            subject: "status".into(),
            body: body.into(),
            ml_tainted: false,
            operator_originated,
            refs: vec![],
            dedupe_key: None,
            reply_to: None,
        };
        self.inbox.send_message(message, chrono::Utc::now()).unwrap().message
    }

    /// Run one pass after `wait_ms`, answering every send with `outcome`.
    fn pass(&mut self, wait_ms: i64, outcome: SendOutcome) -> Vec<Sent> {
        self.now.set(self.now.get() + wait_ms);
        let mut sent = Vec::new();
        let ctx = Context { inbox: &self.inbox, profiles: &self.profiles, live: &self.live, gate: &self.gate };
        let now = &self.now;
        self.worker.run_with(&ctx, &|| now.get(), &mut |_, id, request, input, _, _| {
            assert_eq!(id, "one");
            let text = String::from_utf8(input).unwrap();
            sent.push((request.key.to_owned(), request.retry_only, text));
            outcome
        });
        sent
    }

    /// Make the ledger look like one written by a newer release.
    fn break_ledger(&self) {
        let db = rusqlite::Connection::open(self.dir.path().join(DATABASE)).unwrap();
        db.pragma_update(None, "user_version", 99).unwrap();
    }

    fn row(&self) -> DeliveryRecord {
        let ledger = Ledger::open(self.dir.path()).unwrap();
        ledger.list(None, None, None, 1).unwrap().0.remove(0)
    }

    fn state(&self, msg: &MessageEnvelope) -> MessageState {
        self.inbox.message_by_id(&msg.id).unwrap().state
    }
}

#[test]
fn an_offline_target_gets_the_message_later() {
    let mut fx = Fixture::new("pass-offline");
    assert!(fx.pass(0, SENT).is_empty());
    assert!(!fx.dir.path().join(DATABASE).exists(), "an idle mailbox creates no ledger");
    let msg = fx.queue("orbis:a", "secret-looking body");
    assert_eq!(fx.pass(0, SendOutcome::Offline).len(), 1);
    assert_eq!(fx.pass(1_000, SENT).len(), 0, "not due yet");
    assert_eq!(fx.state(&msg), MessageState::Queued);
    let sent = fx.pass(30_000, SENT);
    assert_eq!((sent[0].0.as_str(), sent[0].1), (format!("mbx:{}", msg.id).as_str(), false));
    assert_eq!(fx.state(&msg), MessageState::Delivered);
    assert_eq!((fx.row().state, fx.row().attempts), (DeliveryState::Delivered, 1));
    let bytes = std::fs::read(fx.dir.path().join(DATABASE)).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("secret-looking"));
}

#[test]
fn an_ambiguous_send_waits_for_the_operator() {
    let mut fx = Fixture::new("pass-ambiguous");
    let msg = fx.queue("orbis:a", "hello");
    assert_eq!(fx.pass(0, SendOutcome::Unconfirmed).len(), 1);
    for _ in 0..3 {
        assert!(fx.pass(3_600_000, SENT).is_empty(), "never sent again on its own");
    }
    let id = fx.row().id;
    Ledger::open(fx.dir.path()).unwrap().replay(&id, true, fx.now.get()).unwrap();
    let sent = fx.pass(1, SENT);
    assert_eq!(sent[0].0, format!("mbx:{}:r1", msg.id));
    assert!(sent[0].2.starts_with("Redelivered by operator. May be a duplicate. "));
    assert_eq!(fx.state(&msg), MessageState::Delivered);
}

#[test]
fn a_crashed_attempt_is_looked_up_before_it_is_sent() {
    for (found, state) in [
        (SENT, DeliveryState::Delivered),
        (SendOutcome::Unconfirmed, DeliveryState::Unconfirmed),
        (SendOutcome::ReceiptMissing, DeliveryState::RetryWait),
    ] {
        let mut fx = Fixture::new("pass-crash");
        let msg = fx.queue("orbis:a", "hello");
        let ledger = Ledger::open(fx.dir.path()).unwrap();
        let now = fx.now.get();
        let row = ledger.ensure(&msg.id, &msg.to, now, now).unwrap().record;
        assert!(ledger.claim(&row.id, &Owner::new().unwrap(), now).unwrap());
        drop(ledger);
        let sent = fx.pass(1, found);
        assert!(sent.len() == 1 && sent[0].1, "only the receipt is looked up");
        assert_eq!(fx.row().state, state);
        if found == SendOutcome::ReceiptMissing {
            let sent = fx.pass(1, SENT);
            assert!(!sent[0].1);
            assert_eq!(fx.state(&msg), MessageState::Delivered);
        }
    }
}

#[test]
fn a_provider_hold_pauses_automated_messages_only() {
    let mut fx = Fixture::new("pass-hold");
    let auth = Some(DeliveryHoldReason::Authentication);
    delivery_ledger::report(fx.dir.path(), ANY_TARGET, "claude", auth, fx.now.get()).unwrap();
    let held = fx.queue("orbis:a", "automated");
    assert!(fx.pass(0, SENT).is_empty());
    let row = fx.row();
    assert_eq!((row.state, row.attempts), (DeliveryState::Pending, 0));
    assert_eq!(row.last_code, Some(DeliveryCode::AuthHold));
    // Every local caller without a run ID gets this address, so it proves nothing.
    let console = "orbis:main-console";
    let unverified = fx.queue(console, "from a local token");
    let operator = fx.queue_as(console, "from the operator", true);
    assert_eq!(fx.pass(1, SENT).len(), 1);
    assert_eq!(fx.state(&operator), MessageState::Delivered);
    assert_eq!(fx.state(&held), MessageState::Queued);
    assert_eq!(fx.state(&unverified), MessageState::Queued);
    delivery_ledger::report(fx.dir.path(), ANY_TARGET, "claude", None, fx.now.get()).unwrap();
    assert_eq!(fx.pass(1, SENT).len(), 2);
    assert_eq!(fx.state(&held), MessageState::Delivered);
}

#[test]
fn an_archived_target_is_rechecked_and_recovers() {
    let mut fx = Fixture::new("pass-dead");
    fx.t3("UPDATE orchestration_v2_projection_threads SET archived_at=1");
    let msg = fx.queue("orbis:a", "hello");
    let gone = SendOutcome::TargetGone { code: DeliveryCode::ThreadArchived };
    assert_eq!(fx.pass(0, gone).len(), 1);
    assert!(fx.pass(60_000, SENT).is_empty(), "still archived");
    let dead = Ledger::open(fx.dir.path()).unwrap().dead_targets().unwrap();
    assert_eq!((dead.len(), dead[0].code), (1, DeliveryCode::ThreadArchived));
    fx.t3("UPDATE orchestration_v2_projection_threads SET archived_at=NULL");
    assert!(fx.pass(1_000, SENT).is_empty(), "checked at most once a minute");
    assert_eq!(fx.pass(60_000, SENT).len(), 1);
    assert_eq!(fx.state(&msg), MessageState::Delivered);
    assert!(Ledger::open(fx.dir.path()).unwrap().dead_targets().unwrap().is_empty());
}

#[test]
fn an_unreadable_ledger_falls_back_without_reviving_stopped_messages() {
    let mut fx = Fixture::new("pass-fallback");
    let stopped = fx.queue("orbis:a", "stopped");
    assert_eq!(fx.pass(0, SendOutcome::Conflict).len(), 1);
    assert_eq!(fx.row().state, DeliveryState::DeadLetter);
    assert!(fx.pass(1, SENT).is_empty());
    fx.break_ledger();
    let fresh = fx.queue("orbis:a", "fresh");
    let sent = fx.pass(1, SENT);
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1), (format!("mbx:{}", fresh.id).as_str(), false));
    assert_eq!(fx.state(&fresh), MessageState::Delivered);
    assert_eq!(fx.state(&stopped), MessageState::Queued);
}

#[test]
fn a_restart_without_a_ledger_does_not_revive_stopped_messages() {
    let mut fx = Fixture::new("pass-restart");
    let refused = fx.queue("orbis:a", "refused");
    assert_eq!(fx.pass(0, SendOutcome::Conflict).len(), 1);
    let ambiguous = fx.queue("orbis:b", "ambiguous");
    assert_eq!(fx.pass(1, SendOutcome::Unconfirmed).len(), 1);
    let mut ledger = Ledger::open(fx.dir.path()).unwrap();
    let row = ledger.list(None, None, None, 1).unwrap().0.remove(0);
    ledger.replay(&row.id, true, fx.now.get()).unwrap();
    drop(ledger);
    fx.break_ledger();
    // A restart: the worker forgets everything and the mailbox is read from disk.
    fx.worker = Worker::default();
    fx.inbox = WakeInbox::open(fx.dir.path()).unwrap();
    let fresh = fx.queue("orbis:c", "fresh");
    let keys: Vec<_> = fx.pass(1, SENT).into_iter().map(|sent| sent.0).collect();
    assert_eq!(keys, [format!("mbx:{}", fresh.id)]);
    for msg in [refused, ambiguous] {
        assert_eq!(fx.state(&msg), MessageState::Queued);
        assert!(fx.inbox.message_by_id(&msg.id).unwrap().delivery_stopped);
    }
}

#[test]
fn a_full_batch_is_followed_by_another_pass_at_once() {
    let mut fx = Fixture::new("pass-batch");
    for index in 0..=BATCH {
        fx.queue(&format!("orbis:s{index}"), &format!("body {index}"));
    }
    let now = fx.now.get();
    let run = |fx: &mut Fixture| {
        let ctx = Context { inbox: &fx.inbox, profiles: &fx.profiles, live: &fx.live, gate: &fx.gate };
        let mut sent = 0;
        let wait = fx.worker.run_with(&ctx, &|| now, &mut |_, _, _, _, _, _| {
            sent += 1;
            SENT
        });
        (sent, wait)
    };
    assert_eq!(run(&mut fx), (BATCH, Some(Duration::from_millis(1_000))));
    assert_eq!(run(&mut fx), (1, Some(Duration::from_millis(30_000))));
}

#[test]
fn parks_only_when_empty_and_no_ledger_and_retries_within_30s_on_errors_or_estop() {
    let mut fx = Fixture::new("pass-park-policy");
    let run_wait = |fx: &mut Fixture| {
        let ctx = Context { inbox: &fx.inbox, profiles: &fx.profiles, live: &fx.live, gate: &fx.gate };
        let now = &fx.now;
        fx.worker.run_with(&ctx, &|| now.get(), &mut |_, _, _, _, _, _| SENT)
    };

    // 1. Verified empty queue + no ledger -> parks indefinitely (`None`).
    assert_eq!(run_wait(&mut fx), None);

    // 2. ESTOP active -> MUST keep 30s retry, never park indefinitely.
    let root = fx.dir.path().to_owned();
    crate::estop::engage(&root, None, chrono::Utc::now()).unwrap();
    assert_eq!(run_wait(&mut fx), Some(Duration::from_secs(30)));
    crate::estop::clear(&root).unwrap();
    assert_eq!(run_wait(&mut fx), None);

    // 3. Mailbox read unavailable (`queued_t3_messages() == None`) -> MUST keep 30s retry,
    //    and recover as soon as the outbox becomes readable again.
    let outbox = fx.dir.path().join("completion-outbox.json");
    let saved_outbox = std::fs::read(&outbox).unwrap_or_default();
    std::fs::write(&outbox, b"{corrupt").unwrap();
    assert_eq!(run_wait(&mut fx), Some(Duration::from_secs(30)));
    if saved_outbox.is_empty() {
        let _ = std::fs::remove_file(&outbox);
    } else {
        std::fs::write(&outbox, saved_outbox).unwrap();
    }
    let msg = fx.queue("orbis:a", "recovered after outbox error");
    assert_eq!(run_wait(&mut fx), Some(Duration::from_secs(30)));
    assert_eq!(fx.state(&msg), MessageState::Delivered);

    // 4. Ledger error -> MUST keep 30s retry, never park indefinitely.
    fx.break_ledger();
    assert_eq!(run_wait(&mut fx), Some(Duration::from_secs(30)));
}

#[test]
fn a_message_read_elsewhere_closes_its_delivery() {
    let mut fx = Fixture::new("pass-read");
    let msg = fx.queue("orbis:a", "hello");
    fx.pass(0, SendOutcome::Offline);
    fx.inbox.ack_message(&msg.id, None, true).unwrap();
    assert!(fx.pass(30_000, SENT).is_empty());
    assert_eq!(fx.row().state, DeliveryState::Cancelled);
    assert_eq!(fx.row().last_code, Some(DeliveryCode::MessageGone));
}

#[test]
fn estop_pauses_ledger_and_fallback_without_spending_attempts() {
    for broken in [false, true] {
        let mut fx = Fixture::new("pass-estop");
        let msg = fx.queue("orbis:a", "hello");
        let root = fx.dir.path().to_owned();
        if broken {
            drop(Ledger::open(&root).unwrap());
            fx.break_ledger();
        }
        crate::estop::engage(&root, None, chrono::Utc::now()).unwrap();
        assert!(fx.pass(0, SENT).is_empty());
        crate::estop::clear(&root).unwrap();

        // ESTOP starts and clears while one send is being authorized.
        let ctx = Context { inbox: &fx.inbox, profiles: &fx.profiles, live: &fx.live, gate: &fx.gate };
        let now = &fx.now;
        fx.worker.run_with(&ctx, &|| now.get(), &mut |_, _, _, _, _, authorized| {
            crate::estop::engage(&root, None, chrono::Utc::now()).unwrap();
            assert!(!authorized(true));
            crate::estop::clear(&root).unwrap();
            assert!(!authorized(true));
            SendOutcome::NotAuthorized
        });
        assert_eq!(fx.state(&msg), MessageState::Queued);
        if !broken {
            assert_eq!((fx.row().state, fx.row().attempts), (DeliveryState::RetryWait, 0));
        }
        assert_eq!(fx.pass(30_000, SENT).len(), 1, "broken={broken}");
        assert_eq!(fx.state(&msg), MessageState::Delivered);
    }
}

#[test]
fn a_draining_restart_holds_ledger_and_fallback_without_spending_attempts() {
    for broken in [false, true] {
        let mut fx = Fixture::new("pass-drain");
        let msg = fx.queue("orbis:a", "hello");
        drop(Ledger::open(fx.dir.path()).unwrap());
        if broken {
            fx.break_ledger();
        }
        fx.gate.close(Duration::from_secs(60));
        assert!(fx.pass(0, SENT).is_empty());
        assert_eq!(fx.state(&msg), MessageState::Queued);
        fx.gate.reopen();
        assert_eq!(fx.pass(0, SENT).len(), 1, "broken={broken}");
        assert_eq!(fx.state(&msg), MessageState::Delivered);
        if !broken {
            assert_eq!(fx.row().attempts, 1);
        }
    }
}
