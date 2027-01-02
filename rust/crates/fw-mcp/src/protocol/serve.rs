//! Concurrent stdio JSON-RPC serving loop with strictly serialized stdout framing.
//!
//! Fast local-only tools run inline on the coordinator thread so sequential local reads/writes
//! stay deterministically ordered. Daemon/HTTP tools (and test handlers) run on a bounded
//! worker pool so `ping` and `notifications/cancelled` are never starved by slow calls.

use super::{
    discovery, is_valid_id, jsonrpc_error, tool_result, McpServer, ServerConfig, ERR_INTERNAL,
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_PARSE,
};
#[cfg(test)]
use super::TestToolHandler;
use crate::compact::{
    bound_tool_answer, omit_empty_metadata, strip_delivery_receipts_in_value,
};
use crate::strict_json::{encode_compact_string, encode_frame, parse_strict_bytes, MAX_REQUEST_JSON_DEPTH};
use crate::tools::{collab_tools, lesson_tools, message_tools};
use fw_core::trace_context::{Hop, Span, TraceContext};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc};

const MAX_INFLIGHT_TOOL_CALLS: usize = 8;
const MAX_PENDING_TOOL_CALLS: usize = 32;

pub(super) struct PreparedToolCall {
    pub(super) id: Value,
    pub(super) config: Arc<ServerConfig>,
    pub(super) tool_name: String,
    pub(super) args_map: Map<String, Value>,
    pub(super) compact_call: bool,
    pub(super) now: f64,
    pub(super) dual: bool,
    pub(super) text_budget: usize,
    pub(super) inline: bool,
    pub(super) parent_trace: Option<TraceContext>,
    #[cfg(test)]
    pub(super) test_handler: Option<TestToolHandler>,
}

pub(super) enum Dispatch {
    Immediate(Option<Value>),
    Deferred(PreparedToolCall),
}

enum ServeEvent {
    Input(io::Result<LineRead>),
    ToolDone(Value),
}

enum LineRead {
    Eof,
    Line(Vec<u8>),
    Oversized,
}

/// Pure local-file tools stay inline on the coordinator thread so consecutive reads and
/// local-store writes stay ordered; HTTP/daemon tools (and custom test tools) run on workers.
pub(super) fn runs_inline(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "usage_status" | "pace_status" | "queue_status" | "usage_history" | "team_gate"
    ) || collab_tools::is_collab_tool(tool_name)
        || lesson_tools::is_lesson_tool(tool_name)
}

pub(super) fn execute_tool_call(task: PreparedToolCall) -> Value {
    let mut trace = Span::start(Hop::Mcp, task.parent_trace.clone());
    trace.set_success(false);
    #[cfg(test)]
    let call_outcome = task
        .test_handler
        .map_or_else(|| super::invoke_tool(&task), |handler| handler(&task.args_map));
    #[cfg(not(test))]
    let call_outcome = super::invoke_tool(&task);
    trace.set_success(call_outcome.as_ref().is_ok_and(|output| !output.is_error));
    let PreparedToolCall {
        id,
        config,
        tool_name,
        args_map,
        compact_call,
        dual,
        text_budget,
        ..
    } = task;
    let opts = &config.compact;
    match call_outcome {
        Ok(output) => {
            let mut payload = output.payload;
            if opts.strip_delivery_receipts {
                strip_delivery_receipts_in_value(&mut payload);
            }
            let explicit_fields = match args_map.get("fields") {
                Some(Value::String(s)) => !s.trim().is_empty(),
                Some(Value::Array(a)) => !a.is_empty(),
                _ => false,
            };
            if opts.omit_empty_metadata && compact_call && !explicit_fields {
                omit_empty_metadata(&tool_name, &mut payload);
            }
            let mut is_error = output.is_error;
            if tool_name == "message_poll" && !is_error {
                let since = args_map.get("since").and_then(Value::as_u64).unwrap_or(0);
                is_error = !message_tools::fit_poll_page(&mut payload, since, text_budget);
            }
            let Ok(text) = encode_compact_string(&payload) else {
                return jsonrpc_error(id, ERR_INTERNAL, "internal error");
            };
            let (text, structured) =
                if collab_tools::is_collab_tool(&tool_name)
                    || lesson_tools::is_lesson_tool(&tool_name)
                {
                    // Collab read tools and Coach lesson tools enforce their own
                    // pagination/char caps and contractually return an explicit error
                    // rather than a truncated JSON envelope; the JSON-RPC frame cap
                    // still applies.
                    (text, payload)
                } else {
                    bound_tool_answer(payload, text, text_budget)
                };
            let frame = tool_result(id, text, dual.then_some(structured), is_error);
            if tool_name == "orchestrator_capabilities"
                && args_map.get("view").is_some_and(|v| v == "summary")
            {
                return discovery::bound_summary(frame, dual);
            }
            frame
        }
        Err(bad) => jsonrpc_error(id, ERR_INVALID_PARAMS, &bad.0),
    }
}

fn spawn_tool_worker<'scope, 'env>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    tx: mpsc::SyncSender<ServeEvent>,
    task: PreparedToolCall,
) -> Result<(), Value> {
    let fallback_id = task.id.clone();
    std::thread::Builder::new()
        .spawn_scoped(scope, move || {
            let response = match catch_unwind(AssertUnwindSafe(|| execute_tool_call(task))) {
                Ok(frame) => frame,
                Err(_) => {
                    eprintln!("fw-mcp: internal panic recovered");
                    jsonrpc_error(fallback_id, ERR_INTERNAL, "internal error")
                }
            };
            let _ = tx.send(ServeEvent::ToolDone(response));
        })
        .map(|_| ())
        .map_err(|_| {
            eprintln!("fw-mcp: failed to spawn tool worker");
            jsonrpc_error(Value::Null, ERR_INTERNAL, "tool worker unavailable")
        })
}

fn fallback_id_of(resp: &Value) -> Value {
    resp.as_object()
        .and_then(|o| o.get("id"))
        .filter(|v| is_valid_id(v))
        .cloned()
        .unwrap_or(Value::Null)
}

fn write_response<W: Write>(writer: &mut W, resp: &Value, max_output: usize) -> io::Result<bool> {
    write_safe_frame(writer, resp, fallback_id_of(resp), max_output)
}

impl McpServer {
    /// Serve newline-delimited JSON-RPC 2.0 frames from `reader` to `writer` until clean EOF.
    ///
    /// Guarantees:
    /// - Strictly bounded input line reads (`max_line_bytes`).
    /// - Strictly bounded output frames (`max_output_bytes`).
    /// - Serialized single-thread stdout framing (never interleaves JSON lines).
    /// - Responsive `ping` and `notifications/cancelled` during slow daemon/HTTP tool calls.
    /// - Panic isolation and fail-closed `-32603` error envelopes (never leaks secrets).
    /// - Clean drain of in-flight tool calls on stdin EOF, and stop on stdout `BrokenPipe`.
    pub fn serve<R: BufRead + Send, W: Write>(
        &mut self,
        mut reader: R,
        mut writer: W,
    ) -> io::Result<()> {
        let max_line = self.config.max_line_bytes.max(128);
        let max_output = self.config.max_output_bytes.max(256);
        let (tx, rx) = mpsc::sync_channel::<ServeEvent>(MAX_INFLIGHT_TOOL_CALLS + 4);
        let mut inflight = 0usize;
        let mut pending: VecDeque<PreparedToolCall> = VecDeque::new();
        let mut eof = false;

        std::thread::scope(|scope| {
            let reader_tx = tx.clone();
            let reader_spawned = std::thread::Builder::new().spawn_scoped(scope, move || loop {
                let next = read_bounded_line(&mut reader, max_line);
                let stop = matches!(next, Ok(LineRead::Eof) | Err(_));
                if reader_tx.send(ServeEvent::Input(next)).is_err() || stop {
                    break;
                }
            });
            if reader_spawned.is_err() {
                return Err(io::Error::other("failed to start mcp stdin reader"));
            }

            while !eof || inflight > 0 || !pending.is_empty() {
                let event = match rx.recv() {
                    Ok(ev) => ev,
                    Err(_) => break,
                };
                match event {
                    ServeEvent::ToolDone(frame) => {
                        inflight = inflight.saturating_sub(1);
                        if !write_response(&mut writer, &frame, max_output)? {
                            pending.clear();
                            drop(rx);
                            return Ok(());
                        }
                        while inflight < MAX_INFLIGHT_TOOL_CALLS {
                            let Some(next_task) = pending.pop_front() else {
                                break;
                            };
                            let err_id = next_task.id.clone();
                            match spawn_tool_worker(scope, tx.clone(), next_task) {
                                Ok(()) => inflight += 1,
                                Err(mut err_frame) => {
                                    err_frame["id"] = err_id;
                                    if !write_response(&mut writer, &err_frame, max_output)? {
                                        pending.clear();
                                        drop(rx);
                                        return Ok(());
                                    }
                                }
                            }
                        }
                    }
                    ServeEvent::Input(Err(err)) => {
                        if inflight == 0 && pending.is_empty() {
                            return Err(err);
                        }
                        eof = true;
                    }
                    ServeEvent::Input(Ok(LineRead::Eof)) => {
                        eof = true;
                    }
                    ServeEvent::Input(Ok(LineRead::Oversized)) => {
                        let resp =
                            jsonrpc_error(Value::Null, ERR_INVALID_REQUEST, "request too large");
                        if !write_safe_frame(&mut writer, &resp, Value::Null, max_output)? {
                            pending.clear();
                            drop(rx);
                            return Ok(());
                        }
                    }
                    ServeEvent::Input(Ok(LineRead::Line(raw_line))) => {
                        if raw_line.iter().all(|b| b.is_ascii_whitespace()) {
                            continue;
                        }
                        let dispatch = match parse_strict_bytes(&raw_line, MAX_REQUEST_JSON_DEPTH) {
                            Err(_) => Dispatch::Immediate(Some(jsonrpc_error(
                                Value::Null,
                                ERR_PARSE,
                                "parse error",
                            ))),
                            Ok(msg) => {
                                let fallback_id = fallback_id_of(&msg);
                                match catch_unwind(AssertUnwindSafe(|| self.dispatch_value(msg))) {
                                    Ok(d) => d,
                                    Err(_) => {
                                        eprintln!("fw-mcp: internal panic recovered");
                                        Dispatch::Immediate(Some(jsonrpc_error(
                                            fallback_id,
                                            ERR_INTERNAL,
                                            "internal error",
                                        )))
                                    }
                                }
                            }
                        };

                        match dispatch {
                            Dispatch::Immediate(Some(resp)) => {
                                if !write_response(&mut writer, &resp, max_output)? {
                                    pending.clear();
                                    drop(rx);
                                    return Ok(());
                                }
                            }
                            Dispatch::Immediate(None) => {}
                            Dispatch::Deferred(task) => {
                                if task.inline {
                                    let fallback_id = task.id.clone();
                                    let resp = match catch_unwind(AssertUnwindSafe(|| {
                                        execute_tool_call(task)
                                    })) {
                                        Ok(frame) => frame,
                                        Err(_) => {
                                            eprintln!("fw-mcp: internal panic recovered");
                                            jsonrpc_error(
                                                fallback_id,
                                                ERR_INTERNAL,
                                                "internal error",
                                            )
                                        }
                                    };
                                    if !write_response(&mut writer, &resp, max_output)? {
                                        pending.clear();
                                        drop(rx);
                                        return Ok(());
                                    }
                                } else if inflight < MAX_INFLIGHT_TOOL_CALLS {
                                    let err_id = task.id.clone();
                                    match spawn_tool_worker(scope, tx.clone(), task) {
                                        Ok(()) => inflight += 1,
                                        Err(mut err_frame) => {
                                            err_frame["id"] = err_id;
                                            if !write_response(&mut writer, &err_frame, max_output)?
                                            {
                                                pending.clear();
                                                drop(rx);
                                                return Ok(());
                                            }
                                        }
                                    }
                                } else if pending.len() < MAX_PENDING_TOOL_CALLS {
                                    pending.push_back(task);
                                } else {
                                    let err = jsonrpc_error(
                                        task.id,
                                        ERR_INTERNAL,
                                        "too many concurrent tool calls",
                                    );
                                    if !write_response(&mut writer, &err, max_output)? {
                                        pending.clear();
                                        drop(rx);
                                        return Ok(());
                                    }
                                }
                            }
                        }

                        if std::mem::take(&mut self.list_changed)
                            && !write_safe_frame(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }),
                                Value::Null,
                                max_output,
                            )?
                        {
                            pending.clear();
                            drop(rx);
                            return Ok(());
                        }
                    }
                }
            }
            Ok(())
        })
    }
}

fn write_safe_frame<W: Write>(
    writer: &mut W,
    response: &Value,
    fallback_id: Value,
    max_output: usize,
) -> io::Result<bool> {
    let frame = match encode_frame(response, max_output) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("fw-mcp: response framing failed or exceeded limit");
            let err_with_id = jsonrpc_error(fallback_id, ERR_INTERNAL, "internal error");
            match encode_frame(&err_with_id, max_output) {
                Ok(bytes) => bytes,
                Err(_) => {
                    let err_null = jsonrpc_error(Value::Null, ERR_INTERNAL, "internal error");
                    encode_frame(&err_null, usize::MAX).expect("minimal error frame must encode")
                }
            }
        }
    };

    match writer.write_all(&frame).and_then(|()| writer.flush()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e),
    }
}

/// Read one `\n`-delimited line from `reader` without allocating more than `max_bytes`.
fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<LineRead> {
    let mut buf = Vec::new();
    let mut oversized = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() && !oversized {
                return Ok(LineRead::Eof);
            }
            return Ok(if oversized {
                LineRead::Oversized
            } else {
                LineRead::Line(buf)
            });
        }

        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if !oversized {
                if buf.len().saturating_add(take) > max_bytes {
                    oversized = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&available[..take]);
                }
            }
            reader.consume(take);
            return Ok(if oversized {
                LineRead::Oversized
            } else {
                LineRead::Line(buf)
            });
        }

        let len = available.len();
        if !oversized {
            if buf.len().saturating_add(len) > max_bytes {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
}
