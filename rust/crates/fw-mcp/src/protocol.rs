//! Native stdio JSON-RPC 2.0 MCP server protocol implementation.

use crate::compact::{
    apply_compact_defaults, bound_tool_answer, is_compact_call, omit_empty_metadata,
    strip_delivery_receipts_in_value, CompactOptions,
};
use crate::sources::{read_bytes, MAX_SOURCE_BYTES};
use crate::strict_json::{
    contains_nul, encode_compact_string, encode_frame, parse_strict_bytes, redact_secrets,
    MAX_FILE_JSON_DEPTH, MAX_OUTPUT_FRAME_BYTES, MAX_REQUEST_JSON_DEPTH,
};
use crate::tool_exposure::{
    tool_call_descriptor, tool_search_descriptor, unwrap_proxy_call, SearchableTool, ToolExposure,
    ToolExposureMode, TOOL_CALL, TOOL_SEARCH,
};
use crate::tool_profile::ToolProfile;
use crate::tools::{
    call_tool_with_context, collab_tools, lesson_tools, list_tools_with_context, message_tools,
    permission_gate, raw_tool_descriptor_with_context,
};
#[cfg(test)]
use crate::tools::{BadArguments, ToolOutput};
#[cfg(test)]
type TestToolHandler = fn(&Map<String, Value>) -> Result<ToolOutput, BadArguments>;
use fw_core::{
    arg_coercion::coerce_tool_args_map,
    schema_sanitizer::sanitize_mcp_tool_descriptor,
};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
pub const DEFAULT_SERVER_NAME: &str = "fw";
pub const SERVER_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-read-only");
pub const DEFAULT_MAX_LINE_BYTES: usize = 1 << 20; // 1 MiB
pub const MAX_CANCELLED_TRACKED: usize = 256;
const INLINE_TOOL_FRAME_BYTES: usize = 10_000;
const STDIO_SESSION: &str = "stdio";

pub const ERR_PARSE: i64 = -32700;
pub const ERR_INVALID_REQUEST: i64 = -32600;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
/// The usage view's `initialize` instructions (unchanged without `--collab-file`).
pub const USAGE_INSTRUCTIONS: &str =
    "Read-only Fleet Watch usage view. Unknown is never reported as 0. \
     Use orchestrator_capabilities(view=\"summary\") for routing, full (default) for schemas.";
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL: i64 = -32603;

/// Runtime configuration for the Fleet Watch MCP server.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub skill_dir: PathBuf,
    pub queue_file: Option<PathBuf>,
    /// Agent-collab channel for the read-only collab tools; `None` (default) lists none of them.
    pub collab_file: Option<PathBuf>,
    /// Optional pinned Roster prefix (`--agent PREFIX`) authorizing `lesson_propose` / `lesson_verify`.
    pub pinned_agent: Option<String>,
    pub server_name: String,
    pub max_line_bytes: usize,
    pub max_output_bytes: usize,
    /// Optional fixed clock (Unix seconds) for deterministic testing.
    pub fixed_now: Option<f64>,
    /// Token-efficiency switches for `tools/call` answers.
    pub compact: CompactOptions,
    /// Tool disclosure mode (defaults to `DeferredProxy`; `--eager-tools` opts out to `Eager`).
    pub exposure_mode: ToolExposureMode,
    /// Role scope for the catalog; tools outside it are neither listed nor callable.
    pub tool_profile: ToolProfile,
    /// Caller's `FW_PERMISSION_MODE`. `None` means no limit was set for this session.
    pub permission_mode: Option<String>,
}

impl ServerConfig {
    pub fn new(skill_dir: PathBuf) -> Self {
        Self {
            skill_dir,
            queue_file: None,
            collab_file: None,
            pinned_agent: None,
            server_name: DEFAULT_SERVER_NAME.to_owned(),
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
            max_output_bytes: MAX_OUTPUT_FRAME_BYTES,
            fixed_now: None,
            compact: CompactOptions::default(),
            exposure_mode: ToolExposureMode::default(),
            tool_profile: ToolProfile::default(),
            permission_mode: permission_gate::mode_from_env(),
        }
    }

    /// Build a config opted out into eager full-catalog mode (`--eager-tools`).
    pub fn eager(skill_dir: PathBuf) -> Self {
        Self {
            exposure_mode: ToolExposureMode::Eager,
            ..Self::new(skill_dir)
        }
    }
}

/// Recorded cancellation notice from `notifications/cancelled`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelledNotice {
    pub request_id: String,
    pub reason: Option<String>,
}

/// Stateful stdio session with a bounded cancellation log and optional tool discovery.
pub struct McpServer {
    config: ServerConfig,
    cancelled: VecDeque<CancelledNotice>,
    exposure: ToolExposure,
    list_changed: bool,
    #[cfg(test)]
    test_tools: Vec<(Value, TestToolHandler)>,
}

impl McpServer {
    pub fn new(config: ServerConfig) -> Self {
        Self {
            config,
            cancelled: VecDeque::new(),
            exposure: ToolExposure::new(),
            list_changed: false,
            #[cfg(test)]
            test_tools: Vec::new(),
        }
    }

    #[cfg(test)]
    fn register_test_tool(&mut self, raw_descriptor: Value, handler: TestToolHandler) {
        self.test_tools.push((raw_descriptor, handler));
    }

    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    pub fn cancelled_notices(&self) -> &VecDeque<CancelledNotice> {
        &self.cancelled
    }

    /// `initialize` instructions; the collab text is added only with a configured channel.
    fn instructions(&self) -> String {
        let mut text = USAGE_INSTRUCTIONS.to_owned();
        if self.config.collab_file.is_some() {
            text.push_str(&collab_tools::instructions(&self.config.skill_dir));
        }
        text
    }

    /// Whether this session lists the tool: inside the role profile, and not hidden from a
    /// caller limited to reading.
    fn exposes(&self, descriptor: &Value) -> bool {
        self.config.tool_profile.allows(descriptor)
            && (!permission_gate::read_only_catalog(self.config.permission_mode.as_deref())
                || permission_gate::open_to_limited_callers(descriptor))
    }

    fn tool_catalog(&self) -> Vec<Value> {
        let mut catalog = list_tools_with_context(
            &self.config.skill_dir,
            self.config.collab_file.as_deref(),
            self.config.pinned_agent.as_deref(),
        );
        catalog.retain(|tool| self.exposes(tool));
        if !self.config.compact.compact_default {
            for tool in &mut catalog {
                if matches!(tool["name"].as_str(), Some("queue_status" | "usage_history")) {
                    tool["inputSchema"]["properties"]["format"]["default"] = json!("full");
                }
            }
        }
        #[cfg(test)]
        let catalog = {
            let mut catalog = catalog;
            for (raw_desc, _) in &self.test_tools {
                if self.exposes(raw_desc) {
                    catalog.push(sanitize_mcp_tool_descriptor(raw_desc));
                }
            }
            catalog
        };
        catalog
    }

    fn raw_tool_descriptor(&self, tool_name: &str) -> Option<Value> {
        #[cfg(test)]
        if let Some((raw_desc, _)) = self
            .test_tools
            .iter()
            .find(|(desc, _)| desc["name"] == tool_name)
        {
            return self.exposes(raw_desc).then(|| raw_desc.clone());
        }
        let descriptor = raw_tool_descriptor_with_context(
            tool_name,
            &self.config.skill_dir,
            self.config.collab_file.as_deref(),
            self.config.pinned_agent.as_deref(),
        )?;
        self.exposes(&descriptor).then_some(descriptor)
    }

    fn deferred_tool_page(&self, id: Value, cursor: Option<&Value>) -> Value {
        let mode = self.config.exposure_mode;
        let mut tools: Vec<_> = self
            .tool_catalog()
            .into_iter()
            .filter(|t| t["name"].as_str().is_some_and(|n| self.exposure.is_listed(STDIO_SESSION, n, mode)))
            .collect();
        tools.push(sanitize_mcp_tool_descriptor(&tool_search_descriptor(mode)));
        if mode == ToolExposureMode::DeferredProxy {
            tools.push(sanitize_mcp_tool_descriptor(&tool_call_descriptor()));
            return jsonrpc_result(id, json!({ "tools": tools }));
        }
        let start = match cursor {
            None => 0,
            Some(cursor) => match cursor.as_str().and_then(|s| s.parse::<usize>().ok()) {
                Some(index) if index < tools.len() => index,
                _ => return jsonrpc_error(id, ERR_INVALID_PARAMS, "invalid cursor"),
            },
        };
        let mut page = Vec::new();
        let mut last_frame = None;
        for (index, tool) in tools.iter().enumerate().skip(start) {
            page.push(tool);
            let mut result = json!({ "tools": page });
            if index + 1 < tools.len() {
                result["nextCursor"] = json!((index + 1).to_string());
            }
            let frame = jsonrpc_result(id.clone(), result);
            if !fits_inline(&frame) {
                break;
            }
            last_frame = Some(frame);
        }
        last_frame.unwrap_or_else(|| jsonrpc_error(id, ERR_INTERNAL, "tool descriptor exceeds inline budget"))
    }

    fn search_tools(&mut self, id: Value, args: &Map<String, Value>) -> Value {
        let Some(query) = args.get("query").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
            return jsonrpc_error(id, ERR_INVALID_PARAMS, "query must be a non-empty string");
        };
        if args.len() != 1 {
            return jsonrpc_error(id, ERR_INVALID_PARAMS, "unknown tool_search argument");
        }
        let catalog: Vec<_> = self.tool_catalog().into_iter().filter_map(|tool| {
            Some(SearchableTool {
                name: tool["name"].as_str()?.to_owned(),
                description: tool["description"].as_str()?.to_owned(),
                input_schema: tool["inputSchema"].clone(),
                enabled: true,
            })
        }).collect();
        let outcome = self
            .exposure
            .search(STDIO_SESSION, query, self.config.exposure_mode, &catalog);
        self.list_changed |= outcome.list_changed;
        let matches: Vec<_> = outcome.tools.iter().map(|tool| tool.to_json()).collect();
        let answer = |payload: Value| {
            let structured = self.config.compact.dual_output;
            tool_result(id.clone(), payload.to_string(), structured.then_some(payload), false)
        };
        let mut frame = answer(json!({ "tools": matches }));
        if !fits_inline(&frame) {
            // Keep the JSON valid if quoting descriptions expands the content.
            let names: Vec<_> = outcome.tools.iter().map(|tool| &tool.name).collect();
            frame = answer(json!({ "tools": names.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>() }));
        }
        if fits_inline(&frame) {
            frame
        } else {
            jsonrpc_error(id, ERR_INVALID_REQUEST, "request id exceeds inline budget")
        }
    }

    fn now_secs(&self) -> f64 {
        if let Some(fixed) = self.config.fixed_now {
            return fixed;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    /// Handle one parsed JSON-RPC message. Returns `Some(response)` for requests or protocol
    /// errors, and `None` for valid notifications (including `notifications/cancelled`).
    pub fn handle_value(&mut self, message: Value) -> Option<Value> {
        let Some(obj) = message.as_object() else {
            return Some(jsonrpc_error(
                Value::Null,
                ERR_INVALID_REQUEST,
                "invalid request: expected one JSON object (batches are not supported)",
            ));
        };

        let has_id = obj.contains_key("id");
        let id_val = obj.get("id").cloned().unwrap_or(Value::Null);
        if has_id && !is_valid_id(&id_val) {
            return Some(jsonrpc_error(
                Value::Null,
                ERR_INVALID_REQUEST,
                "invalid request: id must be a string or an integer",
            ));
        }

        let version_ok = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
        let method = obj.get("method").and_then(Value::as_str);
        if !version_ok || method.is_none() || method.is_some_and(|m| m.contains('\0')) {
            return Some(jsonrpc_error(
                if has_id { id_val } else { Value::Null },
                ERR_INVALID_REQUEST,
                "invalid request",
            ));
        }
        let method = method.unwrap();

        // Notifications have no `id` field and MUST NOT produce a JSON-RPC response.
        if !has_id {
            if method == "notifications/cancelled" {
                self.record_cancellation(obj.get("params"));
            }
            return None;
        }

        let params_map = match obj.get("params") {
            None => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => {
                return Some(jsonrpc_error(
                    id_val,
                    ERR_INVALID_PARAMS,
                    "params must be an object",
                ));
            }
        };

        if contains_nul(&Value::Object(params_map.clone())) {
            return Some(jsonrpc_error(
                id_val,
                ERR_INVALID_PARAMS,
                "params hold NUL or text that is not valid UTF-8",
            ));
        }

        match method {
            "initialize" => {
                let asked = params_map.get("protocolVersion").and_then(Value::as_str);
                let version = asked
                    .filter(|v| PROTOCOL_VERSIONS.contains(v))
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                Some(jsonrpc_result(
                    id_val,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {
                            "tools": {
                                "listChanged": self.config.exposure_mode == ToolExposureMode::Deferred
                            }
                        },
                        "serverInfo": {
                            "name": self.config.server_name,
                            "version": SERVER_VERSION
                        },
                        "instructions": self.instructions()
                    }),
                ))
            }
            "ping" => Some(jsonrpc_result(id_val, json!({}))),
            "tools/list" => {
                let frame = match self.config.exposure_mode {
                    ToolExposureMode::Eager => {
                        jsonrpc_result(id_val, json!({ "tools": self.tool_catalog() }))
                    }
                    ToolExposureMode::Deferred | ToolExposureMode::DeferredProxy => {
                        self.deferred_tool_page(id_val, params_map.get("cursor"))
                    }
                };
                Some(frame)
            }
            "tools/call" => {
                use fw_core::trace_context::{Hop, Span, TraceContext};
                let meta = params_map.get("_meta");
                let field = |key: &str| meta?.get(key)?.as_str();
                let parent = match field("traceparent") {
                    Some(value) => TraceContext::parse(value, field("tracestate").unwrap_or_default()),
                    None => TraceContext::from_env(),
                };
                let mut trace = Span::start(Hop::Mcp, parent);
                trace.set_success(false);
                let Some(requested_name) = params_map.get("name").and_then(Value::as_str) else {
                    return Some(jsonrpc_error(id_val, ERR_INVALID_PARAMS, "unknown tool"));
                };
                let mut args_map = match params_map.get("arguments") {
                    None => Map::new(),
                    Some(Value::Object(m)) => m.clone(),
                    Some(_) => {
                        return Some(jsonrpc_error(
                            id_val,
                            ERR_INVALID_PARAMS,
                            "arguments must be an object",
                        ));
                    }
                };
                let mode = self.config.exposure_mode;
                if mode != ToolExposureMode::Eager && requested_name == TOOL_SEARCH {
                    return Some(self.search_tools(id_val, &args_map));
                }
                let (tool_name, proxied) =
                    if mode == ToolExposureMode::DeferredProxy && requested_name == TOOL_CALL {
                        match unwrap_proxy_call(&mut args_map) {
                            Ok(target) => (target, true),
                            Err(msg) => return Some(jsonrpc_error(id_val, ERR_INVALID_PARAMS, msg)),
                        }
                    } else {
                        (requested_name.to_owned(), false)
                    };
                let tool_name = tool_name.as_str();
                let raw_descriptor = self.raw_tool_descriptor(tool_name);
                if (self.config.tool_profile != ToolProfile::Implementation || proxied)
                    && raw_descriptor.is_none()
                {
                    return Some(jsonrpc_error(id_val, ERR_INVALID_PARAMS, "unknown tool"));
                }
                if mode == ToolExposureMode::Deferred
                    && (!self.exposure.is_listed(STDIO_SESSION, tool_name, mode)
                        || raw_descriptor.is_none())
                {
                    return Some(jsonrpc_error(id_val, ERR_INVALID_PARAMS, "unknown tool"));
                }
                if let Some(raw_schema) =
                    raw_descriptor.as_ref().and_then(|tool| tool.get("inputSchema"))
                {
                    args_map = coerce_tool_args_map(raw_schema, &args_map);
                    // Coercion parses JSON-encoded strings, so escaped NULs only appear now.
                    if args_map
                        .iter()
                        .any(|(key, value)| key.contains('\0') || contains_nul(value))
                    {
                        return Some(jsonrpc_error(
                            id_val,
                            ERR_INVALID_PARAMS,
                            "params hold NUL or text that is not valid UTF-8",
                        ));
                    }
                }
                let opts = &self.config.compact;
                if opts.compact_default {
                    apply_compact_defaults(tool_name, &mut args_map);
                }
                let compact_call = is_compact_call(tool_name, &args_map);
                let now = self.now_secs();
                let dual = opts.dual_output
                    || raw_descriptor.as_ref().is_some_and(|tool| tool["outputSchema"].is_object());
                // Serialized JSON can double when escaped as text. Only dual output needs
                // another copy. Include the actual id, envelope and newline in both budgets.
                let empty = tool_result(id_val.clone(), String::new(), dual.then_some(Value::Null), false);
                let framing = empty.to_string().len() + 1;
                let frame_budget = self.config.max_output_bytes.saturating_sub(framing)
                    / if dual { 3 } else { 2 };
                let text_budget = opts.max_tool_text_bytes.min(frame_budget);
                let dispatch = || call_tool_with_context(
                    tool_name,
                    &args_map,
                    &self.config.skill_dir,
                    self.config.queue_file.as_deref(),
                    self.config.collab_file.as_deref(),
                    self.config.pinned_agent.as_deref(),
                    now,
                    self.config.permission_mode.as_deref(),
                    text_budget,
                );
                #[cfg(test)]
                let call_outcome = self.test_tools.iter()
                    .find(|(desc, _)| desc["name"] == tool_name)
                    .map_or_else(dispatch, |(_, handler)| handler(&args_map));
                #[cfg(not(test))]
                let call_outcome = dispatch();
                trace.set_success(call_outcome.as_ref().is_ok_and(|output| !output.is_error));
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
                            omit_empty_metadata(tool_name, &mut payload);
                        }
                        let mut is_error = output.is_error;
                        if tool_name == "message_poll" && !is_error {
                            let since = args_map.get("since").and_then(Value::as_u64).unwrap_or(0);
                            is_error = !message_tools::fit_poll_page(&mut payload, since, text_budget);
                        }
                        let Ok(text) = encode_compact_string(&payload) else {
                            return Some(jsonrpc_error(id_val, ERR_INTERNAL, "internal error"));
                        };
                        let (text, structured) =
                            if collab_tools::is_collab_tool(tool_name)
                                || lesson_tools::is_lesson_tool(tool_name)
                            {
                                // Collab read tools and Coach lesson tools enforce their own
                                // pagination/char caps and contractually return an explicit error
                                // rather than a truncated JSON envelope; the JSON-RPC frame cap
                                // still applies.
                                (text, payload)
                            } else {
                                bound_tool_answer(payload, text, text_budget)
                            };
                        Some(tool_result(id_val, text, dual.then_some(structured), is_error))
                    }
                    Err(bad) => Some(jsonrpc_error(id_val, ERR_INVALID_PARAMS, &bad.0)),
                }
            }
            _ => Some(jsonrpc_error(
                id_val,
                ERR_METHOD_NOT_FOUND,
                "method not found",
            )),
        }
    }

    fn record_cancellation(&mut self, params: Option<&Value>) {
        let Some(obj) = params.and_then(Value::as_object) else {
            return;
        };
        let id_str = match obj.get("requestId") {
            Some(Value::String(s)) if !s.contains('\0') && s.len() <= 128 => s.clone(),
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.to_string(),
            _ => return,
        };
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .filter(|s| !s.contains('\0'))
            .map(|s| s.chars().take(200).collect());
        if self.cancelled.len() >= MAX_CANCELLED_TRACKED {
            self.cancelled.pop_front();
        }
        self.cancelled.push_back(CancelledNotice {
            request_id: id_str,
            reason,
        });
    }

    /// Serve newline-delimited JSON-RPC 2.0 frames from `reader` to `writer` until clean EOF.
    ///
    /// Guarantees:
    /// - Strictly bounded input line reads (`max_line_bytes`).
    /// - Strictly bounded output frames (`max_output_bytes`).
    /// - Panic isolation and fail-closed `-32603` error envelopes (never leaks secrets).
    /// - Clean shutdown on stdin EOF or stdout `BrokenPipe`.
    pub fn serve<R: BufRead, W: Write>(&mut self, mut reader: R, mut writer: W) -> io::Result<()> {
        let max_line = self.config.max_line_bytes.max(128);
        let max_output = self.config.max_output_bytes.max(256);

        loop {
            match read_bounded_line(&mut reader, max_line)? {
                LineRead::Eof => return Ok(()),
                LineRead::Oversized => {
                    let resp = jsonrpc_error(Value::Null, ERR_INVALID_REQUEST, "request too large");
                    if !write_safe_frame(&mut writer, &resp, Value::Null, max_output)? {
                        return Ok(());
                    }
                }
                LineRead::Line(raw_line) => {
                    if raw_line.iter().all(|b| b.is_ascii_whitespace()) {
                        continue;
                    }
                    let (parsed, parse_err) = match parse_strict_bytes(&raw_line, MAX_REQUEST_JSON_DEPTH) {
                        Ok(val) => (Some(val), None),
                        Err(_) => (
                            None,
                            Some(jsonrpc_error(Value::Null, ERR_PARSE, "parse error")),
                        ),
                    };

                    let response = if let Some(err_resp) = parse_err {
                        Some(err_resp)
                    } else {
                        let msg = parsed.unwrap();
                        let fallback_id = msg
                            .as_object()
                            .and_then(|o| o.get("id"))
                            .filter(|v| is_valid_id(v))
                            .cloned()
                            .unwrap_or(Value::Null);
                        match catch_unwind(AssertUnwindSafe(|| self.handle_value(msg))) {
                            Ok(resp) => resp,
                            Err(_) => {
                                eprintln!("fw-mcp: internal panic recovered");
                                Some(jsonrpc_error(fallback_id, ERR_INTERNAL, "internal error"))
                            }
                        }
                    };

                    if let Some(resp) = response {
                        let id_fallback = resp
                            .as_object()
                            .and_then(|o| o.get("id"))
                            .filter(|v| is_valid_id(v))
                            .cloned()
                            .unwrap_or(Value::Null);
                        if !write_safe_frame(&mut writer, &resp, id_fallback, max_output)? {
                            return Ok(());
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
                        return Ok(());
                    }
                }
            }
        }
    }
}

fn fits_inline(frame: &Value) -> bool {
    serde_json::to_vec(frame).is_ok_and(|bytes| bytes.len() < INLINE_TOOL_FRAME_BYTES)
}

fn is_valid_id(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.contains('\0'),
        Value::Number(n) => n.is_i64() || n.is_u64(),
        _ => false,
    }
}

pub fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": redact_secrets(message)
        }
    })
}

pub fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn tool_result(id: Value, text: String, structured: Option<Value>, is_error: bool) -> Value {
    // Move the payloads into the frame without copying them through json!.
    let mut frame = jsonrpc_result(id, json!({
        "content": [{ "type": "text", "text": null }]
    }));
    frame["result"]["content"][0]["text"] = Value::String(text);
    if let Some(payload) = structured {
        frame["result"]["structuredContent"] = payload;
    }
    frame["result"]["isError"] = Value::Bool(is_error);
    frame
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

enum LineRead {
    Eof,
    Line(Vec<u8>),
    Oversized,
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

/// Read startup-only JSON `--sources-config` safely (expects `{ "queue_file"?: "<abs path>" }`).
/// Diagnostics never echo file contents.
pub fn load_sources_config(path: &Path) -> Result<Option<PathBuf>, String> {
    let path_str = path.to_string_lossy();
    if path_str.contains('\0') || !path.is_absolute() {
        return Err("absolute sources-config path required".to_owned());
    }
    let read = read_bytes(path, None, MAX_SOURCE_BYTES);
    let Some(raw) = read.bytes else {
        return Err(format!("sources-config {}", read.state.as_str()));
    };
    let val = parse_strict_bytes(&raw, MAX_FILE_JSON_DEPTH)
        .map_err(|_| "sources-config invalid JSON object".to_owned())?;
    let Some(obj) = val.as_object() else {
        return Err("sources-config expected object with only queue_file".to_owned());
    };
    if obj.keys().any(|k| k != "queue_file") {
        return Err("sources-config expected object with only queue_file".to_owned());
    }
    let Some(qf) = obj.get("queue_file") else {
        return Ok(None);
    };
    let Some(s) = qf.as_str() else {
        return Err("sources-config queue_file must be an absolute path".to_owned());
    };
    if s.contains('\0') {
        return Err("sources-config queue_file must be an absolute path".to_owned());
    }
    let qpath = PathBuf::from(s);
    if !qpath.is_absolute() {
        return Err("sources-config queue_file must be an absolute path".to_owned());
    }
    Ok(Some(qpath))
}

#[cfg(test)]
mod tests;
