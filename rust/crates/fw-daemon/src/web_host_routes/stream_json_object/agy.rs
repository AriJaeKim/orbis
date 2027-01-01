//! Antigravity (`agy --output-format stream-json`) `"event"`-discriminated NDJSON:
//! `init`, `step_update` (`step_type` + `text_delta`), `result` (`result: { status, response }`), `error`.

use super::*;

pub(super) fn parse(ev_name: &str, obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    match ev_name {
        "init" => init(obj, elapsed_ms),
        "step_update" => step_update(obj, elapsed_ms),
        "result" => result(obj, elapsed_ms),
        "error" => generic::error_event(obj, elapsed_ms),
        _ => Vec::new(),
    }
}

fn init(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let init_obj = obj
        .get("init")
        .and_then(Value::as_object)
        .unwrap_or(obj);
    let model = init_obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let title = if model.is_empty() {
        "Session · agy".to_owned()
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

fn step_update(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let step_obj = obj
        .get("step_update")
        .and_then(Value::as_object)
        .unwrap_or(obj);
    let step_type = step_obj
        .get("step_type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let step_state = step_obj
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match step_type {
        "agent_response" => agent_response(step_obj, elapsed_ms),
        "thinking" | "thought" | "planner_thought" => thinking(step_obj, elapsed_ms),
        "tool" | "tool_call" | "tool_use" | "run_command" => {
            tool(step_obj, step_type, step_state, elapsed_ms)
        }
        "tool_result" => tool_result(step_obj, step_state, elapsed_ms),
        _ => Vec::new(),
    }
}

fn agent_response(step_obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    if let Some(delta) = step_obj
        .get("text_delta")
        .or_else(|| step_obj.get("delta"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return vec![PromptTraceEvent::new(
            "delta",
            "Response",
            delta,
            "running",
            elapsed_ms,
        )];
    }
    Vec::new()
}

fn thinking(step_obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let text = step_obj
        .get("text_delta")
        .or_else(|| step_obj.get("thinking_delta"))
        .or_else(|| step_obj.get("thought_delta"))
        .or_else(|| step_obj.get("thinking"))
        .or_else(|| step_obj.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !text.is_empty() {
        return vec![PromptTraceEvent::new(
            "thinking",
            "Thinking",
            text,
            "running",
            elapsed_ms,
        )];
    }
    Vec::new()
}

fn tool(step_obj: &Map<String, Value>, step_type: &str, step_state: &str, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let tool_info = step_obj.get("tool_info").and_then(Value::as_object);
    let name = step_obj
        .get("tool_name")
        .or_else(|| tool_info.and_then(|t| t.get("name")))
        .or_else(|| step_obj.get("name"))
        .or_else(|| step_obj.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or(step_type);
    if step_type == "tool"
        && matches!(
            step_state.to_ascii_uppercase().as_str(),
            "DONE" | "FAILED" | "ERROR"
        )
    {
        let is_err = matches!(
            step_state.to_ascii_uppercase().as_str(),
            "FAILED" | "ERROR"
        );
        return vec![PromptTraceEvent::new(
            "tool_result",
            if is_err { "Tool error" } else { name },
            &agy_tool_result_detail(step_obj, tool_info),
            if is_err { "error" } else { "ok" },
            elapsed_ms,
        )
        .with_agy_tool(step_obj, Some(name))];
    }
    let input = tool_info
        .and_then(|t| t.get("parameters"))
        .or_else(|| step_obj.get("input"))
        .or_else(|| step_obj.get("arguments"))
        .or_else(|| step_obj.get("args"));
    vec![
        format_tool_call_event(name, input, elapsed_ms)
            .with_agy_tool(step_obj, Some(name)),
    ]
}

fn tool_result(step_obj: &Map<String, Value>, step_state: &str, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let err_val = step_obj.get("error").filter(|v| !v.is_null());
    let is_err = err_val.is_some()
        || matches!(
            step_state.to_ascii_uppercase().as_str(),
            "FAILED" | "ERROR"
        );
    let name = step_obj
        .get("tool_name")
        .or_else(|| step_obj.get("name"))
        .and_then(Value::as_str);
    let detail = err_val
        .or_else(|| step_obj.get("output"))
        .or_else(|| step_obj.get("result"))
        .map(compact_json_or_str)
        .unwrap_or_default();
    vec![PromptTraceEvent::new(
        "tool_result",
        if is_err { "Tool error" } else { name.unwrap_or("Tool result") },
        &detail,
        if is_err { "error" } else { "ok" },
        elapsed_ms,
    )
    .with_agy_tool(step_obj, name)]
}

fn result(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let inner = obj.get("result").and_then(Value::as_object);
    let result_ms = if elapsed_ms > 0 {
        elapsed_ms
    } else {
        inner
            .and_then(|r| r.get("duration_seconds"))
            .and_then(Value::as_f64)
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| (s * 1000.0) as u64)
            .unwrap_or(0)
    };
    let failure = cli_runner_io::agy_result_error(obj);
    let is_err = failure.is_some();
    let text = failure.map(|err| err.to_string())
        .unwrap_or_else(|| agy_reply_text(obj).unwrap_or_default().to_owned());
    vec![PromptTraceEvent::new(
        if is_err { "error" } else { "done" },
        if is_err { "Error" } else { "Done" },
        &text,
        if is_err { "error" } else { "ok" },
        result_ms,
    ).with_execution(turn_usage(obj))]
}
