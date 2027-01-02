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

pub(crate) mod dedup;
mod config;
mod format;
mod matcher;
mod replay;
pub use dedup::{SessionDedup, MAX_DEDUP_SESSIONS};

use crate::core_compat::json::parse_strict;
use crate::core_compat::storage::abspath;
use crate::prompt_brief;
use serde_json::{Map, Value};
#[cfg(test)]
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::io::{self, Read, Write};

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
/// Minimum effective corpus size for BM25 IDF so 1–3 lesson stores remain discriminative.
pub(crate) const MIN_IDF_CORPUS_SIZE: usize = 4;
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
pub(crate) const SUMMARY_CUT: &str = "...";
/// Single LF byte written after the compact JSON hook envelope.
pub(crate) const NEWLINE_BYTES: usize = 1;
/// Default operation label when a lesson snapshot omits `op`.
pub(super) const DEFAULT_LESSON_OP: &str = "annotate";
/// Hooks config file name checked inside `<skill_dir>` when `--config` is omitted.
pub const HOOKS_CONFIG_FILE: &str = "hooks-config.json";
/// Fallback skill config file name checked inside `<skill_dir>`.
pub const SKILL_CONFIG_FILE: &str = "config.json";
/// Daemon subdirectory inside `<skill_dir>` probed for default Coach stores.
pub(crate) const DAEMON_DIR: &str = "daemon";
/// Default Coach lesson store filenames probed in priority order.
pub(super) const DEFAULT_STORE_FILES: [&str; 2] = ["coach-lessons.json", "coach-lessons.jsonl"];
/// Input keys inspected in order for prompt text.
pub(super) const PROMPT_KEYS: [&str; 2] = ["prompt", "user_prompt"];
/// Optional host character cap key sent on the hook event.
pub(crate) const HOST_CHARS_KEY: &str = "context_max_chars";
/// Optional host serialized-byte cap key sent on the hook event.
pub(crate) const HOST_BYTES_KEY: &str = "context_max_bytes";
/// Lesson states eligible for prompt injection (active L3 and legacy approved L2).
pub(super) const LIVE_STATES: [&str; 2] = ["active", "approved"];
/// Expected schema version for daemon Coach lessons JSON snapshots.
pub(super) const EXPECTED_SCHEMA_VERSION: u64 = 1;
/// Initial sequence number for a lesson's first event in a JSONL event log.
pub(super) const INITIAL_EVENT_SEQ: u64 = 1;

pub use config::parse_config_value;
pub(crate) use config::{
    read_json_file, safe_ancestor_root, strict_limits, verify_dir_no_reparse,
};
use config::{is_reparse_or_symlink, validate_safe_path};
pub use format::{load_live_lessons, load_live_lessons_from_path, render_injection_block};
pub(crate) use format::{build_hook_envelope, extract_prompt, sanitize_single_line, validate_id};
use format::{head, lesson_brief, parse_nodes};
#[cfg(test)]
use format::parse_lesson_array;
pub use matcher::{
    extract_keywords, match_lessons, match_lessons_filtered, match_lessons_with_threshold,
};
pub(crate) use matcher::tokenize;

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
    let briefs: Vec<_> = matches.iter().map(lesson_brief).collect();
    let (block, emitted_ids, budget) =
        prompt_brief::fit(&head(), &briefs, obj, cfg.max_chars, cfg.output_bytes)?;
    if block.is_empty() || emitted_ids.is_empty() {
        return None;
    }
    let mut envelope = build_hook_envelope(block);
    crate::output_spill::spill_hook_envelope_context(
        &mut envelope,
        session_id,
        MODULE_NAME,
        cfg.skill_dir.as_deref(),
    );
    crate::output_spill::fit_context(&mut envelope, budget)?;
    if let (Some(sid), Some(state)) = (session_id, dedup) {
        let shown = prompt_brief::represented(&envelope, &briefs, emitted_ids);
        // An empty session would take a slot from one with real history.
        if !shown.is_empty() {
            state.record(sid, shown);
        }
    }
    Some(envelope)
}

/// Preview without persisting delivery. Only run_io can confirm the host received it.
pub fn evaluate_event(event: &Value, cfg: &LessonInjectConfig) -> Option<Value> {
    evaluate_event_with_dedup(event, cfg, None)
}

/// Testable I/O entry point: reads hook event JSON from `stdin` and writes compact JSON to
/// `stdout` only when opted in and at least one live verified lesson matches the prompt.
pub fn run_io(
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    stdin: impl Read,
    stdout: impl Write,
) {
    let mut cfg = load_config(config_path, skill_dir);
    if !cfg.enabled {
        return;
    }
    let mut raw = Vec::new();
    let _ = stdin.take(MAX_STDIN_BYTES as u64).read_to_end(&mut raw);
    let Some((wire, mut event)) = parse_strict(&raw, strict_limits(MAX_STDIN_BYTES))
        .ok()
        .and_then(crate::event::decode)
    else {
        return;
    };
    let Some(skill) = cfg.skill_dir.clone() else {
        return;
    };
    let _ = dedup::deliver(
        &skill,
        crate::turn_budget::Source::Lesson,
        &mut event,
        wire,
        stdout,
        |event, state, limit| {
            cfg.output_bytes = cfg.output_bytes.min(limit);
            evaluate_event_with_dedup(event, &cfg, Some(state))
        },
    );
}

/// Binary entry point. Advisory `UserPromptSubmit` hook: always fails closed and exits 0.
pub fn run(config_path: Option<&Path>, skill_dir: Option<&Path>) {
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| {
        run_io(config_path, skill_dir, io::stdin().lock(), io::stdout().lock());
    });
}

#[cfg(test)]
#[path = "lesson_prompt_inject/tests.rs"]
mod dedup_tests;

#[cfg(test)]
#[path = "lesson_prompt_inject/core_tests.rs"]
pub(crate) mod tests;
