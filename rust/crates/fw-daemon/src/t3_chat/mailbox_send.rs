//! Mailbox delivery into a T3 thread, reported as a closed set of outcomes.
use super::{
    Delivery, DeliveryError, DeliveryMode, LiveServices, Path, Value, bridge,
    cache, deliver, journal, local_runtime, open, sendable, valid,
};
use crate::t3_pending::{Interaction, interaction};
use fw_contract::delivery::DeliveryCode;
use rusqlite::OptionalExtension;
use std::cell::Cell;

/// What is known about one delivery attempt. Every variant except `Delivered`
/// and `Unconfirmed` means that nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendOutcome {
    /// `replayed` means an earlier receipt settled it without a new send.
    Delivered { replayed: bool },
    /// T3 is not running here, or its state could not be read.
    Offline,
    /// The thread is waiting for the user to answer a question.
    WaitingForAnswer,
    /// Ownership, isolation or the queued message no longer allows the send.
    NotAuthorized,
    /// ESTOP refused the send. The message keeps its place and its attempts.
    Estopped,
    /// The thread or its project was read as archived or deleted.
    TargetGone { code: DeliveryCode },
    /// T3 refused the request in its current runtime mode.
    Restricted,
    NotSendable,
    /// This request key was already used for a different payload.
    Conflict,
    /// The message may have arrived. Sending it again could duplicate it.
    Unconfirmed,
    /// A receipt lookup found no earlier send.
    ReceiptMissing,
    /// The send path refused before submission for another reason.
    Failed,
}

/// Request key plus whether only an earlier receipt may be looked up.
#[derive(Clone, Copy)]
pub(crate) struct Request<'a> {
    pub key: &'a str,
    pub retry_only: bool,
}

impl<'a> From<&'a str> for Request<'a> {
    fn from(key: &'a str) -> Self {
        Self { key, retry_only: false }
    }
}

/// Local read of whether a thread can still receive messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetState {
    Active,
    Gone(DeliveryCode),
    /// Unreadable state or a thread this machine does not know.
    Unknown,
}

pub(crate) fn target_state(dir: &Path, id: &str) -> TargetState {
    open(dir)
        .and_then(|db| read_target(&db, id))
        .unwrap_or(TargetState::Unknown)
}

pub(super) fn read_target(db: &rusqlite::Connection, id: &str) -> rusqlite::Result<TargetState> {
    // The project join is outer only to tell a missing project from a closed one.
    let row = db
        .query_row(
            "SELECT t.deleted_at IS NOT NULL, t.archived_at IS NOT NULL, p.project_id IS NOT NULL,
                p.deleted_at IS NOT NULL, p.archived_at IS NOT NULL
             FROM orchestration_v2_projection_threads t
             LEFT JOIN projection_projects p ON p.project_id=t.project_id WHERE t.thread_id=?1",
            [id],
            |row| {
                Ok([row.get::<_, bool>(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?])
            },
        )
        .optional()?;
    Ok(match row {
        Some([true, ..]) => TargetState::Gone(DeliveryCode::ThreadDeleted),
        Some([_, true, ..]) => TargetState::Gone(DeliveryCode::ThreadArchived),
        Some([_, _, _, true, _]) => TargetState::Gone(DeliveryCode::ProjectDeleted),
        Some([.., true]) => TargetState::Gone(DeliveryCode::ProjectArchived),
        Some([_, _, true, ..]) => TargetState::Active,
        _ => TargetState::Unknown,
    })
}

/// Provider the thread is set to use, for matching provider-wide holds. An
/// instance ID can be any name the user chose, so it is the last resort.
pub(crate) fn thread_provider(dir: &Path, id: &str) -> Option<String> {
    let raw: String = open(dir)
        .ok()?
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [id],
            |row| row.get(0),
        )
        .ok()?;
    let payload: Value = serde_json::from_str(&raw).ok()?;
    let selection = &payload["modelSelection"];
    [
        &selection["provider"],
        &selection["driverKind"],
        &selection["instanceId"],
        &payload["provider"],
        &payload["driverKind"],
        &payload["providerInstanceId"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .map(crate::delivery_ledger::provider_name)
}

/// Why the thread cannot take a message now. Read again at each transport boundary.
fn blocked(dir: &Path, root: &Path, id: &str) -> Option<SendOutcome> {
    if !valid(id) {
        return Some(SendOutcome::NotSendable);
    }
    let Ok(db) = open(dir) else { return Some(SendOutcome::Offline) };
    match read_target(&db, id) {
        Ok(TargetState::Active) => {}
        Ok(TargetState::Gone(code)) => return Some(SendOutcome::TargetGone { code }),
        Ok(TargetState::Unknown) => return Some(SendOutcome::NotSendable),
        Err(_) => return Some(SendOutcome::Offline),
    }
    match interaction(&db, id) {
        Ok(Interaction::None) => {}
        Ok(_) => return Some(SendOutcome::WaitingForAnswer),
        Err(_) => return Some(SendOutcome::Offline),
    }
    (!sendable(root, id)).then_some(SendOutcome::NotAuthorized)
}

pub(crate) fn mailbox_send(
    live: &LiveServices,
    id: &str,
    request: Request<'_>,
    input: Vec<u8>,
    mode: DeliveryMode,
    authorized: &dyn Fn(bool) -> bool,
) -> SendOutcome {
    mailbox_send_with(live, id, request, input, mode, authorized, deliver)
}

pub(super) fn mailbox_send_with<'a>(
    live: &LiveServices,
    id: &str,
    request: impl Into<Request<'a>>,
    input: Vec<u8>,
    mode: DeliveryMode,
    authorized: &dyn Fn(bool) -> bool,
    deliver: impl FnOnce(&Path, &str, &str, Vec<u8>, Delivery<'_>) -> Result<Value, DeliveryError>,
) -> SendOutcome {
    let request = request.into();
    let (Some(dir), Some(root)) = (live.bridge_userdata.as_deref(), live.daemon_dir.as_deref())
    else {
        return SendOutcome::Offline;
    };
    let Some(service) = bridge(Some(live)).filter(|s| s.up) else {
        cache::forget(dir);
        return SendOutcome::Offline;
    };
    // The journal reports one code for several refusals. Keep the specific reason.
    let reason = Cell::new(None);
    let recheck = |persist| {
        let refused = blocked(dir, root, id)
            .or_else(|| (!authorized(persist)).then_some(SendOutcome::NotAuthorized));
        reason.set(refused);
        refused.is_none()
    };
    let options = Delivery {
        port: service.port,
        mode,
        request_id: Some(request.key),
        retry_only: request.retry_only,
        recheck: Some(&recheck),
        // `blocked` already refuses every open question.
        via_cli: None,
    };
    let response = journal::once(Some(root), id, input, options, |bytes| {
        if !local_runtime(dir, service.port) {
            reason.set(Some(SendOutcome::Offline));
            return Err(DeliveryError::Unavailable);
        }
        if !recheck(false) {
            return Err(DeliveryError::Unavailable);
        }
        deliver(dir, "send", id, bytes, options)
    });
    // T3's own commit already invalidates later reads. Also cover a lost reply.
    cache::forget(dir);
    let body: Value = serde_json::from_slice(&response.body).unwrap_or_default();
    if response.status == 200 {
        return SendOutcome::Delivered { replayed: body["replayed"] == true };
    }
    match body["error"]["code"].as_str() {
        // A possible submission outranks whatever a later check reported.
        Some("t3_delivery_unconfirmed") => SendOutcome::Unconfirmed,
        Some("t3_request_conflict") => SendOutcome::Conflict,
        Some("t3_receipt_missing") => SendOutcome::ReceiptMissing,
        Some(crate::estop::BLOCKED) => SendOutcome::Estopped,
        code => reason.get().unwrap_or(match code {
            Some("t3_runtime_restricted") => SendOutcome::Restricted,
            Some("t3_thread_not_sendable") => SendOutcome::NotSendable,
            Some("t3_local_runtime_unavailable") => SendOutcome::Offline,
            _ => SendOutcome::Failed,
        }),
    }
}

/// Adapter tests report plain success or failure.
#[cfg(test)]
impl From<bool> for SendOutcome {
    fn from(sent: bool) -> Self {
        if sent { Self::Delivered { replayed: false } } else { Self::Failed }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_positive_read_marks_a_target_as_gone() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE projection_projects(project_id, archived_at, deleted_at);
             INSERT INTO projection_projects VALUES ('p',NULL,NULL),('pa',1,NULL),('pd',1,1);
             CREATE TABLE orchestration_v2_projection_threads(thread_id, project_id, archived_at, deleted_at);
             INSERT INTO orchestration_v2_projection_threads VALUES
                ('live','p',NULL,NULL),('archived','p',1,NULL),('deleted','p',1,1),
                ('in-archived','pa',NULL,NULL),('in-deleted','pd',NULL,NULL),('orphan','none',NULL,NULL);",
        )
        .unwrap();
        for (id, expected) in [
            ("live", TargetState::Active),
            ("archived", TargetState::Gone(DeliveryCode::ThreadArchived)),
            ("deleted", TargetState::Gone(DeliveryCode::ThreadDeleted)),
            ("in-archived", TargetState::Gone(DeliveryCode::ProjectArchived)),
            ("in-deleted", TargetState::Gone(DeliveryCode::ProjectDeleted)),
            ("orphan", TargetState::Unknown),
            ("missing", TargetState::Unknown),
        ] {
            assert_eq!(read_target(&db, id).unwrap(), expected, "{id}");
        }
        assert_eq!(target_state(Path::new("no-such-folder"), "live"), TargetState::Unknown);
    }

    #[test]
    fn a_custom_instance_name_does_not_hide_the_provider() {
        let dir = crate::storage::tests::TempDir::new("thread-provider");
        let db = rusqlite::Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch(
            r#"CREATE TABLE orchestration_v2_projection_threads(thread_id, payload_json);
             INSERT INTO orchestration_v2_projection_threads VALUES
                ('provider','{"modelSelection":{"instanceId":"work","provider":"claudeAgent"}}'),
                ('driver','{"modelSelection":{"instanceId":"work","driverKind":"codex"}}'),
                ('instance','{"modelSelection":{"instanceId":"claudeAgent"}}'),
                ('payload','{"providerInstanceId":"work","driverKind":"openai"}'),
                ('none','{}');"#,
        )
        .unwrap();
        for (id, expected) in [
            ("provider", Some("claude")),
            ("driver", Some("codex")),
            ("instance", Some("claude")),
            ("payload", Some("codex")),
            ("none", None),
        ] {
            assert_eq!(thread_provider(dir.path(), id).as_deref(), expected, "{id}");
        }
    }
}
