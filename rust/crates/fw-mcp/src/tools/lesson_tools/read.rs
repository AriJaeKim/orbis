//! Status, list, get, search, and match handlers.

use super::arguments::{
    lesson_id_re, name_re, optional_bounded_str, optional_bounded_usize, refused_output,
    reject_unknown_args, require_bounded_str,
};
use super::config::{CoachConfig, RubricMode};
use super::rubric::{RUBRIC_ORIGIN_ID, RUBRIC_POLICY_ID};
use super::store::{load_store, proposal_origin_sha256, Lesson};
use super::text::{claim_clauses, extract_keywords, lesson_keyword_counts, one_line};
use super::{
    DEFAULT_STORE_FILE, FILTER_MAX, GET_TOOL, LESSON_ID_MAX, LESSON_MATCH_LIMIT_CEILING,
    LESSON_MATCH_MAX_CHARS_CEILING, LESSON_STATE_MAX, LIST_TOOL, LIVE_STATES, MATCH_INPUT_CHARS,
    MATCH_TOOL, SCORE_ROUND_FACTOR, SEARCH_LIMIT_CEILING, SEARCH_TOOL, STATES, STATUS_TOOL,
};
use crate::strict_json::redact_secrets;
use crate::tools::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const RUBRIC_DELTA_GUIDANCE: &str = "For a counterexamples pass, put two lines in its note: \
    'Before: <concrete failure>' and 'After: <passing result of the same check>'. \
    A mutation causing the failure also counts. Tie both results to the claim and cited scenario.";

const INJECTION_TITLE: &str = "## Coach lessons";
const INJECTION_INTRO: &str =
    "Confirmed workflow lessons that match this task; follow them where they apply.";
const SUMMARY_CUT: &str = "...";

const TERMINAL_STATES: &[&str] = &["rejected", "retired", "rolled_back"];
const ENGINE_LEXICAL: &str = "lexical";

fn lesson_edges(lessons: &BTreeMap<String, Lesson>) -> Vec<Value> {
    let mut edges: BTreeSet<(String, String, String, String)> = BTreeSet::new();
    for (lid, lesson) in lessons {
        if let Some(sup) = &lesson.supersedes {
            edges.insert((
                lid.clone(),
                "supersedes".to_owned(),
                sup.clone(),
                "supersede".to_owned(),
            ));
        }
        for target in &lesson.contradicts {
            edges.insert((
                lid.clone(),
                "contradicts".to_owned(),
                target.clone(),
                "link".to_owned(),
            ));
        }
        for target in &lesson.relates_to {
            edges.insert((
                lid.clone(),
                "relates_to".to_owned(),
                target.clone(),
                "link".to_owned(),
            ));
        }
        if let Some(conflicts) = lesson
            .verdict
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|v| v.get("conflicts"))
            .and_then(Value::as_array)
        {
            for item in conflicts {
                if let Some(dst) = item.as_str().filter(|id| lesson_id_re().is_match(id)) {
                    edges.insert((
                        lid.clone(),
                        "contradicts".to_owned(),
                        dst.to_owned(),
                        "verdict".to_owned(),
                    ));
                }
            }
        }
    }
    edges
        .into_iter()
        .map(|(src, kind, dst, via)| json!({ "src": src, "kind": kind, "dst": dst, "via": via }))
        .collect()
}

fn edges_for_lesson(all_edges: &[Value], lid: &str) -> Vec<Value> {
    all_edges
        .iter()
        .filter(|e| {
            e.get("src").and_then(Value::as_str) == Some(lid)
                || e.get("dst").and_then(Value::as_str) == Some(lid)
        })
        .cloned()
        .collect()
}

fn injection_block(rows: &[Value], max_chars: usize) -> (String, Vec<Value>, bool) {
    let head = format!("{INJECTION_TITLE}\n{INJECTION_INTRO}");
    let head_len = head.chars().count();
    if head_len > max_chars {
        return (String::new(), Vec::new(), !rows.is_empty());
    }
    let mut lines = vec![head];
    let mut kept = Vec::new();
    let mut used = head_len;
    let mut cut = false;

    for row in rows {
        let id = row.get("id").and_then(Value::as_str).unwrap_or("");
        let cat = row.get("category").and_then(Value::as_str).unwrap_or("");
        let op = row.get("op").and_then(Value::as_str).unwrap_or("");
        let raw_claim = row.get("claim").and_then(Value::as_str).unwrap_or("");
        let mut claim = one_line(&redact_secrets(raw_claim));
        let prefix = format!("- {id} ({cat}/{op}): ");
        let prefix_len = prefix.chars().count();
        let needed_base = used + 1 + prefix_len;
        if needed_base >= max_chars {
            break;
        }
        let room = max_chars - needed_base;
        let claim_len = claim.chars().count();
        if claim_len > room {
            if !kept.is_empty() || room <= SUMMARY_CUT.len() {
                break;
            }
            let take = room - SUMMARY_CUT.len();
            let truncated: String = claim.chars().take(take).collect();
            claim = format!("{}{SUMMARY_CUT}", truncated.trim_end());
            cut = true;
        }
        let line = format!("{prefix}{claim}");
        used += 1 + line.chars().count();
        lines.push(line);
        kept.push(row.clone());
    }
    let truncated = cut || kept.len() < rows.len();
    let text = if kept.is_empty() {
        String::new()
    } else {
        lines.join("\n")
    };
    (text, kept, truncated)
}

pub(super) fn handle_status(
    cfg: &CoachConfig,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(STATUS_TOOL, args, &[])?;
    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let mut counts = Map::new();
    for state in STATES {
        counts.insert(state.to_owned(), json!(0));
    }
    for lesson in store.lessons.values() {
        if let Some(slot) = counts.get_mut(&lesson.state) {
            if let Some(n) = slot.as_u64() {
                *slot = json!(n + 1);
            }
        }
    }
    let store_label = cfg
        .store_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(DEFAULT_STORE_FILE);
    let last_id = store
        .events
        .last()
        .map(|e| json!(e.id))
        .unwrap_or(Value::Null);
    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "mode": cfg.mode.as_str(),
            "mcp_tools_enabled": cfg.mcp_tools_enabled,
            "store": store_label,
            "lessons": store.lessons.len(),
            "states": Value::Object(counts),
            "log_head": {
                "events": store.events.len(),
                "last_id": last_id,
                "digest": store.head_digest()
            }
        }),
        is_error: false,
    })
}

pub(super) fn handle_list(
    cfg: &CoachConfig,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(LIST_TOOL, args, &["state"])?;
    let state_filter = optional_bounded_str(LIST_TOOL, args, "state", LESSON_STATE_MAX)?;
    if let Some(st) = state_filter {
        if !STATES.contains(&st) {
            return Err(BadArguments(format!(
                "state must be one of {}",
                STATES.join(", ")
            )));
        }
    }
    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let mut rows: Vec<Value> = store
        .lessons
        .values()
        .filter(|l| state_filter.is_none_or(|st| l.state == st))
        .map(|l| Value::Object(l.to_view()))
        .collect();
    if rows.len() > cfg.limits.list_rows {
        let drop_n = rows.len() - cfg.limits.list_rows;
        rows.drain(0..drop_n);
    }
    Ok(ToolOutput {
        payload: json!({ "ok": true, "lessons": rows }),
        is_error: false,
    })
}

pub(super) fn handle_get(
    cfg: &CoachConfig,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(GET_TOOL, args, &["id"])?;
    let lid = require_bounded_str(GET_TOOL, args, "id", LESSON_ID_MAX)?;
    if !lesson_id_re().is_match(lid) {
        return Err(BadArguments("id must match L000001".to_owned()));
    }
    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let Some(lesson) = store.lessons.get(lid) else {
        return Ok(refused_output(format!("no lesson {lid}")));
    };
    let mut view = lesson.to_view();
    if cfg.rubric_mode != RubricMode::Off {
        view.insert(
            "proposal_origin_sha256".into(),
            json!(proposal_origin_sha256(
                lesson,
                &store.generation,
                lesson.events
            )),
        );
        view.insert("claim_clauses".into(), json!(claim_clauses(&lesson.claim)));
        let mut server_ids = Vec::new();
        if lesson.origin.is_some() {
            server_ids.push(RUBRIC_ORIGIN_ID);
        }
        server_ids.push(RUBRIC_POLICY_ID);
        view.insert("rubric_server_ids".into(), json!(server_ids));
        view.insert(
            "rubric_counterexamples".into(),
            json!(RUBRIC_DELTA_GUIDANCE),
        );
    }
    Ok(ToolOutput {
        payload: json!({ "ok": true, "lesson": Value::Object(view) }),
        is_error: false,
    })
}

pub(super) fn handle_search(
    cfg: &CoachConfig,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(SEARCH_TOOL, args, &["query", "limit", "status", "category"])?;
    let query = require_bounded_str(SEARCH_TOOL, args, "query", MATCH_INPUT_CHARS)?;
    let limit = optional_bounded_usize(
        SEARCH_TOOL,
        args,
        "limit",
        cfg.lesson_match.limit,
        SEARCH_LIMIT_CEILING,
    )?;
    let status = optional_bounded_str(SEARCH_TOOL, args, "status", LESSON_STATE_MAX)?;
    if let Some(st) = status {
        if !STATES.contains(&st) {
            return Err(BadArguments(format!(
                "status must be one of {}",
                STATES.join(", ")
            )));
        }
    }
    let category = optional_bounded_str(SEARCH_TOOL, args, "category", FILTER_MAX)?;
    if let Some(cat) = category {
        if !name_re().is_match(cat) {
            return Err(BadArguments(
                "category must be lowercase letters, digits, _ or -".to_owned(),
            ));
        }
    }

    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let words = extract_keywords(query);
    let all_edges = lesson_edges(&store.lessons);

    let mut ranked: Vec<(f64, String, Vec<String>)> = Vec::new();
    if !words.is_empty() {
        for (lid, lesson) in &store.lessons {
            // Terminal lessons remain available for explicit audit queries only.
            if match status {
                Some(st) => lesson.state != st,
                None => TERMINAL_STATES.contains(&lesson.state.as_str()),
            } {
                continue;
            }
            if category.is_some_and(|cat| lesson.category != cat) {
                continue;
            }
            let counts = lesson_keyword_counts(lesson);
            let mut matched = Vec::new();
            let mut score = 0usize;
            for w in &words {
                if let Some(&weight) = counts.get(w) {
                    matched.push(w.clone());
                    score = score.saturating_add(weight);
                }
            }
            if !matched.is_empty() {
                let rounded = ((score as f64) * SCORE_ROUND_FACTOR).round() / SCORE_ROUND_FACTOR;
                ranked.push((rounded, lid.clone(), matched));
            }
        }
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.truncate(limit);

    let results: Vec<Value> = ranked
        .into_iter()
        .map(|(score, lid, matched)| {
            let l = &store.lessons[&lid];
            json!({
                "id": lid,
                "score": score,
                "matched": matched,
                "state": l.state,
                "category": l.category,
                "op": l.op,
                "claim": redact_secrets(&l.claim),
                "edges": edges_for_lesson(&all_edges, &lid)
            })
        })
        .collect();

    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "engine": ENGINE_LEXICAL,
            "keywords": words,
            "results": results
        }),
        is_error: false,
    })
}

pub(super) fn handle_match(
    cfg: &CoachConfig,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    reject_unknown_args(
        MATCH_TOOL,
        args,
        &["text", "limit", "max_chars", "category"],
    )?;
    let text = require_bounded_str(MATCH_TOOL, args, "text", MATCH_INPUT_CHARS)?;
    let limit = optional_bounded_usize(
        MATCH_TOOL,
        args,
        "limit",
        cfg.lesson_match.limit,
        LESSON_MATCH_LIMIT_CEILING,
    )?;
    let max_chars = optional_bounded_usize(
        MATCH_TOOL,
        args,
        "max_chars",
        cfg.lesson_match.max_chars,
        LESSON_MATCH_MAX_CHARS_CEILING,
    )?;
    let category = optional_bounded_str(MATCH_TOOL, args, "category", FILTER_MAX)?;
    if let Some(cat) = category {
        if !name_re().is_match(cat) {
            return Err(BadArguments(
                "category must be lowercase letters, digits, _ or -".to_owned(),
            ));
        }
    }

    if !cfg.lesson_match.enabled {
        return Ok(ToolOutput {
            payload: json!({
                "ok": true,
                "enabled": false,
                "reason": "lesson_match is off (coach_lessons.py --set-lesson-match on)",
                "engine": null,
                "keywords": [],
                "matches": [],
                "injection": "",
                "truncated": false
            }),
            is_error: false,
        });
    }

    let store = match load_store(cfg) {
        Ok(s) => s,
        Err(e) => return Ok(refused_output(e)),
    };
    let words = extract_keywords(text);
    let mut ranked: Vec<(f64, String, Vec<String>)> = Vec::new();
    if !words.is_empty() {
        for (lid, lesson) in &store.lessons {
            if !LIVE_STATES.contains(&lesson.state.as_str()) {
                continue;
            }
            if category.is_some_and(|cat| lesson.category != cat) {
                continue;
            }
            if [&lesson.claim, &lesson.category, &lesson.op]
                .iter()
                .any(|text| !fw_core::coach_sqlite::lesson_text_allowed(text))
            {
                continue;
            }
            let counts = lesson_keyword_counts(lesson);
            let mut matched = Vec::new();
            let mut score = 0usize;
            for w in &words {
                if let Some(&weight) = counts.get(w) {
                    matched.push(w.clone());
                    score = score.saturating_add(weight);
                }
            }
            if !matched.is_empty() {
                let rounded = ((score as f64) * SCORE_ROUND_FACTOR).round() / SCORE_ROUND_FACTOR;
                ranked.push((rounded, lid.clone(), matched));
            }
        }
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.truncate(limit);

    let rows: Vec<Value> = ranked
        .into_iter()
        .map(|(score, lid, matched)| {
            let l = &store.lessons[&lid];
            json!({
                "id": lid,
                "score": score,
                "matched": matched,
                "state": l.state,
                "category": l.category,
                "op": l.op,
                "claim": redact_secrets(&l.claim),
                "node_ids": l.node_ids
            })
        })
        .collect();

    let (block, kept, truncated) = injection_block(&rows, max_chars);
    Ok(ToolOutput {
        payload: json!({
            "ok": true,
            "enabled": true,
            "reason": null,
            "engine": ENGINE_LEXICAL,
            "keywords": words,
            "matches": kept,
            "injection": block,
            "truncated": truncated
        }),
        is_error: false,
    })
}
