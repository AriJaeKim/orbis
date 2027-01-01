//! Claude CLI `--output-format stream-json --verbose` frames.

use super::*;

/// `None` leaves the frame to the later vocabularies and the plain-text fallback.
pub(super) fn parse(
    ty: &str,
    obj: &Map<String, Value>,
    depth: u8,
    elapsed_ms: u64,
) -> Option<Vec<PromptTraceEvent>> {
    match ty {
        "system" => Some(system(obj, elapsed_ms)),
        // Claude CLI quota telemetry: never raw output. Only a non-"allowed" status is
        // surfaced, as one concise status line.
        "rate_limit_event" => Some(rate_limit_event_trace(obj, elapsed_ms)),
        "assistant" => message_blocks(obj).map(|blocks| assistant(blocks, elapsed_ms)),
        "user" => message_blocks(obj).map(|blocks| user(blocks, elapsed_ms)),
        "stream_event" if depth < MAX_STREAM_EVENT_DEPTH => obj
            .get("event")
            .and_then(Value::as_object)
            .map(|inner| parse_stream_json_object(inner, depth + 1)),
        "content_block_start" => obj
            .get("content_block")
            .and_then(Value::as_object)
            .map(|block| content_block_start(block, elapsed_ms)),
        "content_block_delta" => obj
            .get("delta")
            .and_then(Value::as_object)
            .map(|delta| content_block_delta(delta, elapsed_ms)),
        "result" => Some(result(obj, elapsed_ms)),
        _ => None,
    }
}

fn message_blocks(obj: &Map<String, Value>) -> Option<&Vec<Value>> {
    obj.get("message")
        .and_then(|m| m.get("content"))
        .or_else(|| obj.get("content"))
        .and_then(Value::as_array)
}

fn system(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let subtype = obj.get("subtype").and_then(Value::as_str).unwrap_or("system");
    let model = obj.get("model").and_then(Value::as_str).unwrap_or_default();
    let title = if model.is_empty() {
        format!("System · {subtype}")
    } else {
        format!("Session · {model}")
    };
    vec![PromptTraceEvent::new(
        "status",
        &title,
        model,
        "running",
        elapsed_ms,
    ).with_execution(json!({"model": model}))]
}

fn assistant(blocks: &[Value], elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let mut out = Vec::new();
    for block in blocks {
        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
        match btype {
            "thinking" => {
                let detail = block
                    .get("thinking")
                    .or_else(|| block.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !detail.is_empty() {
                    out.push(PromptTraceEvent::new(
                        "thinking",
                        "Thinking",
                        detail,
                        "running",
                        elapsed_ms,
                    ));
                }
            }
            "tool_use" => {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                let event =
                    format_tool_call_event(name, block.get("input"), elapsed_ms);
                out.push(match block.as_object() {
                    Some(source) => event.with_tool(source, Some(name)),
                    None => event,
                });
            }
            "text" => {
                let text = block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !text.is_empty() {
                    out.push(PromptTraceEvent::new(
                        "delta",
                        "Response",
                        text,
                        "running",
                        elapsed_ms,
                    ));
                }
            }
            _ => {}
        }
    }
    out
}

fn user(blocks: &[Value], elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let mut out = Vec::new();
    for block in blocks.iter().filter_map(Value::as_object) {
        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let detail = extract_tool_result_detail(block.get("content"));
            out.push(PromptTraceEvent::new(
                "tool_result",
                if is_error { "Tool error" } else { "Tool result" },
                &detail,
                if is_error { "error" } else { "ok" },
                elapsed_ms,
            )
            .with_tool(block, None));
        }
    }
    out
}

fn content_block_start(block: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    match block.get("type").and_then(Value::as_str) {
        Some("thinking") => {
            let text = block
                .get("thinking")
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![PromptTraceEvent::new(
                "thinking",
                "Thinking",
                text,
                "running",
                elapsed_ms,
            )]
        }
        Some("tool_use") => {
            let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
            vec![
                format_tool_call_event(name, block.get("input"), elapsed_ms)
                    .with_tool(block, Some(name)),
            ]
        }
        Some("text") => {
            let text = block
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![PromptTraceEvent::new(
                    "delta",
                    "Response",
                    text,
                    "running",
                    elapsed_ms,
                )]
            }
        }
        _ => Vec::new(),
    }
}

fn content_block_delta(delta: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    match delta.get("type").and_then(Value::as_str) {
        Some("thinking_delta") => {
            let text = delta
                .get("thinking")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![PromptTraceEvent::new(
                    "thinking",
                    "Thinking",
                    text,
                    "running",
                    elapsed_ms,
                )]
            }
        }
        Some("text_delta") => {
            let text = delta
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![PromptTraceEvent::new(
                    "delta",
                    "Response",
                    text,
                    "running",
                    elapsed_ms,
                )]
            }
        }
        _ => Vec::new(),
    }
}

fn result(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let is_error = obj
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || obj
            .get("subtype")
            .and_then(Value::as_str)
            .is_some_and(|s| s.to_ascii_lowercase().contains("error"));
    let detail = extract_result_text_from_obj(obj);
    vec![PromptTraceEvent::new(
        if is_error { "error" } else { "done" },
        if is_error { "Error" } else { "Done" },
        &detail,
        if is_error { "error" } else { "ok" },
        elapsed_ms,
    ).with_execution(turn_usage(obj))]
}
