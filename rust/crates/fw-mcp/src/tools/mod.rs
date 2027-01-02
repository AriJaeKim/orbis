//! Fleet Watch MCP tools, compact JSON schemas, and projection helpers.

pub mod collab_tools;
mod byte_budget;
mod daemon_client;
mod delegate_batch;
mod delegate_lineage;
mod delegate_target;
pub mod delegate_tools;
mod dispatch_evaluate;
mod environment_link;
mod dispatch_t3;
pub mod device_tools;
pub mod html_render_tools;
pub mod lesson_tools;
mod local_endpoint;
pub mod mcp_manager_tools;
pub mod message_tools;
mod orchestrator_tools;
pub(crate) use orchestrator_tools::MAX_SUMMARY_BYTES;
pub mod pace_status;
pub mod permission_gate;
pub mod pr_tools;
pub mod preview_tools;
pub mod queue_status;
mod project_memory;
mod rag_document;
pub mod rag_search;
mod schedule_tools;
pub mod secret_tools;
pub mod team_gate;
pub mod theme_tools;
mod thread_tools;
pub mod usage_history;
pub mod usage_status;
mod worktree_tools;
mod backlog_tools;
mod blackboard_tools;

use fw_core::schema_sanitizer::sanitize_mcp_tool_descriptors;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

pub const MAX_FIELDS_LENGTH: usize = 1024;

/// Tool argument validation error -> JSON-RPC `-32602 Invalid params`.
/// Messages are fixed static strings and never echo untrusted caller input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadArguments(pub String);

impl fmt::Display for BadArguments {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BadArguments {}

/// Outcome of invoking a tool: structured JSON payload + MCP `isError` flag.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub payload: Value,
    pub is_error: bool,
}

/// Shared read-only MCP tool annotations.
pub fn read_only_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

/// Shared append-only MCP tool annotations (used by `collab_post`, `lesson_propose`, and `lesson_verify`).
pub fn append_only_annotations() -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
    })
}

/// Parse a comma-separated `fields` projection argument.
pub fn parse_fields(value: &Value) -> Result<Vec<String>, BadArguments> {
    static FIELD_RE: OnceLock<Regex> = OnceLock::new();
    let re = FIELD_RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z_0-9]*$").unwrap());
    let Some(s) = value.as_str() else {
        return Err(BadArguments(
            "fields must be a comma-separated list of field names (up to 1024 characters)"
                .to_owned(),
        ));
    };
    if s.len() > MAX_FIELDS_LENGTH {
        return Err(BadArguments(
            "fields must be a comma-separated list of field names (up to 1024 characters)"
                .to_owned(),
        ));
    }
    let mut fields = Vec::new();
    for part in s.split(',') {
        let trimmed = part.trim();
        if !re.is_match(trimmed) {
            return Err(BadArguments(
                "fields must be a comma-separated list of field names".to_owned(),
            ));
        }
        fields.push(trimmed.to_owned());
    }
    Ok(fields)
}

/// Select only the requested top-level keys (always preserving `available`, `reason`,
/// `untrusted_external_content`, and `content_notice` if present).
pub fn project_payload(payload: Value, fields: &[String]) -> Value {
    let Value::Object(map) = payload else {
        return payload;
    };
    let mut out = Map::new();
    let mut wanted: Vec<&str> = vec![
        "available",
        "reason",
        "untrusted_external_content",
        "content_notice",
    ];
    for f in fields {
        if !wanted.contains(&f.as_str()) {
            wanted.push(f.as_str());
        }
    }
    for key in wanted {
        if let Some(v) = map.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    Value::Object(out)
}

/// Convert a list of JSON objects into a compact columnar `{columns, rows, extras?}` table.
pub fn compact_rows(records: &[Value]) -> Value {
    let objs: Vec<&Map<String, Value>> = records.iter().filter_map(Value::as_object).collect();
    if objs.is_empty() {
        return json!({
            "columns": [],
            "rows": []
        });
    }
    let columns: Vec<String> = objs[0]
        .keys()
        .filter(|k| objs.iter().all(|row| row.contains_key(*k)))
        .cloned()
        .collect();
    let shared: HashSet<&str> = columns.iter().map(String::as_str).collect();
    let rows: Vec<Value> = objs
        .iter()
        .map(|row| {
            Value::Array(
                columns
                    .iter()
                    .map(|col| row.get(col).cloned().unwrap_or(Value::Null))
                    .collect(),
            )
        })
        .collect();
    let mut extras = Map::new();
    for (idx, row) in objs.iter().enumerate() {
        let mut extra = Map::new();
        for (k, v) in *row {
            if !shared.contains(k.as_str()) {
                extra.insert(k.clone(), v.clone());
            }
        }
        if !extra.is_empty() {
            extras.insert(idx.to_string(), Value::Object(extra));
        }
    }
    let mut table = Map::new();
    table.insert(
        "columns".to_owned(),
        Value::Array(columns.into_iter().map(Value::String).collect()),
    );
    table.insert("rows".to_owned(), Value::Array(rows));
    if !extras.is_empty() {
        table.insert("extras".to_owned(), Value::Object(extras));
    }
    Value::Object(table)
}

/// Build the `tools/list` descriptor list (respecting `dispatch_gate.mcp_tool` and `mcp_manager.mcp_tool` toggles).
pub fn list_tools(skill_dir: &Path) -> Vec<Value> {
    let mut tools = vec![
        usage_status::descriptor(),
        queue_status::descriptor(),
        usage_history::descriptor(),
        pace_status::descriptor(),
        rag_search::descriptor(),
        rag_document::descriptor(),
        secret_tools::descriptor(),
    ];
    if mcp_manager_tools::mcp_tool_enabled(skill_dir) {
        tools.push(mcp_manager_tools::descriptor());
    }
    if team_gate::mcp_tool_enabled(skill_dir) {
        tools.push(team_gate::descriptor());
    }
    tools.extend(delegate_tools::descriptors());
    tools.push(dispatch_evaluate::tool());
    tools.push(environment_link::tool());
    tools.push(dispatch_t3::tool());
    tools.extend(project_memory::NAMES.iter().map(|name| project_memory::tool(name)));
    tools.push(orchestrator_tools::tool());
    tools.extend(thread_tools::NAMES.iter().map(|name| thread_tools::tool(name)));
    tools.extend(message_tools::NAMES.iter().map(|name| message_tools::tool(name)));
    tools.extend(schedule_tools::NAMES.iter().map(|name| schedule_tools::tool(name)));
    tools.extend(backlog_tools::NAMES.iter().map(|name| backlog_tools::tool(name)));
    tools.extend(blackboard_tools::NAMES.iter().map(|name| blackboard_tools::tool(name)));
    tools.extend(worktree_tools::NAMES.iter().map(|name| worktree_tools::tool(name)));
    tools.extend(device_tools::descriptors());
    tools.extend(preview_tools::descriptors());
    tools.extend(html_render_tools::descriptors());
    tools.push(theme_tools::descriptor());
    if pr_tools::enabled(skill_dir) {
        tools.extend(pr_tools::descriptors());
    }
    sanitize_mcp_tool_descriptors(tools)
}

/// Dispatch one `tools/call` by name.
pub fn call_tool(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    queue_file: Option<&Path>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    match name {
        "usage_status" => usage_status::handle_call(skill_dir, args, now),
        "pace_status" => pace_status::handle_call(skill_dir, args, now),
        "queue_status" => queue_status::handle_call(queue_file, args, now),
        "usage_history" => usage_history::handle_call(skill_dir, args, now),
        "rag_document" => rag_document::handle_call(skill_dir, args),
        "rag_search" => rag_search::handle_call(skill_dir, args),
        "request_secret" => secret_tools::handle_call(skill_dir, args),
        "theme_set" => theme_tools::handle_call(skill_dir, args),
        "mcp_server_update" if mcp_manager_tools::mcp_tool_enabled(skill_dir) => {
            mcp_manager_tools::handle_call(skill_dir, args)
        }
        "team_gate" => team_gate::handle_call(skill_dir, args, now),
        tool if delegate_tools::is_delegate_tool(tool) => {
            delegate_tools::handle_call(tool, args, skill_dir)
        }
        "dispatch_t3" => dispatch_t3::handle_call(args, skill_dir),
        "environment_link" => environment_link::handle_call(args, skill_dir),
        "dispatch_evaluate" => dispatch_evaluate::handle_call(args, skill_dir),
        "orchestrator_capabilities" => orchestrator_tools::handle_call(args, skill_dir),
        name if project_memory::NAMES.contains(&name) => project_memory::handle_call(name, args, skill_dir),
        name if thread_tools::NAMES.contains(&name) => thread_tools::handle_call(
            name, args, skill_dir, crate::compact::DEFAULT_MAX_TOOL_TEXT_BYTES),
        name if message_tools::NAMES.contains(&name) => message_tools::handle_call(name, args, skill_dir),
        name if schedule_tools::NAMES.contains(&name) => schedule_tools::handle_call(name, args, skill_dir),
        name if backlog_tools::NAMES.contains(&name) => backlog_tools::handle_call(name, args, skill_dir),
        name if blackboard_tools::NAMES.contains(&name) => blackboard_tools::handle_call(name, args, skill_dir),
        name if worktree_tools::NAMES.contains(&name) => worktree_tools::handle_call(name, args, skill_dir),
        name if device_tools::is_device_tool(name) => {
            device_tools::handle_call(name, args, skill_dir)
        }
        name if preview_tools::is_preview_tool(name) => {
            preview_tools::handle_call(name, args, skill_dir)
        }
        name if html_render_tools::is_html_render_tool(name) => {
            html_render_tools::handle_call(name, args, skill_dir)
        }
        name if pr_tools::is_pr_tool(name) => pr_tools::handle_call(name, args, skill_dir),
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}

/// `tools/list` with the collab tools appended when a channel is configured
/// (`--collab-file`). Without one this is exactly [`list_tools`].
pub fn list_tools_for(skill_dir: &Path, collab_file: Option<&Path>) -> Vec<Value> {
    let mut tools = list_tools(skill_dir);
    if collab_file.is_some() {
        tools.extend(sanitize_mcp_tool_descriptors(collab_tools::descriptors(skill_dir)));
    }
    tools
}

/// [`call_tool`] plus the collab tools when a channel is configured; without one, collab tool
/// names stay unknown.
pub fn call_tool_for(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    queue_file: Option<&Path>,
    collab_file: Option<&Path>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    match collab_file {
        Some(channel) if collab_tools::is_collab_tool(name) => {
            collab_tools::handle_call(name, args, skill_dir, channel, now)
        }
        _ => call_tool(name, args, skill_dir, queue_file, now),
    }
}

/// [`list_tools_for`] plus enabled Coach Lesson tools (`lesson_status`, `lesson_list`,
/// `lesson_get`, `lesson_search`, `lesson_match`, and when pinned `lesson_propose` /
/// `lesson_verify`).
pub fn list_tools_with_context(
    skill_dir: &Path,
    collab_file: Option<&Path>,
    pinned_agent: Option<&str>,
) -> Vec<Value> {
    let mut tools = list_tools_for(skill_dir, collab_file);
    tools.extend(sanitize_mcp_tool_descriptors(lesson_tools::descriptors(
        skill_dir,
        pinned_agent,
    )));
    tools
}

/// Look up the single unsanitized descriptor for `name` without building or sanitizing
/// the full catalog. Returns `None` when the tool is unknown or disabled by config.
pub fn raw_tool_descriptor_with_context(
    name: &str,
    skill_dir: &Path,
    collab_file: Option<&Path>,
    pinned_agent: Option<&str>,
) -> Option<Value> {
    if lesson_tools::is_lesson_tool(name) {
        return lesson_tools::descriptors(skill_dir, pinned_agent)
            .into_iter()
            .find(|tool| tool["name"] == name);
    }
    if collab_file.is_some() && collab_tools::is_collab_tool(name) {
        return collab_tools::descriptors(skill_dir)
            .into_iter()
            .find(|tool| tool["name"] == name);
    }
    match name {
        "usage_status" => Some(usage_status::descriptor()),
        "queue_status" => Some(queue_status::descriptor()),
        "usage_history" => Some(usage_history::descriptor()),
        "pace_status" => Some(pace_status::descriptor()),
        "rag_search" => Some(rag_search::descriptor()),
        "rag_document" => Some(rag_document::descriptor()),
        "request_secret" => Some(secret_tools::descriptor()),
        "mcp_server_update" if mcp_manager_tools::mcp_tool_enabled(skill_dir) => {
            Some(mcp_manager_tools::descriptor())
        }
        "team_gate" if team_gate::mcp_tool_enabled(skill_dir) => Some(team_gate::descriptor()),
        tool if delegate_tools::is_delegate_tool(tool) => delegate_tools::descriptors()
            .into_iter()
            .find(|desc| desc["name"] == tool),
        "dispatch_evaluate" => Some(dispatch_evaluate::tool()),
        "environment_link" => Some(environment_link::tool()),
        "dispatch_t3" => Some(dispatch_t3::tool()),
        name if project_memory::NAMES.contains(&name) => Some(project_memory::tool(name)),
        "orchestrator_capabilities" => Some(orchestrator_tools::tool()),
        name if thread_tools::NAMES.contains(&name) => Some(thread_tools::tool(name)),
        name if message_tools::NAMES.contains(&name) => Some(message_tools::tool(name)),
        name if schedule_tools::NAMES.contains(&name) => Some(schedule_tools::tool(name)),
        name if backlog_tools::NAMES.contains(&name) => Some(backlog_tools::tool(name)),
        name if blackboard_tools::NAMES.contains(&name) => Some(blackboard_tools::tool(name)),
        name if worktree_tools::NAMES.contains(&name) => Some(worktree_tools::tool(name)),
        name if device_tools::is_device_tool(name) => device_tools::descriptors()
            .into_iter()
            .find(|desc| desc["name"] == name),
        name if preview_tools::is_preview_tool(name) => preview_tools::descriptors()
            .into_iter()
            .find(|desc| desc["name"] == name),
        name if html_render_tools::is_html_render_tool(name) => html_render_tools::descriptors()
            .into_iter()
            .find(|desc| desc["name"] == name),
        "theme_set" => Some(theme_tools::descriptor()),
        name if pr_tools::is_pr_tool(name) && pr_tools::enabled(skill_dir) => {
            pr_tools::descriptor_for(name)
        }
        _ => None,
    }
}

/// [`call_tool_for`] plus Coach Lesson tools when enabled in `config.json`.
///
/// Every production `tools/call` passes through here. A `permission_mode` other than
/// `full_access` reaches only read-only tools and the acknowledgement allowlist, whatever
/// the individual tool checks. See [`permission_gate`].
#[allow(
    clippy::too_many_arguments,
    reason = "single entry point for tools/call; each argument is independent request context"
)]
pub fn call_tool_with_context(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    queue_file: Option<&Path>,
    collab_file: Option<&Path>,
    pinned_agent: Option<&str>,
    now: f64,
    permission_mode: Option<&str>,
    max_text_bytes: usize,
) -> Result<ToolOutput, BadArguments> {
    if let Some(mode) = permission_gate::limited(permission_mode) {
        let descriptor = raw_tool_descriptor_with_context(name, skill_dir, collab_file, pinned_agent)
            .ok_or_else(|| BadArguments("unknown tool".to_owned()))?;
        if !permission_gate::open_to_limited_callers_for_call(&descriptor, args) {
            return Ok(permission_gate::refusal(name, mode));
        }
    }
    if lesson_tools::is_lesson_tool(name) {
        return lesson_tools::handle_call(name, args, skill_dir, pinned_agent, now);
    }
    if thread_tools::NAMES.contains(&name) {
        return thread_tools::handle_call(name, args, skill_dir, max_text_bytes);
    }
    call_tool_for(name, args, skill_dir, queue_file, collab_file, now)
}
