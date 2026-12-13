//! Native Rust Coach Lesson MCP tools (`lesson_status`, `lesson_list`, `lesson_get`,
//! `lesson_search`, `lesson_match`, `lesson_propose`, `lesson_verify`).
//!
//! Mirrors the schemas, state machine, and fail-closed safety invariants of
//! `tools/coach_lessons.py` and `agent-collab/scripts/collab_mcp.py`:
//! - Append-only event log persisted atomically as strict JSON (compatible with
//!   `fw-daemon`'s `coach_lessons` event replay).
//! - Rejects symlinks, Windows reparse points/junctions, `..` traversal, and Windows
//!   device paths on every read and write.
//! - Enforces bounded inputs, queries, result sets, and secret detection/redaction.
//! - Advertises read tools only when `workflow_rules.coach.mcp_tools_enabled` is `true`
//!   and `workflow_rules.coach.mode` is `"shadow"` or `"on"`; advertises `lesson_propose`
//!   only for a pinned server (`--agent PREFIX`) and `lesson_verify` only when that pinned
//!   agent is listed in `workflow_rules.coach.verifiers`.
#![forbid(unsafe_code)]

mod arguments;
mod config;
mod descriptors;
mod policy;
mod propose;
mod read;
mod rubric;
mod store;
mod text;
mod verify;

pub use self::arguments::validate_agent_prefix;
use self::config::load_coach_config;
pub use self::descriptors::descriptors;
use self::propose::handle_propose;
use self::read::{handle_get, handle_list, handle_match, handle_search, handle_status};
use self::verify::handle_verify;
use crate::tools::{BadArguments, ToolOutput};
use serde_json::{Map, Value};
use std::path::Path;

// ── tool names ───────────────────────────────────────────────────────────────

pub const STATUS_TOOL: &str = "lesson_status";
pub const LIST_TOOL: &str = "lesson_list";
pub const GET_TOOL: &str = "lesson_get";
pub const SEARCH_TOOL: &str = "lesson_search";
pub const MATCH_TOOL: &str = "lesson_match";
pub const PROPOSE_TOOL: &str = "lesson_propose";
pub const VERIFY_TOOL: &str = "lesson_verify";

pub const TOOL_NAMES: [&str; 7] = [
    STATUS_TOOL,
    LIST_TOOL,
    GET_TOOL,
    SEARCH_TOOL,
    MATCH_TOOL,
    PROPOSE_TOOL,
    VERIFY_TOOL,
];

// ── named bounds & constants (no magic numbers) ──────────────────────────────

pub const STORE_SCHEMA_VERSION: u64 = 1;
pub const MAX_STORE_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_STORE_SUBDIR: &str = "daemon";
pub const DEFAULT_STORE_FILE: &str = "coach-lessons.json";
pub const LESSON_ID_MAX: usize = 20;
pub const LESSON_STATE_MAX: usize = 20;
pub const FILTER_MAX: usize = 60;
pub const WAKE_TOKEN_HEX_LEN: usize = 64;
pub const GENERATION_HEX_LEN: usize = 64;
pub const LESSON_ID_DIGITS: usize = 6;

pub const DEFAULT_CLAIM_CHARS: usize = 1_000;
pub const DEFAULT_NOTE_CHARS: usize = 2_000;
pub const DEFAULT_CATEGORY_CHARS: usize = 40;
pub const DEFAULT_OP_CHARS: usize = 40;
pub const DEFAULT_NODE_IDS: usize = 20;
pub const DEFAULT_NODE_ID_CHARS: usize = 120;
pub const DEFAULT_EVIDENCE_ITEMS: usize = 20;
pub const DEFAULT_EVIDENCE_REF_CHARS: usize = 300;
pub const DEFAULT_LESSON_IDS: usize = 50;
pub const DEFAULT_LIST_ROWS: usize = 200;

pub const DEFAULT_ACTIVE_CAP_PER_CATEGORY: usize = 20;
pub const DEFAULT_REVIEW_AFTER_DAYS: u64 = 14;
pub const SECONDS_PER_DAY: f64 = 86_400.0;

pub const MATCH_INPUT_CHARS: usize = 20_000;
pub const SEARCH_LIMIT_CEILING: usize = 200;
pub const LESSON_MATCH_LIMIT_DEFAULT: usize = 5;
pub const LESSON_MATCH_LIMIT_CEILING: usize = 50;
pub const LESSON_MATCH_MAX_CHARS_DEFAULT: usize = 2_000;
pub const LESSON_MATCH_MAX_CHARS_CEILING: usize = 20_000;
pub const NEAR_DUPLICATES_DEFAULT: usize = 3;
pub const NEAR_DUPLICATES_CEILING: usize = 20;
pub const NEAR_DUPLICATE_SIMILARITY_DEFAULT: f64 = 0.6;

pub const SCORE_ROUND_FACTOR: f64 = 1_000_000_000.0;
pub const KEYWORD_CAP: usize = 24;
pub const KEYWORD_MIN_CHARS: usize = 3;
pub const KEYWORD_FIELDS_WEIGHT: usize = 2;

pub const RUBRIC_VERSION: u64 = 1;
pub const RUBRIC_MAX_BYTES_CEILING: usize = 16_384;
pub const RUBRIC_NOTE_CHARS_CEILING: usize = 240;
pub const RUBRIC_EVIDENCE_IDS_CEILING: usize = 16;
pub const RUBRIC_CLAIMS_CEILING: usize = 8;
pub const RUBRIC_CLAIM_EVIDENCE_IDS_CEILING: usize = 4;
pub const RUBRIC_MAX_SUPERSEDES_DEFAULT: usize = 3;
pub const RUBRIC_MAX_SUPERSEDES_CEILING: usize = 64;

pub const STATES: [&str; 8] = [
    "proposed",
    "verified",
    "active",
    "l2_pending",
    "approved",
    "rejected",
    "retired",
    "rolled_back",
];
const LIVE_STATES: [&str; 2] = ["active", "approved"];
const DUPLICATE_TARGETS: [&str; 5] = ["proposed", "verified", "active", "l2_pending", "approved"];

const EVIDENCE_KINDS: [&str; 3] = ["collab", "pr_sha", "receipt"];
const LEVELS: [&str; 2] = ["L2", "L3"];

/// Returns `true` if `name` is one of the 7 Coach Lesson MCP tools.
pub fn is_lesson_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

// ── dispatch ─────────────────────────────────────────────────────────────────

/// Dispatch one of the 7 Coach Lesson MCP tools.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    pinned_agent: Option<&str>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let Some(cfg) = load_coach_config(skill_dir) else {
        return Err(BadArguments("unknown tool".to_owned()));
    };
    match name {
        STATUS_TOOL => handle_status(&cfg, args),
        LIST_TOOL => handle_list(&cfg, args),
        GET_TOOL => handle_get(&cfg, args),
        SEARCH_TOOL => handle_search(&cfg, args),
        MATCH_TOOL => handle_match(&cfg, args),
        PROPOSE_TOOL => handle_propose(&cfg, args, pinned_agent, now),
        VERIFY_TOOL => handle_verify(&cfg, args, pinned_agent, now),
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}
