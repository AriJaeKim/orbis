//! Prompt trace, steer and thread output route handlers.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptTraceQuery<'a> {
    pub(crate) id: &'a str,
    pub(crate) after: Option<usize>,
    pub(crate) stream: bool,
}

pub(crate) fn parse_prompt_trace_query(
    query: Option<&str>,
) -> Result<PromptTraceQuery<'_>, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_prompt_id");
    }
    let mut id: Option<&str> = None;
    let mut after: Option<usize> = None;
    let mut stream: Option<bool> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match key {
            "id" | "prompt_id" => {
                if id.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "after" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_after")?;
                if after.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "stream" => {
                let flag = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_stream"),
                };
                if stream.replace(flag).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "format" => {
                let flag = match value {
                    "sse" => true,
                    "json" => false,
                    _ => return Err("invalid_format"),
                };
                if stream.replace(flag).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    let Some(prompt_id) = id else {
        return Err("missing_prompt_id");
    };
    if !is_valid_thread_output_id(prompt_id) {
        return Err("invalid_prompt_id");
    }
    Ok(PromptTraceQuery {
        id: prompt_id,
        after,
        stream: stream.unwrap_or(false),
    })
}

/// Handle `GET` or `HEAD` `/v1/prompt/trace?id=<prompt_id>` (polling snapshot).
pub fn respond_prompt_trace(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    let parsed = match parse_prompt_trace_query(query) {
        Ok(q) => q,
        Err(code) => return error(400, code),
    };
    let snap = match config {
        Some(cfg) => cfg.prompt_trace_store.snapshot(parsed.id, parsed.after),
        None => PromptTraceSnapshot {
            prompt_id: parsed.id.to_owned(),
            found: false,
            done: false,
            events: Vec::new(),
            next_index: 0,
            rag: None,
            rag_trace: None,
            attempts: Vec::new(),
            accounting: None,
        },
    };
    let mut payload = json!({
        "ok": true,
        "schema_version": SCHEMA_VERSION,
        "prompt_id": snap.prompt_id,
        "found": snap.found,
        "done": snap.done,
        "events": snap.events,
        "next_index": snap.next_index,
    });
    if let Some(mut turn) = config.and_then(|cfg| cfg.journal.as_ref()).and_then(|j| j.lookup(parsed.id)) {
        // The journal gets the marks when the turn ends. Until then they are live here.
        if durable_turn::open_status(&turn["status"])
            && let Some(marks) = config.and_then(|cfg| cfg.prompt_trace_store.marks(parsed.id))
        {
            marks.write(&mut turn);
        }
        payload["found"] = json!(true);
        payload["done"] = json!(!durable_turn::open_status(&turn["status"]));
        payload["status"] = turn["status"].clone();
        payload["turn"] = turn;
    }
    if !snap.attempts.is_empty()
        && let Some(obj) = payload.as_object_mut()
        && let Ok(attempts_val) = serde_json::to_value(&snap.attempts)
    {
        obj.insert("attempts".to_owned(), attempts_val);
    }
    if let Some(ref rag) = snap.rag
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("rag_engine".to_owned(), json!(rag.rag_engine));
        obj.insert("rag_hits".to_owned(), json!(rag.rag_hits));
        obj.insert("rag_latency_ms".to_owned(), json!(rag.rag_latency_ms));
        obj.insert("rag_reason".to_owned(), json!(rag.rag_reason));
        obj.insert("rag_status".to_owned(), json!(rag.rag_status));
        if let Ok(rag_val) = serde_json::to_value(rag) {
            obj.insert("rag".to_owned(), rag_val);
        }
    }
    if let Some(ref rag_trace) = snap.rag_trace
        && let Some(obj) = payload.as_object_mut()
    {
        if let Ok(rag_trace_val) = serde_json::to_value(rag_trace) {
            obj.insert("rag_trace".to_owned(), rag_trace_val);
        }
        if let Some(ref preview) = rag_trace.retrieved_context {
            obj.insert(
                "rag_context_preview".to_owned(),
                Value::String(preview.clone()),
            );
        }
    }
    if let Some(accounting) = snap.accounting {
        payload["cache_divergence"] = json!(accounting.cache_divergence);
        payload["usage_anchor"] = json!(accounting.usage_anchor);
    }
    json_response(200, &payload)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PromptSteerRequest {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) prompt_id: Option<String>,
    #[serde(default)]
    pub(super) thread_id: Option<String>,
    #[serde(default)]
    pub(super) message: Option<String>,
    #[serde(default)]
    pub(super) prompt: Option<String>,
    #[serde(default)]
    pub(super) text: Option<String>,
    #[serde(default, deserialize_with = "crate::http::client_request_id")]
    pub(super) client_request_id: Option<String>,
    #[serde(rename = "requestId")]
    pub(super) request_id: Option<String>,
    #[serde(default, rename = "expectedRequestId", deserialize_with = "crate::http::client_request_id")]
    pub(super) expected_request_id: Option<String>,
    pub(super) ack_ids: Option<Vec<String>>,
    #[serde(default, rename = "whenIdle")]
    pub(super) when_idle: IdleDispatchMode,
}

pub(super) fn pick_single_non_empty_field<'a>(
    candidates: [Option<&'a str>; 3],
    missing_code: &'static str,
    conflict_code: &'static str,
) -> Result<&'a str, (u16, &'static str)> {
    let mut chosen: Option<&str> = None;
    for raw in candidates.into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(prev) = chosen {
            if prev != trimmed {
                return Err((400, conflict_code));
            }
        } else {
            chosen = Some(trimmed);
        }
    }
    chosen.ok_or((400, missing_code))
}

pub(super) fn parse_prompt_steer_query(query: Option<&str>) -> Result<(&str, bool), &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_id");
    }
    let mut id: Option<&str> = None;
    let mut drain: Option<bool> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match key {
            "id" | "prompt_id" | "thread_id" => {
                if id.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "drain" => {
                let flag = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_drain"),
                };
                if drain.replace(flag).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    let Some(target_id) = id else {
        return Err("missing_id");
    };
    if !is_valid_thread_output_id(target_id) {
        return Err("invalid_id");
    }
    Ok((target_id, drain.unwrap_or(false)))
}

/// Handle `GET` / `HEAD` / `POST` `/v1/prompt/steer`.
/// A draining GET claims the batch. Repeat to recover a lost response. After durable
/// persistence, POST the same target and ack_ids to release only those claimed items.
/// POST accepts `requestId` for retry deduplication and `whenIdle: "reject"` for thread targets.
pub fn respond_prompt_steer(
    method: &str,
    query: Option<&str>,
    body: &[u8],
    config: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> Response {
    let Some(cfg) = config else {
        return error(503, "steer_queue_unavailable");
    };
    match method {
        "GET" | "HEAD" => {
            let (target_id, drain) = match parse_prompt_steer_query(query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            let drain = drain && method == "GET";
            let result = if drain {
                cfg.prompt_steer_queue.try_claim(target_id)
            } else {
                cfg.prompt_steer_queue.try_list(target_id)
            };
            let steers = match result {
                Ok(items) => items,
                Err((status, code)) => return error(status, code),
            };
            json_response(
                200,
                &json!({
                    "ok": true,
                    "schema_version": SCHEMA_VERSION,
                    "id": target_id,
                    "drained": drain,
                    "ack_required": drain && !steers.is_empty(),
                    "queued_count": steers.len(),
                    "steers": steers,
                }),
            )
        }
        "POST" => {
            if query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if body.is_empty() {
                return error(400, "empty_body");
            }
            if body.len() > MAX_PROMPT_STEER_BODY_BYTES {
                return error(413, "payload_too_large");
            }
            let limits = Limits {
                max_bytes: MAX_PROMPT_STEER_BODY_BYTES,
                ..Limits::default()
            };
            let parsed_value = match parse_strict(body, limits) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_json"),
            };
            let hash = parsed_value.get("client_request_id").or_else(|| parsed_value.get("requestId"))
                .map(|_| durable_turn::payload_sha256(&parsed_value));
            let req: PromptSteerRequest = match serde_json::from_value(parsed_value) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_request"),
            };
            let target_id = match pick_single_non_empty_field(
                [
                    req.id.as_deref(),
                    req.prompt_id.as_deref(),
                    req.thread_id.as_deref(),
                ],
                "missing_id",
                "conflicting_id",
            ) {
                Ok(id) => id,
                Err((status, code)) => return error(status, code),
            };
            if req.client_request_id.is_some() && (req.request_id.is_some() || req.ack_ids.is_some()) {
                return error(400, "invalid_request");
            }
            let request_id = req.client_request_id.as_deref().or(req.request_id.as_deref());
            if let Some(ids) = req.ack_ids {
                if !is_valid_thread_output_id(target_id)
                    || ids.is_empty()
                    || ids.len() > MAX_QUEUED_STEERS
                    || ids
                        .iter()
                        .any(|id| !id.starts_with("steer_") || validate_id(id).is_err())
                    || req.message.is_some()
                    || req.prompt.is_some()
                    || req.text.is_some()
                    || req.request_id.is_some()
                    || req.expected_request_id.is_some()
                    || req.when_idle != IdleDispatchMode::Queue
                {
                    return error(400, "invalid_steer_ack");
                }
                let acknowledged = match cfg.prompt_steer_queue.try_acknowledge(target_id, &ids) {
                    Ok(count) => count,
                    Err((status, code)) => return error(status, code),
                };
                return json_response(
                    200,
                    &json!({
                        "ok": true, "schema_version": SCHEMA_VERSION,
                        "id": target_id, "acknowledged": acknowledged,
                    }),
                );
            }
            let raw_message = match pick_single_non_empty_field(
                [
                    req.message.as_deref(),
                    req.prompt.as_deref(),
                    req.text.as_deref(),
                ],
                "empty_steer",
                "conflicting_steer",
            ) {
                Ok(msg) => msg,
                Err((status, code)) => return error(status, code),
            };
            let reject_when_idle = req.when_idle == IdleDispatchMode::RejectWhenIdle;
            if req.expected_request_id.is_some() && (!reject_when_idle || request_id.is_none()) {
                return error(400, "invalid_request");
            }
            if reject_when_idle
                && req
                    .thread_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
            {
                return error(400, "thread_id_required_for_when_idle");
            }
            // A finished prompt never reads its queue again. Refuse rather than strand
            // the steer, and point the caller at the thread whose next turn would.
            if req.thread_id.is_none()
                && let Some(row) = cfg.journal.as_ref().and_then(|j| j.lookup(target_id))
                && !durable_turn::open_status(&row["status"])
            {
                return json_response(
                    409,
                    &json!({
                        "schema_version": SCHEMA_VERSION, "ok": false,
                        "error": {"code": "run_finished"},
                        "id": target_id, "status": row["status"], "thread_id": row["thread_id"],
                    }),
                );
            }
            let claim = if let Some((key, hash)) = request_id.zip(hash) {
                if validate_id(key).is_err() {
                    return error(400, "invalid_request_id");
                }
                let Ok(dir) = cfg.prompt_state_dir() else {
                    return error(503, "idempotency_receipts_unavailable");
                };
                let scope = format!("prompt/steer/{target_id}");
                match dir.or_else(|| cfg.core_dir.clone()) {
                    Some(dir) => match crate::idempotency_receipts::Claim::begin(&dir, &scope, key, &hash) {
                        Ok(claim) => Some(claim),
                        Err(mut response) => {
                            // Mobile expects a projected steer object and its original requestId.
                            if response.status == 200
                                && let Ok(mut data) = serde_json::from_slice::<Value>(&response.body)
                            {
                                data["steer"] = json!({"id":data["steer_id"], "requestId":key,
                                    "target_id":target_id, "status":"waiting"});
                                response.body = data.to_string().into_bytes();
                            }
                            return response;
                        }
                    },
                    None if req.client_request_id.is_none() => None, // Legacy in-memory queue.
                    None => return error(503, "idempotency_receipts_unavailable"),
                }
            } else {
                None
            };
            let enqueue = |target_active| {
                cfg.prompt_steer_queue.enqueue_submission(
                    target_id,
                    raw_message,
                    now,
                    request_id,
                    req.when_idle,
                    target_active,
                )
            };
            let submit = if reject_when_idle {
                // Keep the running-state check and queue insertion atomic with respect
                // to thread start, interrupt and finish.
                let active = cfg
                    .active_thread_prompts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let running = active.get(target_id)
                    .filter(|state| state.signal.load(Ordering::Acquire) == PROMPT_RUNNING);
                let mismatch = running.is_some_and(|state| req.expected_request_id.as_deref()
                    .is_some_and(|expected| state.client_request_id.as_deref() != Some(expected)));
                // Keep deduplication ahead of rejection. Otherwise a repeated
                // request after a turn changed could start a second prompt.
                match enqueue(running.is_some() && !mismatch) {
                    Err((409, "thread_idle")) if mismatch => Err((409, "steer_turn_mismatch")),
                    other => other,
                }
            } else {
                enqueue(false)
            };
            let (item, queued_count) = match submit {
                Ok(res) => res,
                Err((status, code)) => {
                    if let Some(claim) = claim && let Err(response) = claim.release() {
                        return response;
                    }
                    return error(status, code);
                }
            };
            // `after: usize::MAX` checks the trace's state without cloning its events.
            let trace = cfg.prompt_trace_store.snapshot(target_id, Some(usize::MAX));
            let target_active = reject_when_idle
                || cfg.is_thread_prompt_active(target_id)
                || (trace.found && !trace.done);
            if trace.found {
                cfg.prompt_trace_store.push_event(
                    target_id,
                    PromptTraceEvent::new(
                        "status",
                        "Steer · waiting to be read",
                        &item.message,
                        "running",
                        0,
                    ),
                );
            }
            let response = prompt_delivery::steer_receipt(cfg, target_id, &item, queued_count, target_active);
            if let Some(claim) = claim && let Err(failure) = claim.finish_prompt(&response, None) {
                return failure;
            }
            response
        }
        _ => error(405, "method_not_allowed"),
    }
}

pub(super) fn parse_thread_output_query(query: Option<&str>) -> Result<String, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_thread_id");
    }
    let mut thread_id = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if key != "id" {
            return Err("unknown_query_parameter");
        }
        if thread_id.replace(value).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    let Some(id) = thread_id else {
        return Err("missing_thread_id");
    };
    let id = crate::http::decode_query_component(id)?;
    if !is_valid_thread_output_id(&id) {
        return Err("invalid_thread_id");
    }
    Ok(id)
}

pub(super) fn redact_and_bound_messages(
    messages: Vec<ThreadOutputMessage>,
) -> Vec<ThreadOutputMessage> {
    let mut kept = Vec::new();
    let mut used_bytes = 0usize;
    for msg in messages.into_iter().rev() {
        if kept.len() >= MAX_THREAD_OUTPUT_MESSAGES {
            break;
        }
        let redacted = ThreadOutputMessage {
            role: secrets::redact_string(&msg.role),
            content: secrets::redact_string(&msg.content),
            timestamp: msg.timestamp.map(|ts| secrets::redact_string(&ts)),
        };
        let msg_bytes = redacted.role.len()
            + redacted.content.len()
            + redacted.timestamp.as_ref().map_or(0, String::len);
        if used_bytes.saturating_add(msg_bytes) > MAX_THREAD_OUTPUT_BYTES {
            break;
        }
        used_bytes += msg_bytes;
        kept.push(redacted);
    }
    kept.reverse();
    kept
}

/// Handle `GET /v1/thread-output?id=<thread_id>` (or `HEAD`).
pub fn respond_thread_output(
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    sessions: Option<&crate::runner::SessionService>,
) -> Response {
    let thread_id = match parse_thread_output_query(query) {
        Ok(id) => id,
        Err(code) => return error(400, code),
    };
    let thread_id = thread_id.as_str();
    let messages = if let Some(reader) = config.and_then(|cfg| cfg.thread_output_reader.as_deref()) {
        match reader.read_thread_output(
            thread_id,
            MAX_THREAD_OUTPUT_MESSAGES,
            MAX_THREAD_OUTPUT_BYTES,
        ) {
            Ok(messages) => messages,
            Err(ThreadOutputError::NotFound) => return error(404, "not_found"),
            Err(ThreadOutputError::InvalidInput(_)) => return error(400, "invalid_thread_id"),
            Err(ThreadOutputError::Unavailable(_)) => return error(503, "thread_output_unavailable"),
            Err(ThreadOutputError::Internal(_)) => return error(500, "internal_error"),
        }
    } else if let Some(svc) = sessions {
        match svc.get_thread_tail_page(thread_id, MAX_THREAD_OUTPUT_BYTES, None) {
            Ok(page) => page
                .thread
                .messages
                .into_iter()
                .map(|m| ThreadOutputMessage {
                    role: m.role,
                    content: m.content,
                    timestamp: Some(m.created_at),
                })
                .collect(),
            Err(crate::runner::ServiceError::NotFound(_)) => {
                return error(404, "not_found");
            }
            Err(crate::runner::ServiceError::InvalidInput(_)) => {
                return error(400, "invalid_thread_id");
            }
            Err(_) => return error(500, "internal_error"),
        }
    } else {
        return error(503, "thread_output_unavailable");
    };
    let bounded = redact_and_bound_messages(messages);
    json_response(
        200,
        &json!({
            "ok": true,
            "thread_id": thread_id,
            "messages": bounded,
        }),
    )
}

#[cfg(test)]
mod follow_up_tests {
    use super::*;

    #[test]
    fn thread_output_decodes_exactly_one_id_before_validation() {
        for id in ["id=t3:abc.1", "id=t3%3Aabc.1", "id=t3%3aabc%2E1"] {
            assert_eq!(parse_thread_output_query(Some(id)).unwrap(), "t3:abc.1");
        }
        for id in ["id=a%253Ab", "id=a%2Fb", "id=a%00b", "id=a%26id%3Db",
                   "id=a%2eb%2e%2e", "id=a%ZZ", "id=a&id=b", "id=t%FF", "id=a%2"] {
            assert!(parse_thread_output_query(Some(id)).is_err(), "{id}");
        }
    }

    #[test]
    fn steer_requires_the_matching_admitted_parent_but_duplicates_take_precedence() {
        let cfg = WebHostConfig::new();
        let post = |parent: Value, id: &str, when: &str| {
            let body = json!({"thread_id":"thread", "message":"correction", "requestId":id,
                "whenIdle":when, "expectedRequestId": parent});
            let response = respond_prompt_steer(
                "POST", None, body.to_string().as_bytes(), Some(&cfg), Utc::now(),
            );
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        assert_eq!(post(json!("my-parent"), "item", "reject")["error"]["code"], "thread_idle");
        let remote = cfg.begin_thread_prompt("thread").unwrap();
        assert_eq!(post(json!("my-parent"), "item", "reject")["error"]["code"], "steer_turn_mismatch");
        remote.bind_request(Some("other".into()), None);
        assert_eq!(post(json!("my-parent"), "item", "reject")["error"]["code"], "steer_turn_mismatch");
        assert!(cfg.prompt_steer_queue.list("thread").is_empty());
        drop(remote);
        let mine = cfg.begin_thread_prompt("thread").unwrap();
        mine.bind_request(Some("my-parent".into()), None);
        for invalid in [json!(""), json!("abc/xyz"), Value::Null] {
            assert_eq!(post(invalid, "item", "reject")["error"]["code"], "invalid_request");
        }
        assert_eq!(post(json!("my-parent"), "item", "queue")["error"]["code"], "invalid_request");
        assert_eq!(post(json!("my-parent"), "item", "reject")["ok"], true);
        assert_eq!(cfg.prompt_steer_queue.drain("thread").len(), 1);
        drop(mine);
        let next = cfg.begin_thread_prompt("thread").unwrap();
        next.bind_request(Some("different".into()), None);
        assert_eq!(post(json!("my-parent"), "item", "reject")["error"]["code"], "duplicate_request_id");
        assert!(cfg.prompt_steer_queue.list("thread").is_empty());
    }
}
