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

/// Parse one CLI stream line and also report whether it carried an unrecognized
/// Codex `item.*` type whose tool/side-effect status cannot be certified.
pub(super) fn parse_cli_stream_line_observed(line: &str) -> (Vec<PromptTraceEvent>, bool) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return (Vec::new(), false);
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(obj)) => {
            let unknown = is_unrecognized_codex_item(&obj);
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
            false,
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
