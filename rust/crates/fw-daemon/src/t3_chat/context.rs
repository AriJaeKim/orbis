//! Start an idle T3 thread in a fresh provider session. No steering, interruption,
//! CLI fallback or automatic retry on an ambiguous submission.
use super::*;

#[cfg(test)]
mod tests;
use crate::dispatch_eval::ml_isolation::{handoff_has_ml, packet_has_ml};
use crate::threads::{
    MAX_MESSAGE_CONTENT_BYTES, ThreadKey, ThreadRecord, ThreadStore, generate_id,
};
use chrono::{DateTime, Utc};
use fw_contract::{
    delivery::DeliveryCode,
    thread_api::{ThreadContextAction, ThreadContextResponse},
};
use rusqlite::OptionalExtension;
use std::sync::Mutex;

fn unavailable(_: rusqlite::Error) -> Response {
    error(503, "t3_state_unavailable")
}

// Inspect the newest turn before selecting its text. Filtering rows instead
// would silently fall back to an older reply during a tool call.
pub(super) const COMPLETE_REPLY: &str = "
    coalesce(json_extract(payload_json,'$.streaming'),0)=0
    AND coalesce(json_extract(payload_json,'$.partial'),0)=0
    AND coalesce(json_extract(payload_json,'$.finishReason'),
                 json_extract(payload_json,'$.finish_reason'),'')
        NOT IN ('tool_calls','tool_use','function_call')
    AND NOT EXISTS (
        SELECT 1 FROM json_each(payload_json, CASE
            WHEN json_type(payload_json,'$.toolCalls') = 'array' THEN '$.toolCalls'
            WHEN json_type(payload_json,'$.tool_calls') = 'array' THEN '$.tool_calls' END) AS call
        WHERE call.type!='object' OR coalesce(json_extract(call.value,'$.status'),'')
            NOT IN ('ok','error','completed','failed'))
    AND json_type(payload_json,'$.text')='text'";

// Read availability and the exact source from one SQLite snapshot. A new turn
// racing the MCP handshake must invalidate the plan, even if it already ended.
fn source(dir: &Path, id: &str, restore: bool) -> Result<(String, String), Response> {
    let db = open(dir).map_err(unavailable)?;
    match mailbox_send::read_target(&db, id).map_err(unavailable)? {
        TargetState::Active => {}
        TargetState::Gone(DeliveryCode::ThreadArchived | DeliveryCode::ProjectArchived) => {
            return Err(error(409, "thread_archived"));
        }
        _ => return Err(error(404, "t3_thread_not_found")),
    }
    let busy: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND completed_at IS NULL)",
            [id],
            |row| row.get(0),
        )
        .map_err(unavailable)?;
    if busy {
        return Err(error(409, "thread_busy"));
    }
    // SQLite substr on a BLOB counts bytes. Trim only an incomplete last
    // codepoint, leaving room for a long multibyte reply to seed the excerpt.
    let latest = db.query_row(
        &format!("SELECT message_id, CASE WHEN ?2 AND role='assistant' AND {COMPLETE_REPLY}
             THEN substr(CAST(json_extract(payload_json,'$.text') AS BLOB),1,?3) END
         FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role IN ('user','assistant')
         ORDER BY created_at DESC, message_id DESC LIMIT 1"),
        params![id, restore, MAX_MESSAGE_CONTENT_BYTES as i64],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default())),
    ).optional().map_err(unavailable)?;
    let missing = || error(409, "no_handoff_source");
    let Some((message_id, mut bytes)) = latest else {
        return Err(if restore {
            missing()
        } else {
            error(409, "context_already_empty")
        });
    };
    if let Err(err) = std::str::from_utf8(&bytes) {
        if err.error_len().is_some() || bytes.len() != MAX_MESSAGE_CONTENT_BYTES {
            return Err(missing());
        }
        bytes.truncate(err.valid_up_to());
    }
    let text = String::from_utf8(bytes).map_err(|_| missing())?;
    if restore && text.trim().is_empty() {
        return Err(missing());
    }
    Ok((message_id, text))
}

// Reconcile on the next operator action or checkpoint, including after a daemon
// restart. Never infer a start from a missing projection.
pub(super) fn reconcile(
    dir: &Path,
    id: &str,
    store: &ThreadStore,
    key: &ThreadKey,
    now: DateTime<Utc>,
) -> Result<(), Response> {
    let uncertain = || error(502, "t3_context_unconfirmed");
    let Some(pending) = store
        .thread_profile(key)
        .map_err(|_| uncertain())?
        .pending_t3_context
    else {
        return Ok(());
    };
    let status: Option<String> = open(dir)
        .map_err(unavailable)?
        .query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            params![id, pending.run_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(unavailable)?;
    let started = match status.as_deref() {
        Some("running" | "completed" | "waiting") => true,
        Some("failed" | "cancelled" | "interrupted" | "rolled_back") => false,
        _ => return Err(error(409, "t3_context_queued")),
    };
    store
        .reconcile_t3_submission(key, &pending.run_id, started, now)
        .map_err(|_| uncertain())
}

pub(crate) fn start(
    live: Option<&LiveServices>,
    threads: &Mutex<ThreadStore>,
    key: &ThreadKey,
    result: &mut ThreadContextResponse,
    now: DateTime<Utc>,
) -> Result<(), Response> {
    let live = live.ok_or_else(|| error(503, "t3_offline"))?;
    let service = bridge(Some(live))
        .filter(|s| s.up)
        .ok_or_else(|| error(503, "t3_offline"))?;
    let dir = live
        .bridge_userdata
        .as_deref()
        .ok_or_else(|| error(503, "t3_state_unavailable"))?;
    if !local_runtime(dir, service.port) {
        return Err(error(503, "t3_local_runtime_unavailable"));
    }
    start_with(dir, threads, key, result, now, |args, check| {
        mcp::handoff(dir, service.port, "t3_thread_send", args, Some(check))
    })
}

fn start_with(
    dir: &Path,
    threads: &Mutex<ThreadStore>,
    key: &ThreadKey,
    result: &mut ThreadContextResponse,
    now: DateTime<Utc>,
    send: impl FnOnce(Value, &dyn Fn(bool) -> bool) -> Result<Value, DeliveryError>,
) -> Result<(), Response> {
    let id = key
        .as_str()
        .strip_prefix("t3:")
        .ok_or_else(|| error(400, "invalid_id"))?;
    let restore = result.action == ThreadContextAction::ClearAndRestore;
    let store = threads
        .lock()
        .map_err(|_| error(503, "sessions_unavailable"))?
        .clone();
    let root = store.state_dir();
    let stopped = || error(503, crate::estop::BLOCKED);
    let allowed = || !crate::estop::active(root) && sendable(root, id);
    if crate::estop::active(root) {
        return Err(stopped());
    }
    reconcile(dir, id, &store, key, now)?;
    let latest = source(dir, id, restore)?;
    if !sendable(root, id) {
        return Err(error(409, "t3_thread_not_sendable"));
    }
    let isolated = |marked: bool| {
        !crate::toggles::ml_isolation_enabled(root)
            || !(marked
                || crate::wake_inbox::delivery_adapter::profile_excluded(threads, key.as_str()))
            || thread_binding(dir, id, DeliveryMode::Auto).is_some()
    };
    let request_id = generate_id("context").map_err(|_| error(503, "sessions_unavailable"))?;
    let excluded = || error(409, "claude_ml_context_excluded");
    let save_failed = || error(503, "bookmark_save_failed");
    let (tx, message, marked, prior) = if restore {
        let summary = ThreadRecord::handoff_text(id, "t3", &latest.1, now)
            .map_err(|_| error(409, "no_handoff_source"))?;
        // Inspect the verified form under the writer lock. Resolve binding
        // outside that lock, then recheck at every transport boundary.
        let ordinary_allowed = isolated(false);
        let marked_allowed = isolated(true);
        let (tx, (message, marked)) = store.stage_t3_snapshot(key, &summary, now, |saved, prompt| {
            let message = format!(
                "Restore this handoff as context only. Do not take actions or use tools. Acknowledge and wait for the next instruction.\n\n{prompt}"
            );
            let marked = handoff_has_ml(saved, true) || packet_has_ml(&message, Some(saved));
            (if marked { marked_allowed } else { ordinary_allowed }).then_some((message, marked))
        }).map_err(|_| save_failed())?.ok_or_else(excluded)?;
        (Some(tx), message, marked, None)
    } else {
        if !isolated(false) {
            return Err(excluded());
        }
        (
            None,
            String::from(
                "Start with an empty context. Do not resume earlier tasks or use tools. Acknowledge and wait for the next instruction.",
            ),
            false,
            store
                .load_bookmark(key)
                .map_err(|_| save_failed())?
                .map(|v| v.bookmark.content_sha256),
        )
    };
    let recheck = |persist: bool| {
        allowed()
            && isolated(marked)
            && source(dir, id, restore).is_ok_and(|current| current == latest)
            && (!persist || !marked || store.reconcile_takeover(id, None, true).is_ok())
    };
    let submission = send(
        json!({
            "threadId": id, "message": message, "mode": "auto",
            "freshContext": true, "clientRequestId": request_id,
        }),
        &recheck,
    );
    cache::forget(dir);
    let uncertain = || error(502, "t3_context_unconfirmed");
    let digest = tx
        .as_ref()
        .map(|t| t.verified.bookmark.content_sha256.as_str());
    match receipt(submission, id) {
        Ok(Submission::Started(run)) => {
            store
                .confirm_t3_clear(key, digest, prior.as_deref(), now)
                .map_err(|_| uncertain())?;
            result.run_id = Some(run);
            result.bookmark_sha256 = digest.map(str::to_owned);
            Ok(())
        }
        Ok(Submission::Queued(run)) => {
            store
                .retain_t3_submission(key, digest, Some(run), prior, now)
                .map_err(|_| uncertain())?;
            Err(error(409, "t3_context_queued"))
        }
        Err(DeliveryError::Unconfirmed) => {
            if digest.is_some() {
                store
                    .retain_t3_submission(key, digest, None, None, now)
                    .map_err(|_| uncertain())?;
            }
            Err(uncertain())
        }
        Err(failure) => {
            if let Some(tx) = tx {
                store
                    .rollback_t3_snapshot(key, tx)
                    .map_err(|_| save_failed())?;
            }
            Err(match failure {
                DeliveryError::NotSendable if crate::estop::active(root) => stopped(),
                DeliveryError::NotSendable => error(409, "t3_thread_not_sendable"),
                DeliveryError::Runtime | DeliveryError::Interaction => {
                    error(403, "t3_runtime_restricted")
                }
                DeliveryError::Stopped => stopped(),
                DeliveryError::Unavailable | DeliveryError::RuntimeChanged => {
                    error(503, "t3_send_unavailable")
                }
                DeliveryError::Unconfirmed => unreachable!(),
            })
        }
    }
}

enum Submission {
    Started(String),
    Queued(String),
}

fn receipt(
    submission: Result<Value, DeliveryError>,
    id: &str,
) -> Result<Submission, DeliveryError> {
    let data = submission?;
    let receipt = mcp::checked_receipt(&data, id, |d| matches!(d, "started" | "queued"))
        .ok_or(DeliveryError::Unconfirmed)?;
    if data.get("accepted").is_some_and(|v| v != true)
        || data.get("ok").is_some_and(|v| v != true)
        || !data["error"].is_null()
        || data.get("freshContext").is_some_and(|v| v != true)
        || !matches!(
            receipt["status"].as_str(),
            Some("preparing" | "starting" | "running" | "completed" | "queued")
        )
    {
        return Err(DeliveryError::Unconfirmed);
    }
    let queued = receipt["delivery"] == "queued" || receipt["status"] == "queued";
    let run_id = receipt["run_id"]
        .as_str()
        .ok_or(DeliveryError::Unconfirmed)?;
    Ok(if queued {
        Submission::Queued(run_id.to_owned())
    } else {
        Submission::Started(run_id.to_owned())
    })
}
