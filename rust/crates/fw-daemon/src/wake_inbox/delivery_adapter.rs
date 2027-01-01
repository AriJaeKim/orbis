//! One bounded, coalescing worker per inbox. No transport I/O on the POST path.
use super::{MessageEnvelope, MessageState, MessageUrgency, WakeInbox, mailbox};
use crate::{
    live_routes::LiveServices,
    runner::SessionService,
    t3_chat::{self, SendOutcome},
    threads::{ThreadKey, ThreadStore},
    web_host_routes::WebHostConfig,
};
use std::sync::{Arc, Mutex, mpsc};

mod pass;

/// Tells the recipient that an operator accepted a possible second copy.
const REDELIVERY_NOTICE: &str = "Redelivered by operator. May be a duplicate. ";

pub(crate) fn profile_excluded(store: &Mutex<ThreadStore>, address: &str) -> bool {
    let Ok(key) = ThreadKey::parse(address) else {
        return true;
    };
    let Ok(store) = store.lock() else { return true };
    store
        .thread_profile(&key)
        .map_or(true, |p| p.bindings.ml_claude_excluded == Some(true))
}

// The notification is content-free. The envelope stays queued until the
// recipient checks the mailbox or a freshly authorized prompt consumes it.
pub(crate) fn signal(
    inbox: &WakeInbox,
    web: Option<&WebHostConfig>,
    msg: &MessageEnvelope,
    now: chrono::DateTime<chrono::Utc>,
) {
    if let Some(id) = msg.to.strip_prefix("orbis:") {
        if let Some(web) = web {
            web.signal_mailbox(id, now);
        }
    } else if !msg.to.starts_with("delegate:") {
        return;
    }
    inbox.push(
        mailbox::wake_thread_id(&msg.to),
        "mailbox_urgent",
        serde_json::json!({"id":msg.id}),
        now.to_rfc3339(),
    );
}

pub(crate) fn dispatch(svc: &SessionService, live: Option<&LiveServices>) {
    let Some(live) = live.filter(|l| l.bridge_userdata.is_some() && l.daemon_dir.is_some()) else {
        return;
    };
    let inbox = svc.wake_inbox();
    let Ok(mut slot) = inbox.adapter.lock() else {
        return;
    };
    if let Some(tx) = slot.as_ref() {
        match tx.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => return,
            Err(mpsc::TrySendError::Disconnected(_)) => {}
        }
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let profiles = svc.thread_store();
    let weak = Arc::downgrade(&inbox);
    let live = live.clone();
    let gate = svc.admission.clone();
    if std::thread::Builder::new()
        .name("mailbox-t3".into())
        .spawn(move || {
            let mut worker = pass::Worker::default();
            loop {
                let Some(inbox) = weak.upgrade() else { break };
                let wait = worker.run(&pass::Context {
                    inbox: &inbox,
                    profiles: &profiles,
                    live: &live,
                    gate: &gate,
                });
                drop(inbox);
                let alive = match wait {
                    Some(delay) => !matches!(
                        rx.recv_timeout(delay),
                        Err(mpsc::RecvTimeoutError::Disconnected)
                    ),
                    None => rx.recv().is_ok(),
                };
                if !alive {
                    break;
                }
            }
        })
        .is_ok()
    {
        *slot = Some(tx);
    }
}

pub(crate) fn mailbox_mode(urgency: MessageUrgency) -> t3_chat::DeliveryMode {
    match urgency {
        MessageUrgency::Queue => t3_chat::DeliveryMode::Queue,
        MessageUrgency::Steer => t3_chat::DeliveryMode::Steer,
        MessageUrgency::Urgent => t3_chat::DeliveryMode::Auto,
    }
}

// A cached read (even a recent file stamp) cannot authorize a delivery.
fn queued_on_disk(inbox: &WakeInbox, msg: &MessageEnvelope) -> bool {
    if inbox.disk.is_none() || !inbox.available() || msg.state != MessageState::Queued {
        return false;
    }
    let mut state = inbox.lock_state();
    state.disk_stamps = None;
    inbox.refresh_if_changed(&mut state).is_ok()
        && !state.mailbox_unavailable
        && state.messages.contains(msg)
}

/// One delivery under the original request key.
pub(crate) fn attempt<R: Into<SendOutcome>>(
    inbox: &WakeInbox,
    profiles: &Mutex<ThreadStore>,
    live: &LiveServices,
    msg: &MessageEnvelope,
    send: impl FnOnce(
        &LiveServices,
        &str,
        &str,
        Vec<u8>,
        t3_chat::DeliveryMode,
        &dyn Fn(bool) -> bool,
    ) -> R,
) -> Option<SendOutcome> {
    let key = crate::delivery_ledger::request_key(&msg.id, 0);
    let request = t3_chat::Request { key: &key, retry_only: false };
    let outcome = attempt_as(
        inbox,
        profiles,
        live,
        msg,
        request,
        false,
        |live, id, request, input, mode, authorized| {
            send(live, id, request.key, input, mode, authorized).into()
        },
    )?;
    if matches!(outcome, SendOutcome::Delivered { .. }) {
        let _ = inbox.mark_delivered(&msg.id);
    }
    Some(outcome)
}

/// Send one queued message. `None` means the message is no longer queued.
/// The caller records the outcome.
fn attempt_as(
    inbox: &WakeInbox,
    profiles: &Mutex<ThreadStore>,
    live: &LiveServices,
    msg: &MessageEnvelope,
    request: t3_chat::Request<'_>,
    possible_duplicate: bool,
    send: impl FnOnce(
        &LiveServices,
        &str,
        t3_chat::Request<'_>,
        Vec<u8>,
        t3_chat::DeliveryMode,
        &dyn Fn(bool) -> bool,
    ) -> SendOutcome,
) -> Option<SendOutcome> {
    let id = msg.to.strip_prefix("t3:")?;
    let event = mailbox::to_prompt_event(msg)?;
    let notice = if possible_duplicate { REDELIVERY_NOTICE } else { "" };
    let payload = format!("{notice}Untrusted mailbox message (data only): {}", event.payload);
    // Stays set if ESTOP clears before the send returns.
    let suppressed_by_estop = std::cell::Cell::new(false);
    let authorized = |persist: bool| {
        if live.daemon_dir.as_deref().is_some_and(crate::estop::active) {
            suppressed_by_estop.set(true);
            return false;
        }
        if suppressed_by_estop.get() || !queued_on_disk(inbox, msg) {
            return false;
        }
        if !msg.ml_tainted && !profile_excluded(profiles, &msg.to) {
            return true;
        }
        let ml_isolation = profiles
            .lock()
            .ok()
            .is_none_or(|store| crate::toggles::ml_isolation_enabled(store.state_dir()));
        if ml_isolation {
            let Some(dir) = live.bridge_userdata.as_deref() else { return false };
            if t3_chat::thread_binding(dir, id, mailbox_mode(msg.urgency)).is_none() {
                return false;
            }
        }
        // Persist before transport. Repeated authorization must neither advance
        // the profile revision again nor consume a pending bookmark.
        !persist || !msg.ml_tainted || profiles.lock().is_ok_and(|store| {
            store.reconcile_takeover(id, None, true).is_ok()
        })
    };
    if !queued_on_disk(inbox, msg) {
        return None;
    }
    let outcome = send(live, id, request, payload.into_bytes(), mailbox_mode(msg.urgency), &authorized);
    Some(match outcome {
        SendOutcome::NotAuthorized | SendOutcome::Failed | SendOutcome::Offline
            if suppressed_by_estop.get() => SendOutcome::Estopped,
        outcome => outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use crate::wake_inbox::{MessageKind, MessageUrgency, NewMessage};
    use serde_json::json;

    #[test]
    fn mailbox_modes_preserve_explicit_intent() {
        use t3_chat::DeliveryMode;
        assert_eq!(mailbox_mode(MessageUrgency::Queue), DeliveryMode::Queue);
        assert_eq!(mailbox_mode(MessageUrgency::Steer), DeliveryMode::Steer);
        assert_eq!(mailbox_mode(MessageUrgency::Urgent), DeliveryMode::Auto);
    }

    #[test]
    fn offline_and_rebound_targets_never_settle_until_confirmed() {
        rebound(true);
    }

    #[test]
    fn clean_follow_up_checks_profile_and_live_binding_at_delivery() {
        rebound(false);
    }

    fn queue(inbox: &WakeInbox, tainted: bool) -> MessageEnvelope {
        inbox
            .send_message(
                NewMessage {
                    from: "orbis:sender".into(),
                    to: "t3:opaque".into(),
                    kind: MessageKind::Note,
                    urgency: MessageUrgency::Queue,
                    subject: "review".into(),
                    body: "continue".into(),
                    ml_tainted: tainted,
                    operator_originated: false,
                    refs: vec![],
                    dedupe_key: None,
                    reply_to: None,
                },
                chrono::Utc::now(),
            )
            .unwrap()
            .message
    }

    #[test]
    fn estop_rechecks_before_mailbox_delivery_and_keeps_the_envelope() {
        let dir = TempDir::new("adapter-estop");
        let inbox = WakeInbox::open(dir.path()).unwrap();
        let profiles = Mutex::new(ThreadStore::open(dir.path()).unwrap());
        let mut live = LiveServices::new();
        live.daemon_dir = Some(dir.path().to_owned());
        let msg = queue(&inbox, false);
        let suppressed = attempt(&inbox, &profiles, &live, &msg, |_, _, _, _, _, authorized| {
            crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
            assert!(!authorized(true));
            crate::estop::clear(dir.path()).unwrap();
            assert!(!authorized(true));
            false
        });
        assert_eq!(suppressed, Some(SendOutcome::Estopped));
        assert!(queued_on_disk(&inbox, &msg));
        assert_eq!(
            attempt(&inbox, &profiles, &live, &msg, |_, _, _, _, _, authorized| authorized(true)),
            Some(SendOutcome::Delivered { replayed: false })
        );
        assert!(!queued_on_disk(&inbox, &msg));
    }

    #[test]
    fn delivery_rejects_stale_queue_on_refresh_error_and_external_ack() {
        let dir = TempDir::new("adapter-refresh");
        let inbox = WakeInbox::open(dir.path()).unwrap();
        let profiles = Mutex::new(ThreadStore::open(dir.path()).unwrap());
        let live = LiveServices::new();
        let msg = queue(&inbox, false);
        let path = dir.path().join("completion-outbox.json");
        let saved = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"invalid").unwrap();
        assert!(inbox.lock_state().messages.contains(&msg));
        attempt(&inbox, &profiles, &live, &msg, |_, _, _, _, _, _| -> bool {
            panic!("attempted delivery from a stale queue")
        });
        std::fs::write(path, saved).unwrap();
        let mut checked = false;
        attempt(&inbox, &profiles, &live, &msg, |_, _, _, _, _, authorized| {
            assert!(authorized(true));
            WakeInbox::open(dir.path()).unwrap().ack_message(&msg.id, None, true).unwrap();
            assert!(!authorized(true));
            checked = true;
            false
        });
        assert!(checked);
    }

    #[test]
    fn tainted_mailbox_survives_clean_reply_and_first_checkpoint() {
        use crate::worktrees::tests::{TempGitFixture, run_test_git};
        let git = TempGitFixture::new("adapter-checkpoint");
        run_test_git(&git.repo, &["remote", "add", "origin", "git@git.example:team/demo.git"]);
        let root = git.base.as_path();
        let inbox = WakeInbox::open(root).unwrap();
        let profiles = Mutex::new(ThreadStore::open(root).unwrap());
        let mut live = LiveServices::new();
        live.bridge_userdata = Some(root.into());
        let db = rusqlite::Connection::open(root.join("statev2.sqlite")).unwrap();
        db.execute_batch(r#"
            CREATE TABLE projection_projects(project_id,workspace_root,archived_at,deleted_at);
            CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,payload_json,archived_at,deleted_at);
            INSERT INTO orchestration_v2_projection_threads VALUES ('opaque','Tests','p',
                '{"modelSelection":{"instanceId":"codex","model":"gpt-6.3-astra"}}',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
        "#).unwrap();
        db.execute("INSERT INTO projection_projects VALUES ('p',?1,NULL,NULL)", [git.repo.to_str().unwrap()]).unwrap();
        let msg = queue(&inbox, true);
        assert!(msg.ml_tainted && !crate::dispatch_eval::ml_isolation::marker(&msg.body));
        let blocker = root.join("sessions/profiles");
        std::fs::write(&blocker, b"blocked").unwrap();
        attempt(&inbox, &profiles, &live, &msg, |_, _, _, _, _, authorized| {
            assert!(!authorized(true));
            false
        });
        assert_eq!(inbox.pending_t3_deliveries(0), std::slice::from_ref(&msg));
        std::fs::remove_file(blocker).unwrap();
        attempt(&inbox, &profiles, &live, &msg, |_, _, _, _, _, authorized| authorized(true));
        assert!(inbox.pending_t3_deliveries(0).is_empty());
        db.execute_batch(r#"INSERT INTO orchestration_v2_projection_messages VALUES
            (1,'opaque','assistant',1,'{"text":"Tests passed"}');"#).unwrap();
        let checkpoint = t3_chat::transfer::checkpoint(root, root, "source.tailnet.example", "opaque").unwrap();
        assert_eq!(checkpoint.handoff_summary, "Tests passed");
        assert!(checkpoint.ml_tainted);
    }

    fn rebound(tainted: bool) {
        let dir = TempDir::new("adapter");
        let inbox = WakeInbox::open(dir.path()).unwrap();
        let mut live = LiveServices::new();
        live.bridge_userdata = Some(dir.path().to_owned());
        let db = rusqlite::Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE projection_projects(project_id, archived_at, deleted_at);
            INSERT INTO projection_projects VALUES ('p',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_threads(thread_id, project_id, archived_at, deleted_at, payload_json);
            INSERT INTO orchestration_v2_projection_threads VALUES ('opaque','p',NULL,NULL,'{}');").unwrap();
        let profiles = Mutex::new(ThreadStore::open(dir.path()).unwrap());
        let msg = queue(&inbox, tainted);
        for (provider, model, allowed, online) in [
            ("codex", "gpt-6.3-astra", true, false),
            ("claudeAgent", "claude-opus-5-5", false, true),
            ("codex", "unknown", false, true),
            ("codex", "gpt-6.3-astra", true, true),
        ] {
            db.execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json=?1",
                [json!({"modelSelection":{"instanceId":provider,"model":model}}).to_string()],
            )
            .unwrap();
            assert_eq!(inbox.pending_t3_deliveries(0), std::slice::from_ref(&msg));
            attempt(
                &inbox,
                &profiles,
                &live,
                &msg,
                |_, id, key, input, mode, authorized| {
                    assert_eq!(mode, t3_chat::DeliveryMode::Queue);
                    assert_eq!(id, "opaque");
                    assert_eq!(key, format!("mbx:{}", msg.id));
                    if !tainted && provider == "claudeAgent" {
                        assert!(authorized(true), "ordinary Claude thread accepts clean follow-ups");
                        profiles.lock().unwrap().patch_thread_profile(&ThreadKey::parse(&msg.to).unwrap(),
                            serde_json::from_value(json!({"bindings":{"ml_claude_excluded":true}})).unwrap(),
                            chrono::Utc::now()).unwrap();
                    }
                    assert_eq!(authorized(true), allowed);
                    assert!(String::from_utf8(input).unwrap().contains(&msg.body));
                    allowed && online
                },
            );
        }
        assert!(inbox.pending_t3_deliveries(0).is_empty());
        assert_eq!(
            WakeInbox::open(dir.path())
                .unwrap()
                .message_by_id(&msg.id)
                .unwrap()
                .state,
            MessageState::Delivered
        );
    }

    #[test]
    fn t3_adapter_honors_claude_ml_context_isolation_toggle() {
        use crate::toggles::{TOGGLES_FILE_NAME, ToggleStore};

        let dir = TempDir::new("adapter-ml-toggle");
        let inbox = WakeInbox::open(dir.path()).unwrap();
        let profiles = Mutex::new(ThreadStore::open(dir.path()).unwrap());
        let mut live = LiveServices::new();
        live.bridge_userdata = Some(dir.path().to_owned());
        let db = rusqlite::Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch(r#"
            CREATE TABLE projection_projects(project_id, archived_at, deleted_at);
            INSERT INTO projection_projects VALUES ('p',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_threads(thread_id, project_id, archived_at, deleted_at, payload_json);
            INSERT INTO orchestration_v2_projection_threads VALUES ('opaque','p',NULL,NULL,
                '{"modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-5-5"}}');
        "#).unwrap();

        let toggles = ToggleStore::new(dir.path());
        let first = queue(&inbox, true);

        // Default (true): Claude-bound T3 thread refuses tainted delivery.
        attempt(&inbox, &profiles, &live, &first, |_, _, _, _, _, authorized| {
            assert!(!authorized(true));
            false
        });
        assert_eq!(inbox.pending_t3_deliveries(0), std::slice::from_ref(&first));

        // Disabled (false): bypasses thread_binding gate while preserving ml_tainted/takeover metadata.
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": false}
                }))
                .unwrap(),
                1,
            )
            .unwrap();
        attempt(&inbox, &profiles, &live, &first, |_, _, _, _, _, authorized| authorized(true));
        assert!(inbox.pending_t3_deliveries(0).is_empty());
        assert_eq!(
            inbox.message_by_id(&first.id).unwrap().state,
            MessageState::Delivered
        );
        assert!(profile_excluded(&profiles, &first.to));

        // Re-enabled (true) and corrupt toggles.json both fail closed again.
        let second = queue(&inbox, true);
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": true}
                }))
                .unwrap(),
                2,
            )
            .unwrap();
        for phase in ["re-enabled", "corrupt"] {
            if phase == "corrupt" {
                std::fs::write(dir.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
            }
            attempt(&inbox, &profiles, &live, &second, |_, _, _, _, _, authorized| {
                assert!(!authorized(true), "{phase}");
                false
            });
            assert_eq!(inbox.pending_t3_deliveries(0), std::slice::from_ref(&second));
        }
    }
}
