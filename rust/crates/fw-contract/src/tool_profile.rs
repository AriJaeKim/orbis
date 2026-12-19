//! Names shared by the daemon runner and `fw-mcp` for role-scoped MCP tool profiles.
//!
//! The runner sets [`TOOL_PROFILE_ENV`] in a delegated worker's environment. An `fw-mcp`
//! process started in that environment narrows its tool catalog to the named profile.

/// Env var naming the `fw-mcp` tool profile.
pub const TOOL_PROFILE_ENV: &str = "FW_MCP_TOOL_PROFILE";
/// Full catalog.
pub const IMPLEMENTATION: &str = "implementation";
/// Read-only tools without the pull-request, device, preview and render families.
pub const RESEARCH: &str = "research";
/// Research plus the read-only pull-request tools.
pub const REVIEW: &str = "review";
/// Every profile name.
pub const NAMES: [&str; 3] = [IMPLEMENTATION, RESEARCH, REVIEW];
