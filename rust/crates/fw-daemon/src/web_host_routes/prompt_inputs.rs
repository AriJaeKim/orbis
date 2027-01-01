//! Prompt validation, request preparation, and thread history.

use super::*;

pub(super) fn valid_prompt_meta_field(raw: &str, max_len: usize) -> bool {
    !raw.is_empty() && raw.len() <= max_len && !raw.bytes().any(|b| b.is_ascii_control())
}

pub(super) fn parse_delegate_mode(
    raw: Option<&str>,
) -> Result<Option<&'static str>, (u16, &'static str)> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "off" => Ok(Some("off")),
        "smart" => Ok(Some("smart")),
        "full" => Ok(Some("full")),
        _ => Err((400, "invalid_delegate_mode")),
    }
}

/// Fewest agents a prompt may ask Orbis to fan out to.
pub(crate) const MIN_ORBIS_MAX_AGENTS: u16 = 1;
/// Most agents a prompt may ask for. "unlimited" means this cap, never more.
pub(crate) const MAX_ORBIS_MAX_AGENTS: u16 = 256;
/// Fan-out used when a prompt names no limit or asks for "auto".
pub(crate) const DEFAULT_ORBIS_MAX_AGENTS: u16 = 8;

/// The bounded fan-out for a validated `max_agents` value.
pub(crate) fn resolve_orbis_max_agents(max_agents: Option<&str>) -> u16 {
    let value = max_agents.map(str::trim).unwrap_or_default();
    if value.eq_ignore_ascii_case("unlimited") {
        return MAX_ORBIS_MAX_AGENTS;
    }
    value
        .parse::<u16>()
        .ok()
        .filter(|n| (MIN_ORBIS_MAX_AGENTS..=MAX_ORBIS_MAX_AGENTS).contains(n))
        .unwrap_or(DEFAULT_ORBIS_MAX_AGENTS)
}

pub(super) fn parse_max_agents(raw: Option<&str>) -> Result<Option<String>, (u16, &'static str)> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "auto" | "unlimited") {
        return Ok(Some(lower));
    }
    if let Ok(n) = trimmed.parse::<u16>()
        && (MIN_ORBIS_MAX_AGENTS..=MAX_ORBIS_MAX_AGENTS).contains(&n)
    {
        return Ok(Some(n.to_string()));
    }
    Err((400, "invalid_max_agents"))
}

pub(crate) fn prepend_orbis_delegation_context(
    prompt: &mut String,
    delegate_mode: Option<&str>,
    max_agents: Option<&str>,
) {
    let mode = match delegate_mode
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("smart") => "smart",
        Some("full") => "full",
        _ => return,
    };
    let agents = resolve_orbis_max_agents(max_agents);
    let depth = fw_contract::delegation_contract::MAX_DELEGATION_DEPTH;
    let prefix = format!(
        "[Orbis Auto-Delegate: mode={mode}, max_agents={agents}. Parallel independent subtasks \
         can be delegated via fw-mcp `delegate_task` or `POST /v1/delegates`. Max delegation \
         depth={depth}: workers return blockers to you instead of delegating.]\n\n"
    );
    prompt.insert_str(0, &prefix);
}

pub(super) fn valid_prompt_mode(raw: &str) -> bool {
    (1..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn validate_and_extract_prompt_history(
    raw_history: Option<Vec<Value>>,
) -> Result<Vec<ChatMessage>, (u16, &'static str)> {
    let Some(items) = raw_history else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_PROMPT_HISTORY_ITEMS {
        return Err((400, "too_many_history_items"));
    }
    let mut total_bytes = 0usize;
    let mut messages = Vec::new();
    for item in items {
        let Value::Object(map) = item else {
            return Err((400, "invalid_history"));
        };
        let serialized_len = serde_json::to_vec(&map).map(|v| v.len()).unwrap_or(0);
        total_bytes = total_bytes.saturating_add(serialized_len);
        if total_bytes > MAX_PROMPT_BODY_BYTES {
            return Err((413, "payload_too_large"));
        }
        let Some(role_str) = map.get("role").and_then(Value::as_str) else {
            continue;
        };
        let Some(content) = map.get("content").and_then(Value::as_str) else {
            continue;
        };
        if content.trim().is_empty() || content.bytes().any(|b| b == 0) {
            continue;
        }
        let role = match role_str.trim().to_ascii_lowercase().as_str() {
            "user" => ChatRole::User,
            "assistant" => ChatRole::Assistant,
            "system" if crate::frozen_context::reserved(content) => {
                return Err((400, "invalid_history"));
            }
            "system" => ChatRole::System,
            _ => continue,
        };
        messages.push(ChatMessage {
            pinned: false,
            verified_handoff: false,
            generated_snapshot: false,
            role,
            content: content.to_owned(),
        });
    }
    Ok(messages)
}

/// Handle `POST /v1/prompt`.
#[cfg(test)]
pub(crate) fn respond_api_prompt(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Response {
    respond_api_prompt_with_stores(query, body, snap, config, None, None, now)
}

#[derive(Default)]
pub(crate) struct StagedUploads {
    pub(super) paths: Vec<PathBuf>,
    owned: usize,
}

impl StagedUploads {
    pub(crate) fn commit(&mut self) {
        self.owned = 0;
    }
}

impl Drop for StagedUploads {
    fn drop(&mut self) {
        cleanup_saved_uploads(&self.paths[..self.owned]);
    }
}

pub(crate) fn stage_prompt_attachments(
    attachments: Vec<Value>,
    uploads_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Result<(Vec<Value>, StagedUploads), Response> {
    if attachments.len() > MAX_PROMPT_ATTACHMENTS {
        return Err(error(400, "too_many_attachments"));
    }
    if attachments.iter().any(Value::is_null) {
        return Err(error(400, "invalid_attachment"));
    }
    let mut processed_attachments = Vec::with_capacity(attachments.len());
    let mut uploads = StagedUploads::default();
    let mut extra_attachment_paths: Vec<PathBuf> = Vec::new();
    let mut batch = None;
    for att in attachments {
        match att {
            Value::Object(mut map)
                if map.get("data_url").is_some_and(|v| v.as_str() != Some("")) =>
            {
                let Some(data_url) = map
                    .get("data_url")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    return Err(error(400, "invalid_attachment"));
                };
                let Some(dir) = uploads_dir else {
                    let resp = match decode_attachment_data_url(&data_url) {
                        Ok(_) => error(503, "uploads_unavailable"),
                        Err(ImageAttachmentError::TooLarge) => error(413, "payload_too_large"),
                        Err(_) => error(400, "invalid_attachment"),
                    };
                    return Err(resp);
                };
                let saved = decode_attachment_data_url(&data_url).and_then(|(ext, bytes)| {
                    let writer = match &mut batch {
                        Some(writer) => writer,
                        None => batch.insert(UploadBatch::begin(dir)?),
                    };
                    writer.save_decoded_attachment(ext, &bytes, now)
                });
                match saved {
                    Ok(saved_path) => {
                        let path_str = saved_path.display().to_string();
                        map.remove("data_url");
                        map.insert("saved_path".to_owned(), Value::String(path_str));
                        uploads.paths.push(saved_path);
                        uploads.owned += 1;
                        processed_attachments.push(Value::Object(map));
                    }
                    Err(err) => {
                        return Err(match err {
                            ImageAttachmentError::TooLarge => error(413, "payload_too_large"),
                            ImageAttachmentError::UnsafePath(_) => error(403, "uploads_forbidden"),
                            ImageAttachmentError::Io(_) => error(500, "upload_write_failed"),
                            ImageAttachmentError::InvalidDataUrl(_)
                            | ImageAttachmentError::UnsupportedMime(_)
                            | ImageAttachmentError::InvalidBase64(_)
                            | ImageAttachmentError::Empty => error(400, "invalid_attachment"),
                        });
                    }
                }
            }
            Value::Object(mut map) if map.contains_key("upload_id") => {
                let resolved = match (uploads_dir, map.get("upload_id").and_then(Value::as_str)) {
                    (Some(dir), Some(id)) => crate::attachments_routes::resolve_upload_id(dir, id),
                    (None, Some(_)) => Err(error(503, "uploads_unavailable")),
                    _ => Err(error(400, "invalid_attachment")),
                };
                match resolved {
                    Ok(saved_path) => {
                        map.remove("upload_id");
                        map.insert(
                            "saved_path".to_owned(),
                            Value::String(saved_path.display().to_string()),
                        );
                        // Pre-uploaded files stay on disk (not cleaned up on a later failure).
                        extra_attachment_paths.push(saved_path);
                        processed_attachments.push(Value::Object(map));
                    }
                    Err(resp) => {
                        return Err(resp);
                    }
                }
            }
            Value::Object(mut map) => {
                // Only the daemon may turn a client attachment into a filesystem reference.
                map.remove("saved_path");
                processed_attachments.push(Value::Object(map));
            }
            other => processed_attachments.push(other),
        }
    }
    uploads.paths.extend(extra_attachment_paths);

    Ok((processed_attachments, uploads))
}

/// Handle `POST /v1/prompt` with optional [`AutoPolicyStore`] and [`ProviderEvalStore`]
/// backing risk-aware, category-tiered, capability-filtered `"auto"` routing.
pub fn respond_api_prompt_with_stores(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    respond_api_prompt_with_all_stores(
        query,
        body,
        snap,
        config,
        auto_policy,
        provider_eval,
        None,
        None,
        now,
    )
}

#[cfg(test)]
pub(super) fn recent_thread_history(thread: &ThreadRecord) -> Vec<Value> {
    recent_thread_context(thread).0
}

const MAX_HISTORY_BYTES: usize = 12 * 1024;

/// Admission needs the complete recent window for confirmation. Only narrow it
/// for dispatch, replaying the same serialized costs from the last clear.
pub(super) fn apply_thread_epoch(thread: &ThreadRecord, history: &mut Vec<ChatMessage>) {
    let sizes = thread.post_clear_messages().0.iter()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant" | "system"))
        .map(|m| json!({"role":m.role,"content":m.content}).to_string().len() + 1);
    // Preserve the existing bounded preview of an oversized last message.
    let keep = routine::epoch_len(sizes, MAX_HISTORY_BYTES, MAX_PROMPT_HISTORY_ITEMS).max(1);
    history.drain(..history.len().saturating_sub(keep));
}

/// Preserve provenance separately from JSON. Never accept a snapshot flag from the wire.
/// The worker confirmation guard still needs the complete recent history.
pub(super) fn recent_thread_context(thread: &ThreadRecord) -> (Vec<Value>, bool) {
    const ITEM_ENVELOPE_RESERVE: usize = 128;
    let mut history = Vec::new();
    let mut bytes = 0;
    let (messages, active) = thread.post_clear_messages();
    let mut generated = false;
    for (index, message) in messages.iter().enumerate().rev() {
        if !matches!(message.role.as_str(), "user" | "assistant" | "system") {
            continue;
        }
        let item = json!({"role":message.role,"content":message.content});
        let item_len = item.to_string().len() + 1;
        if history.len() == MAX_PROMPT_HISTORY_ITEMS {
            break;
        }
        if bytes + item_len > MAX_HISTORY_BYTES {
            if history.is_empty() {
                let bounded = truncate_utf8_bytes(
                    &message.content,
                    MAX_HISTORY_BYTES.saturating_sub(ITEM_ENVELOPE_RESERVE),
                );
                history.push(json!({"role":message.role,"content":bounded}));
            }
            break;
        }
        generated = active && index == 0 && message.is_handoff_snapshot();
        bytes += item_len;
        history.push(item);
    }
    history.reverse();
    (history, generated)
}

pub(super) fn append_thread_prompt_message(
    threads: &ThreadStore,
    id: &str,
    role: &str,
    content: &str,
    now: DateTime<Utc>,
) -> Result<ThreadMessage, StoreError> {
    append_prompt_with_metadata(threads, id, role, content, None, now)
}

pub(super) fn append_prompt_with_metadata(
    threads: &ThreadStore,
    id: &str,
    role: &str,
    content: &str,
    metadata: Option<Value>,
    now: DateTime<Utc>,
) -> Result<ThreadMessage, StoreError> {
    let (message, _) =
        threads.append_message_with_metadata(id, prompt_message(role, content), metadata, now)?;
    Ok(message)
}

pub(super) fn prompt_message(role: &str, content: &str) -> NewMessage {
    let clean = fw_core::secrets::redact_rule(content);
    let truncated = clean.len() > MAX_MESSAGE_CONTENT_BYTES;
    let bounded = if matches!(role, "assistant" | "user") {
        generated_media::bounded_content(clean)
    } else {
        truncate_utf8_bytes(&clean, MAX_MESSAGE_CONTENT_BYTES).to_owned()
    };
    NewMessage {
        id: None,
        role: role.to_owned(),
        partial: truncated || bounded.len() != content.len(),
        content: bounded,
        finish_reason: None,
    }
}

/// Handle `POST /v1/prompt` with optional [`AutoPolicyStore`], [`ProviderEvalStore`],
/// [`crate::ad_hoc::AdHocStore`], and [`crate::feature_requests::FeatureRequestStore`]
/// backing decoupled Ad-Hoc detached background threads and Backlog saves.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate optional store"
)]
pub fn respond_api_prompt_with_all_stores(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    ad_hoc_store: Option<&crate::ad_hoc::AdHocStore>,
    feature_requests: Option<&crate::feature_requests::FeatureRequestStore>,
    now: DateTime<Utc>,
) -> Response {
    respond_with_delegation(query, body, snap, config, auto_policy, provider_eval,
        ad_hoc_store, feature_requests, now, None)
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate optional store or request field"
)]
pub(crate) fn respond_with_delegation(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    ad_hoc_store: Option<&crate::ad_hoc::AdHocStore>,
    feature_requests: Option<&crate::feature_requests::FeatureRequestStore>,
    now: DateTime<Utc>,
    delegation: Option<crate::http::PromptDelegation<'_>>,
) -> Response {
    let mut turn = PromptTurn { delegation, ..Default::default() };
    let response = respond_api_prompt_inner(
        query,
        body,
        snap,
        config,
        auto_policy,
        provider_eval,
        ad_hoc_store,
        feature_requests,
        now,
        None,
        None,
        &mut turn,
    );
    let response = prompt_new_thread::with_thread_id(response, turn.new_thread.as_deref());
    turn.finish(&response);
    response
}

/// Run a prompt turn transferring a caller-held per-thread prompt lock.
/// Used by background wake drains so pending-wake verification and turn
/// execution remain atomic under the thread's `.prompt.lock`.
#[expect(
    clippy::too_many_arguments,
    reason = "the watch drain passes its thread lock beside each optional store"
)]
pub(crate) fn respond_api_prompt_with_lock(
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
    prompt_lock: crate::storage::FileLock,
    batch: &[crate::wake_inbox::InboxEvent],
    delegation: Option<crate::http::PromptDelegation<'_>>,
) -> Response {
    if let Some(response) = prompt_dispatch::watch::resume(config, batch, auto_policy, now) {
        return response;
    }
    let mut turn = PromptTurn { account_watch: Some(batch), delegation, ..Default::default() };
    let response = respond_api_prompt_inner(
        None,
        body,
        snap,
        config,
        auto_policy,
        provider_eval,
        None,
        None,
        now,
        None,
        Some(prompt_lock),
        &mut turn,
    );
    turn.finish(&response);
    response
}

#[test]
fn sliding_thread_windows_keep_the_dispatch_prefix() {
    let mut thread: ThreadRecord = serde_json::from_value(json!({
        "id":"chat", "title":"test", "provider":"local", "model":"test",
        "created_at":"", "updated_at":"", "messages":[]
    })).unwrap();
    let mut previous = Vec::new();
    for i in 0..102 {
        thread.messages.push(serde_json::from_value(json!({
            "id":i.to_string(), "role":"user", "content":format!("{i:03}"), "created_at":""
        })).unwrap());
        if i < 100 {
            continue;
        }
        let recent = recent_thread_history(&thread);
        assert_eq!(recent[0]["content"], format!("{:03}", i - 99));
        let mut history = validate_and_extract_prompt_history(Some(recent)).unwrap();
        apply_thread_epoch(&thread, &mut history);
        assert_eq!(history[0].content, "026");
        assert_eq!(history.last().unwrap().content, format!("{i:03}"));
        assert!(history.starts_with(&previous));
        previous = history;
    }
}
