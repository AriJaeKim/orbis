//! Wire budgets include the JSON-RPC envelope, escaped text, structured copy and newline.
use super::{
    fits_inline, jsonrpc_error, jsonrpc_result, tool_result, McpServer, ERR_INTERNAL,
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST,
};
use crate::strict_json::encode_frame;
use crate::tool_exposure::{
    tool_call_descriptor, tool_search_descriptor, SearchableTool, ToolExposureMode,
};
use crate::tools::MAX_SUMMARY_BYTES;
use fw_core::schema_sanitizer::sanitize_mcp_tool_descriptor;
use serde_json::{json, Map, Value};

const MAX_PROXY_LIST_BYTES: usize = 700;
const STDIO_SESSION: &str = "stdio";

fn bounded(frame: Value, limit: usize) -> Value {
    if encode_frame(&frame, limit).is_ok() {
        return frame;
    }
    let error = jsonrpc_error(
        frame["id"].clone(),
        ERR_INVALID_REQUEST,
        "request id exceeds wire budget",
    );
    if encode_frame(&error, limit).is_ok() {
        error
    } else {
        jsonrpc_error(
            Value::Null,
            ERR_INVALID_REQUEST,
            "request id exceeds wire budget",
        )
    }
}

pub(super) fn bound_summary(frame: Value, dual: bool) -> Value {
    if encode_frame(&frame, MAX_SUMMARY_BYTES).is_ok() {
        return frame;
    }
    // Keep routing data intact. The caller can opt into the full response.
    let error = json!({"ok": false, "reason": "summary_too_large_use_full"});
    bounded(
        tool_result(
            frame["id"].clone(),
            error.to_string(),
            dual.then_some(error),
            true,
        ),
        MAX_SUMMARY_BYTES,
    )
}

impl McpServer {
    pub(super) fn deferred_tool_page(&self, id: Value, cursor: Option<&Value>) -> Value {
        let mode = self.config.exposure_mode;
        let search = sanitize_mcp_tool_descriptor(&tool_search_descriptor(mode));
        if mode == ToolExposureMode::DeferredProxy {
            // Both workers and orchestrators use the same fixed discovery pair.
            // Do not load the catalog or read per-tool configuration at startup.
            let call = sanitize_mcp_tool_descriptor(&tool_call_descriptor());
            let frame = jsonrpc_result(id, json!({"tools": [search, call]}));
            return bounded(frame, MAX_PROXY_LIST_BYTES);
        }
        let mut tools = self.tool_catalog();
        tools.retain(|t| {
            t["name"]
                .as_str()
                .is_some_and(|n| self.exposure.is_listed(STDIO_SESSION, n, mode))
        });
        tools.push(search);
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
        last_frame.unwrap_or_else(|| {
            jsonrpc_error(id, ERR_INTERNAL, "tool descriptor exceeds inline budget")
        })
    }

    pub(super) fn search_tools(&mut self, id: Value, args: &Map<String, Value>) -> Value {
        let Some(query) = args
            .get("query")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return jsonrpc_error(id, ERR_INVALID_PARAMS, "query must be a non-empty string");
        };
        if args.keys().any(|key| key != "query" && key != "detail") {
            return jsonrpc_error(id, ERR_INVALID_PARAMS, "unknown tool_search argument");
        }
        let detail = match args.get("detail") {
            None => None,
            Some(Value::String(value)) if matches!(value.as_str(), "signature" | "full") => {
                Some(value.as_str())
            }
            _ => return jsonrpc_error(id, ERR_INVALID_PARAMS, "detail must be signature or full"),
        };
        let catalog: Vec<_> = self
            .tool_catalog()
            .into_iter()
            .filter_map(|tool| {
                Some(SearchableTool {
                    name: tool["name"].as_str()?.to_owned(),
                    description: tool["description"].as_str()?.to_owned(),
                    input_schema: tool["inputSchema"].clone(),
                    enabled: true,
                })
            })
            .collect();
        let outcome = self.exposure.search_with_detail(
            STDIO_SESSION,
            query,
            self.config.exposure_mode,
            &catalog,
            detail,
            self.config.compact.dual_output,
        );
        self.list_changed |= outcome.list_changed;
        // A long request id can still consume the spare framing allowance.
        let mut matches: Vec<_> = outcome.tools.iter().map(|tool| tool.to_json()).collect();
        loop {
            let payload = json!({"tools": matches});
            let frame = tool_result(
                id.clone(),
                payload.to_string(),
                self.config.compact.dual_output.then_some(payload),
                false,
            );
            if fits_inline(&frame) {
                return frame;
            }
            if matches.len() <= 1 {
                return jsonrpc_error(
                    id,
                    ERR_INVALID_REQUEST,
                    "search result exceeds inline budget",
                );
            }
            matches.pop();
        }
    }
}
