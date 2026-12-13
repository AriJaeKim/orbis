//! Tool schemas and visibility for the current Coach configuration and pinned agent.

use super::arguments::validate_agent_prefix;
use super::config::load_coach_config;
use super::rubric::{rubric_reason_codes, RUBRIC_CHECKS, RUBRIC_RESULTS};
use super::{
    EVIDENCE_KINDS, FILTER_MAX, GET_TOOL, LESSON_ID_MAX, LESSON_MATCH_LIMIT_CEILING,
    LESSON_MATCH_MAX_CHARS_CEILING, LEVELS, LIST_TOOL, MATCH_INPUT_CHARS, MATCH_TOOL, PROPOSE_TOOL,
    RUBRIC_VERSION, SEARCH_LIMIT_CEILING, SEARCH_TOOL, STATES, STATUS_TOOL, VERIFY_TOOL,
};
use crate::tools::{append_only_annotations, read_only_annotations};
use serde_json::{json, Map, Value};
use std::path::Path;

/// Build `tools/list` descriptors for the enabled Coach Lesson tools.
///
/// Mirrors `collab_mcp.lesson_tool_specs`:
/// - Returns empty when Coach MCP tools are off or misconfigured.
/// - Always lists the 5 read-only tools when enabled.
/// - Lists `lesson_propose` only when `pinned_agent` is set.
/// - Lists `lesson_verify` only when `pinned_agent` is set and in `coach.verifiers`.
pub fn descriptors(skill_dir: &Path, pinned_agent: Option<&str>) -> Vec<Value> {
    let Some(cfg) = load_coach_config(skill_dir) else {
        return Vec::new();
    };
    let lim = &cfg.limits;
    let states_json: Vec<Value> = STATES.iter().map(|s| json!(s)).collect();
    let lid_schema = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": LESSON_ID_MAX,
        "description": "a lesson id, e.g. L000001"
    });
    let ids_schema = json!({
        "type": "array",
        "maxItems": lim.lesson_ids,
        "items": lid_schema
    });
    let agent_schema = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": FILTER_MAX,
        "description": "Pinned Roster prefix."
    });
    let wake_token_schema = json!({
        "type": "string",
        "pattern": "^[0-9a-f]{64}$",
        "description": "Use the task token when acting on an autonomous Coach wake."
    });
    let evidence_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "ref"],
        "properties": {
            "kind": { "type": "string", "enum": EVIDENCE_KINDS },
            "ref": {
                "type": "string",
                "minLength": 1,
                "maxLength": lim.evidence_ref_chars,
                "description": "collab: an entry index; receipt: a gate receipt .json path; pr_sha: [PR@]SHA"
            }
        }
    });

    let mut specs = vec![
        json!({
            "name": STATUS_TOOL,
            "annotations": read_only_annotations(),
            "description": "Coach lessons: mode, switches, lesson counts per state and the event log head.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }
        }),
        json!({
            "name": LIST_TOOL,
            "annotations": read_only_annotations(),
            "description": format!("Coach lessons, oldest first (at most {}), optionally only one state.", lim.list_rows),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "state": { "type": "string", "enum": states_json }
                }
            }
        }),
        json!({
            "name": GET_TOOL,
            "annotations": read_only_annotations(),
            "description": "One coach lesson with its replayed state.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {
                    "id": lid_schema
                }
            }
        }),
        json!({
            "name": SEARCH_TOOL,
            "annotations": read_only_annotations(),
            "description": "Search coach lessons by keywords: ranked results with matched keywords and typed edges (supersedes, contradicts, relates_to). Read-only; records nothing.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": MATCH_INPUT_CHARS },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": SEARCH_LIMIT_CEILING,
                        "description": "default coach.lesson_match.limit"
                    },
                    "status": { "type": "string", "enum": states_json },
                    "category": { "type": "string", "minLength": 1, "maxLength": FILTER_MAX }
                }
            }
        }),
        json!({
            "name": MATCH_TOOL,
            "annotations": read_only_annotations(),
            "description": "Match a prompt or task text against live coach lessons (active L3 and legacy approved L2). \
                Returns ranked matches, matched keywords, and a bounded injection block. Read-only; records no hit.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": { "type": "string", "minLength": 1, "maxLength": MATCH_INPUT_CHARS },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": LESSON_MATCH_LIMIT_CEILING,
                        "description": "default coach.lesson_match.limit"
                    },
                    "max_chars": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": LESSON_MATCH_MAX_CHARS_CEILING,
                        "description": "default coach.lesson_match.max_chars"
                    },
                    "category": { "type": "string", "minLength": 1, "maxLength": FILTER_MAX }
                }
            }
        }),
    ];

    if let Some(pinned) = pinned_agent.and_then(|p| validate_agent_prefix(p).ok()) {
        specs.push(json!({
            "name": PROPOSE_TOOL,
            "annotations": append_only_annotations(),
            "description": "Propose a workflow lesson (append-only; needs a server pinned to your prefix). \
                Stays proposed until a cross-provider verifier checks it; duplicates and secrets are refused.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["claim", "category", "op", "node_ids", "evidence"],
                "properties": {
                    "agent": agent_schema,
                    "wake_token": wake_token_schema,
                    "check_only": {
                        "type": "boolean",
                        "default": false,
                        "description": "Preview claim clauses and evidence readiness without recording a proposal. Requires wake_token."
                    },
                    "supersedes": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": LESSON_ID_MAX,
                        "description": "your own proposed lesson held by the verifier rubric that this draft replaces"
                    },
                    "contradicts": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": lim.lesson_ids,
                        "items": lid_schema,
                        "description": "existing lessons this one contradicts"
                    },
                    "relates_to": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": lim.lesson_ids,
                        "items": lid_schema,
                        "description": "existing lessons this one relates to"
                    },
                    "claim": { "type": "string", "minLength": 1, "maxLength": lim.claim_chars },
                    "category": { "type": "string", "minLength": 1, "maxLength": lim.category_chars },
                    "op": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": lim.op_chars,
                        "description": "annotate or add_check_step can be L3; anything else is ineligible"
                    },
                    "node_ids": {
                        "type": "array",
                        "maxItems": lim.node_ids,
                        "items": { "type": "string", "minLength": 1, "maxLength": lim.node_id_chars }
                    },
                    "evidence": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": lim.evidence_items,
                        "items": evidence_schema
                    }
                }
            }
        }));

        if cfg.verifiers.contains(&pinned) {
            let rubric_chars = cfg.rubric_limits.note_chars;
            let rubric_text = json!({
                "type": "string",
                "minLength": 1,
                "maxLength": rubric_chars
            });
            let mut checks_props = Map::new();
            for check_name in RUBRIC_CHECKS {
                let mut props = Map::new();
                props.insert(
                    "result".into(),
                    json!({ "type": "string", "enum": RUBRIC_RESULTS }),
                );
                props.insert(
                    "evidence_ids".into(),
                    json!({
                        "type": "array",
                        "uniqueItems": true,
                        "maxItems": cfg.rubric_limits.evidence_ids,
                        "items": { "type": "string" }
                    }),
                );
                props.insert(
                    "reason_code".into(),
                    json!({ "type": "string", "enum": rubric_reason_codes(check_name) }),
                );
                if check_name == "counterexamples" {
                    props.insert(
                        "note".into(),
                        json!({ "type": "string", "maxLength": rubric_chars }),
                    );
                    props.insert("scenario".into(), rubric_text.clone());
                } else {
                    props.insert("note".into(), rubric_text.clone());
                }
                if check_name == "claim_support" {
                    props.insert(
                        "claims".into(),
                        json!({
                            "type": "array",
                            "minItems": 1,
                            "maxItems": cfg.rubric_limits.claims,
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["evidence_ids", "index"],
                                "properties": {
                                    "index": { "type": "integer", "minimum": 1, "maximum": cfg.rubric_limits.claims },
                                    "evidence_ids": {
                                        "type": "array",
                                        "minItems": 1,
                                        "uniqueItems": true,
                                        "maxItems": cfg.rubric_limits.claim_evidence_ids,
                                        "items": { "type": "string", "pattern": "^ev:([1-9]\\d{0,8})$" }
                                    }
                                }
                            }
                        }),
                    );
                }
                if check_name == "generalizability" {
                    props.insert("boundary".into(), rubric_text.clone());
                }
                checks_props.insert(
                    check_name.to_owned(),
                    json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["evidence_ids", "reason_code", "result"],
                        "properties": props
                    }),
                );
            }

            specs.push(json!({
                "name": VERIFY_TOOL,
                "annotations": append_only_annotations(),
                "description": "Record a blind verdict on a proposed lesson (append-only). Pinned server; you must be in coach.verifiers, not the proposer, on a different provider.",
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["lesson_id", "verdict"],
                    "properties": {
                        "agent": agent_schema,
                        "lesson_id": lid_schema,
                        "wake_token": wake_token_schema,
                        "verdict": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["supported", "generalizable", "duplicates", "conflicts", "class"],
                            "properties": {
                                "supported": { "type": "boolean" },
                                "generalizable": { "type": "boolean" },
                                "duplicates": ids_schema,
                                "conflicts": ids_schema,
                                "class": { "type": "string", "enum": LEVELS },
                                "note": { "type": "string", "maxLength": lim.note_chars }
                            }
                        },
                        "rubric": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["checks", "expected_proposal_seq", "proposal_id", "proposal_origin_sha256", "schema_version"],
                            "properties": {
                                "schema_version": { "type": "integer", "enum": [RUBRIC_VERSION] },
                                "proposal_id": lid_schema,
                                "proposal_origin_sha256": { "type": "string", "pattern": "^[0-9a-f]{64}$" },
                                "expected_proposal_seq": { "type": "integer", "minimum": 1 },
                                "checks": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": RUBRIC_CHECKS,
                                    "properties": checks_props
                                }
                            }
                        }
                    }
                }
            }));
        }
    }

    specs
}
