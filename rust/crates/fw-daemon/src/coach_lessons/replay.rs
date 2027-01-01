use super::parse::{parse_nodes_field, parse_note_field};
use super::snapshot::project_snapshot;
use super::validation::{
    default_tier_for_state, derive_title_from_claim, sanitize_multiline, sanitize_single_line,
    strip_invisible, validate_id,
};
use super::*;
use crate::storage::invalid;
use fw_core::json::{Limits, parse_strict};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io;

/// Replay a pre-parsed slice of Coach Loop event JSON objects into a
/// [`CoachLessonsSnapshot`].
pub(crate) fn snapshot_from_event_values(
    events: &[Value],
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    Ok(project_snapshot(replay_events(events)?, filter))
}

struct EventLesson {
    id: String,
    claim: String,
    category: String,
    tier: Option<String>,
    state: String,
    nodes: Vec<String>,
    note: Option<String>,
    events: u64,
    proposer: Option<String>,
    proposer_pinned: Option<bool>,
    proposer_provider: Option<String>,
    verifier: Option<String>,
    verifier_pinned: Option<bool>,
    verifier_provider: Option<String>,
    classified_level: Option<String>,
}

fn non_empty_actor(obj: &Map<String, Value>) -> Option<String> {
    obj.get("actor")
        .and_then(Value::as_str)
        .map(strip_invisible)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn optional_provider(payload: &Map<String, Value>) -> io::Result<Option<String>> {
    match payload.get("provider") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let cleaned = strip_invisible(s);
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                return Err(invalid("coach event provider must not be empty"));
            }
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) => Err(invalid("coach event provider must be a string or null")),
    }
}

fn optional_pinned(payload: &Map<String, Value>) -> io::Result<Option<bool>> {
    match payload.get("pinned") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(invalid("coach event pinned must be a boolean or null")),
    }
}

pub(super) fn replay_events(events: &[Value]) -> io::Result<Vec<CoachLessonView>> {
    if events.len() > MAX_COACH_EVENTS {
        return Err(invalid("oversized coach event log"));
    }
    let mut lessons: BTreeMap<String, EventLesson> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut last_event_id: Option<i64> = None;
    let mut pending_supersede: Option<(String, String)> = None;

    for row in events {
        let obj = row
            .as_object()
            .ok_or_else(|| invalid("coach event must be a JSON object"))?;
        let eid = obj
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid("coach event id must be an integer"))?;
        if eid < 1 {
            return Err(invalid("coach event id must be positive"));
        }
        if let Some(prev) = last_event_id
            && eid <= prev
        {
            return Err(invalid("coach event ids are not strictly increasing"));
        }
        last_event_id = Some(eid);
        let lid = validate_id(
            obj.get("lesson_id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("coach event lesson_id must be a string"))?,
        )?;
        let seq = obj
            .get("seq")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("coach event seq must be a non-negative integer"))?;
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("coach event kind must be a string"))?;
        let actor = non_empty_actor(obj);

        let payload_val = match obj.get("payload") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(Value::String(s)) => parse_strict(
                s.as_bytes(),
                Limits {
                    max_bytes: MAX_STORE_BYTES,
                    ..Limits::default()
                },
            )
            .map_err(|_| invalid("corrupt coach event payload JSON"))?,
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return Err(invalid("coach event payload must be JSON object or string")),
        };
        let payload = payload_val
            .as_object()
            .ok_or_else(|| invalid("coach event payload must be an object"))?;

        let expected_seq = match lessons.get(&lid) {
            None => 1,
            Some(l) => l
                .events
                .checked_add(1)
                .ok_or_else(|| invalid("coach lesson event sequence overflow"))?,
        };
        if seq != expected_seq {
            return Err(invalid("coach lesson event sequence jumped"));
        }

        if let Some((ref new_id, ref target_id)) = pending_supersede {
            let reason = payload.get("reason").and_then(Value::as_str);
            let by = payload.get("by").and_then(Value::as_str);
            if kind != "rejected"
                || lid != *target_id
                || reason != Some("superseded")
                || by != Some(new_id.as_str())
            {
                return Err(invalid("incomplete or mismatched supersede event pair"));
            }
            pending_supersede = None;
        } else if kind == "rejected"
            && (payload.get("reason").and_then(Value::as_str) == Some("superseded")
                || payload.contains_key("by"))
        {
            return Err(invalid("unpaired superseded rejection event"));
        }

        match kind {
            "proposed" => {
                if lessons.contains_key(&lid) {
                    return Err(invalid("duplicate proposed event for lesson"));
                }
                let proposer = actor
                    .clone()
                    .ok_or_else(|| invalid("proposed event missing actor"))?;
                let raw_claim = payload
                    .get("claim")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("proposed event missing claim"))?;
                let claim = sanitize_multiline(raw_claim, MAX_CLAIM_CHARS);
                let category = match payload.get("category") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => sanitize_single_line(s, MAX_CATEGORY_CHARS),
                    Some(_) => return Err(invalid("proposed event category must be a string")),
                };
                let nodes = parse_nodes_field(payload)?;
                let proposer_pinned = optional_pinned(payload)?;
                let proposer_provider = optional_provider(payload)?;
                if let Some(sup_val) = payload.get("supersedes")
                    && !sup_val.is_null()
                {
                    let target_id = validate_id(
                        sup_val
                            .as_str()
                            .ok_or_else(|| invalid("supersedes target must be a string"))?,
                    )?;
                    let Some(target) = lessons.get(&target_id) else {
                        return Err(invalid("supersedes targets unknown lesson"));
                    };
                    if target.state != "proposed" {
                        return Err(invalid("supersedes targets non-proposed lesson"));
                    }
                    pending_supersede = Some((lid.clone(), target_id));
                }
                order.push(lid.clone());
                lessons.insert(
                    lid.clone(),
                    EventLesson {
                        id: lid,
                        claim,
                        category,
                        tier: None,
                        state: "proposed".to_owned(),
                        nodes,
                        note: None,
                        events: 1,
                        proposer: Some(proposer),
                        proposer_pinned,
                        proposer_provider,
                        verifier: None,
                        verifier_pinned: None,
                        verifier_provider: None,
                        classified_level: None,
                    },
                );
            }
            "verified" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("verified event for unknown lesson"))?;
                if lesson.state != "proposed" {
                    return Err(invalid("illegal transition to verified"));
                }
                let verifier = actor
                    .as_deref()
                    .ok_or_else(|| invalid("verified event missing actor"))?;
                if let Some(proposer) = lesson.proposer.as_deref()
                    && proposer.eq_ignore_ascii_case(verifier)
                {
                    return Err(invalid("self-verification in coach event log"));
                }
                let verifier_pinned = optional_pinned(payload)?;
                let verifier_provider = optional_provider(payload)?;
                if let (Some(pp), Some(vp)) = (
                    lesson.proposer_provider.as_deref(),
                    verifier_provider.as_deref(),
                ) && pp.eq_ignore_ascii_case(vp)
                {
                    return Err(invalid("same-provider verification in coach event log"));
                }
                lesson.state = "verified".to_owned();
                lesson.verifier = actor;
                lesson.verifier_pinned = verifier_pinned;
                lesson.verifier_provider = verifier_provider;
                lesson.events += 1;
                if let Some(note) = parse_note_field(payload)? {
                    lesson.note = Some(note);
                }
            }
            "classified" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("classified event for unknown lesson"))?;
                if lesson.state != "verified" {
                    return Err(invalid("classified event outside verified state"));
                }
                if lesson.classified_level.is_some() {
                    return Err(invalid("duplicate classified event for lesson"));
                }
                let level = payload
                    .get("level")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("classified event missing level"))?;
                if !matches!(level, "L2" | "L3") {
                    return Err(invalid("classified event has invalid level"));
                }
                lesson.classified_level = Some(level.to_owned());
                lesson.tier = Some(level.to_owned());
                lesson.events += 1;
                if lesson.note.is_none()
                    && let Some(note) = parse_note_field(payload)?
                {
                    lesson.note = Some(note);
                }
            }
            "l2_pending" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("l2_pending event for unknown lesson"))?;
                if lesson.state != "verified" || lesson.classified_level.as_deref() == Some("L3") {
                    return Err(invalid("illegal transition to l2_pending"));
                }
                lesson.state = "l2_pending".to_owned();
                lesson.tier = Some("L2".to_owned());
                lesson.events += 1;
                if lesson.note.is_none()
                    && let Some(note) = parse_note_field(payload)?
                {
                    lesson.note = Some(note);
                }
            }
            "approved" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("approved event for unknown lesson"))?;
                // Historical approvals must carry an independent owner/operator
                // attribution. Replay never grants a writer permission to approve.
                if lesson.state != "l2_pending"
                    || !actor.as_deref().is_some_and(|name| {
                        super::validation::reserved_actor(name)
                            && ![lesson.proposer.as_deref(), lesson.verifier.as_deref()]
                                .into_iter()
                                .flatten()
                                .any(|agent| name.eq_ignore_ascii_case(agent))
                    })
                {
                    return Err(invalid("illegal transition to approved"));
                }
                lesson.state = "approved".to_owned();
                lesson.tier = Some("L2".to_owned());
                lesson.events += 1;
            }
            "active" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("active event for unknown lesson"))?;
                match lesson.state.as_str() {
                    "verified" => {
                        if payload.contains_key("migrated_from") {
                            return Err(invalid("migrated_from only allowed on approved to active"));
                        }
                        if lesson.classified_level.as_deref() != Some("L3") {
                            return Err(invalid("active event requires L3 classification"));
                        }
                        if lesson.proposer_pinned != Some(true)
                            || lesson.verifier_pinned != Some(true)
                        {
                            return Err(invalid("unpinned actor cannot activate L3 lesson"));
                        }
                    }
                    "approved" => {
                        if payload.get("migrated_from").and_then(Value::as_str) != Some("approved")
                            || !payload
                                .get("pruned")
                                .and_then(Value::as_array)
                                .is_some_and(Vec::is_empty)
                        {
                            return Err(invalid("invalid L2 migration event"));
                        }
                    }
                    _ => return Err(invalid("illegal transition to active")),
                }
                lesson.state = "active".to_owned();
                lesson.tier = Some("L3".to_owned());
                lesson.events += 1;
            }
            "rejected" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("rejected event for unknown lesson"))?;
                if !matches!(
                    lesson.state.as_str(),
                    "proposed" | "verified" | "l2_pending"
                ) {
                    return Err(invalid("illegal transition to rejected"));
                }
                if payload.contains_key("migrated_from") {
                    return Err(invalid("migrated_from not allowed on rejected event"));
                }
                lesson.state = "rejected".to_owned();
                lesson.events += 1;
                if let Some(note) = parse_note_field(payload)? {
                    lesson.note = Some(note);
                }
            }
            "retired" | "rolled_back" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("terminal event for unknown lesson"))?;
                if !matches!(lesson.state.as_str(), "active" | "approved") {
                    return Err(invalid("illegal terminal transition"));
                }
                lesson.state = kind.to_owned();
                lesson.events += 1;
                if let Some(note) = parse_note_field(payload)? {
                    lesson.note = Some(note);
                }
            }
            "hit" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("hit event for unknown lesson"))?;
                if !matches!(lesson.state.as_str(), "active" | "approved") {
                    return Err(invalid("hit event for non-live lesson"));
                }
                lesson.events += 1;
            }
            "shadow_would_activate" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("shadow event for unknown lesson"))?;
                if lesson.state != "verified" {
                    return Err(invalid("shadow_would_activate outside verified state"));
                }
                if lesson.classified_level.as_deref() != Some("L3") {
                    return Err(invalid("shadow_would_activate requires L3 classification"));
                }
                if lesson.proposer_pinned != Some(true)
                    || lesson.verifier_pinned != Some(true)
                {
                    return Err(invalid("unpinned actor cannot shadow-activate L3 lesson"));
                }
                lesson.events += 1;
            }
            _ => return Err(invalid("unknown coach lesson event kind")),
        }
    }

    if pending_supersede.is_some() {
        return Err(invalid("incomplete supersede event pair"));
    }

    let mut views = Vec::with_capacity(order.len());
    for lid in order {
        if let Some(lesson) = lessons.remove(&lid) {
            let title = derive_title_from_claim(&lesson.claim);
            let tier = lesson
                .tier
                .unwrap_or_else(|| default_tier_for_state(&lesson.state));
            views.push(CoachLessonView {
                id: lesson.id,
                title,
                claim: lesson.claim,
                category: lesson.category,
                tier,
                state: lesson.state,
                nodes: lesson.nodes,
                note: lesson.note,
            });
        }
    }
    Ok(views)
}
