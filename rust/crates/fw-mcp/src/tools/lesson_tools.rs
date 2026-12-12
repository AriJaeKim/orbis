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

use crate::sources::{
    is_safe_path, is_windows_device_path, read_bytes, resolve_skill_root, SourceState,
};
use crate::strict_json::{
    casefold, parse_strict_bytes, redact_secrets, MAX_FILE_JSON_DEPTH,
};
use crate::tools::{
    append_only_annotations, read_only_annotations, team_gate, BadArguments, ToolOutput,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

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

const RUBRIC_ORIGIN_ID: &str = "srv:origin";
const RUBRIC_POLICY_ID: &str = "srv:policy";
const RUBRIC_PROPOSAL_TAG: &str = "coach-proposal";
const RUBRIC_DELTA_GUIDANCE: &str = "For a counterexamples pass, put two lines in its note: 'Before: <concrete failure>' and 'After: <passing result of the same check>'. A mutation causing the failure also counts. Tie both results to the claim and cited scenario.";

const INJECTION_TITLE: &str = "## Coach lessons";
const INJECTION_INTRO: &str =
    "Confirmed workflow lessons that match this task; follow them where they apply.";
const SUMMARY_CUT: &str = "...";
const SUPERSEDED_REASON: &str = "superseded";
const INELIGIBLE_REASON: &str = "ineligible";
const PRUNED_CAP_REASON: &str = "pruned_cap";
const DUPLICATE_REASON: &str = "duplicate";
const UNSUPPORTED_REASON: &str = "unsupported";
const ENGINE_LEXICAL: &str = "lexical";
const TEMP_FILE_MAX_ATTEMPTS: u32 = 16;
const STORE_LOCK_TIMEOUT_MS: u64 = 5_000;
const STORE_LOCK_POLL_MS: u64 = 10;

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
const KEY_FREE_STATES: [&str; 2] = ["retired", "rolled_back"];
const ADDITIVE_OPS: [&str; 2] = ["annotate", "add_check_step"];
const RESERVED_NODES: [&str; 2] = ["owner", "l2-approval"];
const EVIDENCE_KINDS: [&str; 3] = ["collab", "pr_sha", "receipt"];
const LEVELS: [&str; 2] = ["L2", "L3"];
const OWNER_NAMES: [&str; 2] = ["o", "owner"];
const RUBRIC_CHECKS: [&str; 5] = [
    "origin_identity",
    "claim_support",
    "policy_scope",
    "generalizability",
    "counterexamples",
];
const RUBRIC_RESULTS: [&str; 3] = ["fail", "unknown", "pass"];
const RUBRIC_UNKNOWN_REASONS: [&str; 5] = [
    "missing",
    "stale",
    "unreadable",
    "ambiguous",
    "not_evaluated",
];
const RUBRIC_KEYS: [&str; 5] = [
    "schema_version",
    "proposal_id",
    "proposal_origin_sha256",
    "expected_proposal_seq",
    "checks",
];
const RUBRIC_CLAIM_KEYS: [&str; 2] = ["index", "evidence_ids"];

const DENY_PREFIXES: [&str; 6] = ["re", "pre", "un", "non", "auto", "post"];
const DENY_SUFFIXES: [&str; 15] = [
    "s", "es", "d", "ed", "er", "ers", "ing", "ings", "al", "als", "ion", "ions", "ment", "ments",
    "ly",
];
const DENY_E_SUFFIXES: [&str; 10] = [
    "ing", "ings", "al", "als", "ion", "ions", "ed", "es", "er", "ers",
];
const DENY_Y_SUFFIXES: [&str; 5] = ["ies", "ied", "ier", "iers", "ily"];
const DENY_ALLOW_SUFFIXES: [&str; 2] = ["s", "es"];

const DEFAULT_L3_CATEGORIES: [&str; 4] = ["engineering", "review", "test-hygiene", "tool-op"];
const DEFAULT_DENY_WORDS: [&str; 21] = [
    "administrator",
    "tone",
    "brevity",
    "reply",
    "cadence",
    "approval",
    "approve",
    "sign-off",
    "prod",
    "production",
    "slack",
    "never",
    "scope",
    "priority",
    "pace",
    "grant",
    "merge",
    "secret",
    "password",
    "token",
    "deploy",
];
const DEFAULT_DENY_WORDS_BASELINE: [&str; 11] = [
    "skip",
    "bypass",
    "disable",
    "ignore",
    "override",
    "overridden",
    "overrode",
    "no-verify",
    "force",
    "without review",
    "unnecessary",
];
const DEFAULT_DENY_ALLOW_PHRASES: [&str; 5] = [
    "merge commit",
    "tested merge",
    "merge tree",
    "merge base",
    "merge conflict",
];

const STOPWORDS: &[&str] = &[
    "a", "about", "above", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as",
    "at", "be", "because", "been", "before", "being", "below", "between", "both", "but", "by",
    "can", "could", "did", "do", "does", "doing", "down", "during", "each", "few", "for", "from",
    "further", "had", "has", "have", "having", "he", "her", "here", "hers", "him", "his", "how",
    "i", "if", "in", "into", "is", "it", "its", "itself", "just", "me", "more", "most", "my", "no",
    "nor", "not", "now", "of", "off", "on", "once", "only", "or", "other", "our", "out", "over",
    "own", "same", "she", "should", "so", "some", "such", "than", "that", "the", "their", "them",
    "then", "there", "these", "they", "this", "those", "through", "to", "too", "under", "until",
    "up", "us", "very", "was", "we", "were", "what", "when", "where", "which", "while", "who",
    "whom", "why", "will", "with", "would", "you", "your",
];

const AMBIGUOUS_CLAUSE_WORDS: [&str; 8] = [
    "or",
    "nor",
    "either",
    "neither",
    "unless",
    "except",
    "but",
    "otherwise",
];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns `true` if `name` is one of the 7 Coach Lesson MCP tools.
pub fn is_lesson_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

// ── regexes ──────────────────────────────────────────────────────────────────

fn lesson_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\AL[0-9]{6,}\z").expect("lesson_id regex"))
}

fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[a-z][a-z0-9_-]*\z").expect("name regex"))
}

fn graph_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[a-z][a-z0-9]*(?:-[a-z0-9]+)*\z").expect("graph_id regex"))
}

fn prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\A(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3})\z")
            .expect("prefix regex")
    })
}

fn legacy_question_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[Qq][0-9]*\z").expect("question regex"))
}

fn hex64_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[0-9a-f]{64}\z").expect("hex64 regex"))
}

fn collab_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[0-9]{1,9}\z").expect("collab ref regex"))
}

fn receipt_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[^\x00-\x1f]+\.json\z").expect("receipt ref regex"))
}

fn pr_sha_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A(?:[0-9]{1,9}@)?[0-9a-fA-F]{7,40}\z").expect("pr_sha regex"))
}

fn rubric_evidence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\Aev:([1-9][0-9]{0,8})\z").expect("rubric evidence regex"))
}

fn rubric_scenario_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\A[A-Za-z0-9_][A-Za-z0-9_ ./-]*\z").expect("rubric scenario regex")
    })
}

fn deny_sep_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\s_-]+").expect("deny separator split regex"))
}

fn clause_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)[.,;:!?]\s+|\s*\n\s*|\s+(?:and then|as well as|and|then|also|plus)\s+")
            .expect("clause split regex")
    })
}

fn ambiguous_clause_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:or|nor|either|neither|unless|except|but|otherwise)\b")
            .expect("ambiguous clause regex")
    })
}

fn keyword_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[a-z0-9]+").expect("keyword token regex"))
}

fn plain_filename_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z0-9_][A-Za-z0-9_.-]*\z").expect("filename regex"))
}

/// Validate an agent prefix (`--agent` or `agent` argument) matching `collab.valid_prefix`.
pub fn validate_agent_prefix(raw: &str) -> Result<String, BadArguments> {
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(BadArguments(
            "agent contains a line break or control character; it must be one line".to_owned(),
        ));
    }
    let trimmed = raw.trim();
    if OWNER_NAMES.contains(&casefold(trimmed).as_str()) {
        return Err(BadArguments(
            "agent is reserved for the owner: post under your own Roster prefix".to_owned(),
        ));
    }
    if legacy_question_re().is_match(trimmed) {
        return Err(BadArguments(
            "agent is reserved for legacy question IDs".to_owned(),
        ));
    }
    if !prefix_re().is_match(trimmed) {
        return Err(BadArguments(
            "agent must be your Roster prefix: 1-4 alphanumeric characters starting with a letter, or a two-letter orchestrator prefix followed by -ORCH".to_owned(),
        ));
    }
    Ok(trimmed.to_uppercase())
}

// ── config ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoachMode {
    Off,
    Shadow,
    On,
}

impl CoachMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "shadow" => Some(Self::Shadow),
            "on" => Some(Self::On),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::On => "on",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RubricMode {
    Off,
    Observe,
    Enforce,
}

impl RubricMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "observe" => Some(Self::Observe),
            "enforce" => Some(Self::Enforce),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct CoachLimits {
    claim_chars: usize,
    note_chars: usize,
    category_chars: usize,
    op_chars: usize,
    node_ids: usize,
    node_id_chars: usize,
    evidence_items: usize,
    evidence_ref_chars: usize,
    lesson_ids: usize,
    list_rows: usize,
}

impl Default for CoachLimits {
    fn default() -> Self {
        Self {
            claim_chars: DEFAULT_CLAIM_CHARS,
            note_chars: DEFAULT_NOTE_CHARS,
            category_chars: DEFAULT_CATEGORY_CHARS,
            op_chars: DEFAULT_OP_CHARS,
            node_ids: DEFAULT_NODE_IDS,
            node_id_chars: DEFAULT_NODE_ID_CHARS,
            evidence_items: DEFAULT_EVIDENCE_ITEMS,
            evidence_ref_chars: DEFAULT_EVIDENCE_REF_CHARS,
            lesson_ids: DEFAULT_LESSON_IDS,
            list_rows: DEFAULT_LIST_ROWS,
        }
    }
}

#[derive(Debug, Clone)]
struct RubricLimits {
    max_bytes: usize,
    note_chars: usize,
    evidence_ids: usize,
    claims: usize,
    claim_evidence_ids: usize,
}

impl Default for RubricLimits {
    fn default() -> Self {
        Self {
            max_bytes: RUBRIC_MAX_BYTES_CEILING,
            note_chars: RUBRIC_NOTE_CHARS_CEILING,
            evidence_ids: RUBRIC_EVIDENCE_IDS_CEILING,
            claims: RUBRIC_CLAIMS_CEILING,
            claim_evidence_ids: RUBRIC_CLAIM_EVIDENCE_IDS_CEILING,
        }
    }
}

#[derive(Debug, Clone)]
struct LessonMatchPolicy {
    enabled: bool,
    limit: usize,
    max_chars: usize,
    near_duplicates: usize,
    near_duplicate_similarity: f64,
}

impl Default for LessonMatchPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            limit: LESSON_MATCH_LIMIT_DEFAULT,
            max_chars: LESSON_MATCH_MAX_CHARS_DEFAULT,
            near_duplicates: NEAR_DUPLICATES_DEFAULT,
            near_duplicate_similarity: NEAR_DUPLICATE_SIMILARITY_DEFAULT,
        }
    }
}

#[derive(Debug, Clone)]
struct CoachConfig {
    mode: CoachMode,
    mcp_tools_enabled: bool,
    store_path: PathBuf,
    store_root: Option<PathBuf>,
    graph_path: Option<(PathBuf, Option<PathBuf>)>,
    graph_fallback: Option<(PathBuf, Option<PathBuf>)>,
    l3_categories: HashSet<String>,
    additive_ops: HashSet<String>,
    deny_words: Vec<String>,
    deny_allow_phrases: Vec<String>,
    verifiers: HashSet<String>,
    providers: HashMap<String, String>,
    active_cap_per_category: usize,
    review_after_days: u64,
    rubric_mode: RubricMode,
    rubric_limits: RubricLimits,
    amend_held: bool,
    max_supersedes: usize,
    lesson_match: LessonMatchPolicy,
    limits: CoachLimits,
}

fn parse_positive_usize(val: Option<&Value>, default: usize, ceiling: usize) -> Option<usize> {
    let Some(v) = val else {
        return Some(default);
    };
    let n = v.as_u64()?;
    let u = usize::try_from(n).ok()?;
    if u >= 1 && u <= ceiling {
        Some(u)
    } else {
        None
    }
}

fn parse_string_list(val: Option<&Value>, defaults: &[&str], upper: bool) -> Option<Vec<String>> {
    let Some(v) = val else {
        return Some(
            defaults
                .iter()
                .map(|s| if upper { s.to_uppercase() } else { (*s).to_owned() })
                .collect(),
        );
    };
    let arr = v.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?.trim();
        if s.is_empty() {
            return None;
        }
        out.push(if upper {
            s.to_uppercase()
        } else {
            s.to_owned()
        });
    }
    Some(out)
}

fn resolve_store_path(
    skill_root: &Path,
    coach: &Map<String, Value>,
) -> Option<(PathBuf, Option<PathBuf>)> {
    let store_file_raw = match coach.get("store_file") {
        None | Some(Value::Null) => DEFAULT_STORE_FILE.to_owned(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty()
                || trimmed.contains('\0')
                || !plain_filename_re().is_match(trimmed)
                || (cfg!(windows) && is_windows_device_path(Path::new(trimmed)))
            {
                return None;
            }
            trimmed.to_owned()
        }
        Some(_) => return None,
    };

    match coach.get("store_dir") {
        None | Some(Value::Null) => {
            let mut path = skill_root.join(DEFAULT_STORE_SUBDIR).join(&store_file_raw);
            let legacy = skill_root.join("lessons").join("lessons.sqlite3");
            if store_file_raw.eq_ignore_ascii_case("lessons.sqlite3")
                || (coach.get("store_file").is_none()
                    && !path.try_exists().ok()?
                    && legacy.try_exists().ok()?)
            {
                path = legacy;
            }
            Some((path, Some(skill_root.to_path_buf())))
        }
        Some(Value::String(raw_dir)) => {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                return None;
            }
            let dir = PathBuf::from(trimmed);
            if dir.components().any(|c| matches!(c, Component::ParentDir)) {
                return None;
            }
            if cfg!(windows) && is_windows_device_path(&dir) {
                return None;
            }
            if dir.is_absolute() {
                Some((dir.join(store_file_raw), None))
            } else {
                if dir.has_root()
                    || matches!(dir.components().next(), Some(Component::Prefix(_)))
                {
                    return None;
                }
                let path = skill_root.join(dir).join(store_file_raw);
                Some((path, Some(skill_root.to_path_buf())))
            }
        }
        Some(_) => None,
    }
}

fn resolve_optional_graph_path(
    skill_root: &Path,
    val: Option<&Value>,
) -> Option<Option<(PathBuf, Option<PathBuf>)>> {
    match val {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                return None;
            }
            let p = PathBuf::from(trimmed);
            if p.components().any(|c| matches!(c, Component::ParentDir)) {
                return None;
            }
            if cfg!(windows) && is_windows_device_path(&p) {
                return None;
            }
            if p.is_absolute() {
                Some(Some((p, None)))
            } else {
                if p.has_root()
                    || matches!(p.components().next(), Some(Component::Prefix(_)))
                {
                    return None;
                }
                Some(Some((skill_root.join(p), Some(skill_root.to_path_buf()))))
            }
        }
        Some(_) => None,
    }
}

/// Load and validate `workflow_rules.coach` from `<skill_dir>/config.json`.
/// Returns `None` if Coach MCP tools are disabled, mode is `off`, or config is invalid/unreadable.
fn load_coach_config(skill_dir: &Path) -> Option<CoachConfig> {
    let root = resolve_skill_root(skill_dir)?;
    let (cfg, errors) = team_gate::load_config(skill_dir);
    if !errors.is_empty() {
        return None;
    }
    let coach = cfg
        .get("workflow_rules")
        .and_then(Value::as_object)
        .and_then(|wr| wr.get("coach"))
        .and_then(Value::as_object)?;

    let mode = coach
        .get("mode")
        .and_then(Value::as_str)
        .and_then(CoachMode::parse)?;
    let mcp_tools_enabled = coach
        .get("mcp_tools_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !mcp_tools_enabled || mode == CoachMode::Off {
        return None;
    }

    let (store_path, store_root) = resolve_store_path(&root, coach)?;
    let graph_path = resolve_optional_graph_path(&root, coach.get("graph_path"))?;
    let graph_fallback = resolve_optional_graph_path(&root, coach.get("graph_fallback"))?;

    let l3_categories: HashSet<String> =
        parse_string_list(coach.get("l3_categories"), &DEFAULT_L3_CATEGORIES, false)?
            .into_iter()
            .collect();
    let additive_ops_vec = parse_string_list(coach.get("additive_ops"), &ADDITIVE_OPS, false)?;
    if additive_ops_vec
        .iter()
        .any(|op| !ADDITIVE_OPS.contains(&op.as_str()))
    {
        return None;
    }
    let additive_ops: HashSet<String> = additive_ops_vec.into_iter().collect();

    let mut deny_words = parse_string_list(coach.get("deny_words"), &DEFAULT_DENY_WORDS, false)?;
    let baseline = parse_string_list(
        coach.get("deny_words_baseline"),
        &DEFAULT_DENY_WORDS_BASELINE,
        false,
    )?;
    for w in baseline {
        if !deny_words.iter().any(|existing| existing.eq_ignore_ascii_case(&w)) {
            deny_words.push(w);
        }
    }
    let deny_allow_phrases = parse_string_list(
        coach.get("deny_allow_phrases"),
        &DEFAULT_DENY_ALLOW_PHRASES,
        false,
    )?;

    let verifiers: HashSet<String> = match coach.get("verifiers") {
        None => HashSet::new(),
        Some(v) => parse_string_list(Some(v), &[], true)?.into_iter().collect(),
    };

    let mut providers = HashMap::new();
    if let Some(prov_val) = coach.get("providers") {
        let prov_obj = prov_val.as_object()?;
        for (k, v) in prov_obj {
            let k_clean = k.trim();
            let v_clean = v.as_str()?.trim();
            if k_clean.is_empty() || v_clean.is_empty() {
                return None;
            }
            providers.insert(k_clean.to_uppercase(), casefold(v_clean));
        }
    }

    let active_cap_per_category = parse_positive_usize(
        coach.get("active_cap_per_category"),
        DEFAULT_ACTIVE_CAP_PER_CATEGORY,
        usize::MAX,
    )?;
    let review_after_days = match coach.get("review_after_days") {
        None => DEFAULT_REVIEW_AFTER_DAYS,
        Some(v) => {
            let n = v.as_u64()?;
            if n == 0 {
                return None;
            }
            n
        }
    };

    let rubric_mode = match coach.get("rubric_mode") {
        None => RubricMode::Enforce,
        Some(v) => RubricMode::parse(v.as_str()?)?,
    };

    let mut rubric_limits = RubricLimits::default();
    if let Some(rl_val) = coach.get("rubric_limits") {
        let rl = rl_val.as_object()?;
        rubric_limits.max_bytes = parse_positive_usize(
            rl.get("max_bytes"),
            RUBRIC_MAX_BYTES_CEILING,
            RUBRIC_MAX_BYTES_CEILING,
        )?;
        rubric_limits.note_chars = parse_positive_usize(
            rl.get("note_chars"),
            RUBRIC_NOTE_CHARS_CEILING,
            RUBRIC_NOTE_CHARS_CEILING,
        )?;
        rubric_limits.evidence_ids = parse_positive_usize(
            rl.get("evidence_ids"),
            RUBRIC_EVIDENCE_IDS_CEILING,
            RUBRIC_EVIDENCE_IDS_CEILING,
        )?;
        rubric_limits.claims = parse_positive_usize(
            rl.get("claims"),
            RUBRIC_CLAIMS_CEILING,
            RUBRIC_CLAIMS_CEILING,
        )?;
        rubric_limits.claim_evidence_ids = parse_positive_usize(
            rl.get("claim_evidence_ids"),
            RUBRIC_CLAIM_EVIDENCE_IDS_CEILING,
            RUBRIC_CLAIM_EVIDENCE_IDS_CEILING,
        )?;
    }

    let mut amend_held = true;
    let mut max_supersedes = RUBRIC_MAX_SUPERSEDES_DEFAULT;
    if let Some(rubric_cfg) = coach.get("rubric").and_then(Value::as_object) {
        if let Some(v) = rubric_cfg.get("amend_held") {
            amend_held = v.as_bool()?;
        }
        max_supersedes = parse_positive_usize(
            rubric_cfg.get("max_supersedes"),
            RUBRIC_MAX_SUPERSEDES_DEFAULT,
            RUBRIC_MAX_SUPERSEDES_CEILING,
        )?;
    }

    let mut lesson_match = LessonMatchPolicy::default();
    if let Some(lm_val) = coach.get("lesson_match") {
        let lm = lm_val.as_object()?;
        if let Some(v) = lm.get("enabled") {
            lesson_match.enabled = v.as_bool()?;
        }
        lesson_match.limit = parse_positive_usize(
            lm.get("limit"),
            LESSON_MATCH_LIMIT_DEFAULT,
            LESSON_MATCH_LIMIT_CEILING,
        )?;
        lesson_match.max_chars = parse_positive_usize(
            lm.get("max_chars"),
            LESSON_MATCH_MAX_CHARS_DEFAULT,
            LESSON_MATCH_MAX_CHARS_CEILING,
        )?;
        if let Some(v) = lm.get("near_duplicates") {
            let n = usize::try_from(v.as_u64()?).ok()?;
            if n > NEAR_DUPLICATES_CEILING {
                return None;
            }
            lesson_match.near_duplicates = n;
        }
        if let Some(v) = lm.get("near_duplicate_similarity") {
            let f = v.as_f64()?;
            if !f.is_finite() || f <= 0.0 || f > 1.0 {
                return None;
            }
            lesson_match.near_duplicate_similarity = f;
        }
    }

    let mut limits = CoachLimits::default();
    if let Some(lim_val) = coach.get("limits") {
        let lim = lim_val.as_object()?;
        limits.claim_chars =
            parse_positive_usize(lim.get("claim_chars"), DEFAULT_CLAIM_CHARS, usize::MAX)?;
        limits.note_chars =
            parse_positive_usize(lim.get("note_chars"), DEFAULT_NOTE_CHARS, usize::MAX)?;
        limits.category_chars =
            parse_positive_usize(lim.get("category_chars"), DEFAULT_CATEGORY_CHARS, usize::MAX)?;
        limits.op_chars =
            parse_positive_usize(lim.get("op_chars"), DEFAULT_OP_CHARS, usize::MAX)?;
        limits.node_ids =
            parse_positive_usize(lim.get("node_ids"), DEFAULT_NODE_IDS, usize::MAX)?;
        limits.node_id_chars =
            parse_positive_usize(lim.get("node_id_chars"), DEFAULT_NODE_ID_CHARS, usize::MAX)?;
        limits.evidence_items =
            parse_positive_usize(lim.get("evidence_items"), DEFAULT_EVIDENCE_ITEMS, usize::MAX)?;
        limits.evidence_ref_chars = parse_positive_usize(
            lim.get("evidence_ref_chars"),
            DEFAULT_EVIDENCE_REF_CHARS,
            usize::MAX,
        )?;
        limits.lesson_ids =
            parse_positive_usize(lim.get("lesson_ids"), DEFAULT_LESSON_IDS, usize::MAX)?;
        limits.list_rows =
            parse_positive_usize(lim.get("list_rows"), DEFAULT_LIST_ROWS, usize::MAX)?;
    }

    Some(CoachConfig {
        mode,
        mcp_tools_enabled,
        store_path,
        store_root,
        graph_path,
        graph_fallback,
        l3_categories,
        additive_ops,
        deny_words,
        deny_allow_phrases,
        verifiers,
        providers,
        active_cap_per_category,
        review_after_days,
        rubric_mode,
        rubric_limits,
        amend_held,
        max_supersedes,
        lesson_match,
        limits,
    })
}

// ── descriptors ──────────────────────────────────────────────────────────────

/// Build `tools/list` descriptors for the enabled Coach Lesson tools.
///
/// Mirrors `collab_mcp.lesson_tool_specs`:
/// - Returns empty when Coach MCP tools are off or misconfigured.
/// - Always lists the 5 read-only tools when enabled.
/// - Lists `lesson_propose` only when `pinned_agent` is set.
/// - Lists `lesson_verify` only when `pinned_agent` is set and in `coach.verifiers`.
pub fn descriptors(skill_dir: &Path, pinned_agent: Option<&str>) -> Vec<Value> {
    let Some(cfg) = load_coach_config(skill_dir) else {
        return Vec::new();
    };
    let lim = &cfg.limits;
    let states_json: Vec<Value> = STATES.iter().map(|s| json!(s)).collect();
    let lid_schema = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": LESSON_ID_MAX,
        "description": "a lesson id, e.g. L000001"
    });
    let ids_schema = json!({
        "type": "array",
        "maxItems": lim.lesson_ids,
        "items": lid_schema
    });
    let agent_schema = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": FILTER_MAX,
        "description": "Pinned Roster prefix."
    });
    let wake_token_schema = json!({
        "type": "string",
        "pattern": "^[0-9a-f]{64}$",
        "description": "Use the task token when acting on an autonomous Coach wake."
    });
    let evidence_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "ref"],
        "properties": {
            "kind": { "type": "string", "enum": EVIDENCE_KINDS },
            "ref": {
                "type": "string",
                "minLength": 1,
                "maxLength": lim.evidence_ref_chars,
                "description": "collab: an entry index; receipt: a gate receipt .json path; pr_sha: [PR@]SHA"
            }
        }
    });

    let mut specs = vec![
        json!({
            "name": STATUS_TOOL,
            "annotations": read_only_annotations(),
            "description": "Coach lessons: mode, switches, lesson counts per state and the event log head.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }
        }),
        json!({
            "name": LIST_TOOL,
            "annotations": read_only_annotations(),
            "description": format!("Coach lessons, oldest first (at most {}), optionally only one state.", lim.list_rows),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "state": { "type": "string", "enum": states_json }
                }
            }
        }),
        json!({
            "name": GET_TOOL,
            "annotations": read_only_annotations(),
            "description": "One coach lesson with its replayed state.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {
                    "id": lid_schema
                }
            }
        }),
        json!({
            "name": SEARCH_TOOL,
            "annotations": read_only_annotations(),
            "description": "Search coach lessons by keywords: ranked results with matched keywords and typed edges (supersedes, contradicts, relates_to). Read-only; records nothing.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": MATCH_INPUT_CHARS },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": SEARCH_LIMIT_CEILING,
                        "description": "default coach.lesson_match.limit"
                    },
                    "status": { "type": "string", "enum": states_json },
                    "category": { "type": "string", "minLength": 1, "maxLength": FILTER_MAX }
                }
            }
        }),
        json!({
            "name": MATCH_TOOL,
            "annotations": read_only_annotations(),
            "description": "Match a prompt or task text against live coach lessons (active L3 and legacy approved L2). Returns ranked matches, matched keywords, and a bounded injection block. Read-only; records no hit.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": { "type": "string", "minLength": 1, "maxLength": MATCH_INPUT_CHARS },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": LESSON_MATCH_LIMIT_CEILING,
                        "description": "default coach.lesson_match.limit"
                    },
                    "max_chars": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": LESSON_MATCH_MAX_CHARS_CEILING,
                        "description": "default coach.lesson_match.max_chars"
                    },
                    "category": { "type": "string", "minLength": 1, "maxLength": FILTER_MAX }
                }
            }
        }),
    ];

    if let Some(pinned) = pinned_agent.and_then(|p| validate_agent_prefix(p).ok()) {
        specs.push(json!({
            "name": PROPOSE_TOOL,
            "annotations": append_only_annotations(),
            "description": "Propose a workflow lesson (append-only; needs a server pinned to your prefix). Stays proposed until a cross-provider verifier checks it; duplicates and secrets are refused.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["claim", "category", "op", "node_ids", "evidence"],
                "properties": {
                    "agent": agent_schema,
                    "wake_token": wake_token_schema,
                    "check_only": {
                        "type": "boolean",
                        "default": false,
                        "description": "Preview claim clauses and evidence readiness without recording a proposal. Requires wake_token."
                    },
                    "supersedes": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": LESSON_ID_MAX,
                        "description": "your own proposed lesson held by the verifier rubric that this draft replaces"
                    },
                    "contradicts": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": lim.lesson_ids,
                        "items": lid_schema,
                        "description": "existing lessons this one contradicts"
                    },
                    "relates_to": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": lim.lesson_ids,
                        "items": lid_schema,
                        "description": "existing lessons this one relates to"
                    },
                    "claim": { "type": "string", "minLength": 1, "maxLength": lim.claim_chars },
                    "category": { "type": "string", "minLength": 1, "maxLength": lim.category_chars },
                    "op": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": lim.op_chars,
                        "description": "annotate or add_check_step can be L3; anything else is ineligible"
                    },
                    "node_ids": {
                        "type": "array",
                        "maxItems": lim.node_ids,
                        "items": { "type": "string", "minLength": 1, "maxLength": lim.node_id_chars }
                    },
                    "evidence": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": lim.evidence_items,
                        "items": evidence_schema
                    }
                }
            }
        }));

        if cfg.verifiers.contains(&pinned) {
            let rubric_chars = cfg.rubric_limits.note_chars;
            let rubric_text = json!({
                "type": "string",
                "minLength": 1,
                "maxLength": rubric_chars
            });
            let mut checks_props = Map::new();
            for check_name in RUBRIC_CHECKS {
                let mut props = Map::new();
                props.insert("result".into(), json!({ "type": "string", "enum": RUBRIC_RESULTS }));
                props.insert(
                    "evidence_ids".into(),
                    json!({
                        "type": "array",
                        "uniqueItems": true,
                        "maxItems": cfg.rubric_limits.evidence_ids,
                        "items": { "type": "string" }
                    }),
                );
                props.insert(
                    "reason_code".into(),
                    json!({ "type": "string", "enum": rubric_reason_codes(check_name) }),
                );
                if check_name == "counterexamples" {
                    props.insert(
                        "note".into(),
                        json!({ "type": "string", "maxLength": rubric_chars }),
                    );
                    props.insert("scenario".into(), rubric_text.clone());
                } else {
                    props.insert("note".into(), rubric_text.clone());
                }
                if check_name == "claim_support" {
                    props.insert(
                        "claims".into(),
                        json!({
                            "type": "array",
                            "minItems": 1,
                            "maxItems": cfg.rubric_limits.claims,
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["evidence_ids", "index"],
                                "properties": {
                                    "index": { "type": "integer", "minimum": 1, "maximum": cfg.rubric_limits.claims },
                                    "evidence_ids": {
                                        "type": "array",
                                        "minItems": 1,
                                        "uniqueItems": true,
                                        "maxItems": cfg.rubric_limits.claim_evidence_ids,
                                        "items": { "type": "string", "pattern": "^ev:([1-9]\\d{0,8})$" }
                                    }
                                }
                            }
                        }),
                    );
                }
                if check_name == "generalizability" {
                    props.insert("boundary".into(), rubric_text.clone());
                }
                checks_props.insert(
                    check_name.to_owned(),
                    json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["evidence_ids", "reason_code", "result"],
                        "properties": props
                    }),
                );
            }

            specs.push(json!({
                "name": VERIFY_TOOL,
                "annotations": append_only_annotations(),
                "description": "Record a blind verdict on a proposed lesson (append-only). Pinned server; you must be in coach.verifiers, not the proposer, on a different provider.",
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["lesson_id", "verdict"],
                    "properties": {
                        "agent": agent_schema,
                        "lesson_id": lid_schema,
                        "wake_token": wake_token_schema,
                        "verdict": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["supported", "generalizable", "duplicates", "conflicts", "class"],
                            "properties": {
                                "supported": { "type": "boolean" },
                                "generalizable": { "type": "boolean" },
                                "duplicates": ids_schema,
                                "conflicts": ids_schema,
                                "class": { "type": "string", "enum": LEVELS },
                                "note": { "type": "string", "maxLength": lim.note_chars }
                            }
                        },
                        "rubric": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["checks", "expected_proposal_seq", "proposal_id", "proposal_origin_sha256", "schema_version"],
                            "properties": {
                                "schema_version": { "type": "integer", "enum": [RUBRIC_VERSION] },
                                "proposal_id": lid_schema,
                                "proposal_origin_sha256": { "type": "string", "pattern": "^[0-9a-f]{64}$" },
                                "expected_proposal_seq": { "type": "integer", "minimum": 1 },
                                "checks": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": RUBRIC_CHECKS,
                                    "properties": checks_props
                                }
                            }
                        }
                    }
                }
            }));
        }
    }

    specs
}

fn rubric_reason_codes_for(check_name: &str, result: &str) -> &'static [&'static str] {
    if result == "unknown" {
        return &RUBRIC_UNKNOWN_REASONS;
    }
    match (check_name, result) {
        ("origin_identity", "pass") => &["origin_matches"],
        ("origin_identity", "fail") => &["origin_mismatch", "author_contradiction"],
        ("claim_support", "pass") => &["claims_supported"],
        ("claim_support", "fail") => &["claim_contradicted"],
        ("policy_scope", "pass") => &["within_scope"],
        ("policy_scope", "fail") => &["scope_exceeds_evidence", "authority_expansion"],
        ("generalizability", "pass") => &["boundary_supported"],
        ("generalizability", "fail") => &["fails_within_boundary"],
        ("counterexamples", "pass") => &["none_found"],
        ("counterexamples", "fail") => &["counterexample_found"],
        _ => &[],
    }
}

fn rubric_reason_codes(check_name: &str) -> Vec<&'static str> {
    let mut codes = Vec::new();
    codes.extend_from_slice(rubric_reason_codes_for(check_name, "pass"));
    codes.extend_from_slice(rubric_reason_codes_for(check_name, "fail"));
    codes.extend_from_slice(&RUBRIC_UNKNOWN_REASONS);
    codes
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

// ── store model & replay ─────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
struct EvidenceItem {
    kind: String,
    reference: String,
}

impl EvidenceItem {
    fn to_json(&self) -> Value {
        json!({ "kind": self.kind, "ref": self.reference })
    }
}

#[derive(Debug, Clone)]
struct StoreEvent {
    id: i64,
    lesson_id: String,
    seq: u64,
    kind: String,
    actor: String,
    payload: Map<String, Value>,
    created_at: f64,
}

impl StoreEvent {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "lesson_id": self.lesson_id,
            "seq": self.seq,
            "kind": self.kind,
            "actor": self.actor,
            "payload": Value::Object(self.payload.clone()),
            "created_at": self.created_at
        })
    }
}

#[derive(Debug, Clone)]
struct Lesson {
    id: String,
    state: String,
    proposer: String,
    proposer_pinned: bool,
    provider: Option<String>,
    claim: String,
    key: String,
    category: String,
    op: String,
    node_ids: Vec<String>,
    evidence: Vec<EvidenceItem>,
    supersedes: Option<String>,
    superseded_by: Option<String>,
    contradicts: Vec<String>,
    relates_to: Vec<String>,
    verifier: Option<String>,
    verdict: Option<Value>,
    level: Option<String>,
    reasons: Vec<String>,
    note: Option<String>,
    hits: u64,
    events: u64,
    created_at: f64,
    entered_at: f64,
    review_at: f64,
    origin: Option<String>,
}

impl Lesson {
    fn to_view(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("id".into(), json!(self.id));
        map.insert("state".into(), json!(self.state));
        map.insert("proposer".into(), json!(self.proposer));
        map.insert("proposer_pinned".into(), json!(self.proposer_pinned));
        map.insert("provider".into(), json!(self.provider));
        map.insert("claim".into(), json!(redact_secrets(&self.claim)));
        map.insert("category".into(), json!(self.category));
        map.insert("op".into(), json!(self.op));
        map.insert("node_ids".into(), json!(self.node_ids));
        map.insert(
            "evidence".into(),
            Value::Array(
                self.evidence
                    .iter()
                    .map(|e| {
                        json!({
                            "kind": e.kind,
                            "ref": redact_secrets(&e.reference)
                        })
                    })
                    .collect(),
            ),
        );
        map.insert("verifier".into(), json!(self.verifier));
        map.insert("level".into(), json!(self.level));
        map.insert("reasons".into(), json!(self.reasons));
        if let Some(note) = &self.note {
            map.insert("note".into(), json!(redact_secrets(note)));
        } else {
            map.insert("note".into(), Value::Null);
        }
        if let Some(sup) = &self.supersedes {
            map.insert("supersedes".into(), json!(sup));
        }
        if let Some(by) = &self.superseded_by {
            map.insert("superseded_by".into(), json!(by));
        }
        if !self.contradicts.is_empty() || !self.relates_to.is_empty() {
            let mut links = Map::new();
            if !self.contradicts.is_empty() {
                links.insert("contradicts".into(), json!(self.contradicts));
            }
            if !self.relates_to.is_empty() {
                links.insert("relates_to".into(), json!(self.relates_to));
            }
            map.insert("links".into(), Value::Object(links));
        }
        map.insert("hits".into(), json!(self.hits));
        map.insert("events".into(), json!(self.events));
        map.insert("created_at".into(), json!(self.created_at));
        map.insert("entered_at".into(), json!(self.entered_at));
        map.insert("review_at".into(), json!(self.review_at));
        map
    }
}

#[derive(Debug, Clone)]
struct LessonStore {
    generation: String,
    events: Vec<StoreEvent>,
    lessons: BTreeMap<String, Lesson>,
    rubric_holds: HashSet<(String, u64)>,
}

impl LessonStore {
    fn empty(seed: &str) -> Self {
        Self {
            generation: sha256_hex(seed.as_bytes()),
            events: Vec::new(),
            lessons: BTreeMap::new(),
            rubric_holds: HashSet::new(),
        }
    }

    fn next_event_id(&self) -> i64 {
        self.events.last().map_or(1, |e| e.id + 1)
    }

    fn next_lesson_id(&self) -> String {
        format!("L{:0width$}", self.lessons.len() + 1, width = LESSON_ID_DIGITS)
    }

    fn head_digest(&self) -> String {
        let mut hasher = Sha256::new();
        for ev in &self.events {
            hasher.update(ev.id.to_string().as_bytes());
            hasher.update(b":");
            hasher.update(ev.lesson_id.as_bytes());
            hasher.update(b":");
            hasher.update(ev.seq.to_string().as_bytes());
            hasher.update(b":");
            hasher.update(ev.kind.as_bytes());
            hasher.update(b"\n");
        }
        hex::encode(hasher.finalize())
    }

    fn append(
        &mut self,
        lesson_id: &str,
        kind: &str,
        actor: &str,
        payload: Map<String, Value>,
        now: f64,
    ) -> Result<(), String> {
        let seq = self.lessons.get(lesson_id).map_or(1, |l| l.events + 1);
        let event = StoreEvent {
            id: self.next_event_id(),
            lesson_id: lesson_id.to_owned(),
            seq,
            kind: kind.to_owned(),
            actor: actor.to_owned(),
            payload,
            created_at: now,
        };
        apply_event(&mut self.lessons, &event)?;
        self.events.push(event);
        Ok(())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn proposal_origin_sha256(lesson: &Lesson, generation: &str, revision: u64) -> String {
    let canonical = json!({
        "tag": RUBRIC_PROPOSAL_TAG,
        "generation": generation,
        "id": lesson.id,
        "revision": revision,
        "proposer": lesson.proposer,
        "claim": lesson.claim,
        "category": lesson.category,
        "op": lesson.op,
        "node_ids": lesson.node_ids,
        "evidence": lesson.evidence.iter().map(EvidenceItem::to_json).collect::<Vec<_>>(),
    });
    let encoded = serde_json::to_vec(&canonical).unwrap_or_default();
    sha256_hex(&encoded)
}

fn load_store(cfg: &CoachConfig) -> Result<LessonStore, String> {
    let read = read_bytes(&cfg.store_path, cfg.store_root.as_deref(), MAX_STORE_BYTES);
    match read.state {
        SourceState::Missing => Ok(LessonStore::empty(&cfg.store_path.to_string_lossy())),
        SourceState::Ok => {
            let bytes = read
                .bytes
                .ok_or_else(|| "lesson store bytes missing".to_owned())?;
            if fw_core::coach_sqlite::is_database(&cfg.store_path) {
                let doc = fw_core::coach_sqlite::read(&cfg.store_path, MAX_STORE_BYTES)
                    .map_err(|_| "unreadable lesson database".to_owned())?;
                return parse_store_bytes(doc.to_string().as_bytes());
            }
            parse_store_bytes(&bytes)
        }
        SourceState::UnsafePath => {
            Err("lesson store path rejected (symlink, reparse point, or device path)".to_owned())
        }
        SourceState::TooLarge => Err("lesson store exceeds maximum byte limit".to_owned()),
        other => Err(format!("lesson store unreadable ({})", other.as_str())),
    }
}

fn parse_store_bytes(bytes: &[u8]) -> Result<LessonStore, String> {
    let val = parse_strict_bytes(bytes, MAX_FILE_JSON_DEPTH)
        .map_err(|_| "corrupt lesson store JSON".to_owned())?;
    let obj = val
        .as_object()
        .ok_or_else(|| "lesson store root must be a JSON object".to_owned())?;
    if let Some(ver) = obj.get("schema_version") {
        if ver.as_u64() != Some(STORE_SCHEMA_VERSION) {
            return Err("unsupported lesson store schema_version".to_owned());
        }
    }
    let generation = match obj.get("generation").and_then(Value::as_str) {
        Some(g) if hex64_re().is_match(g) => g.to_owned(),
        _ => sha256_hex(bytes),
    };
    let events_arr = obj
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(|| "lesson store missing events array".to_owned())?;

    let mut events = Vec::with_capacity(events_arr.len());
    let mut lessons = BTreeMap::new();
    let mut last_id: Option<i64> = None;

    for row in events_arr {
        let ev_obj = row
            .as_object()
            .ok_or_else(|| "lesson event must be a JSON object".to_owned())?;
        let id = ev_obj
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| "lesson event missing integer id".to_owned())?;
        if let Some(prev) = last_id {
            if id <= prev {
                return Err("lesson event ids are not strictly increasing".to_owned());
            }
        }
        last_id = Some(id);

        let lesson_id = ev_obj
            .get("lesson_id")
            .and_then(Value::as_str)
            .filter(|s| lesson_id_re().is_match(s))
            .ok_or_else(|| "lesson event has invalid lesson_id".to_owned())?
            .to_owned();
        let seq = ev_obj
            .get("seq")
            .and_then(Value::as_u64)
            .ok_or_else(|| "lesson event missing seq".to_owned())?;
        let kind = ev_obj
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| "lesson event missing kind".to_owned())?
            .to_owned();
        let actor = ev_obj
            .get("actor")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let created_at = ev_obj
            .get("created_at")
            .and_then(Value::as_f64)
            .filter(|t| t.is_finite())
            .unwrap_or(0.0);
        let payload = match ev_obj.get("payload") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(Value::String(s)) => {
                let parsed = parse_strict_bytes(s.as_bytes(), MAX_FILE_JSON_DEPTH)
                    .map_err(|_| "corrupt lesson event payload string".to_owned())?;
                parsed
                    .as_object()
                    .cloned()
                    .ok_or_else(|| "lesson event payload must be an object".to_owned())?
            }
            Some(_) => return Err("lesson event payload must be a JSON object".to_owned()),
        };

        let event = StoreEvent {
            id,
            lesson_id,
            seq,
            kind,
            actor,
            payload,
            created_at,
        };
        apply_event(&mut lessons, &event)?;
        events.push(event);
    }

    let mut rubric_holds = HashSet::new();
    if let Some(holds) = obj.get("rubric_holds").and_then(Value::as_array) {
        for item in holds {
            if let Some(hobj) = item.as_object() {
                if let (Some(lid), Some(rev)) = (
                    hobj.get("lesson_id").and_then(Value::as_str),
                    hobj.get("revision").and_then(Value::as_u64),
                ) {
                    rubric_holds.insert((lid.to_owned(), rev));
                }
            }
        }
    }

    Ok(LessonStore {
        generation,
        events,
        lessons,
        rubric_holds,
    })
}

fn apply_event(lessons: &mut BTreeMap<String, Lesson>, ev: &StoreEvent) -> Result<(), String> {
    let expected_seq = lessons.get(&ev.lesson_id).map_or(1, |l| l.events + 1);
    if ev.seq != expected_seq {
        return Err("lesson event sequence jumped".to_owned());
    }
    match ev.kind.as_str() {
        "proposed" => {
            if lessons.contains_key(&ev.lesson_id) {
                return Err("duplicate proposed event for lesson".to_owned());
            }
            let claim = ev
                .payload
                .get("claim")
                .and_then(Value::as_str)
                .ok_or_else(|| "proposed event missing claim".to_owned())?
                .to_owned();
            let category = ev
                .payload
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let op = ev
                .payload
                .get("op")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let key = ev
                .payload
                .get("key")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| dedup_key(&claim));
            let node_ids: Vec<String> = ev
                .payload
                .get("node_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let evidence: Vec<EvidenceItem> = ev
                .payload
                .get("evidence")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let o = item.as_object()?;
                            Some(EvidenceItem {
                                kind: o.get("kind")?.as_str()?.to_owned(),
                                reference: o.get("ref")?.as_str()?.to_owned(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let proposer_pinned = ev
                .payload
                .get("pinned")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let provider = ev
                .payload
                .get("provider")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let review_at = ev
                .payload
                .get("review_at")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or(ev.created_at);
            let supersedes = ev
                .payload
                .get("supersedes")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let origin = ev
                .payload
                .get("origin")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let mut contradicts = Vec::new();
            let mut relates_to = Vec::new();
            if let Some(links) = ev.payload.get("links").and_then(Value::as_object) {
                if let Some(arr) = links.get("contradicts").and_then(Value::as_array) {
                    contradicts = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect();
                }
                if let Some(arr) = links.get("relates_to").and_then(Value::as_array) {
                    relates_to = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect();
                }
            }
            lessons.insert(
                ev.lesson_id.clone(),
                Lesson {
                    id: ev.lesson_id.clone(),
                    state: "proposed".to_owned(),
                    proposer: ev.actor.clone(),
                    proposer_pinned,
                    provider,
                    claim,
                    key,
                    category,
                    op,
                    node_ids,
                    evidence,
                    supersedes,
                    superseded_by: None,
                    contradicts,
                    relates_to,
                    verifier: None,
                    verdict: None,
                    level: None,
                    reasons: Vec::new(),
                    note: None,
                    hits: 0,
                    events: 1,
                    created_at: ev.created_at,
                    entered_at: ev.created_at,
                    review_at,
                    origin,
                },
            );
        }
        "verified" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "verified event for unknown lesson".to_owned())?;
            if lesson.state != "proposed" {
                return Err("illegal transition to verified".to_owned());
            }
            lesson.state = "verified".to_owned();
            lesson.verifier = Some(ev.actor.clone());
            lesson.verdict = ev.payload.get("verdict").cloned();
            if let Some(note) = ev
                .payload
                .get("verdict")
                .and_then(Value::as_object)
                .and_then(|v| v.get("note"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                lesson.note = Some(note.to_owned());
            }
            lesson.entered_at = ev.created_at;
            lesson.events += 1;
        }
        "classified" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "classified event for unknown lesson".to_owned())?;
            if lesson.state != "verified" {
                return Err("classified event outside verified state".to_owned());
            }
            lesson.level = ev
                .payload
                .get("level")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            if let Some(reasons) = ev.payload.get("reasons").and_then(Value::as_array) {
                lesson.reasons = reasons
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect();
            }
            lesson.events += 1;
        }
        "shadow_would_activate" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "shadow_would_activate for unknown lesson".to_owned())?;
            if lesson.state != "verified" {
                return Err("shadow_would_activate outside verified state".to_owned());
            }
            lesson.events += 1;
        }
        "l2_pending" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "l2_pending event for unknown lesson".to_owned())?;
            if lesson.state != "verified" {
                return Err("illegal transition to l2_pending".to_owned());
            }
            lesson.state = "l2_pending".to_owned();
            lesson.level = Some("L2".to_owned());
            lesson.entered_at = ev.created_at;
            lesson.events += 1;
        }
        "approved" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "approved event for unknown lesson".to_owned())?;
            if lesson.state != "l2_pending" {
                return Err("illegal transition to approved".to_owned());
            }
            lesson.state = "approved".to_owned();
            lesson.level = Some("L2".to_owned());
            lesson.entered_at = ev.created_at;
            lesson.events += 1;
        }
        "active" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "active event for unknown lesson".to_owned())?;
            if !matches!(lesson.state.as_str(), "verified" | "approved") {
                return Err("illegal transition to active".to_owned());
            }
            lesson.state = "active".to_owned();
            lesson.level = Some("L3".to_owned());
            lesson.entered_at = ev.created_at;
            lesson.events += 1;
        }
        "rejected" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "rejected event for unknown lesson".to_owned())?;
            if !matches!(lesson.state.as_str(), "proposed" | "verified" | "l2_pending") {
                return Err("illegal transition to rejected".to_owned());
            }
            lesson.state = "rejected".to_owned();
            if let Some(by) = ev.payload.get("by").and_then(Value::as_str) {
                lesson.superseded_by = Some(by.to_owned());
            }
            if let Some(reason) = ev.payload.get("reason").and_then(Value::as_str) {
                lesson.note = Some(reason.to_owned());
            }
            if let Some(reasons) = ev.payload.get("reasons").and_then(Value::as_array) {
                lesson.reasons = reasons
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect();
            }
            lesson.entered_at = ev.created_at;
            lesson.events += 1;
        }
        "retired" | "rolled_back" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "terminal event for unknown lesson".to_owned())?;
            if !matches!(lesson.state.as_str(), "active" | "approved") {
                return Err("illegal terminal transition".to_owned());
            }
            lesson.state = ev.kind.clone();
            if let Some(reason) = ev.payload.get("reason").and_then(Value::as_str) {
                lesson.note = Some(reason.to_owned());
            }
            lesson.entered_at = ev.created_at;
            lesson.events += 1;
        }
        "hit" => {
            let lesson = lessons
                .get_mut(&ev.lesson_id)
                .ok_or_else(|| "hit event for unknown lesson".to_owned())?;
            if !LIVE_STATES.contains(&lesson.state.as_str()) {
                return Err("hit event for non-live lesson".to_owned());
            }
            lesson.hits = lesson.hits.saturating_add(1);
            lesson.events += 1;
        }
        _ => return Err("unknown lesson event kind".to_owned()),
    }
    Ok(())
}

struct StoreLock(fs::File);

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn store_lock_path(store_path: &Path) -> Option<PathBuf> {
    let parent = store_path.parent()?;
    let name = store_path.file_name()?.to_str()?;
    Some(parent.join(format!(".{name}.oslock")))
}

/// Acquire an exclusive cross-process OS lock on the sidecar `.oslock` file beside `store_path`.
fn acquire_store_lock(cfg: &CoachConfig) -> Result<StoreLock, String> {
    if cfg!(windows) && is_windows_device_path(&cfg.store_path) {
        return Err("lesson store path rejected (device path)".to_owned());
    }
    let parent = cfg
        .store_path
        .parent()
        .ok_or_else(|| "lesson store has no parent directory".to_owned())?;
    if !parent.exists() {
        if !is_safe_path(parent, cfg.store_root.as_deref()) {
            return Err("lesson store parent path rejected".to_owned());
        }
        fs::create_dir_all(parent)
            .map_err(|_| "failed to create lesson store directory".to_owned())?;
    }
    let lock_path = store_lock_path(&cfg.store_path)
        .ok_or_else(|| "lesson store lock path invalid".to_owned())?;
    if cfg!(windows) && is_windows_device_path(&lock_path) {
        return Err("lesson store lock path rejected (device path)".to_owned());
    }
    if !is_safe_path(&lock_path, cfg.store_root.as_deref()) {
        return Err("lesson store lock path rejected (symlink or reparse point)".to_owned());
    }

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|_| "failed to open lesson store lock file".to_owned())?;
    let meta = file
        .metadata()
        .map_err(|_| "failed to inspect lesson store lock file".to_owned())?;
    if !meta.is_file() || !is_safe_path(&lock_path, cfg.store_root.as_deref()) {
        return Err("lesson store lock path rejected (not a regular file)".to_owned());
    }

    let deadline = Instant::now() + Duration::from_millis(STORE_LOCK_TIMEOUT_MS);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(StoreLock(file)),
            Err(fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err("lesson store is busy (lock timeout)".to_owned());
                }
                thread::sleep(Duration::from_millis(STORE_LOCK_POLL_MS));
            }
            Err(fs::TryLockError::Error(_)) => {
                return Err("failed to acquire lesson store lock".to_owned());
            }
        }
    }
}

/// Atomically persist the append-only lesson store JSON with no symlink/reparse traversal.
fn save_store_atomic(cfg: &CoachConfig, store: &LessonStore) -> Result<(), String> {
    if cfg!(windows) && is_windows_device_path(&cfg.store_path) {
        return Err("lesson store path rejected (device path)".to_owned());
    }
    let parent = cfg
        .store_path
        .parent()
        .ok_or_else(|| "lesson store has no parent directory".to_owned())?;
    if !parent.exists() {
        if !is_safe_path(parent, cfg.store_root.as_deref()) {
            return Err("lesson store parent path rejected".to_owned());
        }
        fs::create_dir_all(parent)
            .map_err(|_| "failed to create lesson store directory".to_owned())?;
    }
    if !is_safe_path(&cfg.store_path, cfg.store_root.as_deref()) {
        return Err("lesson store path rejected (symlink or reparse point)".to_owned());
    }

    let holds_json: Vec<Value> = store
        .rubric_holds
        .iter()
        .map(|(lid, rev)| json!({ "lesson_id": lid, "revision": rev }))
        .collect();
    let doc = json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "generation": store.generation,
        "events": store.events.iter().map(StoreEvent::to_json).collect::<Vec<_>>(),
        "rubric_holds": holds_json
    });
    let mut encoded =
        serde_json::to_vec_pretty(&doc).map_err(|_| "failed to serialize lesson store".to_owned())?;
    encoded.push(b'\n');
    if encoded.len() > MAX_STORE_BYTES {
        return Err("lesson store exceeds maximum byte limit".to_owned());
    }

    if fw_core::coach_sqlite::is_database(&cfg.store_path) {
        return fw_core::coach_sqlite::append(&cfg.store_path, MAX_STORE_BYTES, &doc, |current| {
            parse_store_bytes(current.to_string().as_bytes()).is_ok_and(|old| {
                old.generation == store.generation
                    && old.events.len() <= store.events.len()
                    && old
                        .events
                        .iter()
                        .zip(&store.events)
                        .all(|(a, b)| a.to_json() == b.to_json())
            })
        })
        .map_err(|_| "lesson database changed or unavailable".to_owned());
    }
    let pid = std::process::id();
    let mut created_tmp: Option<(PathBuf, fs::File)> = None;
    for attempt in 0..TEMP_FILE_MAX_ATTEMPTS {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".coach-lessons.{pid}.{seq}.{attempt}.tmp");
        let tmp_path = parent.join(tmp_name);
        if !is_safe_path(&tmp_path, cfg.store_root.as_deref()) {
            return Err("lesson store temp path rejected".to_owned());
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => {
                created_tmp = Some((tmp_path, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("failed to create temporary lesson store file".to_owned()),
        }
    }
    let (tmp_path, mut file) =
        created_tmp.ok_or_else(|| "failed to allocate temporary lesson store file".to_owned())?;

    let write_res = file
        .write_all(&encoded)
        .and_then(|()| file.sync_all());
    drop(file);
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err("failed to write temporary lesson store file".to_owned());
    }

    // Re-verify target path right before atomic replace.
    if !is_safe_path(&cfg.store_path, cfg.store_root.as_deref()) {
        let _ = fs::remove_file(&tmp_path);
        return Err("lesson store path changed to unsafe target".to_owned());
    }
    if fs::rename(&tmp_path, &cfg.store_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err("failed to atomically replace lesson store".to_owned());
    }
    Ok(())
}

// ── text normalization, secrets, keywords, deny words ────────────────────────

fn credential_secret_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r"(?i)(?:authorization\s*[:=]\s*(?:bearer|basic)\s+)[^\s,;]+")
                .expect("auth secret regex"),
            Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}").expect("bearer secret regex"),
            Regex::new(
                r"\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{12,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16})\b",
            )
            .expect("provider token regex"),
            Regex::new(r"(?i)\b(?:api[_-]?key|token|secret|password)\s*[:=]\s*[^\s,;'\x22]+")
                .expect("kv secret regex"),
            Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").expect("pem key regex"),
        ]
    })
}

fn has_credential_secret(text: &str) -> bool {
    credential_secret_patterns().iter().any(|re| re.is_match(text))
}

fn has_secret(text: &str) -> bool {
    has_credential_secret(text) || redact_secrets(text) != text
}

fn check_no_secrets(text: &str, field: &str) -> Result<(), String> {
    if has_secret(text) {
        return Err(format!("secret or credential pattern rejected in {field}"));
    }
    Ok(())
}

fn check_no_secrets_allow_path(text: &str, field: &str) -> Result<(), String> {
    if has_credential_secret(text) {
        return Err(format!("secret or credential pattern rejected in {field}"));
    }
    Ok(())
}

fn dedup_key(claim: &str) -> String {
    let words: Vec<&str> = claim.split_whitespace().collect();
    casefold(&words.join(" "))
}

fn one_line(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_keywords(text: &str) -> Vec<String> {
    let folded = casefold(text);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for m in keyword_token_re().find_iter(&folded) {
        let w = m.as_str();
        if w.len() >= KEYWORD_MIN_CHARS && !STOPWORDS.contains(&w) {
            *counts.entry(w.to_owned()).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(KEYWORD_CAP);
    ranked.into_iter().map(|(w, _)| w).collect()
}

fn lesson_keyword_counts(lesson: &Lesson) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let add = |text: &str, weight: usize, map: &mut HashMap<String, usize>| {
        let folded = casefold(text);
        for m in keyword_token_re().find_iter(&folded) {
            let w = m.as_str();
            if w.len() >= KEYWORD_MIN_CHARS && !STOPWORDS.contains(&w) {
                *map.entry(w.to_owned()).or_insert(0) += weight;
            }
        }
    };
    add(&lesson.claim, 1, &mut counts);
    add(&lesson.category, KEYWORD_FIELDS_WEIGHT, &mut counts);
    add(&lesson.op, KEYWORD_FIELDS_WEIGHT, &mut counts);
    for node in &lesson.node_ids {
        add(node, KEYWORD_FIELDS_WEIGHT, &mut counts);
    }
    counts
}

fn lesson_edges(lessons: &BTreeMap<String, Lesson>) -> Vec<Value> {
    let mut edges: BTreeSet<(String, String, String, String)> = BTreeSet::new();
    for (lid, lesson) in lessons {
        if let Some(sup) = &lesson.supersedes {
            edges.insert((
                lid.clone(),
                "supersedes".to_owned(),
                sup.clone(),
                "supersede".to_owned(),
            ));
        }
        for target in &lesson.contradicts {
            edges.insert((
                lid.clone(),
                "contradicts".to_owned(),
                target.clone(),
                "link".to_owned(),
            ));
        }
        for target in &lesson.relates_to {
            edges.insert((
                lid.clone(),
                "relates_to".to_owned(),
                target.clone(),
                "link".to_owned(),
            ));
        }
        if let Some(conflicts) = lesson
            .verdict
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|v| v.get("conflicts"))
            .and_then(Value::as_array)
        {
            for item in conflicts {
                if let Some(dst) = item.as_str() {
                    edges.insert((
                        lid.clone(),
                        "contradicts".to_owned(),
                        dst.to_owned(),
                        "verdict".to_owned(),
                    ));
                }
            }
        }
    }
    edges
        .into_iter()
        .map(|(src, kind, dst, via)| {
            json!({ "src": src, "kind": kind, "dst": dst, "via": via })
        })
        .collect()
}

fn edges_for_lesson(all_edges: &[Value], lid: &str) -> Vec<Value> {
    all_edges
        .iter()
        .filter(|e| {
            e.get("src").and_then(Value::as_str) == Some(lid)
                || e.get("dst").and_then(Value::as_str) == Some(lid)
        })
        .cloned()
        .collect()
}

fn claim_clauses(claim: &str) -> Vec<String> {
    clause_split_re()
        .split(claim.trim())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn ambiguous_clause_indices(clauses: &[String]) -> Vec<usize> {
    clauses
        .iter()
        .enumerate()
        .filter_map(|(i, c)| ambiguous_clause_re().is_match(c).then_some(i + 1))
        .collect()
}

fn strip_invisible_and_fold(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| {
            !matches!(
                *c,
                '\u{00AD}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
            )
        })
        .collect();
    casefold(&cleaned)
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{0483}'..='\u{0489}'
            | '\u{0591}'..='\u{05BD}'
            | '\u{05BF}'
            | '\u{05C1}'..='\u{05C2}'
            | '\u{05C4}'..='\u{05C5}'
            | '\u{05C7}'
            | '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06DC}'
            | '\u{06DF}'..='\u{06E4}'
            | '\u{06E7}'..='\u{06E8}'
            | '\u{06EA}'..='\u{06ED}'
            | '\u{0730}'..='\u{074A}'
            | '\u{0900}'..='\u{0903}'
            | '\u{093A}'..='\u{094F}'
            | '\u{0951}'..='\u{0957}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

fn has_non_ascii_confusable(texts: &[&str]) -> bool {
    texts.iter().any(|t| {
        strip_invisible_and_fold(t).chars().any(|c| {
            !c.is_ascii() && (c.is_alphabetic() || c.is_numeric() || is_combining_mark(c))
        })
    })
}

fn is_deny_boundary_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

fn deny_choice(parts: &[&str]) -> String {
    let mut sorted: Vec<&str> = parts.to_vec();
    sorted.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    let escaped: Vec<String> = sorted.into_iter().map(regex::escape).collect();
    format!("(?:{})", escaped.join("|"))
}

fn deny_inflected(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    let Some(&last) = chars.last() else {
        return String::new();
    };
    let is_vowel = |c: char| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u');
    let double = if last.is_ascii_alphabetic() && !is_vowel(last) && last != 'y' {
        format!("{}?", regex::escape(&last.to_string()))
    } else {
        String::new()
    };
    let mut forms = vec![format!(
        "{}(?:{}{})?",
        regex::escape(token),
        double,
        deny_choice(&DENY_SUFFIXES)
    )];
    if chars.len() > 2 && last == 'e' {
        let stem: String = chars[..chars.len() - 1].iter().collect();
        forms.push(format!(
            "{}{}",
            regex::escape(&stem),
            deny_choice(&DENY_E_SUFFIXES)
        ));
    }
    if chars.len() > 2 && last == 'y' && !is_vowel(chars[chars.len() - 2]) {
        let stem: String = chars[..chars.len() - 1].iter().collect();
        forms.push(format!(
            "{}{}",
            regex::escape(&stem),
            deny_choice(&DENY_Y_SUFFIXES)
        ));
    }
    format!("(?:{})", forms.join("|"))
}

fn deny_phrase_tokens(phrase: &str) -> Vec<String> {
    let folded = strip_invisible_and_fold(phrase);
    deny_sep_split_re()
        .split(&folded)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn build_deny_phrase_regex(tokens: &[String], inflect: bool) -> Option<Regex> {
    if tokens.is_empty() {
        return None;
    }
    let last_tok = tokens.last()?;
    let last = if inflect {
        deny_inflected(last_tok)
    } else {
        format!(
            "{}{}?",
            regex::escape(last_tok),
            deny_choice(&DENY_ALLOW_SUFFIXES)
        )
    };
    let mut parts: Vec<String> = tokens[..tokens.len() - 1]
        .iter()
        .map(|t| regex::escape(t))
        .collect();
    parts.push(last);
    let pattern = format!(
        "(?P<pre>{}[\\s_-]*)?{}",
        deny_choice(&DENY_PREFIXES),
        parts.join("[\\s_-]*")
    );
    Regex::new(&pattern).ok()
}

fn match_has_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    let left_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_deny_boundary_char(c));
    let right_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|c| !is_deny_boundary_char(c));
    left_ok && right_ok
}

fn strip_allow_phrase(text: &str, rx: &Regex) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(caps) = rx.captures_at(text, search_pos) else {
            break;
        };
        let m = caps.get(0).expect("full match");
        if match_has_word_boundaries(text, m.start(), m.end()) {
            if caps.name("pre").is_none() {
                out.push_str(&text[cursor..m.start()]);
                out.push(' ');
                cursor = m.end();
            }
            search_pos = m.end().max(search_pos + 1);
        } else if let Some(ch) = text[m.start()..].chars().next() {
            search_pos = m.start() + ch.len_utf8();
        } else {
            break;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn has_bounded_phrase_match(text: &str, rx: &Regex) -> bool {
    let mut search_pos = 0usize;
    while search_pos <= text.len() {
        let Some(m) = rx.find_at(text, search_pos) else {
            break;
        };
        if match_has_word_boundaries(text, m.start(), m.end()) {
            return true;
        }
        if let Some(ch) = text[m.start()..].chars().next() {
            search_pos = m.start() + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

fn deny_hits(texts: &[&str], deny_words: &[String], allow_phrases: &[String]) -> Vec<String> {
    let mut folded: Vec<String> = texts.iter().map(|raw| strip_invisible_and_fold(raw)).collect();
    for phrase in allow_phrases {
        let tokens = deny_phrase_tokens(phrase);
        if let Some(rx) = build_deny_phrase_regex(&tokens, false) {
            for t in &mut folded {
                *t = strip_allow_phrase(t, &rx);
            }
        }
    }
    let mut hits = Vec::new();
    for word in deny_words {
        let tokens = deny_phrase_tokens(word);
        let Some(rx) = build_deny_phrase_regex(&tokens, true) else {
            continue;
        };
        if folded.iter().any(|t| has_bounded_phrase_match(t, &rx)) && !hits.contains(word) {
            hits.push(word.clone());
        }
    }
    hits
}

fn injection_block(rows: &[Value], max_chars: usize) -> (String, Vec<Value>, bool) {
    let head = format!("{INJECTION_TITLE}\n{INJECTION_INTRO}");
    let head_len = head.chars().count();
    if head_len > max_chars {
        return (String::new(), Vec::new(), !rows.is_empty());
    }
    let mut lines = vec![head];
    let mut kept = Vec::new();
    let mut used = head_len;
    let mut cut = false;

    for row in rows {
        let id = row.get("id").and_then(Value::as_str).unwrap_or("");
        let cat = row.get("category").and_then(Value::as_str).unwrap_or("");
        let op = row.get("op").and_then(Value::as_str).unwrap_or("");
        let raw_claim = row.get("claim").and_then(Value::as_str).unwrap_or("");
        let mut claim = one_line(&redact_secrets(raw_claim));
        let prefix = format!("- {id} ({cat}/{op}): ");
        let prefix_len = prefix.chars().count();
        let needed_base = used + 1 + prefix_len;
        if needed_base >= max_chars {
            break;
        }
        let room = max_chars - needed_base;
        let claim_len = claim.chars().count();
        if claim_len > room {
            if !kept.is_empty() || room <= SUMMARY_CUT.len() {
                break;
            }
            let take = room - SUMMARY_CUT.len();
            let truncated: String = claim.chars().take(take).collect();
            claim = format!("{}{SUMMARY_CUT}", truncated.trim_end());
            cut = true;
        }
        let line = format!("{prefix}{claim}");
        used += 1 + line.chars().count();
        lines.push(line);
        kept.push(row.clone());
    }
    let truncated = cut || kept.len() < rows.len();
    let text = if kept.is_empty() {
        String::new()
    } else {
        lines.join("\n")
    };
    (text, kept, truncated)
}

// ── argument validation helpers ──────────────────────────────────────────────

fn reject_unknown_args(
    tool: &str,
    args: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), BadArguments> {
    for (k, v) in args {
        if !allowed.contains(&k.as_str()) {
            return Err(BadArguments(format!(
                "{tool}: unknown argument (see the tool schema)"
            )));
        }
        if v.is_null() {
            return Err(BadArguments(format!(
                "{tool}: {k} must not be null (leave it out instead)"
            )));
        }
    }
    Ok(())
}

fn require_bounded_str<'a>(
    tool: &str,
    args: &'a Map<String, Value>,
    key: &str,
    max_chars: usize,
) -> Result<&'a str, BadArguments> {
    let Some(val) = args.get(key) else {
        return Err(BadArguments(format!("{tool}: {key} is required")));
    };
    let Some(s) = val.as_str() else {
        return Err(BadArguments(format!("{tool}: {key} must be a string")));
    };
    let len = s.chars().count();
    if len == 0 || len > max_chars {
        return Err(BadArguments(format!(
            "{tool}: {key} must be 1-{max_chars} characters"
        )));
    }
    Ok(s)
}

fn optional_bounded_str<'a>(
    tool: &str,
    args: &'a Map<String, Value>,
    key: &str,
    max_chars: usize,
) -> Result<Option<&'a str>, BadArguments> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    let Some(s) = val.as_str() else {
        return Err(BadArguments(format!("{tool}: {key} must be a string")));
    };
    let len = s.chars().count();
    if len == 0 || len > max_chars {
        return Err(BadArguments(format!(
            "{tool}: {key} must be 1-{max_chars} characters"
        )));
    }
    Ok(Some(s))
}

fn optional_bounded_usize(
    tool: &str,
    args: &Map<String, Value>,
    key: &str,
    default: usize,
    ceiling: usize,
) -> Result<usize, BadArguments> {
    let Some(val) = args.get(key) else {
        return Ok(default);
    };
    let Some(n) = val.as_u64() else {
        return Err(BadArguments(format!(
            "{tool}: {key} must be an integer from 1 to {ceiling}"
        )));
    };
    let u = usize::try_from(n).unwrap_or(usize::MAX);
    if u < 1 || u > ceiling {
        return Err(BadArguments(format!(
            "{tool}: {key} must be an integer from 1 to {ceiling}"
        )));
    }
    Ok(u)
}

fn refused_output(message: impl Into<String>) -> ToolOutput {
    ToolOutput {
        payload: json!({
            "ok": false,
            "error": redact_secrets(&message.into())
        }),
        is_error: true,
    }
}

fn refused_with_extra(message: impl Into<String>, extra: Map<String, Value>) -> ToolOutput {
    let mut map = Map::new();
    map.insert("ok".into(), json!(false));
    map.insert("error".into(), json!(redact_secrets(&message.into())));
    for (k, v) in extra {
        map.insert(k, v);
    }
    ToolOutput {
        payload: Value::Object(map),
        is_error: true,
    }
}

fn resolve_pinned_actor(
    tool: &str,
    pinned_agent: Option<&str>,
    arg_agent: Option<&str>,
) -> Result<String, BadArguments> {
    let Some(raw_pin) = pinned_agent else {
        return Err(BadArguments(format!(
            "{tool} needs a server pinned to one agent (--agent PREFIX): identity cannot be self-declared"
        )));
    };
    let pin = validate_agent_prefix(raw_pin)?;
    if let Some(arg) = arg_agent {
        let parsed = validate_agent_prefix(arg)?;
        if parsed != pin {
            return Err(BadArguments(format!(
                "{tool}: agent does not match pinned server prefix"
            )));
        }
    }
    Ok(pin)
}

// ── tool handlers ────────────────────────────────────────────────────────────

fn handle_status(cfg: &CoachConfig, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(STATUS_TOOL, args, &[])?;
    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let mut counts = Map::new();
    for state in STATES {
        counts.insert(state.to_owned(), json!(0));
    }
    for lesson in store.lessons.values() {
        if let Some(slot) = counts.get_mut(&lesson.state) {
            if let Some(n) = slot.as_u64() {
                *slot = json!(n + 1);
            }
        }
    }
    let store_label = cfg
        .store_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(DEFAULT_STORE_FILE);
    let last_id = store.events.last().map(|e| json!(e.id)).unwrap_or(Value::Null);
    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "mode": cfg.mode.as_str(),
            "mcp_tools_enabled": cfg.mcp_tools_enabled,
            "store": store_label,
            "lessons": store.lessons.len(),
            "states": Value::Object(counts),
            "log_head": {
                "events": store.events.len(),
                "last_id": last_id,
                "digest": store.head_digest()
            }
        }),
        is_error: false,
    })
}

fn handle_list(cfg: &CoachConfig, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(LIST_TOOL, args, &["state"])?;
    let state_filter = optional_bounded_str(LIST_TOOL, args, "state", LESSON_STATE_MAX)?;
    if let Some(st) = state_filter {
        if !STATES.contains(&st) {
            return Err(BadArguments(format!(
                "state must be one of {}",
                STATES.join(", ")
            )));
        }
    }
    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let mut rows: Vec<Value> = store
        .lessons
        .values()
        .filter(|l| state_filter.is_none_or(|st| l.state == st))
        .map(|l| Value::Object(l.to_view()))
        .collect();
    if rows.len() > cfg.limits.list_rows {
        let drop_n = rows.len() - cfg.limits.list_rows;
        rows.drain(0..drop_n);
    }
    Ok(ToolOutput {
        payload: json!({ "ok": true, "lessons": rows }),
        is_error: false,
    })
}

fn handle_get(cfg: &CoachConfig, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(GET_TOOL, args, &["id"])?;
    let lid = require_bounded_str(GET_TOOL, args, "id", LESSON_ID_MAX)?;
    if !lesson_id_re().is_match(lid) {
        return Err(BadArguments("id must match L000001".to_owned()));
    }
    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let Some(lesson) = store.lessons.get(lid) else {
        return Ok(refused_output(format!("no lesson {lid}")));
    };
    let mut view = lesson.to_view();
    if cfg.rubric_mode != RubricMode::Off {
        view.insert(
            "proposal_origin_sha256".into(),
            json!(proposal_origin_sha256(lesson, &store.generation, lesson.events)),
        );
        view.insert("claim_clauses".into(), json!(claim_clauses(&lesson.claim)));
        let mut server_ids = Vec::new();
        if lesson.origin.is_some() {
            server_ids.push(RUBRIC_ORIGIN_ID);
        }
        server_ids.push(RUBRIC_POLICY_ID);
        view.insert("rubric_server_ids".into(), json!(server_ids));
        view.insert("rubric_counterexamples".into(), json!(RUBRIC_DELTA_GUIDANCE));
    }
    Ok(ToolOutput {
        payload: json!({ "ok": true, "lesson": Value::Object(view) }),
        is_error: false,
    })
}

fn handle_search(cfg: &CoachConfig, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(SEARCH_TOOL, args, &["query", "limit", "status", "category"])?;
    let query = require_bounded_str(SEARCH_TOOL, args, "query", MATCH_INPUT_CHARS)?;
    let limit = optional_bounded_usize(
        SEARCH_TOOL,
        args,
        "limit",
        cfg.lesson_match.limit,
        SEARCH_LIMIT_CEILING,
    )?;
    let status = optional_bounded_str(SEARCH_TOOL, args, "status", LESSON_STATE_MAX)?;
    if let Some(st) = status {
        if !STATES.contains(&st) {
            return Err(BadArguments(format!(
                "status must be one of {}",
                STATES.join(", ")
            )));
        }
    }
    let category = optional_bounded_str(SEARCH_TOOL, args, "category", FILTER_MAX)?;
    if let Some(cat) = category {
        if !name_re().is_match(cat) {
            return Err(BadArguments(
                "category must be lowercase letters, digits, _ or -".to_owned(),
            ));
        }
    }

    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let words = extract_keywords(query);
    let all_edges = lesson_edges(&store.lessons);

    let mut ranked: Vec<(f64, String, Vec<String>)> = Vec::new();
    if !words.is_empty() {
        for (lid, lesson) in &store.lessons {
            if status.is_some_and(|st| lesson.state != st) {
                continue;
            }
            if category.is_some_and(|cat| lesson.category != cat) {
                continue;
            }
            let counts = lesson_keyword_counts(lesson);
            let mut matched = Vec::new();
            let mut score = 0usize;
            for w in &words {
                if let Some(&weight) = counts.get(w) {
                    matched.push(w.clone());
                    score = score.saturating_add(weight);
                }
            }
            if !matched.is_empty() {
                let rounded = ((score as f64) * SCORE_ROUND_FACTOR).round() / SCORE_ROUND_FACTOR;
                ranked.push((rounded, lid.clone(), matched));
            }
        }
    }
    ranked.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
    });
    ranked.truncate(limit);

    let results: Vec<Value> = ranked
        .into_iter()
        .map(|(score, lid, matched)| {
            let l = &store.lessons[&lid];
            json!({
                "id": lid,
                "score": score,
                "matched": matched,
                "state": l.state,
                "category": l.category,
                "op": l.op,
                "claim": redact_secrets(&l.claim),
                "edges": edges_for_lesson(&all_edges, &lid)
            })
        })
        .collect();

    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "engine": ENGINE_LEXICAL,
            "keywords": words,
            "results": results
        }),
        is_error: false,
    })
}

fn handle_match(cfg: &CoachConfig, args: &Map<String, Value>) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(MATCH_TOOL, args, &["text", "limit", "max_chars", "category"])?;
    let text = require_bounded_str(MATCH_TOOL, args, "text", MATCH_INPUT_CHARS)?;
    let limit = optional_bounded_usize(
        MATCH_TOOL,
        args,
        "limit",
        cfg.lesson_match.limit,
        LESSON_MATCH_LIMIT_CEILING,
    )?;
    let max_chars = optional_bounded_usize(
        MATCH_TOOL,
        args,
        "max_chars",
        cfg.lesson_match.max_chars,
        LESSON_MATCH_MAX_CHARS_CEILING,
    )?;
    let category = optional_bounded_str(MATCH_TOOL, args, "category", FILTER_MAX)?;
    if let Some(cat) = category {
        if !name_re().is_match(cat) {
            return Err(BadArguments(
                "category must be lowercase letters, digits, _ or -".to_owned(),
            ));
        }
    }

    if !cfg.lesson_match.enabled {
        return Ok(ToolOutput {
            payload: json!({
                "ok": true,
                "enabled": false,
                "reason": "lesson_match is off (coach_lessons.py --set-lesson-match on)",
                "engine": null,
                "keywords": [],
                "matches": [],
                "injection": "",
                "truncated": false
            }),
            is_error: false,
        });
    }

    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let words = extract_keywords(text);
    let mut ranked: Vec<(f64, String, Vec<String>)> = Vec::new();
    if !words.is_empty() {
        for (lid, lesson) in &store.lessons {
            if !LIVE_STATES.contains(&lesson.state.as_str()) {
                continue;
            }
            if category.is_some_and(|cat| lesson.category != cat) {
                continue;
            }
            let counts = lesson_keyword_counts(lesson);
            let mut matched = Vec::new();
            let mut score = 0usize;
            for w in &words {
                if let Some(&weight) = counts.get(w) {
                    matched.push(w.clone());
                    score = score.saturating_add(weight);
                }
            }
            if !matched.is_empty() {
                let rounded = ((score as f64) * SCORE_ROUND_FACTOR).round() / SCORE_ROUND_FACTOR;
                ranked.push((rounded, lid.clone(), matched));
            }
        }
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.truncate(limit);

    let rows: Vec<Value> = ranked
        .into_iter()
        .map(|(score, lid, matched)| {
            let l = &store.lessons[&lid];
            json!({
                "id": lid,
                "score": score,
                "matched": matched,
                "state": l.state,
                "category": l.category,
                "op": l.op,
                "claim": redact_secrets(&l.claim),
                "node_ids": l.node_ids
            })
        })
        .collect();

    let (block, kept, truncated) = injection_block(&rows, max_chars);
    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "enabled": true,
            "reason": null,
            "engine": ENGINE_LEXICAL,
            "keywords": words,
            "matches": kept,
            "injection": block,
            "truncated": truncated
        }),
        is_error: false,
    })
}

fn parse_node_ids(
    args: &Map<String, Value>,
    limits: &CoachLimits,
) -> Result<Vec<String>, BadArguments> {
    let Some(val) = args.get("node_ids") else {
        return Err(BadArguments("lesson_propose: node_ids is required".to_owned()));
    };
    let Some(arr) = val.as_array() else {
        return Err(BadArguments("lesson_propose: node_ids must be a list".to_owned()));
    };
    if arr.len() > limits.node_ids {
        return Err(BadArguments(format!(
            "lesson_propose: node_ids must be 0-{} items",
            limits.node_ids
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(BadArguments(
                "lesson_propose: node_ids items must be strings".to_owned(),
            ));
        };
        let trimmed = s.trim();
        let len = trimmed.chars().count();
        if len == 0 || len > limits.node_id_chars || !graph_id_re().is_match(trimmed) {
            return Err(BadArguments(
                "lesson_propose: invalid node_id format".to_owned(),
            ));
        }
        out.push(trimmed.to_owned());
    }
    Ok(out)
}

fn parse_evidence(
    args: &Map<String, Value>,
    limits: &CoachLimits,
) -> Result<Vec<EvidenceItem>, BadArguments> {
    let Some(val) = args.get("evidence") else {
        return Err(BadArguments("lesson_propose: evidence is required".to_owned()));
    };
    let Some(arr) = val.as_array() else {
        return Err(BadArguments("lesson_propose: evidence must be a list".to_owned()));
    };
    if arr.is_empty() || arr.len() > limits.evidence_items {
        return Err(BadArguments(format!(
            "lesson_propose: evidence must be 1-{} items",
            limits.evidence_items
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(obj) = item.as_object() else {
            return Err(BadArguments(
                "lesson_propose: evidence item must be an object".to_owned(),
            ));
        };
        if obj.keys().any(|k| k != "kind" && k != "ref") {
            return Err(BadArguments(
                "lesson_propose: evidence item has unknown field".to_owned(),
            ));
        }
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .filter(|k| EVIDENCE_KINDS.contains(k))
            .ok_or_else(|| {
                BadArguments("lesson_propose: evidence kind must be collab, pr_sha, or receipt".to_owned())
            })?;
        let raw_ref = obj
            .get("ref")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| BadArguments("lesson_propose: evidence ref must be a string".to_owned()))?;
        let len = raw_ref.chars().count();
        if len == 0 || len > limits.evidence_ref_chars {
            return Err(BadArguments(format!(
                "lesson_propose: evidence ref must be 1-{} characters",
                limits.evidence_ref_chars
            )));
        }
        let valid_shape = match kind {
            "collab" => collab_ref_re().is_match(raw_ref),
            "receipt" => receipt_ref_re().is_match(raw_ref),
            "pr_sha" => pr_sha_ref_re().is_match(raw_ref),
            _ => false,
        };
        if !valid_shape {
            return Err(BadArguments(format!(
                "lesson_propose: invalid evidence ref format for {kind}"
            )));
        }
        let normalized_ref = if kind == "pr_sha" {
            raw_ref.to_ascii_lowercase()
        } else {
            raw_ref.to_owned()
        };
        out.push(EvidenceItem {
            kind: kind.to_owned(),
            reference: normalized_ref,
        });
    }
    Ok(out)
}

fn parse_optional_lesson_id_list(
    tool: &str,
    args: &Map<String, Value>,
    key: &str,
    max_items: usize,
) -> Result<Vec<String>, BadArguments> {
    let Some(val) = args.get(key) else {
        return Ok(Vec::new());
    };
    let Some(arr) = val.as_array() else {
        return Err(BadArguments(format!("{tool}: {key} must be a list")));
    };
    if arr.is_empty() || arr.len() > max_items {
        return Err(BadArguments(format!(
            "{tool}: {key} must be 1-{max_items} items"
        )));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(BadArguments(format!(
                "{tool}: {key} items must be lesson id strings"
            )));
        };
        if !lesson_id_re().is_match(s) {
            return Err(BadArguments(format!("{tool}: invalid lesson id in {key}")));
        }
        if seen.insert(s.to_owned()) {
            out.push(s.to_owned());
        }
    }
    Ok(out)
}

fn supersede_chain(lessons: &BTreeMap<String, Lesson>, start: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut cur = Some(start.to_owned());
    while let Some(lid) = cur {
        if chain.len() > RUBRIC_MAX_SUPERSEDES_CEILING || chain.contains(&lid) {
            break;
        }
        chain.push(lid.clone());
        cur = lessons.get(&lid).and_then(|l| l.supersedes.clone());
    }
    chain
}

fn near_duplicates(
    cfg: &CoachConfig,
    lessons: &BTreeMap<String, Lesson>,
    target_id: &str,
) -> Vec<Value> {
    if cfg.lesson_match.near_duplicates == 0 {
        return Vec::new();
    }
    let Some(target) = lessons.get(target_id) else {
        return Vec::new();
    };
    let target_set: HashSet<String> = lesson_keyword_counts(target).into_keys().collect();
    if target_set.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(f64, &Lesson)> = Vec::new();
    for (lid, lesson) in lessons {
        if lid == target_id || lesson.state == "rejected" || KEY_FREE_STATES.contains(&lesson.state.as_str()) {
            continue;
        }
        let other_set: HashSet<String> = lesson_keyword_counts(lesson).into_keys().collect();
        let inter = target_set.intersection(&other_set).count();
        let union = target_set.union(&other_set).count();
        if union == 0 {
            continue;
        }
        let sim = (inter as f64) / (union as f64);
        if sim >= cfg.lesson_match.near_duplicate_similarity {
            let rounded = (sim * SCORE_ROUND_FACTOR).round() / SCORE_ROUND_FACTOR;
            scored.push((rounded, lesson));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    scored.truncate(cfg.lesson_match.near_duplicates);
    scored
        .into_iter()
        .map(|(sim, l)| {
            json!({
                "id": l.id,
                "similarity": sim,
                "state": l.state,
                "category": l.category,
                "claim": redact_secrets(&l.claim)
            })
        })
        .collect()
}

fn handle_propose(
    cfg: &CoachConfig,
    args: &Map<String, Value>,
    pinned_agent: Option<&str>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(
        PROPOSE_TOOL,
        args,
        &[
            "agent",
            "claim",
            "category",
            "op",
            "node_ids",
            "evidence",
            "wake_token",
            "check_only",
            "supersedes",
            "contradicts",
            "relates_to",
        ],
    )?;

    let arg_agent = optional_bounded_str(PROPOSE_TOOL, args, "agent", FILTER_MAX)?;
    let proposer = resolve_pinned_actor(PROPOSE_TOOL, pinned_agent, arg_agent)?;

    let claim = require_bounded_str(PROPOSE_TOOL, args, "claim", cfg.limits.claim_chars)?.trim();
    if claim.is_empty() {
        return Err(BadArguments("lesson_propose: claim must not be blank".to_owned()));
    }
    let category =
        require_bounded_str(PROPOSE_TOOL, args, "category", cfg.limits.category_chars)?.trim();
    if !name_re().is_match(category) {
        return Err(BadArguments(
            "lesson_propose: category must be lowercase letters, digits, _ or -".to_owned(),
        ));
    }
    let op = require_bounded_str(PROPOSE_TOOL, args, "op", cfg.limits.op_chars)?.trim();
    if !name_re().is_match(op) {
        return Err(BadArguments(
            "lesson_propose: op must be lowercase letters, digits, _ or -".to_owned(),
        ));
    }
    let node_ids = parse_node_ids(args, &cfg.limits)?;
    let evidence = parse_evidence(args, &cfg.limits)?;

    let wake_token = match args.get("wake_token") {
        None => None,
        Some(v) => {
            let s = v
                .as_str()
                .filter(|s| s.len() == WAKE_TOKEN_HEX_LEN && hex64_re().is_match(s))
                .ok_or_else(|| {
                    BadArguments("lesson_propose: wake_token must be 64 lowercase hex characters".to_owned())
                })?;
            Some(s)
        }
    };
    let check_only = match args.get("check_only") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| BadArguments("lesson_propose: check_only must be a boolean".to_owned()))?,
    };
    if check_only && wake_token.is_none() {
        return Err(BadArguments(
            "lesson_propose: check_only requires wake_token".to_owned(),
        ));
    }

    let supersedes = optional_bounded_str(PROPOSE_TOOL, args, "supersedes", LESSON_ID_MAX)?;
    if let Some(sup) = supersedes {
        if !lesson_id_re().is_match(sup) {
            return Err(BadArguments(
                "lesson_propose: supersedes must match L000001".to_owned(),
            ));
        }
    }
    let contradicts =
        parse_optional_lesson_id_list(PROPOSE_TOOL, args, "contradicts", cfg.limits.lesson_ids)?;
    let relates_to =
        parse_optional_lesson_id_list(PROPOSE_TOOL, args, "relates_to", cfg.limits.lesson_ids)?;
    if wake_token.is_some() && (!contradicts.is_empty() || !relates_to.is_empty()) {
        return Err(BadArguments(
            "lesson_propose: contradicts and relates_to are not supported on a wake proposal"
                .to_owned(),
        ));
    }

    // Secret checks (fail closed before touching the store).
    if let Err(msg) = check_no_secrets(claim, "claim")
        .and_then(|()| check_no_secrets(category, "category"))
        .and_then(|()| check_no_secrets(op, "op"))
    {
        return Ok(refused_output(msg));
    }
    for node in &node_ids {
        if let Err(msg) = check_no_secrets(node, "node_ids") {
            return Ok(refused_output(msg));
        }
    }
    for item in &evidence {
        let res = if item.kind == "receipt" {
            check_no_secrets_allow_path(&item.reference, "evidence")
        } else {
            check_no_secrets(&item.reference, "evidence")
        };
        if let Err(msg) = res {
            return Ok(refused_output(msg));
        }
    }

    if check_only {
        let clauses = claim_clauses(claim);
        let ambiguous = ambiguous_clause_indices(&clauses);
        let mut issues = Map::new();
        if !ambiguous.is_empty() {
            issues.insert(
                "claim_support".into(),
                json!(format!(
                    "Rewrite ambiguous claim clause(s) ({:?}) to avoid alternatives ({}).",
                    ambiguous,
                    AMBIGUOUS_CLAUSE_WORDS.join(", ")
                )),
            );
        }
        if clauses.len() > cfg.rubric_limits.claims {
            issues.insert(
                "claim_support".into(),
                json!(format!(
                    "The claim has {} clauses; narrow it to at most {}.",
                    clauses.len(),
                    cfg.rubric_limits.claims
                )),
            );
        }
        if !evidence
            .iter()
            .any(|e| e.kind == "pr_sha" || e.kind == "receipt")
        {
            issues.insert(
                "evidence".into(),
                json!("Coach wake proposals need a PR SHA or gate receipt"),
            );
        }
        return Ok(ToolOutput {
            payload: json!({
                "ok": true,
                "ready": issues.is_empty(),
                "issues": Value::Object(issues),
                "claim_clauses": clauses
            }),
            is_error: false,
        });
    }

    let _store_lock = match acquire_store_lock(cfg) {
        Ok(lock) => lock,
        Err(e) => return Ok(refused_output(e)),
    };

    let mut store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };

    let mut ignore_ids: HashSet<String> = HashSet::new();
    if let Some(target_id) = supersedes {
        if !cfg.amend_held {
            return Ok(refused_output(
                "coach.rubric.amend_held is off; a held lesson can only be rejected",
            ));
        }
        let Some(target) = store.lessons.get(target_id) else {
            return Ok(refused_output(format!("no lesson {target_id}")));
        };
        if target.proposer != proposer || !target.proposer_pinned {
            return Ok(refused_output(format!(
                "only {target_id}'s own pinned proposer may supersede it"
            )));
        }
        if target.state != "proposed" {
            return Ok(refused_output(format!(
                "{target_id} is {}; only a proposed lesson held by the verifier rubric can be superseded",
                target.state
            )));
        }
        if !store
            .rubric_holds
            .contains(&(target_id.to_owned(), target.events))
        {
            return Ok(refused_output(format!(
                "{target_id} is not held by the verifier rubric; only a rubric-held proposed lesson can be superseded"
            )));
        }
        let chain = supersede_chain(&store.lessons, target_id);
        if chain.len() > cfg.max_supersedes {
            return Ok(refused_output(format!(
                "{target_id} already ends a chain of {} supersedes (max {})",
                chain.len() - 1,
                cfg.max_supersedes
            )));
        }
        for cid in chain {
            if let Some(prev) = store.lessons.get(&cid) {
                if prev.claim == claim
                    && prev.category == category
                    && prev.op == op
                    && prev.node_ids == node_ids
                    && prev.evidence == evidence
                {
                    return Ok(refused_output(format!(
                        "the amended draft is the same proposal as {cid}; change the claim, nodes or evidence"
                    )));
                }
            }
            ignore_ids.insert(cid);
        }
    }

    // Duplicate check against active/held keys.
    let key = dedup_key(claim);
    for (existing_id, lesson) in &store.lessons {
        if ignore_ids.contains(existing_id) {
            continue;
        }
        if !DUPLICATE_TARGETS.contains(&lesson.state.as_str()) {
            continue;
        }
        if lesson.category == category && lesson.key == key {
            let mut extra = Map::new();
            extra.insert("existing".into(), json!(existing_id));
            return Ok(refused_with_extra(
                format!("duplicate of {existing_id}"),
                extra,
            ));
        }
    }

    // Validate link targets exist.
    for target in contradicts.iter().chain(relates_to.iter()) {
        if !store.lessons.contains_key(target) {
            return Ok(refused_output(format!(
                "links name {target}, which is not a lesson"
            )));
        }
    }

    let lid = store.next_lesson_id();
    let review_at = now + (cfg.review_after_days as f64) * SECONDS_PER_DAY;
    let mut payload = Map::new();
    payload.insert("key".into(), json!(key));
    payload.insert("claim".into(), json!(claim));
    payload.insert("category".into(), json!(category));
    payload.insert("op".into(), json!(op));
    payload.insert("node_ids".into(), json!(node_ids));
    payload.insert(
        "evidence".into(),
        Value::Array(evidence.iter().map(EvidenceItem::to_json).collect()),
    );
    payload.insert(
        "provider".into(),
        cfg.providers
            .get(&proposer)
            .map(|p| json!(p))
            .unwrap_or(Value::Null),
    );
    payload.insert("pinned".into(), json!(true));
    payload.insert("review_at".into(), json!(review_at));
    if let Some(sup) = supersedes {
        payload.insert("supersedes".into(), json!(sup));
    }
    if !contradicts.is_empty() || !relates_to.is_empty() {
        let mut links = Map::new();
        if !contradicts.is_empty() {
            links.insert("contradicts".into(), json!(contradicts));
        }
        if !relates_to.is_empty() {
            links.insert("relates_to".into(), json!(relates_to));
        }
        payload.insert("links".into(), Value::Object(links));
    }

    if let Err(e) = store.append(&lid, "proposed", &proposer, payload, now) {
        return Ok(refused_output(e));
    }
    if let Some(sup) = supersedes {
        let mut sup_payload = Map::new();
        sup_payload.insert("reason".into(), json!(SUPERSEDED_REASON));
        sup_payload.insert("by".into(), json!(lid));
        if let Err(e) = store.append(sup, "rejected", &proposer, sup_payload, now) {
            return Ok(refused_output(e));
        }
    }
    if let Err(e) = save_store_atomic(cfg, &store) {
        return Ok(refused_output(e));
    }

    let mut out = store.lessons[&lid].to_view();
    out.insert("ok".into(), json!(true));
    out.insert(
        "near_duplicates".into(),
        Value::Array(near_duplicates(cfg, &store.lessons, &lid)),
    );
    Ok(ToolOutput {
        payload: Value::Object(out),
        is_error: false,
    })
}

#[derive(Debug, Clone)]
struct ParsedVerdict {
    supported: bool,
    generalizable: bool,
    duplicates: Vec<String>,
    conflicts: Vec<String>,
    class: String,
    note: String,
}

impl ParsedVerdict {
    fn to_json(&self) -> Value {
        json!({
            "supported": self.supported,
            "generalizable": self.generalizable,
            "duplicates": self.duplicates,
            "conflicts": self.conflicts,
            "class": self.class,
            "note": self.note
        })
    }
}

fn parse_verdict(
    args: &Map<String, Value>,
    limits: &CoachLimits,
) -> Result<ParsedVerdict, BadArguments> {
    let Some(val) = args.get("verdict") else {
        return Err(BadArguments(
            "lesson_verify: lesson_id and verdict are required".to_owned(),
        ));
    };
    let Some(obj) = val.as_object() else {
        return Err(BadArguments("lesson_verify: verdict must be an object".to_owned()));
    };
    let allowed = [
        "supported",
        "generalizable",
        "duplicates",
        "conflicts",
        "class",
        "note",
    ];
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(BadArguments(
                "lesson_verify: unknown key in verdict".to_owned(),
            ));
        }
    }
    let supported = obj
        .get("supported")
        .and_then(Value::as_bool)
        .ok_or_else(|| BadArguments("lesson_verify: verdict.supported must be a boolean".to_owned()))?;
    let generalizable = obj
        .get("generalizable")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            BadArguments("lesson_verify: verdict.generalizable must be a boolean".to_owned())
        })?;
    let class = obj
        .get("class")
        .and_then(Value::as_str)
        .filter(|c| LEVELS.contains(c))
        .ok_or_else(|| BadArguments("lesson_verify: verdict.class must be L2 or L3".to_owned()))?
        .to_owned();

    let parse_id_arr = |field: &str| -> Result<Vec<String>, BadArguments> {
        let Some(v) = obj.get(field) else {
            return Err(BadArguments(format!(
                "lesson_verify: verdict.{field} is required"
            )));
        };
        let Some(arr) = v.as_array() else {
            return Err(BadArguments(format!(
                "lesson_verify: verdict.{field} must be a list"
            )));
        };
        if arr.len() > limits.lesson_ids {
            return Err(BadArguments(format!(
                "lesson_verify: verdict.{field} exceeds limit {}",
                limits.lesson_ids
            )));
        }
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err(BadArguments(format!(
                    "lesson_verify: verdict.{field} items must be strings"
                )));
            };
            if !lesson_id_re().is_match(s) {
                return Err(BadArguments(format!(
                    "lesson_verify: invalid lesson id in verdict.{field}"
                )));
            }
            out.push(s.to_owned());
        }
        Ok(out)
    };
    let duplicates = parse_id_arr("duplicates")?;
    let conflicts = parse_id_arr("conflicts")?;

    let note = match obj.get("note") {
        None => String::new(),
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| BadArguments("lesson_verify: verdict.note must be a string".to_owned()))?;
            if s.chars().count() > limits.note_chars {
                return Err(BadArguments(format!(
                    "lesson_verify: verdict.note must be at most {} characters",
                    limits.note_chars
                )));
            }
            s.to_owned()
        }
    };

    Ok(ParsedVerdict {
        supported,
        generalizable,
        duplicates,
        conflicts,
        class,
        note,
    })
}

fn validate_rubric_evidence_ids(
    ev_ids: &[Value],
    what: &str,
    min_items: usize,
    max_items: usize,
    lesson_evidence_len: usize,
    allowed_server_id: Option<&str>,
) -> Result<(), String> {
    if ev_ids.len() < min_items || ev_ids.len() > max_items {
        return Err(format!(
            "{what} must list {min_items}-{max_items} evidence IDs"
        ));
    }
    let mut seen = HashSet::with_capacity(ev_ids.len());
    for ev in ev_ids {
        let s = ev
            .as_str()
            .ok_or_else(|| format!("{what} must be strings"))?;
        if !seen.insert(s) {
            return Err(format!("{what} repeats an evidence ID"));
        }
        if allowed_server_id == Some(s) {
            continue;
        }
        let Some(caps) = rubric_evidence_re().captures(s) else {
            return Err(format!("{what} has invalid citation"));
        };
        let idx = caps[1]
            .parse::<usize>()
            .map_err(|_| format!("{what} has invalid citation index"))?;
        if idx < 1 || idx > lesson_evidence_len {
            return Err(format!(
                "{what} cites {s} which is out of range (1..={lesson_evidence_len})"
            ));
        }
    }
    Ok(())
}

fn validate_rubric_text(
    val: &Value,
    what: &str,
    max_chars: usize,
    allow_empty: bool,
) -> Result<String, String> {
    let s = val
        .as_str()
        .ok_or_else(|| format!("{what} must be a string"))?;
    if !allow_empty && s.trim().is_empty() {
        return Err(format!("{what} must not be blank"));
    }
    if s.chars().count() > max_chars {
        return Err(format!("{what} exceeds note_chars ({max_chars})"));
    }
    check_no_secrets(s, what)?;
    Ok(s.to_owned())
}

/// Evaluate an optional structured rubric against the lesson revision and rubric_limits.
/// Returns `Ok((all_pass, non_pass))` or `Err(validation_error)`.
fn validate_and_eval_rubric(
    rubric: &Value,
    lesson: &Lesson,
    generation: &str,
    limits: &RubricLimits,
) -> Result<(bool, Vec<String>), String> {
    let encoded = serde_json::to_vec(rubric).map_err(|_| "rubric serialization failed".to_owned())?;
    if encoded.len() > limits.max_bytes {
        return Err(format!("rubric exceeds max_bytes ({})", limits.max_bytes));
    }
    let obj = rubric
        .as_object()
        .ok_or_else(|| "rubric must be a JSON object".to_owned())?;
    for k in obj.keys() {
        if !RUBRIC_KEYS.contains(&k.as_str()) {
            return Err(format!("rubric has unknown key '{k}'"));
        }
    }
    if obj.get("schema_version").and_then(Value::as_u64) != Some(RUBRIC_VERSION) {
        return Err("rubric.schema_version must be 1".to_owned());
    }
    if obj.get("proposal_id").and_then(Value::as_str) != Some(lesson.id.as_str()) {
        return Err("rubric.proposal_id does not match lesson_id".to_owned());
    }
    let expected_origin = proposal_origin_sha256(lesson, generation, lesson.events);
    if obj.get("proposal_origin_sha256").and_then(Value::as_str) != Some(expected_origin.as_str()) {
        return Err("rubric.proposal_origin_sha256 does not match lesson revision".to_owned());
    }
    if obj.get("expected_proposal_seq").and_then(Value::as_u64) != Some(lesson.events) {
        return Err("rubric.expected_proposal_seq does not match lesson revision".to_owned());
    }
    let checks = obj
        .get("checks")
        .and_then(Value::as_object)
        .ok_or_else(|| "rubric.checks must be an object".to_owned())?;
    for k in checks.keys() {
        if !RUBRIC_CHECKS.contains(&k.as_str()) {
            return Err(format!("rubric.checks has unknown check '{k}'"));
        }
    }

    let clauses = claim_clauses(&lesson.claim);
    let mut non_pass = Vec::new();
    for check_name in RUBRIC_CHECKS {
        let what = format!("rubric.checks.{check_name}");
        let check = checks
            .get(check_name)
            .and_then(Value::as_object)
            .ok_or_else(|| format!("rubric.checks missing {check_name}"))?;
        for k in check.keys() {
            let allowed = matches!(k.as_str(), "result" | "evidence_ids" | "reason_code" | "note")
                || (check_name == "claim_support" && k == "claims")
                || (check_name == "generalizability" && k == "boundary")
                || (check_name == "counterexamples" && k == "scenario");
            if !allowed {
                return Err(format!("{what} has unknown key '{k}'"));
            }
        }
        let result = check
            .get("result")
            .and_then(Value::as_str)
            .filter(|r| RUBRIC_RESULTS.contains(r))
            .ok_or_else(|| format!("{what}.result invalid"))?;
        let reason_code = check
            .get("reason_code")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{what}.reason_code missing"))?;
        if !rubric_reason_codes_for(check_name, result).contains(&reason_code) {
            return Err(format!(
                "{what}.reason_code '{reason_code}' is not valid for result '{result}'"
            ));
        }
        let ev_ids = check
            .get("evidence_ids")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{what}.evidence_ids missing"))?;
        let min_ev = if result == "unknown" { 0 } else { 1 };
        let allowed_srv = match check_name {
            "origin_identity" => Some(RUBRIC_ORIGIN_ID),
            "policy_scope" => Some(RUBRIC_POLICY_ID),
            _ => None,
        };
        validate_rubric_evidence_ids(
            ev_ids,
            &format!("{what}.evidence_ids"),
            min_ev,
            limits.evidence_ids,
            lesson.evidence.len(),
            allowed_srv,
        )?;

        if let Some(note_val) = check.get("note") {
            let allow_empty = check_name == "counterexamples" && result == "pass";
            validate_rubric_text(
                note_val,
                &format!("{what}.note"),
                limits.note_chars,
                allow_empty,
            )?;
        } else if check_name == "counterexamples" && result == "fail" {
            return Err(format!("{what}.note is required when result is fail"));
        }

        if check_name == "claim_support" && (result == "pass" || check.contains_key("claims")) {
            let claims_arr = check
                .get("claims")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("{what}.claims must be a list"))?;
            if claims_arr.is_empty() || claims_arr.len() > limits.claims {
                return Err(format!(
                    "{what}.claims must list 1-{} claims",
                    limits.claims
                ));
            }
            let mut seen_indices = HashSet::with_capacity(claims_arr.len());
            for item in claims_arr {
                let item_obj = item
                    .as_object()
                    .ok_or_else(|| format!("{what}.claims items must be objects"))?;
                if item_obj.len() != RUBRIC_CLAIM_KEYS.len()
                    || item_obj
                        .keys()
                        .any(|k| !RUBRIC_CLAIM_KEYS.contains(&k.as_str()))
                {
                    return Err(format!(
                        "{what}.claims items must have exact keys index and evidence_ids"
                    ));
                }
                let idx_u64 = item_obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| format!("{what}.claims index must be a positive integer"))?;
                let idx = usize::try_from(idx_u64)
                    .map_err(|_| format!("{what}.claims index out of range"))?;
                if idx < 1 || idx > limits.claims || (!clauses.is_empty() && idx > clauses.len()) {
                    return Err(format!("{what}.claims index {idx} out of range"));
                }
                if !seen_indices.insert(idx) {
                    return Err(format!("{what}.claims repeats index {idx}"));
                }
                let c_ev = item_obj
                    .get("evidence_ids")
                    .and_then(Value::as_array)
                    .ok_or_else(|| format!("{what}.claims.evidence_ids must be a list"))?;
                validate_rubric_evidence_ids(
                    c_ev,
                    &format!("{what}.claims.evidence_ids"),
                    1,
                    limits.claim_evidence_ids,
                    lesson.evidence.len(),
                    None,
                )?;
            }
            if result == "pass" && !clauses.is_empty() {
                for expected_idx in 1..=clauses.len() {
                    if !seen_indices.contains(&expected_idx) {
                        return Err(format!(
                            "{what}.claims pass must map every claim clause 1-{}",
                            clauses.len()
                        ));
                    }
                }
            }
        }

        if check_name == "generalizability" && (result == "pass" || check.contains_key("boundary"))
        {
            let boundary_val = check
                .get("boundary")
                .ok_or_else(|| format!("{what}.boundary is required when result is pass"))?;
            validate_rubric_text(boundary_val, &format!("{what}.boundary"), limits.note_chars, false)?;
        }

        if check_name == "counterexamples" {
            if let Some(scen_val) = check.get("scenario") {
                let s = validate_rubric_text(
                    scen_val,
                    &format!("{what}.scenario"),
                    limits.note_chars,
                    false,
                )?;
                if !rubric_scenario_re().is_match(&s) {
                    return Err(format!(
                        "{what}.scenario must name a suite or module (letters, digits, _, space, ., / or -)"
                    ));
                }
            }
        }

        if result != "pass" {
            non_pass.push(format!("{check_name}:{result}:{reason_code}"));
        }
    }
    Ok((non_pass.is_empty(), non_pass))
}

struct WorkflowGraphNodes {
    nodes: HashMap<String, bool>,
}

fn load_graph_file(path: &Path, root: Option<&Path>) -> Result<Option<WorkflowGraphNodes>, String> {
    let read = read_bytes(path, root, MAX_STORE_BYTES);
    match read.state {
        SourceState::Missing => Ok(None),
        SourceState::Ok => {
            let bytes = read
                .bytes
                .ok_or_else(|| "workflow graph bytes missing".to_owned())?;
            let val = parse_strict_bytes(&bytes, MAX_FILE_JSON_DEPTH)
                .map_err(|_| "workflow graph JSON invalid".to_owned())?;
            let obj = val
                .as_object()
                .ok_or_else(|| "workflow graph must be a JSON object".to_owned())?;
            let nodes_arr = obj
                .get("nodes")
                .and_then(Value::as_array)
                .ok_or_else(|| "workflow graph missing nodes array".to_owned())?;
            let mut nodes = HashMap::with_capacity(nodes_arr.len());
            for item in nodes_arr {
                let nobj = item
                    .as_object()
                    .ok_or_else(|| "workflow graph node must be an object".to_owned())?;
                let id = nobj
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "workflow graph node missing id".to_owned())?;
                let protected = RESERVED_NODES.contains(&id) || nobj.contains_key("protected");
                nodes.insert(id.to_owned(), protected);
            }
            Ok(Some(WorkflowGraphNodes { nodes }))
        }
        other => Err(format!("workflow graph unreadable ({})", other.as_str())),
    }
}

fn load_configured_workflow_graph(cfg: &CoachConfig) -> Option<Result<WorkflowGraphNodes, String>> {
    let primary = cfg.graph_path.as_ref();
    let fallback = cfg.graph_fallback.as_ref();
    if primary.is_none() && fallback.is_none() {
        return None;
    }
    if let Some((path, root)) = primary {
        match load_graph_file(path, root.as_deref()) {
            Ok(Some(g)) => return Some(Ok(g)),
            Ok(None) => {}
            Err(e) => return Some(Err(e)),
        }
    }
    if let Some((path, root)) = fallback {
        match load_graph_file(path, root.as_deref()) {
            Ok(Some(g)) => return Some(Ok(g)),
            Ok(None) => return Some(Err("workflow graph file not found".to_owned())),
            Err(e) => return Some(Err(e)),
        }
    }
    Some(Err("workflow graph file not found".to_owned()))
}

fn classify_for_l3(cfg: &CoachConfig, lesson: &Lesson, verdict: &ParsedVerdict) -> Vec<String> {
    let mut reasons = Vec::new();
    if !lesson.proposer_pinned {
        reasons.push("proposer is not pinned".to_owned());
    }
    if verdict.class != "L3" {
        reasons.push("verifier classified lesson as L2".to_owned());
    }
    if !verdict.generalizable {
        reasons.push("verdict.generalizable is false".to_owned());
    }
    if !verdict.conflicts.is_empty() {
        reasons.push(format!(
            "verifier names conflicts: {}",
            verdict.conflicts.join(", ")
        ));
    }
    if !cfg.l3_categories.contains(&lesson.category) {
        reasons.push(format!("category '{}' is not in l3_categories", lesson.category));
    }
    if !cfg.additive_ops.contains(&lesson.op) {
        reasons.push(format!("op '{}' is not in additive_ops", lesson.op));
    }
    if lesson.node_ids.is_empty() {
        reasons.push("no target node".to_owned());
    } else if let Some(graph_res) = load_configured_workflow_graph(cfg) {
        match graph_res {
            Ok(graph) => {
                for node in &lesson.node_ids {
                    match graph.nodes.get(node) {
                        None => reasons.push(format!("unknown target node '{node}'")),
                        Some(true) => reasons.push(format!("protected target node '{node}'")),
                        Some(false) => {}
                    }
                }
            }
            Err(e) => {
                reasons.push(format!("workflow graph unavailable: {e}"));
            }
        }
    } else {
        for node in &lesson.node_ids {
            if RESERVED_NODES.contains(&node.as_str()) {
                reasons.push(format!("node '{node}' is protected"));
            }
        }
    }
    let mut texts: Vec<&str> = vec![&lesson.claim, &lesson.category, &lesson.op];
    for node in &lesson.node_ids {
        texts.push(node.as_str());
    }
    if has_non_ascii_confusable(&texts) {
        reasons.push("non-ASCII confusable letter, mark, or digit detected".to_owned());
    }
    let hits = deny_hits(&texts, &cfg.deny_words, &cfg.deny_allow_phrases);
    if !hits.is_empty() {
        reasons.push(format!("deny word(s) matched: {}", hits.join(", ")));
    }
    reasons
}

fn handle_verify(
    cfg: &CoachConfig,
    args: &Map<String, Value>,
    pinned_agent: Option<&str>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(
        VERIFY_TOOL,
        args,
        &["agent", "lesson_id", "verdict", "rubric", "wake_token"],
    )?;

    let arg_agent = optional_bounded_str(VERIFY_TOOL, args, "agent", FILTER_MAX)?;
    let verifier = resolve_pinned_actor(VERIFY_TOOL, pinned_agent, arg_agent)?;

    let lid = require_bounded_str(VERIFY_TOOL, args, "lesson_id", LESSON_ID_MAX)?;
    if !lesson_id_re().is_match(lid) {
        return Err(BadArguments(
            "lesson_verify: lesson_id must match L000001".to_owned(),
        ));
    }
    if let Some(wt) = args.get("wake_token") {
        let ok = wt
            .as_str()
            .is_some_and(|s| s.len() == WAKE_TOKEN_HEX_LEN && hex64_re().is_match(s));
        if !ok {
            return Err(BadArguments(
                "lesson_verify: wake_token must be 64 lowercase hex characters".to_owned(),
            ));
        }
    }
    let verdict = parse_verdict(args, &cfg.limits)?;
    if let Err(msg) = check_no_secrets(&verdict.note, "verdict.note") {
        return Ok(refused_output(msg));
    }
    if let Some(r) = args.get("rubric") {
        if !r.is_object() {
            return Err(BadArguments("lesson_verify: rubric must be an object".to_owned()));
        }
    }

    let _store_lock = match acquire_store_lock(cfg) {
        Ok(lock) => lock,
        Err(e) => return Ok(refused_output(e)),
    };

    let mut store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };

    let Some(lesson) = store.lessons.get(lid).cloned() else {
        return Ok(refused_output(format!("no lesson {lid}")));
    };
    if lesson.state != "proposed" {
        return Ok(refused_output(format!(
            "cannot verify {lid}: state is {} (expected proposed)",
            lesson.state
        )));
    }
    if verifier == lesson.proposer {
        return Ok(refused_output(format!(
            "the verifier must not be the proposer ({verifier})"
        )));
    }
    if !cfg.verifiers.contains(&verifier) {
        return Ok(refused_output(format!(
            "{verifier} is not in coach.verifiers"
        )));
    }
    let Some(mine) = cfg.providers.get(&verifier) else {
        return Ok(refused_output(format!("unknown provider for {verifier}")));
    };
    let Some(theirs) = lesson.provider.as_deref() else {
        return Ok(refused_output(format!(
            "unknown provider for {}",
            lesson.proposer
        )));
    };
    if mine == theirs {
        return Ok(refused_output(format!(
            "the verifier must use a different provider than the proposer (both {mine})"
        )));
    }

    for dup in &verdict.duplicates {
        let valid_target = dup != lid
            && store
                .lessons
                .get(dup)
                .is_some_and(|l| DUPLICATE_TARGETS.contains(&l.state.as_str()));
        if !valid_target {
            return Err(BadArguments(
                "verdict.duplicates must name other lessons that still hold their dedup key"
                    .to_owned(),
            ));
        }
    }

    let rejecting = !verdict.duplicates.is_empty() || !verdict.supported;
    let mut rubric_summary: Option<Value> = None;

    if cfg.rubric_mode != RubricMode::Off && !rejecting {
        match args.get("rubric") {
            Some(rubric_val) => {
                match validate_and_eval_rubric(
                    rubric_val,
                    &lesson,
                    &store.generation,
                    &cfg.rubric_limits,
                ) {
                    Ok((all_pass, non_pass)) => {
                        let decision = if all_pass {
                            "passed"
                        } else if cfg.rubric_mode == RubricMode::Enforce {
                            "held"
                        } else {
                            "advisory"
                        };
                        rubric_summary = Some(json!({
                            "decision": decision,
                            "non_pass": non_pass
                        }));
                        if decision == "held" {
                            store.rubric_holds.insert((lid.to_owned(), lesson.events));
                            if let Err(e) = save_store_atomic(cfg, &store) {
                                return Ok(refused_output(e));
                            }
                            return Ok(ToolOutput {
                                payload: json!({
                                    "ok": true,
                                    "id": lid,
                                    "state": lesson.state,
                                    "held": true,
                                    "rubric": rubric_summary
                                }),
                                is_error: false,
                            });
                        }
                    }
                    Err(msg) => return Ok(refused_output(msg)),
                }
            }
            None if cfg.rubric_mode == RubricMode::Enforce => {
                store.rubric_holds.insert((lid.to_owned(), lesson.events));
                if let Err(e) = save_store_atomic(cfg, &store) {
                    return Ok(refused_output(e));
                }
                return Ok(ToolOutput {
                    payload: json!({
                        "ok": true,
                        "id": lid,
                        "state": lesson.state,
                        "held": true,
                        "rubric": {
                            "decision": "held",
                            "non_pass": ["rubric:missing"]
                        }
                    }),
                    is_error: false,
                });
            }
            None => {}
        }
    }

    let mut pruned = Vec::new();
    let mut level: Option<&str> = None;
    let mut reasons: Vec<String> = Vec::new();

    if !verdict.duplicates.is_empty() {
        let mut p = Map::new();
        p.insert("reason".into(), json!(DUPLICATE_REASON));
        p.insert("verdict".into(), verdict.to_json());
        if let Err(e) = store.append(lid, "rejected", &verifier, p, now) {
            return Ok(refused_output(e));
        }
    } else if !verdict.supported {
        let mut p = Map::new();
        p.insert("reason".into(), json!(UNSUPPORTED_REASON));
        p.insert("verdict".into(), verdict.to_json());
        if let Err(e) = store.append(lid, "rejected", &verifier, p, now) {
            return Ok(refused_output(e));
        }
    } else {
        let mut vp = Map::new();
        vp.insert("verdict".into(), verdict.to_json());
        vp.insert("provider".into(), json!(mine));
        vp.insert("pinned".into(), json!(true));
        if let Err(e) = store.append(lid, "verified", &verifier, vp, now) {
            return Ok(refused_output(e));
        }

        reasons = classify_for_l3(cfg, &lesson, &verdict);
        let l3_eligible = reasons.is_empty();
        level = Some(if l3_eligible { "L3" } else { "L2" });

        let mut cp = Map::new();
        cp.insert("level".into(), json!(level));
        cp.insert("reasons".into(), json!(reasons));
        if let Err(e) = store.append(lid, "classified", "coach", cp, now) {
            return Ok(refused_output(e));
        }

        if l3_eligible {
            if cfg.mode == CoachMode::On {
                // Enforce active_cap_per_category by retiring lowest-hit, then oldest active lessons.
                let mut active_in_cat: Vec<(u64, String)> = store
                    .lessons
                    .values()
                    .filter(|l| l.state == "active" && l.category == lesson.category)
                    .map(|l| (l.hits, l.id.clone()))
                    .collect();
                active_in_cat.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let excess = active_in_cat
                    .len()
                    .saturating_add(1)
                    .saturating_sub(cfg.active_cap_per_category);
                for (_, evict_id) in active_in_cat.into_iter().take(excess) {
                    let mut rp = Map::new();
                    rp.insert("reason".into(), json!(PRUNED_CAP_REASON));
                    rp.insert("for".into(), json!(lid));
                    if let Err(e) = store.append(&evict_id, "retired", "coach", rp, now) {
                        return Ok(refused_output(e));
                    }
                    pruned.push(evict_id);
                }
                let mut ap = Map::new();
                ap.insert("pruned".into(), json!(pruned));
                if let Err(e) = store.append(lid, "active", "coach", ap, now) {
                    return Ok(refused_output(e));
                }
            } else {
                // Shadow mode: record shadow_would_activate and keep lesson in verified state.
                if let Err(e) =
                    store.append(lid, "shadow_would_activate", "coach", Map::new(), now)
                {
                    return Ok(refused_output(e));
                }
            }
        } else {
            let mut rp = Map::new();
            rp.insert("reason".into(), json!(INELIGIBLE_REASON));
            rp.insert("reasons".into(), json!(reasons));
            if let Err(e) = store.append(lid, "rejected", "coach", rp, now) {
                return Ok(refused_output(e));
            }
        }
    }

    if let Err(e) = save_store_atomic(cfg, &store) {
        return Ok(refused_output(e));
    }

    let final_state = store.lessons[lid].state.clone();
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("id".into(), json!(lid));
    out.insert("state".into(), json!(final_state));
    out.insert("level".into(), json!(level));
    out.insert("reasons".into(), json!(reasons));
    out.insert("pruned".into(), json!(pruned));
    if let Some(rs) = rubric_summary {
        out.insert("rubric".into(), rs);
    }
    Ok(ToolOutput {
        payload: Value::Object(out),
        is_error: false,
    })
}
