//! Codex CLI `codex exec --json` frames, including the rollout `turn_context`.

use super::*;

/// `None` leaves the frame to the later vocabularies and the plain-text fallback.
pub(super) fn parse(
    ty: &str,
    obj: &Map<String, Value>,
    elapsed_ms: u64,
) -> Option<Vec<PromptTraceEvent>> {
    Some(match ty {
        "turn_context" => turn_context(obj, elapsed_ms),
        "thread.started" => thread_started(obj, elapsed_ms),
        "turn.started" => vec![PromptTraceEvent::new(
            "status",
            "Turn started",
            "",
            "running",
            elapsed_ms,
        )],
        "turn.completed" => turn_completed(obj, elapsed_ms),
        "turn.failed" => turn_failed(obj, elapsed_ms),
        "item.started" | "item.updated" | "item.completed" => obj
            .get("item")
            .and_then(Value::as_object)
            .map(|item| item_event(item, ty == "item.completed", elapsed_ms))
            .unwrap_or_default(),
        _ => return None,
    })
}

fn turn_context(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let Some(payload) = obj.get("payload") else { return vec![] };
    let mut route = json!({});
    if let Some(model) = payload.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
        route["model"] = json!(model);
    }
    if let Some(effort) = payload.get("effort").and_then(Value::as_str)
        .filter(|v| matches!(*v, "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" | "persistent"))
    {
        route["effort"] = json!(effort);
    }
    vec![PromptTraceEvent::new("status", "Turn context", "", "running", elapsed_ms)
        .with_execution(route)]
}

fn thread_started(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let thread_id = obj
        .get("thread_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    vec![PromptTraceEvent::new(
        "status",
        "Thread started",
        thread_id,
        "running",
        elapsed_ms,
    )]
}

fn turn_completed(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let usage = obj
        .get("usage")
        .map(compact_json_or_str)
        .unwrap_or_default();
    vec![PromptTraceEvent::new(
        "done",
        "Done",
        &usage,
        "ok",
        elapsed_ms,
    ).with_execution(turn_usage(obj))]
}

fn turn_failed(obj: &Map<String, Value>, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let msg = obj
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .map(compact_json_or_str)
        .unwrap_or_else(|| "Turn failed".to_owned());
    vec![PromptTraceEvent::new(
        "error",
        "Error",
        &msg,
        "error",
        elapsed_ms,
    )]
}

fn item_event(item: &Map<String, Value>, is_completed: bool, elapsed_ms: u64) -> Vec<PromptTraceEvent> {
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
    match item_type {
        "reasoning" => {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![PromptTraceEvent::new(
                "thinking",
                "Thinking",
                text,
                if is_completed { "ok" } else { "running" },
                elapsed_ms,
            )]
        }
        "command_execution" | "local_shell" => command_item(item, item_type, is_completed, elapsed_ms),
        "file_change" => file_change_item(item, item_type, is_completed, elapsed_ms),
        "mcp_tool_call" | "web_search" | "tool_call" | "collab_tool_call"
        | "sub_agent_activity" => tool_item(item, item_type, is_completed, elapsed_ms),
        "agent_message" => {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![PromptTraceEvent::new(
                "delta",
                "Response",
                text,
                if is_completed { "ok" } else { "running" },
                elapsed_ms,
            )]
        }
        "error" => {
            let msg = item
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("error");
            vec![PromptTraceEvent::new(
                "error",
                "Error",
                msg,
                "error",
                elapsed_ms,
            )]
        }
        _ => Vec::new(),
    }
}

fn command_item(
    item: &Map<String, Value>,
    item_type: &str,
    is_completed: bool,
    elapsed_ms: u64,
) -> Vec<PromptTraceEvent> {
    let cmd_owned = item
        .get("command")
        .or_else(|| item.get("action").and_then(|a| a.get("command")))
        .map(compact_json_or_str)
        .unwrap_or_default();
    let cmd = cmd_owned.as_str();
    if !is_completed {
        return vec![PromptTraceEvent::new(
            "tool_call",
            &format!(">_ {}", first_line_preview(cmd)),
            cmd,
            "running",
            elapsed_ms,
        )
        .with_tool(item, Some(item_type))];
    }
    let exit_code = item.get("exit_code").and_then(Value::as_i64);
    let failed = exit_code.is_some_and(|c| c != 0)
        || item.get("status").and_then(Value::as_str) == Some("failed");
    let title = if let Some(code) = exit_code.filter(|c| *c != 0) {
        format!(">_ {} (exit {code})", first_line_preview(cmd))
    } else {
        format!(">_ {}", first_line_preview(cmd))
    };
    let output = item
        .get("aggregated_output")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let detail = if output.is_empty() { cmd } else { output };
    vec![PromptTraceEvent::new(
        "tool_result",
        &title,
        detail,
        if failed { "error" } else { "ok" },
        elapsed_ms,
    )
    .with_tool(item, Some(item_type))]
}

fn file_change_item(
    item: &Map<String, Value>,
    item_type: &str,
    is_completed: bool,
    elapsed_ms: u64,
) -> Vec<PromptTraceEvent> {
    let changes = item
        .get("changes")
        .map(compact_json_or_str)
        .unwrap_or_default();
    vec![PromptTraceEvent::new(
        if is_completed {
            "tool_result"
        } else {
            "tool_call"
        },
        "File change",
        &changes,
        if is_completed { "ok" } else { "running" },
        elapsed_ms,
    )
    .with_tool(item, Some(item_type))]
}

fn tool_item(
    item: &Map<String, Value>,
    item_type: &str,
    is_completed: bool,
    elapsed_ms: u64,
) -> Vec<PromptTraceEvent> {
    let name = item.get("tool").or_else(|| item.get("name"));
    let tool = name
        // A web search has an object here, which is not a title.
        .or_else(|| item.get("action").filter(|v| v.is_string()))
        .or_else(|| item.get("query"))
        .and_then(Value::as_str)
        .unwrap_or(item_type);
    // A query is input, so it is never used as the name.
    let name = name.and_then(Value::as_str).unwrap_or(item_type);
    if !is_completed {
        let args = item
            .get("arguments")
            .or_else(|| item.get("input"))
            .or_else(|| item.get("prompt"))
            .map(compact_json_or_str)
            .unwrap_or_default();
        return vec![PromptTraceEvent::new(
            "tool_call",
            tool,
            &args,
            "running",
            elapsed_ms,
        )
        .with_tool(item, Some(name))];
    }
    let err_val = item.get("error").filter(|v| !v.is_null());
    let failed = err_val.is_some()
        || item.get("status").and_then(Value::as_str) == Some("failed");
    let detail = err_val
        .or_else(|| item.get("result"))
        .or_else(|| item.get("output"))
        .map(compact_json_or_str)
        .unwrap_or_default();
    vec![PromptTraceEvent::new(
        "tool_result",
        if failed { "Tool error" } else { tool },
        &detail,
        if failed { "error" } else { "ok" },
        elapsed_ms,
    )
    .with_tool(item, Some(name))]
}
