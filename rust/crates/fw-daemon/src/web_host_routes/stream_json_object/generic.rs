//! Agy `--output-format stream-json` and generic `type`-discriminated frames.

use super::*;

/// `None` leaves the frame to the `event` vocabulary and the plain-text fallback.
pub(super) fn parse(
    ty: &str,
    obj: &Map<String, Value>,
    elapsed_ms: u64,
) -> Option<Vec<PromptTraceEvent>> {
    Some(match ty {
        "thinking" | "thought" => thinking(obj, elapsed_ms),
        "tool_call" | "tool_use" => tool_call(obj, elapsed_ms),
        "tool_result" => tool_result(obj, elapsed_ms),
        "delta" | "text" | "message" => {
            let text = extract_result_text_from_obj(obj);
            vec![PromptTraceEvent::new(
                "delta",
                "Response",
                &text,
                "running",
                elapsed_ms,
            )]
        }
        "status" => status(obj, elapsed_ms),
        "done" | "complete" | "completed" => {
            let text = extract_result_text_from_obj(obj);
            vec![PromptTraceEvent::new(
                "done",
                "Done",
                &text,
                "ok",
                elapsed_ms,
            )]
        }
        "error" => error_event(obj, elapsed_ms),
        _ => return None,
    })
}

fn thinking(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let text = obj
        .get("thinking")
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("content"))
        .or_else(|| obj.get("delta"))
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

fn tool_call(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let name = obj
        .get("name")
        .or_else(|| obj.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let input = obj
        .get("input")
        .or_else(|| obj.get("arguments"))
        .or_else(|| obj.get("args"));
    vec![
        format_tool_call_event(name, input, elapsed_ms).with_tool(obj, Some(name)),
    ]
}

fn tool_result(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let err_val = obj.get("error").filter(|v| !v.is_null());
    let is_err = obj
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || err_val.is_some();
    let name = obj
        .get("name")
        .or_else(|| obj.get("tool"))
        .and_then(Value::as_str);
    let detail = err_val
        .or_else(|| obj.get("output"))
        .or_else(|| obj.get("result"))
        .or_else(|| obj.get("content"))
        .map(compact_json_or_str)
        .unwrap_or_default();
    vec![PromptTraceEvent::new(
        "tool_result",
        if is_err { "Tool error" } else { name.unwrap_or("Tool result") },
        &detail,
        if is_err { "error" } else { "ok" },
        elapsed_ms,
    )
    .with_tool(obj, name)]
}

fn status(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let msg = obj
        .get("message")
        .or_else(|| obj.get("detail"))
        .or_else(|| obj.get("status"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    vec![PromptTraceEvent::new(
        "status",
        "Status",
        msg,
        "running",
        elapsed_ms,
    )]
}

/// An `error` frame, in either the `type` or the agy `event` vocabulary.
pub(super) fn error_event(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let msg = obj
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .or_else(|| obj.get("message"))
        .map(compact_json_or_str)
        .unwrap_or_else(|| "error".to_owned());
    vec![PromptTraceEvent::new(
        "error",
        "Error",
        &msg,
        "error",
        elapsed_ms,
    )]
}
