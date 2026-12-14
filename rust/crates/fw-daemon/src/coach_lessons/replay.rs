use super::parse::{parse_nodes_field, parse_note_field};
use super::snapshot::project_snapshot;
use super::validation::{
    default_tier_for_state, derive_title_from_claim, sanitize_multiline, sanitize_single_line,
    validate_id,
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
}

pub(super) fn replay_events(events: &[Value]) -> io::Result<Vec<CoachLessonView>> {
    let mut lessons: BTreeMap<String, EventLesson> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut last_event_id: Option<i64> = None;

    for row in events {
        let obj = row
            .as_object()
            .ok_or_else(|| invalid("coach event must be a JSON object"))?;
        if let Some(id_val) = obj.get("id") {
            let eid = id_val
                .as_i64()
                .ok_or_else(|| invalid("coach event id must be an integer"))?;
            if let Some(prev) = last_event_id
                && eid <= prev
            {
                return Err(invalid("coach event ids are not strictly increasing"));
            }
            last_event_id = Some(eid);
        }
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

        let expected_seq = lessons.get(&lid).map_or(1, |l| l.events + 1);
        if seq != expected_seq {
            return Err(invalid("coach lesson event sequence jumped"));
        }

        match kind {
            "proposed" => {
                if lessons.contains_key(&lid) {
                    return Err(invalid("duplicate proposed event for lesson"));
                }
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
                lesson.state = "verified".to_owned();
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
                let level = payload
                    .get("level")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("classified event missing level"))?;
                lesson.tier = Some(sanitize_single_line(level, MAX_TIER_CHARS));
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
                if lesson.state != "verified" {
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
                if lesson.state != "l2_pending" {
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
                if !matches!(lesson.state.as_str(), "verified" | "approved") {
                    return Err(invalid("illegal transition to active"));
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
                lesson.events += 1;
            }
            _ => return Err(invalid("unknown coach lesson event kind")),
        }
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
