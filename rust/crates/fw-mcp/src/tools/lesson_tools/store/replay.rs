//! Decode the event log and apply the same transitions for replay and new appends.

use super::super::arguments::{hex64_re, lesson_id_re};
use super::super::text::dedup_key;
use super::super::{LIVE_STATES, STORE_SCHEMA_VERSION};
use super::{sha256_hex, EvidenceItem, Lesson, LessonStore, StoreEvent};
use crate::strict_json::{parse_strict_bytes, MAX_FILE_JSON_DEPTH};
use fw_core::lesson_replay::{independent_l2_approval, valid_l2_migration};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

pub(super) fn parse_store_bytes(bytes: &[u8]) -> Result<LessonStore, String> {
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
            .unwrap_or_default()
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
        persisted_events: events.len(),
        generation,
        events,
        lessons,
        rubric_holds,
    })
}

pub(super) fn apply_event(
    lessons: &mut BTreeMap<String, Lesson>,
    ev: &StoreEvent,
) -> Result<(), String> {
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
            let level = ev.payload.get("level").and_then(Value::as_str);
            if lesson.level.is_some() || !matches!(level, Some("L2" | "L3")) {
                return Err("invalid or duplicate classification".to_owned());
            }
            lesson.level = level.map(ToOwned::to_owned);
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
            if lesson.state != "verified" || lesson.level.as_deref() == Some("L3") {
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
            if lesson.state != "l2_pending"
                || !independent_l2_approval(
                    &ev.actor,
                    &lesson.proposer,
                    lesson.verifier.as_deref().unwrap_or_default(),
                )
            {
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
            match lesson.state.as_str() {
                "approved" if valid_l2_migration(&ev.payload) => {}
                "verified"
                    if lesson.level.as_deref() == Some("L3")
                        && !ev.payload.contains_key("migrated_from") => {}
                _ => return Err("illegal transition to active".to_owned()),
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
            if !matches!(
                lesson.state.as_str(),
                "proposed" | "verified" | "l2_pending"
            ) {
                return Err("illegal transition to rejected".to_owned());
            }
            // A direct verifier rejection has no preceding verified event.
            // Supersession and policy rejections must not replace the verifier.
            if let ("proposed", Some(verdict @ Value::Object(_))) =
                (lesson.state.as_str(), ev.payload.get("verdict"))
            {
                lesson.verifier = Some(ev.actor.clone());
                lesson.verdict = Some(verdict.clone());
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_approval_requires_an_independent_owner_and_explicit_migration() {
        let rows = [
            json!({"id":1,"lesson_id":"L000001","seq":1,"kind":"proposed","actor":"N","payload":{"claim":"run tests"}}),
            json!({"id":2,"lesson_id":"L000001","seq":2,"kind":"verified","actor":"reviewer"}),
            json!({"id":3,"lesson_id":"L000001","seq":3,"kind":"l2_pending"}),
            json!({"id":4,"lesson_id":"L000001","seq":4,"kind":"approved","actor":"operator"}),
            json!({"id":5,"lesson_id":"L000001","seq":5,"kind":"active","payload":{"migrated_from":"approved","pruned":[]}}),
        ];
        let replay =
            |events: &[Value]| parse_store_bytes(json!({"events":events}).to_string().as_bytes());
        assert_eq!(
            replay(&rows[..4]).unwrap().lessons["L000001"].state,
            "approved"
        );
        assert_eq!(replay(&rows).unwrap().lessons["L000001"].state, "active");
        for (idx, actor) in [
            (0, json!("Ope\u{200b}rator")),
            (0, json!("owner")),
            (1, json!("O")),
            (1, json!(" OPERATOR ")),
            (1, Value::Null),
            (3, json!("coach")),
            (3, Value::Null),
        ] {
            let mut bad = rows.clone();
            bad[idx]["actor"] = actor;
            assert!(replay(&bad[..4]).is_err());
        }
        for payload in [
            json!({"pruned":[]}),
            json!({"migrated_from":"approved"}),
            json!({"migrated_from":"approved","pruned":["L000002"]}),
        ] {
            let mut bad = rows.clone();
            bad[4]["payload"] = payload;
            assert!(replay(&bad).is_err());
        }
        let mut bad = rows;
        bad[2]["kind"] = json!("classified");
        bad[3]["kind"] = json!("active");
        bad[2]["payload"] = json!({"level":"L2"});
        assert!(replay(&bad[..4]).is_err());
        bad[2]["payload"] = json!({"level":"L3"});
        bad[3]["payload"] = json!({"migrated_from":"approved","pruned":[]});
        assert!(replay(&bad[..4]).is_err());
    }
}
