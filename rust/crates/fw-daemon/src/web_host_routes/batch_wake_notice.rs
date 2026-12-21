/// Bounded notice budget for combined delegate-batch completion wakes so `timed_out`,
/// `pending_run_ids`, and per-child states are never truncated away by verbose child summaries.
pub(super) const MAX_BATCH_WAKE_NOTICE_BYTES: usize = 1024;
/// Bounded notice budget for `account_watch_item` wakes so account, source kind, URL, ID,
/// and title all remain intact without chopping off the link at the end of a JSON object.
pub(super) const MAX_ACCOUNT_WATCH_WAKE_NOTICE_BYTES: usize = 640;

pub(super) fn format_account_watch_wake_notice(payload: &serde_json::Value) -> Option<String> {
    let account = payload.get("account")?.as_str().filter(|s| !s.is_empty())?;
    let source_kind = payload.get("source_kind")?.as_str()?;
    let id = payload.get("id")?.as_str().filter(|s| !s.is_empty())?;
    let title = payload.get("title")?.as_str()?;
    let url = payload.get("url").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let mut out = format!("account=@{account} source={source_kind}");
    if let Some(link) = url {
        out.push_str(" url=");
        out.push_str(link);
    }
    if url != Some(id) {
        out.push_str(" id=");
        out.push_str(id);
    }
    if !title.is_empty() {
        out.push_str(" title=");
        out.push_str(title);
    }
    Some(out)
}

pub(super) fn format_delegate_batch_wake_notice(payload: &serde_json::Value) -> Option<String> {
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
