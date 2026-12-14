//! Agent-collab MCP tools: `collab_read`, `collab_post`, `collab_status`, `roster_status`,
//! `collab_headers`, and `collab_fetch`.
//!
//! Listed only when the server runs with `--collab-file PATH` (`ServerConfig::collab_file`). They
//! follow the Python collab server's contract (`agent-collab/scripts/collab_mcp.py`,
//! `agent-collab/scripts/collab.py`, `usage-ledger/scripts/collab_store.py`,
//! and `usage-ledger/scripts/collab_rules.py`): the same
//! arguments, limits, error texts, output keys, key order, and fail-closed safety invariants
//! (append-only file-locked writes, no symlink/reparse traversal, bounded entry bytes, secret
//! refusal).
//!
//! Settings are read from `<skill_dir>/config.json` on every call, as the Python server does:
//! `collab.store` "off" refuses every call (`reason: collab_off`), and `collab.headers` holds the
//! headers-first switches and limits (an invalid or unreadable block switches both off).

mod arguments;
mod descriptors;
mod headers;
mod post;
mod read;
mod roster;
mod rows;
mod secrets;
mod settings;
mod status;
mod validation;

pub use self::descriptors::descriptors;
use self::headers::{collab_fetch, collab_headers};
use self::post::collab_post;
use self::read::collab_read;
use self::roster::roster_status;
pub use self::settings::HeaderSettings;
use self::settings::{StoreSetting, load_settings, store_off_doc};
use self::status::collab_status;
use crate::tools::{BadArguments, ToolOutput};
use serde_json::{Map, Value};
use std::path::Path;

pub const READ_TOOL: &str = "collab_read";
pub const POST_TOOL: &str = "collab_post";
pub const STATUS_TOOL: &str = "collab_status";
pub const ROSTER_STATUS_TOOL: &str = "roster_status";
pub const HEADERS_TOOL: &str = "collab_headers";
pub const FETCH_TOOL: &str = "collab_fetch";
pub const TOOL_NAMES: [&str; 6] = [
    READ_TOOL,
    POST_TOOL,
    STATUS_TOOL,
    ROSTER_STATUS_TOOL,
    HEADERS_TOOL,
    FETCH_TOOL,
];

/// `initialize` instructions added when the collab tools are configured.
pub const INSTRUCTIONS: &str = " Agent-collab channel enabled: use collab_status, collab_read, collab_post, and roster_status.";
/// collab_mcp.HEADERS_HINT, added while collab_headers is listed.
pub const HEADERS_HINT: &str =
    " Use collab_headers to page or search, then collab_fetch for selected bodies.";

/// Characters of one heading-derived field (collab_mcp.FIELD_CAP).
pub const FIELD_CAP: usize = 300;
pub const READ_LAST: i64 = 20;
pub const READ_LAST_MAX: i64 = 200;
pub const BODY_CHARS: i64 = 4_000;
pub const BODY_CHARS_MAX: i64 = 20_000;
pub const READ_BODY_BUDGET: usize = 200_000;
pub const POST_BODY_MAX: i64 = 20_000;
pub const POST_FIELD_MAX: i64 = 200;
pub const SUMMARY_MAX: usize = 60;
pub const QUALIFIER_MAX: usize = 40;
pub const ID_MAX: i64 = 40;
/// Maximum UTF-8 bytes of a single formatted entry written by `collab_post`.
pub const POST_MAX_ENTRY_BYTES: usize = 64 * 1024;
pub const TYPE_FILTER_MAX: i64 = 20;
pub const STATUS_LAST: i64 = 10;
pub const STATUS_LAST_MAX: i64 = 50;
pub const STATUS_AGENTS_MAX: usize = 50;
pub const ADDRESSED_MAX: usize = 20;
pub const ADDRESSED_SCAN: usize = 50;
pub const FILTER_MAX: i64 = 60;
pub const FORMAT_MAX: i64 = 20;
pub const COMPACT: &str = "compact";
pub const IDENTITY: &str = "self-declared";
/// collab.MAX_COUNT: the largest count or index any argument may carry.
pub const MAX_COUNT: i128 = i64::MAX as i128;
/// Hex digits of a whole entry anchor (SHA-256).
pub const ANCHOR_HEX: usize = 64;

/// True for a tool name this module answers.
pub fn is_collab_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// The `initialize` instructions suffix for a server with collab tools.
pub fn instructions(skill_dir: &Path) -> String {
    let (hs, _) = load_settings(skill_dir);
    let mut text = INSTRUCTIONS.to_owned();
    if hs.enabled {
        text.push_str(HEADERS_HINT);
    }
    text
}

/// Dispatch one collab tool call against `channel`.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    channel: &Path,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let (hs, store) = load_settings(skill_dir);
    if let StoreSetting::Off {
        index_dir,
        rotation,
    } = &store
    {
        return Ok(ToolOutput {
            payload: store_off_doc(name, channel, index_dir, rotation),
            is_error: false,
        });
    }
    match name {
        READ_TOOL => collab_read(channel, args),
        POST_TOOL => collab_post(channel, args),
        STATUS_TOOL => collab_status(channel, args),
        ROSTER_STATUS_TOOL => roster_status(skill_dir, channel, args, now),
        HEADERS_TOOL => collab_headers(channel, &hs, args),
        FETCH_TOOL => collab_fetch(channel, &hs, args),
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}
