//! Verdict parsing, workflow graph checks, classification, and activation.

use super::arguments::{
    hex64_re, lesson_id_re, optional_bounded_str, refused_output, reject_unknown_args,
    require_bounded_str, resolve_pinned_actor,
};
use super::config::{CoachConfig, CoachLimits, CoachMode, RubricMode};
use super::policy::{check_no_secrets, deny_hits, has_non_ascii_confusable};
use super::rubric::validate_and_eval_rubric;
use super::store::{acquire_store_lock, load_store, save_store_atomic, Lesson};
use super::{
    DUPLICATE_TARGETS, FILTER_MAX, LESSON_ID_MAX, LEVELS, MAX_STORE_BYTES, VERIFY_TOOL,
    WAKE_TOKEN_HEX_LEN,
};
use crate::sources::{read_bytes, SourceState};
use crate::strict_json::{parse_strict_bytes, MAX_FILE_JSON_DEPTH};
use crate::tools::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;

const INELIGIBLE_REASON: &str = "ineligible";
const PRUNED_CAP_REASON: &str = "pruned_cap";
const DUPLICATE_REASON: &str = "duplicate";
const UNSUPPORTED_REASON: &str = "unsupported";

const RESERVED_NODES: [&str; 2] = ["owner", "l2-approval"];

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
        return Err(BadArguments(
            "lesson_verify: verdict must be an object".to_owned(),
        ));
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
        .ok_or_else(|| {
            BadArguments("lesson_verify: verdict.supported must be a boolean".to_owned())
        })?;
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
            let s = v.as_str().ok_or_else(|| {
                BadArguments("lesson_verify: verdict.note must be a string".to_owned())
            })?;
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
        reasons.push(format!(
            "category '{}' is not in l3_categories",
            lesson.category
        ));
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

pub(super) fn handle_verify(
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
            return Err(BadArguments(
                "lesson_verify: rubric must be an object".to_owned(),
            ));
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
                if let Err(e) = store.append(lid, "shadow_would_activate", "coach", Map::new(), now)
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
