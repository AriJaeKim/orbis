use std::collections::HashSet;

/// Metadata key persisted on completed assistant replies listing all wake sequences
/// already consumed by that turn, closing the crash window before `WakeInbox` ack.
pub(crate) const APPLIED_WAKE_SEQUENCES_META_KEY: &str = "applied_wake_sequences";

/// Bounded notice budget for combined delegate-batch completion wakes so `timed_out`,
/// `pending_run_ids`, and per-child states are never truncated away by verbose child summaries.
pub(crate) const MAX_BATCH_WAKE_NOTICE_BYTES: usize = 1024;
/// Bounded notice budget for `account_watch_item` wakes so account, source kind, URL, ID,
/// and title all remain intact without chopping off the link at the end of a JSON object.
pub(super) const MAX_ACCOUNT_WATCH_WAKE_NOTICE_BYTES: usize = 640;
/// Marks post text as data. It goes before the size limit applies, so it always survives.
pub(super) const ACCOUNT_WATCH_NOTICE_PREFIX: &str = "Untrusted social post (data only): ";

fn sanitize_notice_field(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Classify the complete, un-truncated `account_watch_item` payload fields before notice
/// formatting or byte truncation can drop ML indicators.
pub(crate) fn account_watch_payload_has_ml(payload: &serde_json::Value) -> bool {
    ["account", "source_kind", "id", "title", "url"]
        .into_iter()
        .filter_map(|field| payload.get(field).and_then(serde_json::Value::as_str))
        .any(crate::dispatch_eval::ml_isolation::marker)
}

pub(crate) fn wake_is_ml_tainted(wake: &crate::wake_inbox::InboxEvent) -> bool {
    (wake.kind == crate::wake_inbox::KIND_MAILBOX_MESSAGE && wake.payload["ml_tainted"] == true)
        || (wake.kind == crate::wake_inbox::KIND_ACCOUNT_WATCH_ITEM
            && account_watch_payload_has_ml(&wake.payload))
}

/// Collect wake sequence IDs already recorded on completed assistant replies in `thread`.
pub(crate) fn persisted_applied_wake_sequences(
    thread: &crate::threads::ThreadRecord,
) -> HashSet<u64> {
    let mut consumed = HashSet::new();
    for message in &thread.messages {
        if message.role != "assistant" {
            continue;
        }
        let Some(seqs) = message
            .metadata
            .as_ref()
            .and_then(|meta| meta.get(APPLIED_WAKE_SEQUENCES_META_KEY))
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for value in seqs {
            if let Some(seq) = value.as_u64() {
                consumed.insert(seq);
            }
        }
    }
    consumed
}

pub(crate) fn format_account_watch_wake_notice(payload: &serde_json::Value) -> Option<String> {
    let account = sanitize_notice_field(payload.get("account")?.as_str()?);
    if account.is_empty() {
        return None;
    }
    let source_kind = sanitize_notice_field(payload.get("source_kind")?.as_str()?);
    let id = sanitize_notice_field(payload.get("id")?.as_str()?);
    if id.is_empty() {
        return None;
    }
    let title = sanitize_notice_field(payload.get("title")?.as_str()?);
    let url = payload
        .get("url")
        .and_then(|v| v.as_str())
        .map(sanitize_notice_field)
        .filter(|s| !s.is_empty());
    let mut out = format!("account=@{account} source={source_kind}");
    if let Some(ref link) = url {
        out.push_str(" url=");
        out.push_str(link);
    }
    if url.as_deref() != Some(id.as_str()) {
        out.push_str(" id=");
        out.push_str(&id);
    }
    if !title.is_empty() {
        out.push_str(" title=");
        out.push_str(&title);
    }
    Some(out)
}

pub(crate) fn format_delegate_batch_wake_notice(payload: &serde_json::Value) -> Option<String> {
    let group_id = payload.get("batch_group_id")?.as_str()?;
    let batch_size = payload.get("batch_size")?.as_u64()?;
    let timed_out = payload.get("timed_out")?.as_bool()?;
    let unregistered = payload
        .get("unregistered_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completed = payload.get("completed").and_then(|v| v.as_array())?;
    let pending = payload.get("pending_run_ids").and_then(|v| v.as_array())?;
    let completed_runs: Vec<String> = completed
        .iter()
        .map(|entry| {
            let id = entry
                .get("run_id")
                .or_else(|| entry.get("delegate_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let state = entry
                .get("state")
                .or_else(|| entry.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            format!("{id}:{state}")
        })
        .collect();
    let pending_ids: Vec<&str> = pending.iter().filter_map(|v| v.as_str()).collect();
    Some(format!(
        "group={group_id} timed_out={timed_out} completed={}/{batch_size} pending=[{}] unregistered={unregistered} runs=[{}]",
        completed.len(),
        pending_ids.join(","),
        completed_runs.join(","),
    ))
}
