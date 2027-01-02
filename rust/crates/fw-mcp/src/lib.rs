//! Fleet Watch native Rust stdio JSON-RPC 2.0 MCP server (`fleet-watch mcp`).
//!
//! Exposes six read-only Fleet Watch tools with compact schemas and commercial-neutral labels:
//! - `usage_status`
//! - `pace_status`
//! - `queue_status`
//! - `usage_history`
//! - `rag_search`
//! - `team_gate`
//!
//! It also exposes the Orbis delegation tools `delegate_task`, `task_status`, `task_list`, and
//! `task_cancel`, which call the local `fw-daemon` `/v1/delegates` API over loopback HTTP.
//!
//! With `--collab-file PATH` it also lists the agent-collab tools `collab_read`, `collab_post`,
//! `collab_status`, `roster_status`, `collab_headers`, and `collab_fetch`.
//!
//! When `workflow_rules.coach.mcp_tools_enabled` is `true` and `mode` is `"shadow"` or `"on"`,
//! it also exposes the Coach Lesson tools (`lesson_status`, `lesson_list`, `lesson_get`,
//! `lesson_search`, `lesson_match`, plus `lesson_propose` when pinned via `--agent` and
//! `lesson_verify` when pinned to an agent in `coach.verifiers`).

pub mod collab;
pub mod compact;
pub mod pacing;
pub mod protocol;
pub mod sources;
pub mod strict_json;
pub mod tool_exposure;
pub mod tool_profile;
pub mod tools;

pub use compact::CompactOptions;
pub use protocol::{
    load_sources_config, CancelledNotice, McpServer, ServerConfig, DEFAULT_MAX_LINE_BYTES,
    DEFAULT_SERVER_NAME, PROTOCOL_VERSIONS, SERVER_VERSION,
};
use std::io::{BufRead, Write};

/// Run the stdio JSON-RPC 2.0 MCP server loop until clean EOF.
pub fn serve_stdio<R: BufRead + Send + 'static, W: Write>(
    config: ServerConfig,
    reader: R,
    writer: W,
) -> std::io::Result<()> {
    let mut server = McpServer::new(config);
    server.serve(reader, writer)
}
