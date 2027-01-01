use super::replay::replay_events;
use super::snapshot::project_snapshot;
use super::validation::{
    default_tier_for_state, derive_title_from_claim, non_empty_note, sanitize_multiline,
    sanitize_single_line, validate_id, validate_state,
};
use super::*;
use crate::storage::{invalid, read};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::SCHEMA_VERSION;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

enum ParsedStore {
    Unavailable,
    Lessons(Vec<CoachLessonView>),
}

pub(super) fn load_existing_file(
    path: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    let bytes = read(path, MAX_STORE_BYTES)?;
    let is_jsonl = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
    let parsed = if is_jsonl {
        parse_jsonl_store(&bytes)?
    } else {
        parse_json_store(&bytes)?
    };
    Ok(match parsed {
        ParsedStore::Unavailable => CoachLessonsSnapshot::unavailable(),
        ParsedStore::Lessons(lessons) => project_snapshot(lessons, filter),
    })
}

fn parse_json_store(bytes: &[u8]) -> io::Result<ParsedStore> {
    let limits = Limits {
        max_bytes: MAX_STORE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(bytes, limits).map_err(|_| invalid("corrupt coach lessons JSON"))?;
    match value {
        Value::Array(items) => Ok(ParsedStore::Lessons(parse_lesson_array(&items, None)?)),
        Value::Object(map) => parse_json_object_store(&map),
        _ => Err(invalid("coach lessons JSON must be an object or array")),
    }
}

fn parse_json_object_store(map: &Map<String, Value>) -> io::Result<ParsedStore> {
    if let Some(version) = map.get("schema_version")
        && version.as_u64() != Some(u64::from(SCHEMA_VERSION))
    {
        return Err(invalid("unsupported coach lessons schema_version"));
    }
    if let Some(avail) = map.get("available") {
        let Some(flag) = avail.as_bool() else {
            return Err(invalid("coach lessons available must be a boolean"));
        };
        if !flag {
            if let Some(lessons) = map.get("lessons")
                && !lessons.as_array().is_some_and(Vec::is_empty)
            {
                return Err(invalid("unavailable snapshot must not carry lessons"));
            }
            if let Some(pending) = map.get("pending_l2")
                && !pending.as_array().is_some_and(Vec::is_empty)
            {
                return Err(invalid("unavailable snapshot must not carry pending_l2"));
            }
            if map.contains_key("events") {
                return Err(invalid("unavailable snapshot must not carry events"));
            }
            return Ok(ParsedStore::Unavailable);
        }
    }
    if let Some(events_val) = map.get("events") {
        if map.contains_key("lessons") || map.contains_key("pending_l2") {
            return Err(invalid("coach store cannot mix events and lessons arrays"));
        }
        let events = events_val
            .as_array()
            .ok_or_else(|| invalid("events must be a JSON array"))?;
        return Ok(ParsedStore::Lessons(replay_events(events)?));
    }
    let lessons_arr = map
        .get("lessons")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("coach lessons object must contain a lessons array"))?;
    let mut lessons = parse_lesson_array(lessons_arr, None)?;
    if let Some(pending_val) = map.get("pending_l2") {
        let pending_arr = pending_val
            .as_array()
            .ok_or_else(|| invalid("pending_l2 must be a JSON array"))?;
        let pending = parse_lesson_array(pending_arr, Some("l2_pending"))?;
        let mut by_id: HashMap<String, usize> = lessons
            .iter()
            .enumerate()
            .map(|(idx, item)| (item.id.clone(), idx))
            .collect();
        for item in pending {
            if let Some(&idx) = by_id.get(&item.id) {
                if lessons[idx] != item {
                    return Err(invalid("conflicting lesson entry in pending_l2"));
                }
            } else {
                if lessons.len() >= MAX_STORED_LESSONS {
                    return Err(invalid("too many coach lessons"));
                }
                by_id.insert(item.id.clone(), lessons.len());
                lessons.push(item);
            }
        }
    }
    Ok(ParsedStore::Lessons(lessons))
}

fn parse_jsonl_store(bytes: &[u8]) -> io::Result<ParsedStore> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| invalid("coach lessons JSONL is not UTF-8"))?;
    let limits = Limits {
        max_bytes: MAX_STORE_BYTES,
        ..Limits::default()
    };
    let mut records = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if records.len() >= MAX_COACH_EVENTS.max(MAX_STORED_LESSONS) {
            return Err(invalid("too many coach JSONL records"));
        }
        let val = parse_strict(trimmed.as_bytes(), limits)
            .map_err(|_| invalid("corrupt coach lessons JSONL line"))?;
        if !val.is_object() {
            return Err(invalid("coach lessons JSONL line must be a JSON object"));
        }
        records.push(val);
    }
    if records.is_empty() {
        return Ok(ParsedStore::Lessons(Vec::new()));
    }
    let is_event = |v: &Value| v.get("kind").is_some() && v.get("lesson_id").is_some();
    let first_is_event = is_event(&records[0]);
    if records.iter().any(|r| is_event(r) != first_is_event) {
        return Err(invalid(
            "coach lessons JSONL mixes event and lesson records",
        ));
    }
    let lessons = if first_is_event {
        replay_events(&records)?
    } else {
        parse_lesson_array(&records, None)?
    };
    Ok(ParsedStore::Lessons(lessons))
}

pub(super) fn parse_lesson_array(
    items: &[Value],
    expected_state: Option<&str>,
) -> io::Result<Vec<CoachLessonView>> {
    if items.len() > MAX_STORED_LESSONS {
        return Err(invalid("too many coach lessons"));
    }
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let view = parse_lesson_object(item, expected_state)?;
        if !seen.insert(view.id.clone()) {
            return Err(invalid("duplicate lesson id in snapshot"));
        }
        out.push(view);
    }
    Ok(out)
}

pub(super) fn parse_lesson_object(
    value: &Value,
    expected_state: Option<&str>,
) -> io::Result<CoachLessonView> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid("lesson entry must be a JSON object"))?;
    let id = validate_id(
        obj.get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("lesson id must be a string"))?,
    )?;
    let state = match obj.get("state") {
        Some(v) => validate_state(
            v.as_str()
                .ok_or_else(|| invalid("lesson state must be a string"))?,
        )?,
        None => match expected_state {
            Some(s) => s.to_owned(),
            None => return Err(invalid("lesson state is required")),
        },
    };
    if let Some(expected) = expected_state
        && state != expected
    {
        return Err(invalid("lesson state mismatch in pending_l2"));
    }
    let raw_claim = obj
        .get("claim")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("lesson claim must be a string"))?;
    let claim = sanitize_multiline(raw_claim, MAX_CLAIM_CHARS);

    let category = match obj.get("category") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => sanitize_single_line(s, MAX_CATEGORY_CHARS),
        Some(_) => return Err(invalid("lesson category must be a string")),
    };

    let raw_title = match obj.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(sanitize_single_line(s, MAX_TITLE_CHARS)),
        Some(_) => return Err(invalid("lesson title must be a string")),
    };
    let title = match raw_title.filter(|t| !t.is_empty()) {
        Some(t) => t,
        None => derive_title_from_claim(&claim),
    };

    let tier = match (obj.get("tier"), obj.get("level")) {
        (Some(Value::String(s)), _) => sanitize_single_line(s, MAX_TIER_CHARS),
        (Some(Value::Null) | None, Some(Value::String(s))) => {
            sanitize_single_line(s, MAX_TIER_CHARS)
        }
        (Some(Value::Null) | None, Some(Value::Null) | None) => default_tier_for_state(&state),
        _ => return Err(invalid("lesson tier/level must be a string or null")),
    };

    let nodes = parse_nodes_field(obj)?;
    let note = parse_note_field(obj)?;

    Ok(CoachLessonView {
        id,
        title,
        claim,
        category,
        tier,
        state,
        nodes,
        note,
    })
}

pub(super) fn parse_nodes_field(obj: &Map<String, Value>) -> io::Result<Vec<String>> {
    let val = match (obj.get("nodes"), obj.get("node_ids")) {
        (Some(v), _) if !v.is_null() => v,
        (_, Some(v)) if !v.is_null() => v,
        _ => return Ok(Vec::new()),
    };
    let arr = val
        .as_array()
        .ok_or_else(|| invalid("lesson nodes must be an array"))?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_NODES));
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| invalid("lesson node id must be a string"))?;
        if out.len() < MAX_NODES {
            let cleaned = sanitize_single_line(s, MAX_NODE_CHARS);
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
        }
    }
    Ok(out)
}

pub(super) fn parse_note_field(obj: &Map<String, Value>) -> io::Result<Option<String>> {
    let direct = match obj.get("note") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(invalid("lesson note must be a string")),
    };
    if let Some(s) = direct {
        return Ok(non_empty_note(s));
    }
    if let Some(verdict) = obj.get("verdict")
        && !verdict.is_null()
    {
        let verdict_obj = verdict
            .as_object()
            .ok_or_else(|| invalid("lesson verdict must be an object"))?;
        match verdict_obj.get("note") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => {
                if let Some(note) = non_empty_note(s) {
                    return Ok(Some(note));
                }
            }
            Some(_) => return Err(invalid("lesson verdict.note must be a string")),
        }
    }
    match obj.get("reason") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => {
            if let Some(note) = non_empty_note(s) {
                return Ok(Some(note));
            }
        }
        Some(_) => return Err(invalid("lesson reason must be a string")),
    }
    match obj.get("reasons") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| invalid("lesson reasons entries must be strings"))?;
                if !s.trim().is_empty() {
                    parts.push(s.trim());
                }
            }
            if parts.is_empty() {
                Ok(None)
            } else {
                Ok(non_empty_note(&parts.join("; ")))
            }
        }
        Some(_) => Err(invalid("lesson reasons must be an array")),
    }
}
