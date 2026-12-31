//! Proposal validation, duplicate detection, and supersession.

use super::arguments::{
    hex64_re, lesson_id_re, name_re, optional_bounded_str, refused_output, refused_with_extra,
    reject_unknown_args, require_bounded_str, resolve_pinned_actor,
};
use super::config::{CoachConfig, CoachLimits};
use super::policy::{check_no_secrets, check_no_secrets_allow_path};
use super::store::{acquire_store_lock, load_store, save_store_atomic, EvidenceItem, Lesson};
use super::text::{ambiguous_clause_indices, claim_clauses, dedup_key, lesson_keyword_counts};
use super::{
    DUPLICATE_TARGETS, EVIDENCE_KINDS, FILTER_MAX, LESSON_ID_MAX, PROPOSE_TOOL,
    RUBRIC_MAX_SUPERSEDES_CEILING, SCORE_ROUND_FACTOR, SECONDS_PER_DAY, WAKE_TOKEN_HEX_LEN,
};
use crate::strict_json::redact_secrets;
use crate::tools::{BadArguments, ToolOutput};
use fw_core::lesson_dedup::{find_duplicate, shares_node};
use fw_core::simhash::{hamming_distance, is_near_duplicate, simhash64, SIMHASH_NEAR_DUP_MAX_BITS};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

const SUPERSEDED_REASON: &str = "superseded";

const KEY_FREE_STATES: [&str; 2] = ["retired", "rolled_back"];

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

fn graph_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[a-z][a-z0-9]*(?:-[a-z0-9]+)*\z").expect("graph_id regex"))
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

fn parse_node_ids(
    args: &Map<String, Value>,
    limits: &CoachLimits,
) -> Result<Vec<String>, BadArguments> {
    let Some(val) = args.get("node_ids") else {
        return Err(BadArguments(
            "lesson_propose: node_ids is required".to_owned(),
        ));
    };
    let Some(arr) = val.as_array() else {
        return Err(BadArguments(
            "lesson_propose: node_ids must be a list".to_owned(),
        ));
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
        return Err(BadArguments(
            "lesson_propose: evidence is required".to_owned(),
        ));
    };
    let Some(arr) = val.as_array() else {
        return Err(BadArguments(
            "lesson_propose: evidence must be a list".to_owned(),
        ));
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
                BadArguments(
                    "lesson_propose: evidence kind must be collab, pr_sha, or receipt".to_owned(),
                )
            })?;
        let raw_ref = obj
            .get("ref")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| {
                BadArguments("lesson_propose: evidence ref must be a string".to_owned())
            })?;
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
    let target_hash = simhash64(&target.claim);
    let mut scored: Vec<(f64, &Lesson)> = Vec::new();
    for (lid, lesson) in lessons {
        if lid == target_id
            || lesson.state == "rejected"
            || KEY_FREE_STATES.contains(&lesson.state.as_str())
        {
            continue;
        }
        let other_set: HashSet<String> = lesson_keyword_counts(lesson).into_keys().collect();
        let inter = target_set.intersection(&other_set).count();
        let union = target_set.union(&other_set).count();
        let hash = simhash64(&lesson.claim);
        let near = is_near_duplicate(target_hash, hash, SIMHASH_NEAR_DUP_MAX_BITS);
        let sim = if near {
            1.0 - f64::from(hamming_distance(target_hash, hash)) / 64.0
        } else if union != 0 {
            (inter as f64) / (union as f64)
        } else {
            continue;
        };
        if near || sim >= cfg.lesson_match.near_duplicate_similarity {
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

pub(super) fn handle_propose(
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
        return Err(BadArguments(
            "lesson_propose: claim must not be blank".to_owned(),
        ));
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
                    BadArguments(
                        "lesson_propose: wake_token must be 64 lowercase hex characters".to_owned(),
                    )
                })?;
            Some(s)
        }
    };
    let check_only = match args.get("check_only") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            BadArguments("lesson_propose: check_only must be a boolean".to_owned())
        })?,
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

    let key = dedup_key(claim);
    let duplicate = |lessons: &BTreeMap<String, Lesson>, ignore: &HashSet<String>| {
        let hash = simhash64(claim);
        let scoped = lessons.values().filter_map(|l| {
            let same = l.category == category;
            if ignore.contains(&l.id)
                || !DUPLICATE_TARGETS.contains(&l.state.as_str())
                || !(same || shares_node(&node_ids, &l.node_ids))
            {
                return None;
            }
            // Preserve MCP's Unicode case-folded exact key as well.
            let other = if same && l.key == key {
                hash
            } else {
                simhash64(&l.claim)
            };
            Some((l.id.as_str(), l.claim.as_str(), other, same))
        });
        find_duplicate(claim, hash, scoped).map(str::to_owned)
    };
    if check_only {
        let clauses = claim_clauses(claim);
        let ambiguous = ambiguous_clause_indices(&clauses);
        let mut issues = Map::new();
        let store = match load_store(cfg) {
            Ok(store) => store,
            Err(e) => return Ok(refused_output(e)),
        };
        let ignore = supersedes
            .map(|id| supersede_chain(&store.lessons, id))
            .unwrap_or_default()
            .into_iter()
            .collect();
        if let Some(id) = duplicate(&store.lessons, &ignore) {
            issues.insert("duplicate_lesson".into(), json!(id));
        }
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

    if let Some(existing_id) = duplicate(&store.lessons, &ignore_ids) {
        let mut extra = Map::new();
        extra.insert("existing".into(), json!(existing_id));
        return Ok(refused_with_extra(
            format!("duplicate of {existing_id}"),
            extra,
        ));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn near_duplicate_preview_and_refusal_leave_the_store_unchanged() {
        let root = std::env::temp_dir().join(format!(
            "lesson-preview-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("config.json"),
            json!({"workflow_rules":{"coach":{
                "mode":"on", "mcp_tools_enabled":true
            }}})
            .to_string(),
        )
        .unwrap();
        let cfg = super::super::config::load_coach_config(&root).unwrap();
        let mut args = json!({
            "claim":"Check generated schema changes before publishing release artifacts",
            "category":"engineering","op":"add_check_step","node_ids":["repo"],
            "evidence":[{"kind":"pr_sha","ref":"abcdef1"}],
            "wake_token":"a".repeat(64),"check_only":true
        });
        let run = |v: &Value| {
            handle_propose(&cfg, v.as_object().unwrap(), Some("CI"), 100.0)
                .unwrap()
                .payload
        };
        assert_eq!(run(&args)["ready"], true);
        assert!(!cfg.store_path.parent().unwrap().exists());
        args["check_only"] = json!(false);
        let first = run(&args);
        assert_eq!(first["ok"], true, "{first}");
        let before = fs::read(&cfg.store_path).unwrap();
        args["claim"] = json!(format!("{}.", args["claim"].as_str().unwrap()));
        args["check_only"] = json!(true);
        let preview = run(&args);
        assert_eq!(preview["ready"], false);
        assert_eq!(preview["issues"]["duplicate_lesson"], first["id"]);
        args["check_only"] = json!(false);
        let duplicate = run(&args);
        assert_eq!(duplicate["ok"], false);
        assert_eq!(duplicate["existing"], first["id"]);
        assert_eq!(fs::read(&cfg.store_path).unwrap(), before);
        fs::remove_dir_all(root).unwrap();
    }
}
