//! Start an idle T3 thread in a fresh provider session. No steering, interruption,
//! CLI fallback or automatic retry on an ambiguous submission.
use super::*;

#[cfg(test)]
mod tests;
use crate::dispatch_eval::ml_isolation::{handoff_has_ml, packet_has_ml};
use crate::threads::profile::PendingT3Context;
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

const CLEAN_PROMPT: &str = "Start with an empty context. Do not resume earlier tasks or use tools. Acknowledge and wait for the next instruction.";

fn unavailable(_: rusqlite::Error) -> Response {
    error(503, "t3_state_unavailable")
}

// An operator's handoff must inspect the newest turn before selecting its text.
// Filtering rows would silently fall back to an older reply during a tool call.
// Automatic checkpoints do filter, because an older reply beats a bare title.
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

// A terminal error can follow provider work. Only a valid projection with
// neither start evidence nor output can release the pre-reset bookmark.
const RUN_EVIDENCE: &str = "
    r.status, CASE WHEN json_valid(r.payload_json) THEN
        json_type(r.payload_json)='object'
        AND coalesce(json_extract(r.payload_json,'$.startedAt'),'')=''
        AND coalesce(json_extract(r.payload_json,'$.workStartedAt'),'')=''
        AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_messages output
            WHERE output.thread_id=r.thread_id AND output.run_id=r.run_id
            AND output.role IN ('assistant','tool'))
    ELSE 0 END";

#[derive(PartialEq, Eq)]
enum RunState {
    Started,
    NeverStarted,
    Unconfirmed,
    Queued,
    InFlight,
}

fn run_state(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunState> {
    let status: Option<String> = row.get(0)?;
    Ok(match status.as_deref() {
        Some("running" | "completed" | "waiting") => RunState::Started,
        Some("failed" | "cancelled" | "interrupted" | "rolled_back") if row.get::<_, bool>(1)? => {
            RunState::NeverStarted
        }
        Some("queued") | None => RunState::Queued,
        Some("preparing" | "starting") => RunState::InFlight,
        _ => RunState::Unconfirmed,
    })
}

// Without a receipt, find the reset by its exact prompt after the message that
// preceded it. A retry sends the same prompt, so any started match is enough.
fn lost_runs(
    db: &Connection,
    id: &str,
    after: &str,
) -> rusqlite::Result<Vec<(Option<String>, RunState)>> {
    db.prepare(
        &format!("SELECT DISTINCT {RUN_EVIDENCE},m.run_id FROM orchestration_v2_projection_messages s
         JOIN orchestration_v2_projection_messages m ON m.thread_id=s.thread_id
             AND m.created_at>=s.created_at AND m.message_id!=s.message_id
         LEFT JOIN orchestration_v2_projection_runs r ON r.run_id=m.run_id AND r.thread_id=m.thread_id
         WHERE s.thread_id=?1 AND s.message_id=?2 AND m.role='user'
             AND json_extract(m.payload_json,'$.text')=?3
         ORDER BY m.created_at DESC,m.message_id DESC"),
    )?
    .query_map(params![id, after, CLEAN_PROMPT], |row| Ok((row.get(2)?, run_state(row)?)))?
    .collect()
}

// Use the same projection snapshot that proved the run started. Reconciliation
// can happen long after the first reply in the new context.
fn reset_time(db: &Connection, id: &str, run: &str) -> rusqlite::Result<Option<DateTime<Utc>>> {
    db.query_row(
        "SELECT CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.startedAt') END,
                CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.workStartedAt') END,
                (SELECT min(m.created_at) FROM orchestration_v2_projection_messages m
                 WHERE m.thread_id=?1 AND m.run_id=?2 AND m.role='user'),
                CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.createdAt') END,
                CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.completedAt') END,
                completed_at
         FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
        params![id, run],
        |row| {
            for index in 0..row.as_ref().column_count() {
                if let Some(time) = parse_sql_timestamp_ms(&row.get(index)?)
                    .and_then(DateTime::from_timestamp_millis)
                {
                    return Ok(Some(time));
                }
            }
            Ok(None)
        },
    )
}

// Reconcile on the next operator action or checkpoint, including after a daemon
// restart. Never infer a start from a missing projection. A lost reset with no
// matching run stays pending, so checkpoints can withhold the prior bookmark.
pub(super) fn reconcile(
    dir: &Path,
    id: &str,
    store: &ThreadStore,
    key: &ThreadKey,
    now: DateTime<Utc>,
) -> Result<(), Response> {
    let uncertain = || error(502, "t3_context_unconfirmed");
    let queued = || error(409, "t3_context_queued");
    let load = || {
        store
            .load_bookmark_with_profile(key)
            .map_err(|_| uncertain())
    };
    let (profile, verified) = load()?;
    let Some(pending) = profile.pending_t3_context.as_ref() else {
        return Ok(());
    };
    let db = open(dir).map_err(unavailable)?;
    let settle = |pending: &PendingT3Context, started: Option<&str>| {
        let boundary = match started {
            Some(run) if pending.bookmark_sha256.is_none() => reset_time(&db, id, run)
                .map_err(unavailable)?
                .unwrap_or(pending.recorded_at),
            _ => now,
        };
        store
            .reconcile_t3_submission(key, pending, started.map(|run| (run, boundary)), now)
            .map_err(|_| uncertain())
    };
    if let Some(run) = &pending.run_id {
        let state = db
            .query_row(
                &format!("SELECT {RUN_EVIDENCE} FROM orchestration_v2_projection_runs r
                          WHERE r.thread_id=?1 AND r.run_id=?2"),
                params![id, run],
                run_state,
            )
            .optional()
            .map_err(unavailable)?
            .unwrap_or(RunState::Queued);
        match state {
            RunState::Started => return settle(pending, Some(run)),
            RunState::NeverStarted => settle(pending, None)?,
            RunState::InFlight => return Err(queued()),
            RunState::Queued if !pending.expired(now) => return Err(queued()),
            RunState::Queued | RunState::Unconfirmed => {
                let current = verified.as_ref().map(|v| v.bookmark.content_sha256.as_str());
                // Keep the run ID after expiry so late evidence can still
                // settle a clean reset. A newer save takes precedence.
                if profile.may_have_reset(current) {
                    return if pending.expired(now) { Ok(()) } else { Err(queued()) };
                }
                settle(pending, None)?;
            }
        }
    }
    // Retiring a queued retry can leave an earlier reset with a lost receipt.
    let (profile, verified) = load()?;
    let Some(pending) = profile.pending_t3_context.as_ref() else {
        return Ok(());
    };
    let (None, Some(after)) = (&pending.run_id, &pending.lost_after) else {
        return Err(queued());
    };
    if !profile.may_have_reset(verified.as_ref().map(|v| v.bookmark.content_sha256.as_str())) {
        return settle(pending, None); // A newer save describes the current context.
    }
    let runs = lost_runs(&db, id, after).map_err(unavailable)?;
    if let Some((Some(run), _)) = runs.iter().find(|(_, state)| *state == RunState::Started) {
        return settle(pending, Some(run));
    }
    if runs.iter().any(|(_, state)| {
        *state == RunState::InFlight
            || (matches!(state, RunState::Unconfirmed | RunState::Queued) && !pending.expired(now))
    }) {
        return Err(queued());
    }
    // A pruned prompt must not let one cancelled retry speak for earlier runs.
    if runs.len() >= pending.attempts()
        && runs.iter().all(|(_, state)| *state == RunState::NeverStarted)
    {
        return settle(pending, None);
    }
    Ok(())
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
            CLEAN_PROMPT.to_owned(),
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
    // Publish the uncertainty first. A crash after T3 accepts the turn must not
    // leave the prior bookmark looking current.
    let previous = if restore {
        None
    } else {
        store
            .begin_t3_reset(key, prior.as_deref(), &latest.0, now)
            .map_err(|_| save_failed())?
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
                .confirm_t3_clear(key, digest, prior.as_deref(), &run, now)
                .map_err(|_| uncertain())?;
            result.run_id = Some(run);
            result.bookmark_sha256 = digest.map(str::to_owned);
            Ok(())
        }
        Ok(Submission::Queued(run)) => {
            store
                .retain_t3_submission(key, tx, Some(&run), &latest.0, now)
                .map_err(|_| uncertain())?;
            Err(error(409, "t3_context_queued"))
        }
        Err(DeliveryError::Unconfirmed) => {
            if digest.is_some() {
                store
                    .retain_t3_submission(key, tx, None, &latest.0, now)
                    .map_err(|_| uncertain())?;
            }
            Err(uncertain())
        }
        Err(failure) => {
            if let Some(tx) = tx {
                store
                    .rollback_t3_snapshot(key, tx)
                    .map_err(|_| save_failed())?;
            } else {
                store
                    .cancel_t3_reset(key, previous, now)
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
    // Delivery can precede provider startup. Only a running or completed turn confirms it.
    let queued = receipt["delivery"] == "queued"
        || !matches!(receipt["status"].as_str(), Some("running" | "completed"));
    let run_id = receipt["run_id"]
        .as_str()
        .ok_or(DeliveryError::Unconfirmed)?;
    Ok(if queued {
        Submission::Queued(run_id.to_owned())
    } else {
        Submission::Started(run_id.to_owned())
    })
}
