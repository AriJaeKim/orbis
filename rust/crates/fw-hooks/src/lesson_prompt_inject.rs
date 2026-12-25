//! Native Rust `lesson_prompt_inject` `UserPromptSubmit` hook.
//!
//! Opt-in via `hooks-config.json` (`enabled: true` and `modules.lesson_prompt_inject.enabled: true`)
//! or `<skill_dir>/config.json` (`lesson_prompt_inject.enabled: true` or
//! `workflow_rules.coach.lesson_match.enabled: true` with `mode != "off"`).
//!
//! Fail-closed `UserPromptSubmit` hook (Coach lesson store is strictly read-only;
//! bounded per-session dedup state persists under `<skill_dir>/daemon/lesson-inject-dedup.json`):
//! - Matches only live verified lessons (`state == "active"` or legacy `"approved"`).
//! - Rejects symlinks, Windows reparse points, parent traversal, and oversized files via
//!   [`crate::core_compat::storage::read_bytes_bounded`].
//! - Redacts secrets via [`fw_core::redact::scrub_for_export`] and bounds both character count
//!   and serialized JSON output bytes.
//! - Any disabled switch, missing/corrupt store, invalid input, or budget exhaustion emits no
//!   context and never blocks a prompt.
#![forbid(unsafe_code)]

use crate::core_compat::json::{
    parse_strict, to_python_json_compact, JsonLimits, NonFinitePolicy,
};
use crate::core_compat::storage::{
    abspath, atomic_write_bytes, lock_sidecar, read_bytes_bounded, ReadState,
};
use fw_core::bm25::{stem_english, Bm25Document, Bm25Index};
use fw_core::redact::scrub_for_export;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Hook module name accepted by `fw-hook-shim --module lesson_prompt_inject`.
pub const MODULE_NAME: &str = "lesson_prompt_inject";
/// Hook event handled by this module.
pub const HOOK_EVENT_USER_PROMPT_SUBMIT: &str = "UserPromptSubmit";
/// Markdown heading for the injected Coach lessons block.
pub const INJECTION_TITLE: &str = "## Coach lessons";
/// Intro line for the injected Coach lessons block.
pub const INJECTION_INTRO: &str =
    "Confirmed workflow lessons that match this task; follow them where they apply.";
/// Default maximum number of matched lessons included in one injection.
pub const DEFAULT_LIMIT: usize = 5;
/// Lower bound on configurable matched lesson limit.
pub const MIN_LIMIT: usize = 1;
/// Hard ceiling on configurable matched lesson limit.
pub const MAX_LIMIT: usize = 50;
/// Default maximum Unicode scalar values in the rendered injection block.
pub const DEFAULT_MAX_CHARS: usize = 2_000;
/// Lower bound on configurable `max_chars`.
pub const MIN_MAX_CHARS: usize = 64;
/// Hard ceiling on configurable `max_chars`.
pub const MAX_CHARS_CEILING: usize = 20_000;
/// Default maximum serialized JSON output bytes (including trailing newline).
pub const DEFAULT_OUTPUT_BYTES: usize = 4_096;
/// Lower bound on configurable `limits.output_bytes`.
pub const MIN_OUTPUT_BYTES: usize = 256;
/// Hard ceiling on configurable `limits.output_bytes`.
pub const MAX_OUTPUT_BYTES: usize = 32_768;
/// Maximum prompt characters inspected for keyword extraction.
pub const MAX_PROMPT_INPUT_CHARS: usize = 20_000;
/// Maximum distinct keywords extracted per prompt or lesson.
pub const KEYWORD_CAP: usize = 24;
/// Minimum Unicode scalar length of a candidate keyword token.
pub const KEYWORD_MIN_CHARS: usize = 3;
/// Keyword weight for words in a lesson's claim body.
pub const KEYWORD_CLAIM_WEIGHT: usize = 1;
/// Keyword weight for words in a lesson's scope (`category`, `op`, `nodes`).
pub const KEYWORD_SCOPE_WEIGHT: usize = 2;
/// Default minimum milli-BM25 score required before injecting a matched lesson (`1.500`).
pub const DEFAULT_MIN_SCORE_MILLI: usize = 1_500;
/// Maximum tracked sessions in the bounded session deduplication LRU.
pub const MAX_DEDUP_SESSIONS: usize = 256;
/// Maximum lesson IDs remembered per session in the bounded deduplication store.
const MAX_DEDUP_IDS_PER_SESSION: usize = 256;
/// Maximum on-disk byte size accepted for the durable session deduplication store (256 KiB).
const MAX_DEDUP_FILE_BYTES: usize = 256 * 1024;
const DEDUP_STORE_FILE: &str = "lesson-inject-dedup.json";
const DEDUP_LOCK_FILE: &str = "lesson-inject-dedup.lock";
/// Minimum effective corpus size for BM25 IDF so 1–3 lesson stores remain discriminative.
const MIN_IDF_CORPUS_SIZE: usize = 4;
/// Maximum stdin payload bytes read from the host harness.
pub const MAX_STDIN_BYTES: usize = 1 << 20;
/// Maximum hooks-config / config.json file size accepted.
pub const MAX_CONFIG_BYTES: usize = 1 << 20;
/// Maximum on-disk Coach lessons store size accepted (4 MiB).
pub const MAX_STORE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum JSON nesting depth accepted for stdin, config, and lesson stores.
pub const MAX_JSON_DEPTH: usize = 64;
/// Maximum Unicode scalar values retained per lesson claim.
pub const MAX_CLAIM_CHARS: usize = 512;
/// Maximum Unicode scalar values retained per lesson category.
pub const MAX_CATEGORY_CHARS: usize = 64;
/// Maximum Unicode scalar values retained per lesson operation.
pub const MAX_OP_CHARS: usize = 64;
/// Maximum Unicode scalar values accepted in a lesson ID.
pub const MAX_ID_CHARS: usize = 64;
/// Maximum number of target nodes inspected per lesson.
pub const MAX_NODES: usize = 32;
/// Maximum Unicode scalar values retained per target node ID.
pub const MAX_NODE_CHARS: usize = 128;
/// Ellipsis appended when truncating the first lesson claim to fit `max_chars`.
const SUMMARY_CUT: &str = "...";
/// Single LF byte written after the compact JSON hook envelope.
const NEWLINE_BYTES: usize = 1;
/// Default operation label when a lesson snapshot omits `op`.
const DEFAULT_LESSON_OP: &str = "annotate";
/// Hooks config file name checked inside `<skill_dir>` when `--config` is omitted.
pub const HOOKS_CONFIG_FILE: &str = "hooks-config.json";
/// Fallback skill config file name checked inside `<skill_dir>`.
pub const SKILL_CONFIG_FILE: &str = "config.json";
/// Daemon subdirectory inside `<skill_dir>` probed for default Coach stores.
const DAEMON_DIR: &str = "daemon";
/// Default Coach lesson store filenames probed in priority order.
const DEFAULT_STORE_FILES: [&str; 2] = ["coach-lessons.json", "coach-lessons.jsonl"];
/// Input keys inspected in order for prompt text.
const PROMPT_KEYS: [&str; 2] = ["prompt", "user_prompt"];
/// Optional host character cap key sent on the hook event.
const HOST_CHARS_KEY: &str = "context_max_chars";
/// Optional host serialized-byte cap key sent on the hook event.
const HOST_BYTES_KEY: &str = "context_max_bytes";
/// Lesson states eligible for prompt injection (active L3 and legacy approved L2).
const LIVE_STATES: [&str; 2] = ["active", "approved"];
/// Expected schema version for daemon Coach lessons JSON snapshots.
const EXPECTED_SCHEMA_VERSION: u64 = 1;
/// Initial sequence number for a lesson's first event in a JSONL event log.
const INITIAL_EVENT_SEQ: u64 = 1;

/// English stopwords excluded from keyword extraction (parity with `tools/coach_lessons.py`).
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

/// Effective opt-in configuration for `lesson_prompt_inject`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LessonInjectConfig {
    pub enabled: bool,
    pub skill_dir: Option<PathBuf>,
    pub store_path: Option<PathBuf>,
    pub limit: usize,
    pub max_chars: usize,
    pub output_bytes: usize,
    pub min_score_milli: usize,
}

impl Default for LessonInjectConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            skill_dir: None,
            store_path: None,
            limit: DEFAULT_LIMIT,
            max_chars: DEFAULT_MAX_CHARS,
            output_bytes: DEFAULT_OUTPUT_BYTES,
            min_score_milli: DEFAULT_MIN_SCORE_MILLI,
        }
    }
}

/// Bounded LRU tracking lesson IDs already injected per session (zero duplicates across turns
/// and across one-shot `fw-hook-shim` process invocations).
#[derive(Debug, Default)]
pub struct SessionDedup {
    injected: BTreeMap<String, BTreeSet<String>>,
    order: VecDeque<String>,
}

impl SessionDedup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn already_injected(&self, session_id: &str, lesson_id: &str) -> bool {
        self.injected
            .get(session_id)
            .is_some_and(|seen| seen.contains(lesson_id))
    }

    pub fn seen_set(&self, session_id: &str) -> Option<&BTreeSet<String>> {
        self.injected.get(session_id)
    }

    pub fn record(&mut self, session_id: &str, lesson_ids: impl IntoIterator<Item = String>) {
        if session_id.trim().is_empty() {
            return;
        }
        let mut seen = self.injected.remove(session_id).unwrap_or_default();
        self.order.retain(|s| s != session_id);
        for id in lesson_ids {
            if seen.len() >= MAX_DEDUP_IDS_PER_SESSION {
                break;
            }
            seen.insert(id);
        }
        self.injected.insert(session_id.to_owned(), seen);
        self.order.push_back(session_id.to_owned());
        while self.injected.len() > MAX_DEDUP_SESSIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.injected.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn clear_session(&mut self, session_id: &str) {
        self.injected.remove(session_id);
        self.order.retain(|s| s != session_id);
    }

    fn from_json(doc: &Value) -> Option<Self> {
        let obj = doc.as_object()?;
        if obj.get("schema_version")?.as_u64()? != EXPECTED_SCHEMA_VERSION {
            return None;
        }
        let sessions = obj.get("sessions")?.as_array()?;
        let mut out = Self::new();
        for entry in sessions.iter().take(MAX_DEDUP_SESSIONS) {
            let e = entry.as_object()?;
            let sid = e.get("session_id")?.as_str()?.trim();
            if sid.is_empty() || sid.len() > MAX_NODE_CHARS {
                continue;
            }
            let ids: Vec<String> = e
                .get("lesson_ids")?
                .as_array()?
                .iter()
                .filter_map(|v| v.as_str().and_then(validate_id))
                .take(MAX_DEDUP_IDS_PER_SESSION)
                .collect();
            out.record(sid, ids);
        }
        Some(out)
    }

    fn to_json_bytes(&self) -> Vec<u8> {
        let sessions: Vec<Value> = self
            .order
            .iter()
            .filter_map(|sid| {
                let ids = self.injected.get(sid)?;
                Some(json!({
                    "session_id": sid,
                    "lesson_ids": ids.iter().collect::<Vec<_>>(),
                }))
            })
            .collect();
        to_python_json_compact(&json!({
            "schema_version": EXPECTED_SCHEMA_VERSION,
            "sessions": sessions,
        }))
        .into_bytes()
    }
}

fn durable_dedup_paths(skill_dir: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    if skill_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let root = abspath(skill_dir);
    if !verify_dir_no_reparse(&root) {
        return None;
    }
    let daemon = root.join(DAEMON_DIR);
    if daemon.exists() && !verify_dir_no_reparse(&daemon) {
        return None;
    }
    let _ = std::fs::create_dir_all(&daemon);
    if !verify_dir_no_reparse(&daemon) {
        return None;
    }
    Some((
        root,
        daemon.join(DEDUP_STORE_FILE),
        daemon.join(DEDUP_LOCK_FILE),
    ))
}

fn load_durable_dedup(root: &Path, store_path: &Path) -> SessionDedup {
    let (raw, state) = read_bytes_bounded(store_path, Some(root), MAX_DEDUP_FILE_BYTES);
    if state != ReadState::Ok {
        return SessionDedup::new();
    }
    raw.and_then(|bytes| parse_strict(&bytes, strict_limits(MAX_DEDUP_FILE_BYTES)).ok())
        .and_then(|doc| SessionDedup::from_json(&doc))
        .unwrap_or_default()
}

fn global_dedup() -> &'static Mutex<SessionDedup> {
    static DEDUP: OnceLock<Mutex<SessionDedup>> = OnceLock::new();
    DEDUP.get_or_init(|| Mutex::new(SessionDedup::new()))
}

/// Clear in-memory session deduplication state for `session_id` (e.g. on `/clear` or test reset).
pub fn clear_session_dedup(session_id: &str) {
    global_dedup()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear_session(session_id);
}

/// Sanitized live Coach lesson candidate eligible for prompt matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveLesson {
    pub id: String,
    pub claim: String,
    pub category: String,
    pub op: String,
    pub nodes: Vec<String>,
}

/// Ranked lesson match result for a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedLesson {
    pub lesson: LiveLesson,
    pub score: usize,
    pub matched_keywords: Vec<String>,
}

fn strict_limits(max_bytes: usize) -> JsonLimits {
    JsonLimits {
        max_bytes,
        max_depth: MAX_JSON_DEPTH,
        allow_bom: true,
        reject_duplicate_keys: true,
        non_finite: NonFinitePolicy::Reject,
        max_int_digits: None,
        reject_out_of_range_ints: false,
    }
}

fn is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink()
            || (meta.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn to_absolute_no_collapse(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    let has_root_or_prefix = path
        .components()
        .next()
        .is_some_and(|c| matches!(c, Component::Prefix(_) | Component::RootDir));
    if has_root_or_prefix {
        std::path::absolute(path).ok()
    } else {
        std::env::current_dir().ok().map(|cwd| cwd.join(path))
    }
}

/// Reject symlinks and Windows reparse points (including NTFS junctions) at `dir`
/// or any existing ancestor component, without collapsing `..` via `canonicalize()`.
fn verify_dir_no_reparse(dir: &Path) -> bool {
    let Some(abs) = to_absolute_no_collapse(dir) else {
        return false;
    };
    let mut cur = PathBuf::new();
    let mut missing = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                if missing {
                    return false;
                }
                cur.push(comp.as_os_str());
            }
            Component::RootDir | Component::Normal(_) => {
                if missing {
                    continue;
                }
                cur.push(comp.as_os_str());
            }
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    return false;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(_) => return false,
        }
    }
    true
}

fn path_root_anchor(abs: &Path) -> Option<PathBuf> {
    let mut anchor = PathBuf::new();
    let mut has_root = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => anchor.push(p.as_os_str()),
            Component::RootDir => {
                anchor.push(comp.as_os_str());
                has_root = true;
            }
            _ => break,
        }
    }
    if has_root {
        Some(anchor)
    } else {
        None
    }
}

/// Validate every ancestor component of `abs` against symlinks/reparse points and return the
/// filesystem root anchor so `read_bytes_bounded` re-checks the full path chain on every read.
fn safe_ancestor_root(abs: &Path) -> Option<PathBuf> {
    if abs.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let parent = abs.parent()?;
    if !verify_dir_no_reparse(parent) {
        return None;
    }
    path_root_anchor(abs)
}

fn read_json_file(path: &Path, root: Option<&Path>, max_bytes: usize) -> Option<Value> {
    let (raw, _) = read_bytes_bounded(path, root, max_bytes);
    parse_strict(&raw?, strict_limits(max_bytes)).ok()
}

fn validate_safe_path(raw: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let path = Path::new(trimmed);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
        return None;
    }
    base_dir.map(|base| base.join(path))
}

/// Parse `lesson_prompt_inject` configuration from a parsed JSON document
/// (`hooks-config.json` or `<skill_dir>/config.json`).
pub fn parse_config_value(doc: &Value, cli_skill_dir: Option<&Path>) -> LessonInjectConfig {
    let Some(root) = doc.as_object() else {
        return LessonInjectConfig::default();
    };

    let (enabled, opts) = if let Some(modules) = root.get("modules").and_then(Value::as_object) {
        let root_on = root.get("enabled").and_then(Value::as_bool) == Some(true);
        let mod_obj = modules.get(MODULE_NAME).and_then(Value::as_object);
        let mod_on = mod_obj
            .and_then(|m| m.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true);
        (root_on && mod_on, mod_obj)
    } else if let Some(block) = root.get(MODULE_NAME).and_then(Value::as_object) {
        let root_off = root.get("enabled").and_then(Value::as_bool) == Some(false);
        let block_on = block.get("enabled").and_then(Value::as_bool) == Some(true);
        (!root_off && block_on, Some(block))
    } else if let Some(coach) = root
        .get("workflow_rules")
        .and_then(|v| v.get("coach"))
        .and_then(Value::as_object)
    {
        let mode_on = coach.get("mode").and_then(Value::as_str) != Some("off");
        let lm = coach.get("lesson_match").and_then(Value::as_object);
        let lm_on = lm
            .and_then(|m| m.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true);
        (mode_on && lm_on, lm)
    } else {
        (false, None)
    };

    let mut cfg = LessonInjectConfig {
        enabled,
        ..LessonInjectConfig::default()
    };

    if let Some(output_bytes) = root
        .get("limits")
        .and_then(|v| v.get("output_bytes"))
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
    {
        if (MIN_OUTPUT_BYTES..=MAX_OUTPUT_BYTES).contains(&output_bytes) {
            cfg.output_bytes = output_bytes;
        }
    }

    if let Some(dir) = cli_skill_dir {
        cfg.skill_dir = Some(abspath(dir));
    } else if let Some(raw_dir) = opts.and_then(|o| o.get("skill_dir")).and_then(Value::as_str) {
        if let Some(validated) = validate_safe_path(raw_dir, None) {
            if validated.is_absolute() {
                cfg.skill_dir = Some(validated);
            }
        }
    }

    if let Some(opts) = opts {
        if let Some(lim) = opts
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            if (MIN_LIMIT..=MAX_LIMIT).contains(&lim) {
                cfg.limit = lim;
            }
        }
        if let Some(max_c) = opts
            .get("max_chars")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            if (MIN_MAX_CHARS..=MAX_CHARS_CEILING).contains(&max_c) {
                cfg.max_chars = max_c;
            }
        }
        if let Some(raw_store) = opts
            .get("store_path")
            .or_else(|| opts.get("snapshot_path"))
            .and_then(Value::as_str)
        {
            cfg.store_path = validate_safe_path(raw_store, cfg.skill_dir.as_deref());
        }
        if let Some(ms) = opts.get("min_score_milli").and_then(Value::as_u64) {
            if let Ok(v) = usize::try_from(ms) {
                cfg.min_score_milli = v;
            }
        } else if let Some(ms_f) = opts.get("min_score").and_then(Value::as_f64) {
            if ms_f.is_finite() && (0.0..=100.0).contains(&ms_f) {
                cfg.min_score_milli = (ms_f * 1000.0).round() as usize;
            }
        }
    }

    cfg
}

/// Load opt-in configuration from `--config PATH` or `<skill_dir>/{hooks-config.json,config.json}`.
pub fn load_config(config_path: Option<&Path>, skill_dir: Option<&Path>) -> LessonInjectConfig {
    if let Some(path) = config_path {
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return LessonInjectConfig::default();
        }
        let abs = abspath(path);
        let Some(safe_root) = safe_ancestor_root(&abs) else {
            return LessonInjectConfig::default();
        };
        return read_json_file(&abs, Some(&safe_root), MAX_CONFIG_BYTES)
            .map(|doc| parse_config_value(&doc, skill_dir))
            .unwrap_or_default();
    }
    let Some(dir) = skill_dir else {
        return LessonInjectConfig::default();
    };
    if dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return LessonInjectConfig::default();
    }
    let root = abspath(dir);
    if !verify_dir_no_reparse(&root) {
        return LessonInjectConfig::default();
    }
    let hooks_cfg_path = root.join(HOOKS_CONFIG_FILE);
    match std::fs::symlink_metadata(&hooks_cfg_path) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) || !meta.file_type().is_file() {
                return LessonInjectConfig::default();
            }
            return read_json_file(&hooks_cfg_path, Some(&root), MAX_CONFIG_BYTES)
                .map(|doc| parse_config_value(&doc, Some(&root)))
                .unwrap_or_default();
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return LessonInjectConfig::default(),
    }
    let skill_cfg_path = root.join(SKILL_CONFIG_FILE);
    read_json_file(&skill_cfg_path, Some(&root), MAX_CONFIG_BYTES)
        .map(|doc| parse_config_value(&doc, Some(&root)))
        .unwrap_or_default()
}

/// Extract deterministic, stopword-filtered lowercase stemmed keywords from `text`,
/// ordered by descending frequency with first-seen tie-break, capped at `KEYWORD_CAP`.
pub fn extract_keywords(text: &str) -> Vec<String> {
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (pos, token) in tokenize(text).into_iter().enumerate() {
        let stemmed = stem_english(&token).into_owned();
        counts
            .entry(stemmed)
            .and_modify(|(count, _)| *count += 1)
            .or_insert((1, pos));
    }
    top_keywords(counts, KEYWORD_CAP)
        .into_iter()
        .map(|(word, _)| word)
        .collect()
}

fn lesson_bm25_document(lesson: &LiveLesson) -> Bm25Document {
    let body_terms = tokenize(&lesson.claim)
        .into_iter()
        .map(|t| stem_english(&t).into_owned());
    let mut scope_parts = Vec::with_capacity(2 + lesson.nodes.len());
    scope_parts.push(lesson.category.as_str());
    scope_parts.push(lesson.op.as_str());
    for node in &lesson.nodes {
        scope_parts.push(node.as_str());
    }
    let scope = scope_parts.join(" ");
    let boosted_terms = tokenize(&scope)
        .into_iter()
        .map(|t| stem_english(&t).into_owned());
    Bm25Document::from_terms(body_terms, boosted_terms)
}

fn top_keywords(counts: BTreeMap<String, (usize, usize)>, cap: usize) -> Vec<(String, usize)> {
    let mut items: Vec<(String, usize, usize)> = counts
        .into_iter()
        .map(|(word, (weight, first_pos))| (word, weight, first_pos))
        .collect();
    items.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    items
        .into_iter()
        .take(cap)
        .map(|(word, weight, _)| (word, weight))
        .collect()
}

fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            push_if_keyword(&mut tokens, std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        push_if_keyword(&mut tokens, current);
    }
    tokens
}

fn push_if_keyword(out: &mut Vec<String>, token: String) {
    if token.chars().count() < KEYWORD_MIN_CHARS {
        return;
    }
    if token.chars().all(|c| c.is_ascii_digit()) {
        return;
    }
    if STOPWORDS.binary_search(&token.as_str()).is_ok() {
        return;
    }
    out.push(token);
}

/// Match `prompt` against `lessons` using shared `fw_core::bm25`, default min-score threshold,
/// and keyword coverage gating, returning up to `limit` best-scoring matches.
pub fn match_lessons(prompt: &str, lessons: &[LiveLesson], limit: usize) -> Vec<MatchedLesson> {
    match_lessons_with_threshold(prompt, lessons, limit, DEFAULT_MIN_SCORE_MILLI)
}

/// Match `prompt` against `lessons` with an explicit milli-BM25 score threshold.
pub fn match_lessons_with_threshold(
    prompt: &str,
    lessons: &[LiveLesson],
    limit: usize,
    min_score_milli: usize,
) -> Vec<MatchedLesson> {
    match_lessons_filtered(prompt, lessons, limit, min_score_milli, None)
}

/// Match `prompt` against `lessons`, filtering out `exclude_ids` BEFORE applying top-N `limit`.
pub fn match_lessons_filtered(
    prompt: &str,
    lessons: &[LiveLesson],
    limit: usize,
    min_score_milli: usize,
    exclude_ids: Option<&BTreeSet<String>>,
) -> Vec<MatchedLesson> {
    if limit == 0 || lessons.is_empty() {
        return Vec::new();
    }
    let bounded_prompt: String = prompt.chars().take(MAX_PROMPT_INPUT_CHARS).collect();
    let prompt_words = extract_keywords(&bounded_prompt);
    if prompt_words.is_empty() {
        return Vec::new();
    }

    let docs: Vec<Bm25Document> = lessons.iter().map(lesson_bm25_document).collect();
    let index = Bm25Index::with_min_idf_corpus_size(docs, MIN_IDF_CORPUS_SIZE);
    let hits = index.score_terms(
        &prompt_words,
        KEYWORD_CLAIM_WEIGHT as f64,
        KEYWORD_SCOPE_WEIGHT as f64,
    );

    let mut ranked: Vec<MatchedLesson> = hits
        .into_iter()
        .filter_map(|hit| {
            let lesson = &lessons[hit.doc_index];
            if exclude_ids.is_some_and(|seen| seen.contains(&lesson.id)) {
                return None;
            }
            let score = (hit.score * 1000.0).round() as usize;
            // Require minimum BM25 score and either >= 2 matched terms or an explicit scope match.
            if score < min_score_milli || (hit.matched_terms.len() < 2 && !hit.matched_boosted) {
                return None;
            }
            Some(MatchedLesson {
                lesson: lesson.clone(),
                score,
                matched_keywords: hit.matched_terms,
            })
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.lesson.id.cmp(&b.lesson.id))
    });
    ranked.truncate(limit);
    ranked
}

/// Render a bounded, secret-redacted injection block for `matches` within `max_chars`.
///
/// Whole lesson lines only; if the very first lesson line exceeds `max_chars`, its claim is
/// truncated with `...`. Returns `None` when no lesson fits.
pub fn render_injection_block(matches: &[MatchedLesson], max_chars: usize) -> Option<String> {
    render_injection_block_with_ids(matches, max_chars).map(|(block, _)| block)
}

fn render_injection_block_with_ids(
    matches: &[MatchedLesson],
    max_chars: usize,
) -> Option<(String, Vec<String>)> {
    if matches.is_empty() {
        return None;
    }
    let head = format!("{INJECTION_TITLE}\n{INJECTION_INTRO}");
    let head_chars = head.chars().count();
    if head_chars > max_chars {
        return None;
    }
    let mut lines = vec![head];
    let mut emitted_ids = Vec::new();
    let mut used = head_chars;

    for m in matches {
        let id = sanitize_single_line(&m.lesson.id, MAX_ID_CHARS);
        let category = sanitize_single_line(&m.lesson.category, MAX_CATEGORY_CHARS);
        let op = sanitize_single_line(&m.lesson.op, MAX_OP_CHARS);
        let mut claim = sanitize_single_line(&m.lesson.claim, MAX_CLAIM_CHARS);
        if id.is_empty() || claim.is_empty() {
            continue;
        }
        let prefix = format!("- {id} ({category}/{op}): ");
        let prefix_chars = prefix.chars().count();
        let line_overhead = 1usize.saturating_add(prefix_chars);
        if used.saturating_add(line_overhead) >= max_chars {
            break;
        }
        let room = max_chars - used - line_overhead;
        let claim_chars = claim.chars().count();
        if claim_chars > room {
            if !emitted_ids.is_empty() || room <= SUMMARY_CUT.len() {
                break;
            }
            let mut cut: String = claim.chars().take(room - SUMMARY_CUT.len()).collect();
            while cut.ends_with(char::is_whitespace) {
                cut.pop();
            }
            cut.push_str(SUMMARY_CUT);
            claim = cut;
        }
        let line = format!("{prefix}{claim}");
        let line_chars = line.chars().count();
        used = used.saturating_add(1).saturating_add(line_chars);
        lines.push(line);
        emitted_ids.push(m.lesson.id.clone());
    }

    if emitted_ids.is_empty() {
        None
    } else {
        Some((lines.join("\n"), emitted_ids))
    }
}

fn fit_injection_block_with_ids(
    matches: &[MatchedLesson],
    event: &Map<String, Value>,
    cfg: &LessonInjectConfig,
) -> Option<(String, Vec<String>)> {
    let mut max_chars = cfg.max_chars.clamp(MIN_MAX_CHARS, MAX_CHARS_CEILING);
    if let Some(host_chars) = event
        .get(HOST_CHARS_KEY)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0)
    {
        max_chars = max_chars.min(host_chars);
    }

    let empty_envelope = build_hook_envelope(String::new());
    let empty_envelope_bytes = to_python_json_compact(&empty_envelope).len();
    let empty_quoted_bytes = to_python_json_compact(&Value::String(String::new())).len();
    let base_output_budget = cfg
        .output_bytes
        .clamp(MIN_OUTPUT_BYTES, MAX_OUTPUT_BYTES)
        .saturating_sub(NEWLINE_BYTES)
        .saturating_sub(empty_envelope_bytes)
        .saturating_add(empty_quoted_bytes);

    let mut byte_budget = base_output_budget;
    if let Some(host_bytes) = event.get(HOST_BYTES_KEY).and_then(Value::as_i64) {
        if host_bytes <= 0 {
            return None;
        }
        if let Ok(hb) = usize::try_from(host_bytes) {
            byte_budget = byte_budget.min(hb);
        }
    }
    if byte_budget <= empty_quoted_bytes {
        return None;
    }

    let serialized_len = |text: &str| to_python_json_compact(&Value::String(text.to_owned())).len();

    let initial = render_injection_block_with_ids(matches, max_chars)?;
    if serialized_len(&initial.0) <= byte_budget {
        return Some(initial);
    }

    let mut best: Option<(String, Vec<String>)> = None;
    let mut low = 1usize;
    let mut high = initial
        .0
        .chars()
        .count()
        .saturating_sub(1)
        .min(byte_budget.saturating_sub(empty_quoted_bytes));

    while low <= high {
        let mid = low + (high - low) / 2;
        match render_injection_block_with_ids(matches, mid) {
            None => low = mid.saturating_add(1),
            Some(candidate) => {
                if serialized_len(&candidate.0) > byte_budget {
                    if mid == 0 {
                        break;
                    }
                    high = mid - 1;
                } else {
                    best = Some(candidate);
                    low = mid.saturating_add(1);
                }
            }
        }
    }

    best
}

/// Load live (`active` / `approved`) Coach lessons from `cfg` in read-only, fail-closed mode.
pub fn load_live_lessons(cfg: &LessonInjectConfig) -> Option<Vec<LiveLesson>> {
    if let Some(explicit) = cfg.store_path.as_deref() {
        return load_live_lessons_from_path(explicit, None);
    }
    let skill_dir = cfg.skill_dir.as_deref()?;
    if skill_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let root = abspath(skill_dir);
    if !verify_dir_no_reparse(&root) {
        return None;
    }

    match configured_store_path(&root) {
        Ok(Some(configured)) => return load_live_lessons_from_path(&configured, None),
        Ok(None) => {}
        Err(()) => return None,
    }

    let daemon_dir = root.join(DAEMON_DIR);
    for dir in [daemon_dir.as_path(), root.as_path()] {
        for name in DEFAULT_STORE_FILES {
            let candidate = dir.join(name);
            let (raw, state) = read_bytes_bounded(&candidate, Some(&root), MAX_STORE_BYTES);
            if let Some(bytes) = raw {
                return parse_store_bytes(&candidate, &bytes);
            }
            if state != ReadState::Missing {
                // Fail closed on symlink/reparse/oversize/permission error.
                return None;
            }
        }
    }
    let db = root.join("lessons").join("lessons.sqlite3");
    if db.try_exists().ok()? {
        return load_live_lessons_from_path(&db, Some(&root));
    }
    Some(Vec::new())
}

fn configured_store_path(skill_dir: &Path) -> Result<Option<PathBuf>, ()> {
    let config_path = skill_dir.join(SKILL_CONFIG_FILE);
    let (raw, state) = read_bytes_bounded(&config_path, Some(skill_dir), MAX_CONFIG_BYTES);
    if state == ReadState::Missing {
        return Ok(None);
    }
    let bytes = raw.ok_or(())?;
    let doc = parse_strict(&bytes, strict_limits(MAX_CONFIG_BYTES)).map_err(|_| ())?;
    let raw_val = [
        doc.get("coach_lessons").and_then(|v| v.get("snapshot_path")),
        doc.get("coach_lessons_path"),
        doc.get("workflow_rules")
            .and_then(|v| v.get("coach"))
            .and_then(|v| v.get("snapshot_path")),
    ]
    .into_iter()
    .flatten()
    .find(|v| !v.is_null());
    let Some(raw_val) = raw_val else {
        return Ok(None);
    };
    let path_str = raw_val.as_str().ok_or(())?;
    validate_safe_path(path_str, Some(skill_dir))
        .map(Some)
        .ok_or(())
}

/// Load live lessons from a specific store file path (`.json` or `.jsonl`), failing closed on
/// symlinks, reparse points, oversized files, or corrupt data.
pub fn load_live_lessons_from_path(path: &Path, root: Option<&Path>) -> Option<Vec<LiveLesson>> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let abs = abspath(path);
    let effective_root = match root {
        Some(r) => {
            if r.components().any(|c| matches!(c, Component::ParentDir)) {
                return None;
            }
            let abs_r = abspath(r);
            if !verify_dir_no_reparse(&abs_r) {
                return None;
            }
            abs_r
        }
        None => safe_ancestor_root(&abs)?,
    };
    let (raw, _) = read_bytes_bounded(&abs, Some(&effective_root), MAX_STORE_BYTES);
    let bytes = raw?;
    if fw_core::coach_sqlite::is_database(&abs) {
        let doc = fw_core::coach_sqlite::read(&abs, MAX_STORE_BYTES).ok()?;
        return replay_events_to_live(doc["events"].as_array()?);
    }
    parse_store_bytes(&abs, &bytes)
}

fn parse_store_bytes(path: &Path, bytes: &[u8]) -> Option<Vec<LiveLesson>> {
    let is_jsonl = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
    if is_jsonl {
        parse_jsonl_live_lessons(bytes)
    } else {
        parse_json_live_lessons(bytes)
    }
}

fn parse_json_live_lessons(bytes: &[u8]) -> Option<Vec<LiveLesson>> {
    let value = parse_strict(bytes, strict_limits(MAX_STORE_BYTES)).ok()?;
    match value {
        Value::Array(items) => parse_lesson_array(&items),
        Value::Object(map) => {
            if let Some(version) = map.get("schema_version") {
                if version.as_u64() != Some(EXPECTED_SCHEMA_VERSION) {
                    return None;
                }
            }
            if let Some(avail) = map.get("available") {
                if !avail.as_bool()? {
                    return Some(Vec::new());
                }
            }
            if let Some(events) = map.get("events").and_then(Value::as_array) {
                return replay_events_to_live(events);
            }
            let items = map.get("lessons")?.as_array()?;
            parse_lesson_array(items)
        }
        _ => None,
    }
}

fn parse_jsonl_live_lessons(bytes: &[u8]) -> Option<Vec<LiveLesson>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut records = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = parse_strict(trimmed.as_bytes(), strict_limits(MAX_STORE_BYTES)).ok()?;
        if !val.is_object() {
            return None;
        }
        records.push(val);
    }
    if records.is_empty() {
        return Some(Vec::new());
    }
    let is_event = |v: &Value| v.get("kind").is_some() && v.get("lesson_id").is_some();
    let first_is_event = is_event(&records[0]);
    if records.iter().any(|r| is_event(r) != first_is_event) {
        return None;
    }
    if first_is_event {
        replay_events_to_live(&records)
    } else {
        parse_lesson_array(&records)
    }
}

fn parse_lesson_array(items: &[Value]) -> Option<Vec<LiveLesson>> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::new();
    for item in items {
        let obj = item.as_object()?;
        let id = validate_id(obj.get("id")?.as_str()?)?;
        if !seen.insert(id.clone()) {
            return None;
        }
        let state = obj.get("state")?.as_str()?.trim();
        let raw_claim = obj.get("claim")?.as_str()?;
        if !LIVE_STATES.contains(&state) {
            continue;
        }
        let claim = sanitize_single_line(raw_claim, MAX_CLAIM_CHARS);
        if claim.is_empty() {
            continue;
        }
        let category = match obj.get("category") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => sanitize_single_line(s, MAX_CATEGORY_CHARS),
            Some(_) => return None,
        };
        let op = match obj.get("op") {
            None | Some(Value::Null) => DEFAULT_LESSON_OP.to_owned(),
            Some(Value::String(s)) => {
                let cleaned = sanitize_single_line(s, MAX_OP_CHARS);
                if cleaned.is_empty() {
                    DEFAULT_LESSON_OP.to_owned()
                } else {
                    cleaned
                }
            }
            Some(_) => return None,
        };
        let nodes = parse_nodes(obj)?;
        out.push(LiveLesson {
            id,
            claim,
            category,
            op,
            nodes,
        });
    }
    Some(out)
}

struct EventState {
    id: String,
    claim: String,
    category: String,
    op: String,
    nodes: Vec<String>,
    state: String,
    events: u64,
}

fn replay_events_to_live(events: &[Value]) -> Option<Vec<LiveLesson>> {
    let mut lessons: BTreeMap<String, EventState> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();

    for row in events {
        let obj = row.as_object()?;
        let lid = validate_id(obj.get("lesson_id")?.as_str()?)?;
        let seq = obj.get("seq")?.as_u64()?;
        let kind = obj.get("kind")?.as_str()?;
        let payload_val = match obj.get("payload") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(Value::String(s)) => {
                parse_strict(s.as_bytes(), strict_limits(MAX_STORE_BYTES)).ok()?
            }
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return None,
        };
        let payload = payload_val.as_object()?;

        let expected_seq = lessons.get(&lid).map_or(INITIAL_EVENT_SEQ, |l| l.events + 1);
        if seq != expected_seq {
            return None;
        }

        match kind {
            "proposed" => {
                if lessons.contains_key(&lid) {
                    return None;
                }
                let claim = sanitize_single_line(payload.get("claim")?.as_str()?, MAX_CLAIM_CHARS);
                let category = payload
                    .get("category")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_single_line(s, MAX_CATEGORY_CHARS))
                    .unwrap_or_default();
                let op = payload
                    .get("op")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_single_line(s, MAX_OP_CHARS))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_LESSON_OP.to_owned());
                let nodes = parse_nodes(payload)?;
                order.push(lid.clone());
                lessons.insert(
                    lid.clone(),
                    EventState {
                        id: lid,
                        claim,
                        category,
                        op,
                        nodes,
                        state: "proposed".to_owned(),
                        events: INITIAL_EVENT_SEQ,
                    },
                );
            }
            "verified" => {
                let l = lessons.get_mut(&lid)?;
                if l.state != "proposed" {
                    return None;
                }
                l.state = "verified".to_owned();
                l.events += 1;
            }
            "classified" | "shadow_would_activate" => {
                let l = lessons.get_mut(&lid)?;
                if l.state != "verified" {
                    return None;
                }
                l.events += 1;
            }
            "l2_pending" => {
                let l = lessons.get_mut(&lid)?;
                if l.state != "verified" {
                    return None;
                }
                l.state = "l2_pending".to_owned();
                l.events += 1;
            }
            "approved" => {
                let l = lessons.get_mut(&lid)?;
                if l.state != "l2_pending" {
                    return None;
                }
                l.state = "approved".to_owned();
                l.events += 1;
            }
            "active" => {
                let l = lessons.get_mut(&lid)?;
                if !matches!(l.state.as_str(), "verified" | "approved") {
                    return None;
                }
                l.state = "active".to_owned();
                l.events += 1;
            }
            "rejected" => {
                let l = lessons.get_mut(&lid)?;
                if !matches!(l.state.as_str(), "proposed" | "verified" | "l2_pending") {
                    return None;
                }
                l.state = "rejected".to_owned();
                l.events += 1;
            }
            "retired" | "rolled_back" => {
                let l = lessons.get_mut(&lid)?;
                if !matches!(l.state.as_str(), "active" | "approved") {
                    return None;
                }
                l.state = kind.to_owned();
                l.events += 1;
            }
            "hit" => {
                let l = lessons.get_mut(&lid)?;
                if !matches!(l.state.as_str(), "active" | "approved") {
                    return None;
                }
                l.events += 1;
            }
            _ => return None,
        }
    }

    let mut out = Vec::new();
    for lid in order {
        if let Some(l) = lessons.remove(&lid) {
            if LIVE_STATES.contains(&l.state.as_str()) && !l.claim.is_empty() {
                out.push(LiveLesson {
                    id: l.id,
                    claim: l.claim,
                    category: l.category,
                    op: l.op,
                    nodes: l.nodes,
                });
            }
        }
    }
    Some(out)
}

fn parse_nodes(obj: &Map<String, Value>) -> Option<Vec<String>> {
    let val = match (obj.get("nodes"), obj.get("node_ids")) {
        (Some(v), _) if !v.is_null() => v,
        (_, Some(v)) if !v.is_null() => v,
        _ => return Some(Vec::new()),
    };
    let arr = val.as_array()?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_NODES));
    for item in arr {
        let s = item.as_str()?;
        if out.len() < MAX_NODES {
            let cleaned = sanitize_single_line(s, MAX_NODE_CHARS);
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
        }
    }
    Some(out)
}

fn validate_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_ID_CHARS
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let redacted = scrub_for_export(raw, None);
    let collapsed: String = redacted
        .chars()
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c })
        .collect();
    let normalized = collapsed.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count <= max_chars {
        return normalized;
    }
    if max_chars <= SUMMARY_CUT.len() {
        return normalized.chars().take(max_chars).collect();
    }
    let mut prefix: String = normalized.chars().take(max_chars - SUMMARY_CUT.len()).collect();
    while prefix.ends_with(char::is_whitespace) {
        prefix.pop();
    }
    prefix.push_str(SUMMARY_CUT);
    prefix
}

fn extract_prompt(event: &Map<String, Value>) -> Option<String> {
    for key in PROMPT_KEYS {
        if let Some(s) = event.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn build_hook_envelope(additional_context: String) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": HOOK_EVENT_USER_PROMPT_SUBMIT,
            "additionalContext": additional_context,
        }
    })
}

/// Evaluate one `UserPromptSubmit` JSON event against `cfg`, using `dedup` to guarantee
/// zero duplicate lesson re-injections within the same `session_id`.
pub fn evaluate_event_with_dedup(
    event: &Value,
    cfg: &LessonInjectConfig,
    dedup: Option<&mut SessionDedup>,
) -> Option<Value> {
    if !cfg.enabled {
        return None;
    }
    let obj = event.as_object()?;
    if obj.get("hook_event_name").and_then(Value::as_str) != Some(HOOK_EVENT_USER_PROMPT_SUBMIT) {
        return None;
    }
    let prompt = extract_prompt(obj)?;
    let lessons = load_live_lessons(cfg)?;
    let session_id = obj
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let seen_ids = session_id.and_then(|sid| dedup.as_deref().and_then(|s| s.seen_set(sid)));
    let matches = match_lessons_filtered(
        &prompt,
        &lessons,
        cfg.limit.clamp(MIN_LIMIT, MAX_LIMIT),
        cfg.min_score_milli,
        seen_ids,
    );
    let (block, emitted_ids) = fit_injection_block_with_ids(&matches, obj, cfg)?;
    if block.is_empty() || emitted_ids.is_empty() {
        return None;
    }
    if let (Some(sid), Some(state)) = (session_id, dedup) {
        state.record(sid, emitted_ids);
    }
    let mut envelope = build_hook_envelope(block);
    crate::output_spill::spill_hook_envelope_context(
        &mut envelope,
        session_id,
        MODULE_NAME,
        cfg.skill_dir.as_deref(),
    );
    Some(envelope)
}

/// Evaluate one `UserPromptSubmit` JSON event against `cfg`, returning an optional hook envelope.
///
/// Fails closed (returns `None`) on disabled config, wrong hook event, empty prompt,
/// missing/corrupt/redirected store, or no matching live lessons. Deduplicates per `session_id`
/// durably across one-shot CLI invocations when `skill_dir` is configured.
pub fn evaluate_event(event: &Value, cfg: &LessonInjectConfig) -> Option<Value> {
    let session_id = event
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if session_id.is_some() {
        if let Some(skill_dir) = cfg.skill_dir.as_deref() {
            if let Some((root, store_path, lock_path)) = durable_dedup_paths(skill_dir) {
                if let Ok(_lock) = lock_sidecar(
                    &lock_path,
                    Duration::from_millis(250),
                    Duration::from_millis(10),
                ) {
                    let mut durable = load_durable_dedup(&root, &store_path);
                    let result = evaluate_event_with_dedup(event, cfg, Some(&mut durable));
                    if result.is_some() {
                        let bytes = durable.to_json_bytes();
                        if bytes.len() <= MAX_DEDUP_FILE_BYTES {
                            let _ = atomic_write_bytes(&store_path, &bytes, true, 4, 15);
                        }
                    }
                    return result;
                }
            }
        }
    }
    let mut guard = global_dedup()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    evaluate_event_with_dedup(event, cfg, Some(&mut guard))
}

/// Testable I/O entry point: reads hook event JSON from `stdin` and writes compact JSON to
/// `stdout` only when opted in and at least one live verified lesson matches the prompt.
pub fn run_io(
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    stdin: impl Read,
    mut stdout: impl Write,
) {
    let cfg = load_config(config_path, skill_dir);
    if !cfg.enabled {
        return;
    }
    let mut raw = Vec::new();
    let _ = stdin.take(MAX_STDIN_BYTES as u64).read_to_end(&mut raw);
    if !raw.iter().any(|b| !b.is_ascii_whitespace()) {
        return;
    }
    let Ok(event) = parse_strict(&raw, strict_limits(MAX_STDIN_BYTES)) else {
        return;
    };
    if let Some(envelope) = evaluate_event(&event, &cfg) {
        let encoded = to_python_json_compact(&envelope);
        let _ = stdout.write_all(encoded.as_bytes());
        let _ = stdout.write_all(b"\n");
        let _ = stdout.flush();
    }
}

/// Binary entry point. Advisory `UserPromptSubmit` hook: always fails closed and exits 0.
pub fn run(config_path: Option<&Path>, skill_dir: Option<&Path>) {
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| {
        run_io(config_path, skill_dir, io::stdin().lock(), io::stdout().lock());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create_dir_redirect(link: &Path, target: &Path) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let status = std::process::Command::new("cmd")
                .creation_flags(0x08000000)
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed: {status}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).unwrap();
        }
    }

    fn remove_dir_redirect(link: &Path) {
        #[cfg(windows)]
        let _ = fs::remove_dir(link);
        #[cfg(unix)]
        let _ = fs::remove_file(link);
    }

    #[test]
    fn disabled_wrong_event_and_unverified_lessons_fail_closed() {
        let root = temp_dir("fw-hooks-lpi-fc");
        let daemon = root.join(DAEMON_DIR);
        fs::create_dir_all(&daemon).unwrap();
        let store = daemon.join("coach-lessons.json");
        fs::write(
            &store,
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "available": true,
                "lessons": [
                    {
                        "id": "L000001",
                        "claim": "Always run cargo clippy before pushing",
                        "category": "engineering",
                        "state": "proposed",
                        "nodes": ["gate-core"]
                    },
                    {
                        "id": "L000002",
                        "claim": "Always run cargo clippy before merging",
                        "category": "engineering",
                        "state": "rejected",
                        "nodes": ["gate-core"]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let event = json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "Please run cargo clippy on the daemon crate"
        });

        // Disabled config -> None.
        let disabled_cfg = LessonInjectConfig {
            enabled: false,
            skill_dir: Some(root.clone()),
            ..LessonInjectConfig::default()
        };
        assert!(evaluate_event(&event, &disabled_cfg).is_none());

        // Enabled config, but only proposed/rejected lessons exist -> None.
        let enabled_cfg = LessonInjectConfig {
            enabled: true,
            skill_dir: Some(root.clone()),
            ..LessonInjectConfig::default()
        };
        assert!(evaluate_event(&event, &enabled_cfg).is_none());

        // Wrong hook event -> None.
        let wrong_event = json!({
            "hook_event_name": "PreToolUse",
            "prompt": "Please run cargo clippy on the daemon crate"
        });
        assert!(evaluate_event(&wrong_event, &enabled_cfg).is_none());

        // Corrupt JSON store -> None (fail closed).
        fs::write(&store, b"{not json").unwrap();
        assert!(evaluate_event(&event, &enabled_cfg).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn matches_ranks_redacts_and_bounds_context_bytes_and_chars() {
        let root = temp_dir("fw-hooks-lpi-match");
        let daemon = root.join(DAEMON_DIR);
        fs::create_dir_all(&daemon).unwrap();
        let store = daemon.join("coach-lessons.json");
        fs::write(
            &store,
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "available": true,
                "lessons": [
                    {
                        "id": "L000001",
                        "claim": "Run cargo clippy and scrub sk-ant-secret1234567890abcdef from output",
                        "category": "engineering",
                        "op": "add_check_step",
                        "state": "active",
                        "nodes": ["clippy-gate"]
                    },
                    {
                        "id": "L000002",
                        "claim": "Check release manifest signatures",
                        "category": "release",
                        "state": "approved",
                        "nodes": ["release-sign"]
                    },
                    {
                        "id": "L000003",
                        "claim": "Unrelated proposed clippy draft",
                        "category": "engineering",
                        "state": "proposed",
                        "nodes": ["clippy-gate"]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let cfg = LessonInjectConfig {
            enabled: true,
            skill_dir: Some(root.clone()),
            ..LessonInjectConfig::default()
        };
        let event = json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "Can you run cargo clippy for the engineering PR?"
        });
        let envelope = evaluate_event(&event, &cfg).expect("expected matched lesson envelope");
        let ctx = envelope["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.starts_with(INJECTION_TITLE));
        assert!(ctx.contains("L000001"));
        assert!(!ctx.contains("L000002"));
        assert!(!ctx.contains("L000003"));
        assert!(!ctx.contains("sk-ant-secret1234567890abcdef"));

        // Tight host character cap truncates the first claim with `...`.
        let tight_event = json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "Can you run cargo clippy for the engineering PR?",
            "context_max_chars": 145
        });
        let tight_env = evaluate_event(&tight_event, &cfg).expect("expected truncated block");
        let tight_ctx = tight_env["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(tight_ctx.chars().count() <= 145);
        assert!(tight_ctx.ends_with(SUMMARY_CUT));

        // Impossibly small host byte cap returns None (fail closed).
        let tiny_bytes_event = json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "Can you run cargo clippy for the engineering PR?",
            "context_max_bytes": 10
        });
        assert!(evaluate_event(&tiny_bytes_event, &cfg).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn jsonl_event_log_replay_and_run_io_work_end_to_end() {
        let root = temp_dir("fw-hooks-lpi-jsonl");
        let daemon = root.join(DAEMON_DIR);
        fs::create_dir_all(&daemon).unwrap();
        let store = daemon.join("coach-lessons.jsonl");
        let lines = [
            json!({"id": 1, "lesson_id": "L000010", "seq": 1, "kind": "proposed", "actor": "N", "payload": {"claim": "Verify rollback sha before headless install", "category": "ops", "op": "annotate", "node_ids": ["install"]}}).to_string(),
            json!({"id": 2, "lesson_id": "L000010", "seq": 2, "kind": "verified", "actor": "M", "payload": {}}).to_string(),
            json!({"id": 3, "lesson_id": "L000010", "seq": 3, "kind": "active", "actor": "coach", "payload": {}}).to_string(),
            json!({"id": 4, "lesson_id": "L000011", "seq": 1, "kind": "proposed", "actor": "N", "payload": {"claim": "Unverified headless install note", "category": "ops", "node_ids": ["install"]}}).to_string(),
        ];
        fs::write(&store, lines.join("\n")).unwrap();

        let hooks_cfg = root.join(HOOKS_CONFIG_FILE);
        fs::write(
            &hooks_cfg,
            serde_json::to_vec(&json!({
                "enabled": true,
                "limits": { "output_bytes": 4096 },
                "modules": {
                    "lesson_prompt_inject": {
                        "enabled": true,
                        "skill_dir": root.to_string_lossy()
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let input = serde_json::to_vec(&json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "Prepare a headless install with rollback verification"
        }))
        .unwrap();
        let mut output = Vec::new();
        run_io(Some(&hooks_cfg), None, input.as_slice(), &mut output);
        assert!(output.ends_with(b"\n"));
        let decoded: Value = serde_json::from_slice(&output).unwrap();
        let ctx = decoded["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("L000010"));
        assert!(!ctx.contains("L000011"));

        // Malformed stdin emits zero bytes.
        let mut bad_out = Vec::new();
        run_io(Some(&hooks_cfg), None, b"{bad".as_slice(), &mut bad_out);
        assert!(bad_out.is_empty());

        // Parent traversal store_path is rejected fail-closed.
        let traversal_doc = json!({
            "enabled": true,
            "modules": {
                "lesson_prompt_inject": {
                    "enabled": true,
                    "store_path": "../escape.json"
                }
            }
        });
        let parsed = parse_config_value(&traversal_doc, Some(&root));
        assert!(parsed.store_path.is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ancestor_symlink_and_redirected_hooks_config_fail_closed() {
        let root = temp_dir("fw-hooks-lpi-symlink");
        let real_skill = root.join("real_skill");
        let real_daemon = real_skill.join(DAEMON_DIR);
        fs::create_dir_all(&real_daemon).unwrap();

        let store_payload = serde_json::to_vec(&json!({
            "schema_version": 1,
            "available": true,
            "lessons": [{
                "id": "L000099",
                "claim": "Never follow redirected ancestor directories",
                "category": "security",
                "state": "active",
                "nodes": ["symlink-check"]
            }]
        }))
        .unwrap();
        fs::write(real_daemon.join("coach-lessons.json"), &store_payload).unwrap();

        let enabled_cfg_bytes = serde_json::to_vec(&json!({
            "enabled": true,
            "modules": {
                "lesson_prompt_inject": {
                    "enabled": true
                }
            }
        }))
        .unwrap();
        fs::write(real_skill.join(SKILL_CONFIG_FILE), &enabled_cfg_bytes).unwrap();

        // Create a directory symlink/junction pointing to `real_skill`.
        let link_skill = root.join("link_skill");
        create_dir_redirect(&link_skill, &real_skill);

        // 1) Redirected `skill_dir` (or ancestor of `skill_dir`) fails closed for load_config and load_live_lessons.
        assert!(!load_config(None, Some(&link_skill)).enabled);
        let linked_cfg = LessonInjectConfig {
            enabled: true,
            skill_dir: Some(link_skill.clone()),
            ..LessonInjectConfig::default()
        };
        assert!(load_live_lessons(&linked_cfg).is_none());

        // 2) Explicit `store_path` through an ancestor symlink/junction fails closed.
        let linked_store = link_skill.join(DAEMON_DIR).join("coach-lessons.json");
        assert!(load_live_lessons_from_path(&linked_store, None).is_none());
        let linked_store_cfg = LessonInjectConfig {
            enabled: true,
            store_path: Some(linked_store),
            ..LessonInjectConfig::default()
        };
        assert!(load_live_lessons(&linked_store_cfg).is_none());

        // 3) Explicit `--config` through an ancestor symlink/junction fails closed.
        let linked_cfg_file = link_skill.join(SKILL_CONFIG_FILE);
        assert!(!load_config(Some(&linked_cfg_file), None).enabled);

        // 4) Redirected `hooks-config.json` in real_skill fails closed and does NOT fall back to `config.json`.
        let dummy_target = root.join("dummy_target");
        fs::create_dir_all(&dummy_target).unwrap();
        let hooks_cfg_link = real_skill.join(HOOKS_CONFIG_FILE);
        create_dir_redirect(&hooks_cfg_link, &dummy_target);
        assert!(!load_config(None, Some(&real_skill)).enabled);
        remove_dir_redirect(&hooks_cfg_link);

        // Once the redirect is removed, real_skill loads cleanly.
        assert!(load_config(None, Some(&real_skill)).enabled);

        remove_dir_redirect(&link_skill);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bm25_min_score_rejects_single_word_noise_and_dedups_within_session() {
        let root = temp_dir("fw-hooks-lpi-bm25-dedup");
        let daemon = root.join(DAEMON_DIR);
        fs::create_dir_all(&daemon).unwrap();
        fs::write(
            daemon.join("coach-lessons.json"),
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "available": true,
                "lessons": [
                    {
                        "id": "L000101",
                        "claim": "Always run cargo clippy with locked dependencies before pushing",
                        "category": "engineering",
                        "op": "add_check_step",
                        "state": "active",
                        "nodes": ["clippy-gate"]
                    },
                    {
                        "id": "L000102",
                        "claim": "Verify rollback checksum before headless rollout",
                        "category": "ops",
                        "op": "annotate",
                        "state": "active",
                        "nodes": ["rollout"]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let cfg = LessonInjectConfig {
            enabled: true,
            skill_dir: Some(root.clone()),
            ..LessonInjectConfig::default()
        };
        let mut dedup = SessionDedup::new();

        // Single generic word match ("pushing" -> "push") stays below min_score + coverage gate.
        let noise = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-dedup-1",
            "prompt": "Just pushing a quick typo comment"
        });
        assert!(
            evaluate_event_with_dedup(&noise, &cfg, Some(&mut dedup)).is_none(),
            "single generic word must not trigger false-positive lesson injection"
        );

        // Turn 1 in sess-dedup-1 matches L000101.
        let turn1 = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-dedup-1",
            "prompt": "Run cargo clippy for the engineering PR"
        });
        let env1 = evaluate_event_with_dedup(&turn1, &cfg, Some(&mut dedup))
            .expect("turn 1 should inject L000101");
        assert!(env1["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("L000101"));

        // Turn 2 with the exact same prompt in the same session produces 0 duplicate re-injections.
        assert!(
            evaluate_event_with_dedup(&turn1, &cfg, Some(&mut dedup)).is_none(),
            "same lesson must never re-inject in the same session"
        );

        // Turn 3 matching a different lesson in the same session injects only the new lesson.
        let turn3 = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-dedup-1",
            "prompt": "Prepare headless rollout with rollback checksum verification"
        });
        let env3 = evaluate_event_with_dedup(&turn3, &cfg, Some(&mut dedup))
            .expect("turn 3 should inject newly matched L000102");
        let ctx3 = env3["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx3.contains("L000102") && !ctx3.contains("L000101"));

        // A new session receives L000101 cleanly.
        let new_sess = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-dedup-2",
            "prompt": "Run cargo clippy for the engineering PR"
        });
        assert!(evaluate_event_with_dedup(&new_sess, &cfg, Some(&mut dedup)).is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dedup_filters_before_top_n_limit_and_avoids_id_substring_collision() {
        let root = temp_dir("fw-hooks-lpi-limit-exact-id");
        let daemon = root.join(DAEMON_DIR);
        fs::create_dir_all(&daemon).unwrap();
        fs::write(
            daemon.join("coach-lessons.json"),
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "available": true,
                "lessons": [
                    {
                        "id": "L10",
                        "claim": "Always run cargo clippy locked checks before push",
                        "category": "engineering",
                        "state": "active",
                        "nodes": ["clippy-gate"]
                    },
                    {
                        "id": "L1",
                        "claim": "Run cargo clippy checks on modified crates",
                        "category": "engineering",
                        "state": "active",
                        "nodes": ["clippy"]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let cfg = LessonInjectConfig {
            enabled: true,
            skill_dir: Some(root.clone()),
            limit: 1,
            ..LessonInjectConfig::default()
        };
        let mut dedup = SessionDedup::new();
        let event = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-order-1",
            "prompt": "Run cargo clippy locked checks for engineering"
        });

        // Turn 1 (limit=1): emits L10 ONLY; exact ID tracking must NOT mark prefix ID "L1" seen.
        let env1 = evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).expect("turn 1");
        let ctx1 = env1["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(ctx1.contains("- L10 (") && !ctx1.contains("- L1 ("));
        assert!(dedup.already_injected("sess-order-1", "L10"));
        assert!(!dedup.already_injected("sess-order-1", "L1"));

        // Turn 2 (limit=1): L10 is filtered BEFORE top-1 truncation, so L1 surfaces cleanly!
        let env2 = evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).expect("turn 2");
        let ctx2 = env2["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(ctx2.contains("- L1 (") && !ctx2.contains("- L10 ("));

        // Turn 3: both L10 and L1 already injected -> 0 duplicates.
        assert!(evaluate_event_with_dedup(&event, &cfg, Some(&mut dedup)).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn durable_session_dedup_persists_across_two_separate_os_processes() {
        if let Ok(cfg_path) = std::env::var("FW_LPI_TWO_PROC_CFG") {
            let prompt_event = std::env::var("FW_LPI_TWO_PROC_EVENT").unwrap();
            let mut out = Vec::new();
            run_io(
                Some(Path::new(&cfg_path)),
                None,
                prompt_event.as_bytes(),
                &mut out,
            );
            print!("{}", String::from_utf8_lossy(&out));
            return;
        }

        let root = temp_dir("fw-hooks-lpi-two-proc");
        let daemon = root.join(DAEMON_DIR);
        fs::create_dir_all(&daemon).unwrap();
        fs::write(
            daemon.join("coach-lessons.json"),
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "available": true,
                "lessons": [{
                    "id": "L000777",
                    "claim": "Verify rollback checksum before headless rollout",
                    "category": "ops",
                    "op": "annotate",
                    "state": "active",
                    "nodes": ["rollout"]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let hooks_cfg = root.join(HOOKS_CONFIG_FILE);
        fs::write(
            &hooks_cfg,
            serde_json::to_vec(&json!({
                "enabled": true,
                "modules": {
                    "lesson_prompt_inject": {
                        "enabled": true,
                        "skill_dir": root.to_string_lossy()
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let event_json = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-two-proc-1",
            "prompt": "Verify rollback checksum before headless rollout"
        })
        .to_string();

        let exe = std::env::current_exe().expect("test exe");
        let run_child = || {
            let out = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "lesson_prompt_inject::tests::durable_session_dedup_persists_across_two_separate_os_processes",
                    "--nocapture",
                ])
                .env("FW_LPI_TWO_PROC_CFG", &hooks_cfg)
                .env("FW_LPI_TWO_PROC_EVENT", &event_json)
                .output()
                .expect("spawn child process");
            assert!(out.status.success(), "child failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };

        let first = run_child();
        assert!(first.contains("L000777"), "process 1 must inject L000777: {first}");
        let second = run_child();
        assert!(!second.contains("L000777"), "process 2 must inject 0 duplicates: {second}");

        let _ = fs::remove_dir_all(&root);
    }
}
