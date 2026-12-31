//! Live CLI stdout line parsing into prompt trace events.

use super::*;

pub(super) fn first_line_preview(raw: &str) -> &str {
    raw.lines().next().map(str::trim).unwrap_or_default()
}

pub(super) fn compact_json_or_str(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub(super) fn agy_tool_result_detail(
    step_obj: &Map<String, Value>,
    tool_info: Option<&Map<String, Value>>,
) -> String {
    let dur_detail = step_obj
        .get("duration_seconds")
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(|s| format!("{s:.2}s"))
        .unwrap_or_default();
    let output = ["error", "stdout", "output", "result", "stderr"]
        .iter()
        .filter_map(|key| step_obj.get(*key).or_else(|| tool_info?.get(*key)))
        .map(compact_json_or_str)
        .find(|text| !text.trim().is_empty())
        .unwrap_or_default();
    format!("{dur_detail}\n{output}").trim().to_owned()
}

pub(super) fn format_tool_call_event(
    name: &str,
    input: Option<&Value>,
    elapsed_ms: u64,
) -> PromptTraceEvent {
    let lower = name.to_ascii_lowercase();
    if let Some(map) = input.and_then(Value::as_object) {
        if matches!(lower.as_str(), "bash" | "shell" | "run_command" | "execute")
            && let Some(cmd) = map
                .get("command")
                .or_else(|| map.get("cmd"))
                .or_else(|| map.get("CommandLine"))
                .and_then(Value::as_str)
        {
            return PromptTraceEvent::new(
                "tool_call",
                &format!(">_ {}", first_line_preview(cmd)),
                cmd,
                "running",
                elapsed_ms,
            );
        }
        if let Some(path) = map
            .get("file_path")
            .or_else(|| map.get("path"))
            .or_else(|| map.get("Path"))
            .or_else(|| map.get("TargetFile"))
            .or_else(|| map.get("DirectoryPath"))
            .or_else(|| map.get("SearchPath"))
            .and_then(Value::as_str)
        {
            let verb = match lower.as_str() {
                "read" | "read_file" => "Read file",
                "edit" | "edit_file" => "Edit file",
                "write" | "write_file" => "Write file",
                _ => name,
            };
            let detail = input.map(compact_json_or_str).unwrap_or_default();
            return PromptTraceEvent::new(
                "tool_call",
                &format!("{verb} {}", first_line_preview(path)),
                &detail,
                "running",
                elapsed_ms,
            );
        }
        if let Some(query) = map
            .get("pattern")
            .or_else(|| map.get("query"))
            .or_else(|| map.get("Query"))
            .or_else(|| map.get("Pattern"))
            .and_then(Value::as_str)
        {
            let detail = input.map(compact_json_or_str).unwrap_or_default();
            return PromptTraceEvent::new(
                "tool_call",
                &format!("{name} {}", first_line_preview(query)),
                &detail,
                "running",
                elapsed_ms,
            );
        }
    }
    let detail = input.map(compact_json_or_str).unwrap_or_default();
    PromptTraceEvent::new("tool_call", name, &detail, "running", elapsed_ms)
}

pub(super) fn extract_tool_result_detail(val: Option<&Value>) -> String {
    let Some(val) = val else {
        return String::new();
    };
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        item.get("text")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .or_else(|| Some(compact_json_or_str(item)))
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => compact_json_or_str(other),
    }
}

pub(super) fn extract_result_text_from_obj(obj: &Map<String, Value>) -> String {
    ["result", "response", "text", "output", "content", "delta", "text_delta"]
        .iter()
        .find_map(|key| {
            obj.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            obj.get("result")
                .and_then(Value::as_object)
                .and_then(|inner| {
                    ["response", "text", "output", "content", "result", "delta"]
                        .iter()
                        .find_map(|key| {
                            inner
                                .get(*key)
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                        })
                        .or_else(|| {
                            inner
                                .get("error")
                                .and_then(|e| e.get("message").or(Some(e)))
                                .map(compact_json_or_str)
                                .filter(|s| !s.trim().is_empty())
                        })
                })
        })
        .or_else(|| {
            obj.get("message")
                .and_then(Value::as_object)
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            obj.get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .map(compact_json_or_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default()
}

/// Allow-listed trace text for a Claude `rate_limit_event`; `status == "allowed"` (or any
/// missing/unusable status) is silently absorbed so the raw JSON never reaches `Output`.
pub(super) fn rate_limit_event_trace(
    obj: &Map<String, Value>,
    elapsed_ms: u64,
) -> Vec<PromptTraceEvent> {
    const MAX_RATE_LIMIT_FIELD_CHARS: usize = 40;
    let clean = |value: Option<&Value>| -> Option<String> {
        let text: String = value?
            .as_str()?
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .take(MAX_RATE_LIMIT_FIELD_CHARS)
            .collect();
        (!text.is_empty()).then_some(text)
    };
    let Some(info) = obj.get("rate_limit_info").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(status) = clean(info.get("status")).filter(|s| s != "allowed") else {
        return Vec::new();
    };
    let detail = match clean(info.get("rateLimitType").or_else(|| info.get("rate_limit_type"))) {
        Some(kind) => format!("{kind} limit status: {status}"),
        None => format!("Rate limit status: {status}"),
    };
    vec![PromptTraceEvent::new(
        "status",
        "Rate limit",
        &detail,
        "running",
        elapsed_ms,
    )]
}


const KNOWN_CODEX_ITEM_TYPES: &[&str] = &[
    "reasoning",
    "command_execution",
    "local_shell",
    "file_change",
    "mcp_tool_call",
    "web_search",
    "tool_call",
    "collab_tool_call",
    "sub_agent_activity",
    "agent_message",
    "error",
];

fn is_unrecognized_codex_item(obj: &Map<String, Value>) -> bool {
    matches!(
        obj.get("type").and_then(Value::as_str),
        Some("item.started" | "item.updated" | "item.completed")
    ) && !obj
        .get("item")
        .and_then(Value::as_object)
        .and_then(|item| item.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|ty| KNOWN_CODEX_ITEM_TYPES.contains(&ty))
}

/// `stream_event` envelopes that are opened before the frame counts as unreadable.
pub(super) const MAX_STREAM_EVENT_DEPTH: u8 = 2;

/// Content blocks of `frame` that are either plain text or traced as a tool event
/// there. Tools that run on the provider's side (`server_tool_use`, `mcp_tool_use`,
/// ...) are neither, and a tool block in any other frame is not traced.
fn known_content_blocks(frame: &str) -> &'static [&'static str] {
    match frame {
        "assistant" | "content_block_start" => {
            &["text", "thinking", "redacted_thinking", "tool_use"]
        }
        "user" => &["text", "thinking", "redacted_thinking", "tool_result"],
        _ => &["text", "thinking", "redacted_thinking"],
    }
}

/// Deltas that never carry tool input.
const KNOWN_DELTA_TYPES: &[&str] = &["text_delta", "thinking_delta", "signature_delta"];

/// `step_type` values of an agy `step_update` that are traced, or that only echo the prompt.
const KNOWN_AGY_STEPS: &[&str] = &[
    "user_input",
    "agent_response",
    "thinking",
    "thought",
    "planner_thought",
    "tool",
    "tool_call",
    "tool_use",
    "run_command",
    "tool_result",
];

/// Frame types that carry no tool activity, or that are traced as a tool event.
const KNOWN_FRAME_TYPES: &[&str] = &[
    // Claude
    "system",
    "rate_limit_event",
    "assistant",
    "user",
    "message",
    "message_start",
    "message_delta",
    "message_stop",
    "content_block_start",
    "content_block_delta",
    "content_block_stop",
    "ping",
    "keep_alive",
    "result",
    // Codex
    "turn_context",
    "thread.started",
    "turn.started",
    "turn.completed",
    "turn.failed",
    "item.started",
    "item.updated",
    "item.completed",
    // Shared
    "thinking",
    "thought",
    "tool_call",
    "tool_use",
    "tool_result",
    "delta",
    "text",
    "status",
    "done",
    "complete",
    "completed",
    "error",
];

/// Frames that agy names in `event` instead of `type`.
const KNOWN_AGY_EVENTS: &[&str] = &[
    "init",
    "step_update",
    "result",
    "error",
    "tool_call",
    "tool_use",
    "tool_result",
];

fn has_known_type(value: &Value, known: &[&str]) -> bool {
    value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|ty| known.contains(&ty))
}

/// Whether a frame may hide tool activity that the trace does not show.
fn is_unrecognized_activity(obj: &Map<String, Value>) -> bool {
    let mut frame = obj;
    for _ in 0..MAX_STREAM_EVENT_DEPTH {
        if frame.get("type").and_then(Value::as_str) != Some("stream_event") {
            break;
        }
        let Some(inner) = frame.get("event").and_then(Value::as_object) else {
            return true;
        };
        frame = inner;
    }
    let Some(ty) = frame.get("type").and_then(Value::as_str) else {
        return match frame.get("event").and_then(Value::as_str) {
            Some("step_update") => {
                let step = frame.get("step_update").and_then(Value::as_object).unwrap_or(frame);
                !step
                    .get("step_type")
                    .and_then(Value::as_str)
                    .is_some_and(|step| KNOWN_AGY_STEPS.contains(&step))
            }
            Some(event) => !KNOWN_AGY_EVENTS.contains(&event),
            // The one-object reply of a CLI in plain JSON mode lists no tool calls.
            None => true,
        };
    };
    let unknown_content = match ty {
        "assistant" | "user" | "message" | "message_start" => {
            let content = frame
                .get("message")
                .and_then(|message| message.get("content"))
                .or_else(|| frame.get("content"));
            match content {
                Some(Value::Array(blocks)) => blocks
                    .iter()
                    .any(|block| !has_known_type(block, known_content_blocks(ty))),
                Some(Value::String(_)) => false,
                None | Some(Value::Null) => matches!(ty, "assistant" | "user"),
                Some(_) => true,
            }
        }
        "content_block_start" => !frame
            .get("content_block")
            .is_some_and(|block| has_known_type(block, known_content_blocks(ty))),
        "content_block_delta" => !frame
            .get("delta")
            .is_some_and(|delta| has_known_type(delta, KNOWN_DELTA_TYPES)),
        "message_delta" => frame
            .get("delta")
            .and_then(|delta| delta.get("stop_reason"))
            .and_then(Value::as_str)
            == Some("tool_use"),
        _ => false,
    };
    unknown_content || !KNOWN_FRAME_TYPES.contains(&ty) || is_unrecognized_codex_item(frame)
}

/// Parse one CLI stream line and also report whether it may hide tool activity:
/// an unrecognized frame, content block or Codex item, or a line that is not a
/// JSON object. Such a run cannot be certified as having called no tool.
pub(super) fn parse_cli_stream_line_observed(line: &str) -> (Vec<PromptTraceEvent>, bool) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return (Vec::new(), false);
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(obj)) => {
            let unknown = is_unrecognized_activity(&obj);
            (parse_stream_json_object(&obj, 0), unknown)
        }
        _ => (
            vec![PromptTraceEvent::new(
                "delta",
                "Output",
                trimmed,
                "running",
                0,
            )],
            true,
        ),
    }
}

/// Pure NDJSON / plain-text parser for live CLI stdout streaming (`claude -p --output-format
/// stream-json --verbose`, `codex exec --json`, `agy --output-format stream-json`, or plain
/// JSON/text fallback).
#[must_use]
pub fn parse_cli_stream_line(line: &str) -> Vec<PromptTraceEvent> {
    parse_cli_stream_line_observed(line).0
}
