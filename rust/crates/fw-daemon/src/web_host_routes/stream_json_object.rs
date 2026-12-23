//! Structured stream-json object parsing for provider CLIs.

use super::*;

pub(super) fn parse_stream_json_object(
    obj: &Map<String, Value>,
    depth: u8,
) -> Vec<PromptTraceEvent> {
    let elapsed_ms = obj
        .get("duration_ms")
        .or_else(|| obj.get("elapsed_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let tool_event = obj.get("event").and_then(Value::as_str)
        .filter(|kind| matches!(*kind, "tool_call" | "tool_use" | "tool_result"));
    if let Some(ty) = tool_event.or_else(|| obj.get("type").and_then(Value::as_str)) {
        match ty {
            "turn_context" => {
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
                return vec![PromptTraceEvent::new("status", "Turn context", "", "running", elapsed_ms)
                    .with_execution(route)];
            }
            // Claude CLI `--output-format stream-json --verbose`
            "system" => {
                let subtype = obj.get("subtype").and_then(Value::as_str).unwrap_or("system");
                let model = obj.get("model").and_then(Value::as_str).unwrap_or_default();
                let title = if model.is_empty() {
                    format!("System · {subtype}")
                } else {
                    format!("Session · {model}")
                };
                return vec![PromptTraceEvent::new(
                    "status",
                    &title,
                    model,
                    "running",
                    elapsed_ms,
                ).with_execution(json!({"model": model}))];
            }
            // Claude CLI quota telemetry: never raw output. Only a non-"allowed" status is
            // surfaced, as one concise status line.
            "rate_limit_event" => return rate_limit_event_trace(obj, elapsed_ms),
            "assistant" => {
                let blocks = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| obj.get("content"))
                    .and_then(Value::as_array);
                if let Some(blocks) = blocks {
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
                                let name =
                                    block.get("name").and_then(Value::as_str).unwrap_or("tool");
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
                    return out;
                }
            }
            "user" => {
                let blocks = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| obj.get("content"))
                    .and_then(Value::as_array);
                if let Some(blocks) = blocks {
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
                    return out;
                }
            }
            "stream_event" if depth < MAX_STREAM_EVENT_DEPTH => {
                if let Some(inner) = obj.get("event").and_then(Value::as_object) {
                    return parse_stream_json_object(inner, depth + 1);
                }
            }
            "content_block_start" => {
                if let Some(block) = obj.get("content_block").and_then(Value::as_object) {
                    return match block.get("type").and_then(Value::as_str) {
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
                    };
                }
            }
            "content_block_delta" => {
                if let Some(delta) = obj.get("delta").and_then(Value::as_object) {
                    return match delta.get("type").and_then(Value::as_str) {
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
                    };
                }
            }
            "result" => {
                let is_error = obj
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || obj
                        .get("subtype")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.to_ascii_lowercase().contains("error"));
                let detail = extract_result_text_from_obj(obj);
                return vec![PromptTraceEvent::new(
                    if is_error { "error" } else { "done" },
                    if is_error { "Error" } else { "Done" },
                    &detail,
                    if is_error { "error" } else { "ok" },
                    elapsed_ms,
                ).with_execution(turn_usage(obj))];
            }
            // Codex CLI `codex exec --json`
            "thread.started" => {
                let thread_id = obj
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "status",
                    "Thread started",
                    thread_id,
                    "running",
                    elapsed_ms,
                )];
            }
            "turn.started" => {
                return vec![PromptTraceEvent::new(
                    "status",
                    "Turn started",
                    "",
                    "running",
                    elapsed_ms,
                )];
            }
            "turn.completed" => {
                let usage = obj
                    .get("usage")
                    .map(compact_json_or_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "done",
                    "Done",
                    &usage,
                    "ok",
                    elapsed_ms,
                ).with_execution(turn_usage(obj))];
            }
            "turn.failed" => {
                let msg = obj
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .map(compact_json_or_str)
                    .unwrap_or_else(|| "Turn failed".to_owned());
                return vec![PromptTraceEvent::new(
                    "error",
                    "Error",
                    &msg,
                    "error",
                    elapsed_ms,
                )];
            }
            "item.started" | "item.updated" | "item.completed" => {
                let is_completed = ty == "item.completed";
                if let Some(item) = obj.get("item").and_then(Value::as_object) {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    match item_type {
                        "reasoning" => {
                            let text = item
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
                                "thinking",
                                "Thinking",
                                text,
                                if is_completed { "ok" } else { "running" },
                                elapsed_ms,
                            )];
                        }
                        "command_execution" | "local_shell" => {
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
                            return vec![PromptTraceEvent::new(
                                "tool_result",
                                &title,
                                detail,
                                if failed { "error" } else { "ok" },
                                elapsed_ms,
                            )
                            .with_tool(item, Some(item_type))];
                        }
                        "file_change" => {
                            let changes = item
                                .get("changes")
                                .map(compact_json_or_str)
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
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
                            .with_tool(item, Some(item_type))];
                        }
                        "mcp_tool_call" | "web_search" | "tool_call" | "collab_tool_call"
                        | "sub_agent_activity" => {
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
                            return vec![PromptTraceEvent::new(
                                "tool_result",
                                if failed { "Tool error" } else { tool },
                                &detail,
                                if failed { "error" } else { "ok" },
                                elapsed_ms,
                            )
                            .with_tool(item, Some(name))];
                        }
                        "agent_message" => {
                            let text = item
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            return vec![PromptTraceEvent::new(
                                "delta",
                                "Response",
                                text,
                                if is_completed { "ok" } else { "running" },
                                elapsed_ms,
                            )];
                        }
                        "error" => {
                            let msg = item
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("error");
                            return vec![PromptTraceEvent::new(
                                "error",
                                "Error",
                                msg,
                                "error",
                                elapsed_ms,
                            )];
                        }
                        _ => return Vec::new(),
                    }
                }
                return Vec::new();
            }
            // Agy `--output-format stream-json` & generic stream-json events
            "thinking" | "thought" => {
                let text = obj
                    .get("thinking")
                    .or_else(|| obj.get("text"))
                    .or_else(|| obj.get("content"))
                    .or_else(|| obj.get("delta"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "thinking",
                    "Thinking",
                    text,
                    "running",
                    elapsed_ms,
                )];
            }
            "tool_call" | "tool_use" => {
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let input = obj
                    .get("input")
                    .or_else(|| obj.get("arguments"))
                    .or_else(|| obj.get("args"));
                return vec![
                    format_tool_call_event(name, input, elapsed_ms).with_tool(obj, Some(name)),
                ];
            }
            "tool_result" => {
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
                return vec![PromptTraceEvent::new(
                    "tool_result",
                    if is_err { "Tool error" } else { name.unwrap_or("Tool result") },
                    &detail,
                    if is_err { "error" } else { "ok" },
                    elapsed_ms,
                )
                .with_tool(obj, name)];
            }
            "delta" | "text" | "message" => {
                let text = extract_result_text_from_obj(obj);
                return vec![PromptTraceEvent::new(
                    "delta",
                    "Response",
                    &text,
                    "running",
                    elapsed_ms,
                )];
            }
            "status" => {
                let msg = obj
                    .get("message")
                    .or_else(|| obj.get("detail"))
                    .or_else(|| obj.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return vec![PromptTraceEvent::new(
                    "status",
                    "Status",
                    msg,
                    "running",
                    elapsed_ms,
                )];
            }
            "done" | "complete" | "completed" => {
                let text = extract_result_text_from_obj(obj);
                return vec![PromptTraceEvent::new(
                    "done",
                    "Done",
                    &text,
                    "ok",
                    elapsed_ms,
                )];
            }
            "error" => {
                let msg = obj
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .or_else(|| obj.get("message"))
                    .map(compact_json_or_str)
                    .unwrap_or_else(|| "error".to_owned());
                return vec![PromptTraceEvent::new(
                    "error",
                    "Error",
                    &msg,
                    "error",
                    elapsed_ms,
                )];
            }
            _ => {}
        }
    }

    // Antigravity (`agy --output-format stream-json`) emits `"event"`-discriminated NDJSON:
    // `init`, `step_update` (`step_type` + `text_delta`), `result` (`result: { status, response }`), `error`.
    if let Some(ev_name) = obj.get("event").and_then(Value::as_str) {
        match ev_name {
            "init" => {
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
                return vec![PromptTraceEvent::new(
                    "status",
                    &title,
                    model,
                    "running",
                    elapsed_ms,
                ).with_execution(json!({"model": model}))];
            }
            "step_update" => {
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
                    "agent_response" => {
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
                        return Vec::new();
                    }
                    "thinking" | "thought" | "planner_thought" => {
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
                        return Vec::new();
                    }
                    "tool" | "tool_call" | "tool_use" | "run_command" => {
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
                        return vec![
                            format_tool_call_event(name, input, elapsed_ms)
                                .with_agy_tool(step_obj, Some(name)),
                        ];
                    }
                    "tool_result" => {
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
                        return vec![PromptTraceEvent::new(
                            "tool_result",
                            if is_err { "Tool error" } else { name.unwrap_or("Tool result") },
                            &detail,
                            if is_err { "error" } else { "ok" },
                            elapsed_ms,
                        )
                        .with_agy_tool(step_obj, name)];
                    }
                    _ => return Vec::new(),
                }
            }
            "result" => {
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
                return vec![PromptTraceEvent::new(
                    if is_err { "error" } else { "done" },
                    if is_err { "Error" } else { "Done" },
                    &text,
                    if is_err { "error" } else { "ok" },
                    result_ms,
                ).with_execution(turn_usage(obj))];
            }
            "error" => {
                let msg = obj
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .or_else(|| obj.get("message"))
                    .map(compact_json_or_str)
                    .unwrap_or_else(|| "error".to_owned());
                return vec![PromptTraceEvent::new(
                    "error",
                    "Error",
                    &msg,
                    "error",
                    elapsed_ms,
                )];
            }
            _ => return Vec::new(),
        }
    }

    if let Some(status) = obj.get("status").and_then(Value::as_str) {
        let upper = status.to_ascii_uppercase();
        if matches!(upper.as_str(), "FAILED" | "ERROR") {
            let detail = extract_result_text_from_obj(obj);
            return vec![PromptTraceEvent::new(
                "error",
                "Error",
                if detail.is_empty() { status } else { &detail },
                "error",
                elapsed_ms,
            )];
        }
        if matches!(upper.as_str(), "SUCCESS" | "OK") {
            let detail = extract_result_text_from_obj(obj);
            return vec![PromptTraceEvent::new(
                "done",
                "Done",
                &detail,
                "ok",
                elapsed_ms,
            ).with_execution(turn_usage(obj))];
        }
    }

    let extracted = extract_result_text_from_obj(obj);
    let fallback = if extracted.is_empty() {
        serde_json::to_string(obj).unwrap_or_default()
    } else {
        extracted
    };
    vec![PromptTraceEvent::new(
        "delta",
        "Output",
        &fallback,
        "running",
        elapsed_ms,
    )]
}

// Only turn-scoped numeric counters. Never copy account limits or arbitrary result fields.
pub(super) fn turn_usage(obj: &Map<String, Value>) -> Value {
    let mut usage = json!({});
    let result = obj.get("result").and_then(Value::as_object);
    if let Some(source) = obj.get("usage").or_else(|| result?.get("usage")) {
        for key in ["input_tokens", "cached_input_tokens", "cache_read_input_tokens",
                    "cache_creation_input_tokens", "cache_read_tokens", "output_tokens", "total_tokens"] {
            if let Some(count) = source.get(key).and_then(Value::as_u64) {
                usage[key] = json!(count);
            }
        }
    }
    if let Some(cost) = obj.get("total_cost_usd").or_else(|| result?.get("total_cost_usd"))
        .and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0)
    {
        usage["cost_usd"] = json!(cost);
    }
    if usage == json!({}) { json!({}) } else { json!({"usage": usage}) }
}
