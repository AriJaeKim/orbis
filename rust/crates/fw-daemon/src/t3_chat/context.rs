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

// Read availability and the exact source from one SQLite snapshot. A new turn
// racing the MCP handshake must invalidate the plan, even if it already ended.
fn source(dir: &Path, id: &str, restore: bool) -> Result<Option<(String, String)>, Response> {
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
    let latest = db.query_row(
        "SELECT message_id, CASE WHEN ?2 AND role='assistant'
             AND coalesce(json_extract(payload_json,'$.streaming'),0)=0
             THEN substr(json_extract(payload_json,'$.text'),1,?3) ELSE '' END
         FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role IN ('user','assistant')
         ORDER BY created_at DESC, message_id DESC LIMIT 1",
        params![id, restore, MAX_MESSAGE_CONTENT_BYTES as i64 + 1],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?.unwrap_or_default())),
    ).optional().map_err(unavailable)?;
    if restore
        && latest.as_ref().is_none_or(|(_, text)| {
            text.trim().is_empty() || text.len() > MAX_MESSAGE_CONTENT_BYTES
        })
    {
        return Err(error(409, "no_handoff_source"));
    }
    Ok(latest)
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
    let latest = source(dir, id, restore)?;
    let store = || {
        threads
            .lock()
            .map_err(|_| error(503, "sessions_unavailable"))
    };
    let root = store()?.state_dir().to_owned();
    let allowed = || !crate::estop::active(&root) && sendable(&root, id);
    if !allowed() {
        return Err(error(409, "t3_thread_not_sendable"));
    }
    let isolated = |marked: bool| {
        !crate::toggles::ml_isolation_enabled(&root)
            || !(marked
                || crate::wake_inbox::delivery_adapter::profile_excluded(threads, key.as_str()))
            || thread_binding(dir, id, DeliveryMode::Auto).is_some()
    };
    let (message, marked) = if restore {
        let (_, text) = latest
            .as_ref()
            .ok_or_else(|| error(409, "no_handoff_source"))?;
        let summary = ThreadRecord::handoff_text(id, "t3", text, now)
            .map_err(|_| error(409, "no_handoff_source"))?;
        if !isolated(handoff_has_ml(&summary, true)) {
            return Err(error(409, "claude_ml_context_excluded"));
        }
        let verified = store()?
            .save_t3_snapshot(key, &summary, now)
            .map_err(|_| error(503, "bookmark_save_failed"))?;
        let message = format!(
            "Restore this handoff as context only. Do not take actions or use tools. Acknowledge and wait for the next instruction.\n\n{}",
            verified.prompt_context()
        );
        // Only the exact generated header is exempt. Check the saved excerpt,
        // metadata and the rest of the outgoing packet as on native restores.
        let saved = verified.bookmark.summary.as_str();
        let marked = handoff_has_ml(saved, true) || packet_has_ml(&message, Some(saved));
        result.bookmark_sha256 = Some(verified.bookmark.content_sha256);
        (message, marked)
    } else {
        (
            String::from(
                "Start with an empty context. Do not resume earlier tasks or use tools. Acknowledge and wait for the next instruction.",
            ),
            false,
        )
    };
    if !isolated(marked) {
        return Err(error(409, "claude_ml_context_excluded"));
    }
    let recheck = |persist: bool| {
        allowed()
            && isolated(marked)
            && source(dir, id, restore).is_ok_and(|current| current == latest)
            && (!persist
                || !marked
                || store().is_ok_and(|s| s.reconcile_takeover(id, None, true).is_ok()))
    };
    let request_id = generate_id("context").map_err(|_| error(503, "sessions_unavailable"))?;
    let submission = send(
        json!({
            "threadId": id, "message": message, "mode": "auto",
            "freshContext": true, "clientRequestId": request_id,
        }),
        &recheck,
    );
    cache::forget(dir);
    let uncertain = || error(502, "t3_context_unconfirmed");
    let data = submission.map_err(|failure| match failure {
        DeliveryError::NotSendable => error(409, "t3_thread_not_sendable"),
        DeliveryError::Runtime | DeliveryError::Interaction => error(403, "t3_runtime_restricted"),
        DeliveryError::Stopped => error(503, crate::estop::BLOCKED),
        DeliveryError::Unconfirmed => uncertain(),
        DeliveryError::Unavailable | DeliveryError::RuntimeChanged => {
            error(503, "t3_send_unavailable")
        }
    })?;
    let receipt = mcp::checked_receipt(&data, id, |d| matches!(d, "started" | "queued"))
        .ok_or_else(uncertain)?;
    if data.get("accepted").is_some_and(|v| v != true)
        || data.get("ok").is_some_and(|v| v != true)
        || !data["error"].is_null()
        || data.get("freshContext").is_some_and(|v| v != true)
    {
        return Err(uncertain());
    }
    if receipt["delivery"] == "queued" || receipt["status"] == "queued" {
        return Err(error(409, "t3_context_queued"));
    }
    if !matches!(
        receipt["status"].as_str(),
        Some("preparing" | "starting" | "running" | "completed")
    ) {
        return Err(uncertain());
    }
    store()
        .map_err(|_| uncertain())?
        .confirm_t3_clear(key, result.bookmark_sha256.as_deref(), now)
        .map_err(|_| uncertain())?;
    result.run_id = receipt["run_id"].as_str().map(str::to_owned);
    Ok(())
}
