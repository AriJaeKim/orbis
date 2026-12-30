use super::*;

struct EventState {
    id: String,
    claim: String,
    category: String,
    op: String,
    nodes: Vec<String>,
    state: String,
    events: u64,
    proposer: Option<String>,
    verified_pair: bool,
    level: Option<String>,
}

pub(super) fn replay_events_to_live(events: &[Value]) -> Option<Vec<LiveLesson>> {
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

        let pinned_actor = || {
            if payload.get("pinned")?.as_bool()? {
                validate_id(obj.get("actor")?.as_str()?)
            } else {
                None
            }
        };
        let expected_seq = lessons
            .get(&lid)
            .map_or(INITIAL_EVENT_SEQ, |l| l.events + 1);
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
                        proposer: pinned_actor(),
                        verified_pair: false,
                        level: None,
                    },
                );
            }
            "verified" => {
                let l = lessons.get_mut(&lid)?;
                if l.state != "proposed" {
                    return None;
                }
                l.verified_pair = l
                    .proposer
                    .as_ref()
                    .zip(pinned_actor())
                    .is_some_and(|(p, v)| !p.eq_ignore_ascii_case(&v));
                l.state = "verified".to_owned();
                l.events += 1;
            }
            "classified" | "shadow_would_activate" => {
                let l = lessons.get_mut(&lid)?;
                if l.state != "verified" {
                    return None;
                }
                if kind == "classified" {
                    let level = payload.get("level")?.as_str()?;
                    if l.level.is_some() || !matches!(level, "L2" | "L3") {
                        return None;
                    }
                    l.level = Some(level.to_owned());
                }
                l.events += 1;
            }
            "l2_pending" => {
                let l = lessons.get_mut(&lid)?;
                if l.state != "verified" || l.level.as_deref() == Some("L3") {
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
                if l.state != "approved"
                    && !(l.state == "verified"
                        && l.level.as_deref() == Some("L3")
                        && l.verified_pair)
                {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_requires_classification_and_independent_pins() {
        let rows = [
            json!({"lesson_id":"L1","seq":1,"kind":"proposed","actor":"A","payload":{"claim":"run tests","pinned":true}}),
            json!({"lesson_id":"L1","seq":2,"kind":"verified","actor":"B","payload":{"pinned":true}}),
            json!({"lesson_id":"L1","seq":3,"kind":"classified","payload":{"level":"L3"}}),
            json!({"lesson_id":"L1","seq":4,"kind":"active"}),
        ];
        assert_eq!(replay_events_to_live(&rows).unwrap().len(), 1);
        for idx in [0, 1] {
            let mut bad = rows.clone();
            bad[idx]["payload"]["pinned"] = json!("true");
            assert!(replay_events_to_live(&bad).is_none());
        }
        let mut bad = rows.clone();
        bad[1]["actor"] = json!("a");
        assert!(replay_events_to_live(&bad).is_none());
        let mut bad = rows.clone();
        bad[2]["payload"]["level"] = json!("L2");
        assert!(replay_events_to_live(&bad).is_none());
        let mut bad = rows;
        bad[2]["kind"] = json!("active");
        assert!(replay_events_to_live(&bad[..3]).is_none());
    }

    #[test]
    fn snapshots_require_evidence_and_scrub_before_truncation() {
        let row = json!({"id":"L1","state":"active","tier":"L3","proposer_pinned":true,
            "verifier_pinned":true,"claim":"check sk\u{200B}-abcdefghijklmno\u{E0000} now"});
        let lessons = parse_lesson_array(std::slice::from_ref(&row)).unwrap();
        assert_eq!(lessons[0].claim, "check <redacted> now");
        for key in ["tier", "proposer_pinned", "verifier_pinned"] {
            let mut bad = row.clone();
            bad.as_object_mut().unwrap().remove(key);
            assert!(parse_lesson_array(&[bad]).unwrap().is_empty());
        }
    }
}
