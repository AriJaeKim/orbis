//! Read-only Coach lesson loading, parsing, redaction, and brief formatting.

use super::replay::replay_events_to_live;
use super::*;
use crate::core_compat::json::parse_strict;
use crate::core_compat::storage::{abspath, read_bytes_bounded, ReadState};
use crate::prompt_brief::{self, Brief};
use fw_core::redact::scrub_for_export;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// Render a bounded, secret-redacted injection block for `matches` within `max_chars`.
///
/// Whole lesson lines only; if the very first lesson line exceeds `max_chars`, its claim is
/// truncated with `...`. Returns `None` when no lesson fits.
pub fn render_injection_block(matches: &[MatchedLesson], max_chars: usize) -> Option<String> {
    let briefs: Vec<_> = matches.iter().map(lesson_brief).collect();
    prompt_brief::render(&head(), &briefs, max_chars).map(|(block, _)| block)
}

pub(super) fn lesson_brief(m: &MatchedLesson) -> Brief {
    let id = sanitize_single_line(&m.lesson.id, MAX_ID_CHARS);
    let category = sanitize_single_line(&m.lesson.category, MAX_CATEGORY_CHARS);
    let op = sanitize_single_line(&m.lesson.op, MAX_OP_CHARS);
    Brief {
        prefix: format!("- {id} ({category}/{op}): "),
        body: sanitize_single_line(&m.lesson.claim, MAX_CLAIM_CHARS),
        id: m.lesson.id.clone(),
    }
}

pub(super) fn head() -> String {
    format!("{INJECTION_TITLE}\n{INJECTION_INTRO}")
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
            if let Some(events) = map.get("events") {
                return replay_events_to_live(events.as_array()?);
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

pub(super) fn parse_lesson_array(items: &[Value]) -> Option<Vec<LiveLesson>> {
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
        // Legacy approval is an L2 decision. An active snapshot must retain L3 evidence.
        let mut tiers = ["tier", "level"].into_iter().filter_map(|k| obj.get(k));
        let eligible = if state == "approved" {
            tiers.all(|v| v == "L2" || v.is_null())
        } else {
            tiers.clone().next().is_some() && tiers.all(|v| v == "L3")
                && ["proposer_pinned", "verifier_pinned"].iter().all(|k| obj.get(*k) == Some(&Value::Bool(true)))
        };
        if !eligible {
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

pub(super) fn parse_nodes(obj: &Map<String, Value>) -> Option<Vec<String>> {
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

pub(crate) fn validate_id(raw: &str) -> Option<String> {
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

pub(crate) fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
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

pub(crate) fn extract_prompt(event: &Map<String, Value>) -> Option<String> {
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

pub(crate) fn build_hook_envelope(additional_context: String) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": HOOK_EVENT_USER_PROMPT_SUBMIT,
            "additionalContext": additional_context,
        }
    })
}
