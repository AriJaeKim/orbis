//! Rubric reasons, evidence validation, and evaluation.

use super::config::RubricLimits;
use super::policy::check_no_secrets;
use super::store::{proposal_origin_sha256, Lesson};
use super::text::claim_clauses;
use super::RUBRIC_VERSION;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

pub(super) const RUBRIC_ORIGIN_ID: &str = "srv:origin";
pub(super) const RUBRIC_POLICY_ID: &str = "srv:policy";

pub(super) const RUBRIC_CHECKS: [&str; 5] = [
    "origin_identity",
    "claim_support",
    "policy_scope",
    "generalizability",
    "counterexamples",
];
pub(super) const RUBRIC_RESULTS: [&str; 3] = ["fail", "unknown", "pass"];
const RUBRIC_UNKNOWN_REASONS: [&str; 5] = [
    "missing",
    "stale",
    "unreadable",
    "ambiguous",
    "not_evaluated",
];
const RUBRIC_KEYS: [&str; 5] = [
    "schema_version",
    "proposal_id",
    "proposal_origin_sha256",
    "expected_proposal_seq",
    "checks",
];
const RUBRIC_CLAIM_KEYS: [&str; 2] = ["index", "evidence_ids"];

fn rubric_evidence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\Aev:([1-9][0-9]{0,8})\z").expect("rubric evidence regex"))
}

fn rubric_scenario_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\A[A-Za-z0-9_][A-Za-z0-9_ ./-]*\z").expect("rubric scenario regex")
    })
}

fn rubric_reason_codes_for(check_name: &str, result: &str) -> &'static [&'static str] {
    if result == "unknown" {
        return &RUBRIC_UNKNOWN_REASONS;
    }
    match (check_name, result) {
        ("origin_identity", "pass") => &["origin_matches"],
        ("origin_identity", "fail") => &["origin_mismatch", "author_contradiction"],
        ("claim_support", "pass") => &["claims_supported"],
        ("claim_support", "fail") => &["claim_contradicted"],
        ("policy_scope", "pass") => &["within_scope"],
        ("policy_scope", "fail") => &["scope_exceeds_evidence", "authority_expansion"],
        ("generalizability", "pass") => &["boundary_supported"],
        ("generalizability", "fail") => &["fails_within_boundary"],
        ("counterexamples", "pass") => &["none_found"],
        ("counterexamples", "fail") => &["counterexample_found"],
        _ => &[],
    }
}

pub(super) fn rubric_reason_codes(check_name: &str) -> Vec<&'static str> {
    let mut codes = Vec::new();
    codes.extend_from_slice(rubric_reason_codes_for(check_name, "pass"));
    codes.extend_from_slice(rubric_reason_codes_for(check_name, "fail"));
    codes.extend_from_slice(&RUBRIC_UNKNOWN_REASONS);
    codes
}

fn validate_rubric_evidence_ids(
    ev_ids: &[Value],
    what: &str,
    min_items: usize,
    max_items: usize,
    lesson_evidence_len: usize,
    allowed_server_id: Option<&str>,
) -> Result<(), String> {
    if ev_ids.len() < min_items || ev_ids.len() > max_items {
        return Err(format!(
            "{what} must list {min_items}-{max_items} evidence IDs"
        ));
    }
    let mut seen = HashSet::with_capacity(ev_ids.len());
    for ev in ev_ids {
        let s = ev
            .as_str()
            .ok_or_else(|| format!("{what} must be strings"))?;
        if !seen.insert(s) {
            return Err(format!("{what} repeats an evidence ID"));
        }
        if allowed_server_id == Some(s) {
            continue;
        }
        let Some(caps) = rubric_evidence_re().captures(s) else {
            return Err(format!("{what} has invalid citation"));
        };
        let idx = caps[1]
            .parse::<usize>()
            .map_err(|_| format!("{what} has invalid citation index"))?;
        if idx < 1 || idx > lesson_evidence_len {
            return Err(format!(
                "{what} cites {s} which is out of range (1..={lesson_evidence_len})"
            ));
        }
    }
    Ok(())
}

fn validate_rubric_text(
    val: &Value,
    what: &str,
    max_chars: usize,
    allow_empty: bool,
) -> Result<String, String> {
    let s = val
        .as_str()
        .ok_or_else(|| format!("{what} must be a string"))?;
    if !allow_empty && s.trim().is_empty() {
        return Err(format!("{what} must not be blank"));
    }
    if s.chars().count() > max_chars {
        return Err(format!("{what} exceeds note_chars ({max_chars})"));
    }
    check_no_secrets(s, what)?;
    Ok(s.to_owned())
}

/// Evaluate an optional structured rubric against the lesson revision and rubric_limits.
/// Returns `Ok((all_pass, non_pass))` or `Err(validation_error)`.
pub(super) fn validate_and_eval_rubric(
    rubric: &Value,
    lesson: &Lesson,
    generation: &str,
    limits: &RubricLimits,
) -> Result<(bool, Vec<String>), String> {
    let encoded =
        serde_json::to_vec(rubric).map_err(|_| "rubric serialization failed".to_owned())?;
    if encoded.len() > limits.max_bytes {
        return Err(format!("rubric exceeds max_bytes ({})", limits.max_bytes));
    }
    let obj = rubric
        .as_object()
        .ok_or_else(|| "rubric must be a JSON object".to_owned())?;
    for k in obj.keys() {
        if !RUBRIC_KEYS.contains(&k.as_str()) {
            return Err(format!("rubric has unknown key '{k}'"));
        }
    }
    if obj.get("schema_version").and_then(Value::as_u64) != Some(RUBRIC_VERSION) {
        return Err("rubric.schema_version must be 1".to_owned());
    }
    if obj.get("proposal_id").and_then(Value::as_str) != Some(lesson.id.as_str()) {
        return Err("rubric.proposal_id does not match lesson_id".to_owned());
    }
    let expected_origin = proposal_origin_sha256(lesson, generation, lesson.events);
    if obj.get("proposal_origin_sha256").and_then(Value::as_str) != Some(expected_origin.as_str()) {
        return Err("rubric.proposal_origin_sha256 does not match lesson revision".to_owned());
    }
    if obj.get("expected_proposal_seq").and_then(Value::as_u64) != Some(lesson.events) {
        return Err("rubric.expected_proposal_seq does not match lesson revision".to_owned());
    }
    let checks = obj
        .get("checks")
        .and_then(Value::as_object)
        .ok_or_else(|| "rubric.checks must be an object".to_owned())?;
    for k in checks.keys() {
        if !RUBRIC_CHECKS.contains(&k.as_str()) {
            return Err(format!("rubric.checks has unknown check '{k}'"));
        }
    }

    let clauses = claim_clauses(&lesson.claim);
    let mut non_pass = Vec::new();
    for check_name in RUBRIC_CHECKS {
        let what = format!("rubric.checks.{check_name}");
        let check = checks
            .get(check_name)
            .and_then(Value::as_object)
            .ok_or_else(|| format!("rubric.checks missing {check_name}"))?;
        for k in check.keys() {
            let allowed = matches!(
                k.as_str(),
                "result" | "evidence_ids" | "reason_code" | "note"
            ) || (check_name == "claim_support" && k == "claims")
                || (check_name == "generalizability" && k == "boundary")
                || (check_name == "counterexamples" && k == "scenario");
            if !allowed {
                return Err(format!("{what} has unknown key '{k}'"));
            }
        }
        let result = check
            .get("result")
            .and_then(Value::as_str)
            .filter(|r| RUBRIC_RESULTS.contains(r))
            .ok_or_else(|| format!("{what}.result invalid"))?;
        let reason_code = check
            .get("reason_code")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{what}.reason_code missing"))?;
        if !rubric_reason_codes_for(check_name, result).contains(&reason_code) {
            return Err(format!(
                "{what}.reason_code '{reason_code}' is not valid for result '{result}'"
            ));
        }
        let ev_ids = check
            .get("evidence_ids")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{what}.evidence_ids missing"))?;
        let min_ev = if result == "unknown" { 0 } else { 1 };
        let allowed_srv = match check_name {
            "origin_identity" => Some(RUBRIC_ORIGIN_ID),
            "policy_scope" => Some(RUBRIC_POLICY_ID),
            _ => None,
        };
        validate_rubric_evidence_ids(
            ev_ids,
            &format!("{what}.evidence_ids"),
            min_ev,
            limits.evidence_ids,
            lesson.evidence.len(),
            allowed_srv,
        )?;

        if let Some(note_val) = check.get("note") {
            let allow_empty = check_name == "counterexamples" && result == "pass";
            validate_rubric_text(
                note_val,
                &format!("{what}.note"),
                limits.note_chars,
                allow_empty,
            )?;
        } else if check_name == "counterexamples" && result == "fail" {
            return Err(format!("{what}.note is required when result is fail"));
        }

        if check_name == "claim_support" && (result == "pass" || check.contains_key("claims")) {
            let claims_arr = check
                .get("claims")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("{what}.claims must be a list"))?;
            if claims_arr.is_empty() || claims_arr.len() > limits.claims {
                return Err(format!(
                    "{what}.claims must list 1-{} claims",
                    limits.claims
                ));
            }
            let mut seen_indices = HashSet::with_capacity(claims_arr.len());
            for item in claims_arr {
                let item_obj = item
                    .as_object()
                    .ok_or_else(|| format!("{what}.claims items must be objects"))?;
                if item_obj.len() != RUBRIC_CLAIM_KEYS.len()
                    || item_obj
                        .keys()
                        .any(|k| !RUBRIC_CLAIM_KEYS.contains(&k.as_str()))
                {
                    return Err(format!(
                        "{what}.claims items must have exact keys index and evidence_ids"
                    ));
                }
                let idx_u64 = item_obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| format!("{what}.claims index must be a positive integer"))?;
                let idx = usize::try_from(idx_u64)
                    .map_err(|_| format!("{what}.claims index out of range"))?;
                if idx < 1 || idx > limits.claims || (!clauses.is_empty() && idx > clauses.len()) {
                    return Err(format!("{what}.claims index {idx} out of range"));
                }
                if !seen_indices.insert(idx) {
                    return Err(format!("{what}.claims repeats index {idx}"));
                }
                let c_ev = item_obj
                    .get("evidence_ids")
                    .and_then(Value::as_array)
                    .ok_or_else(|| format!("{what}.claims.evidence_ids must be a list"))?;
                validate_rubric_evidence_ids(
                    c_ev,
                    &format!("{what}.claims.evidence_ids"),
                    1,
                    limits.claim_evidence_ids,
                    lesson.evidence.len(),
                    None,
                )?;
            }
            if result == "pass" && !clauses.is_empty() {
                for expected_idx in 1..=clauses.len() {
                    if !seen_indices.contains(&expected_idx) {
                        return Err(format!(
                            "{what}.claims pass must map every claim clause 1-{}",
                            clauses.len()
                        ));
                    }
                }
            }
        }

        if check_name == "generalizability" && (result == "pass" || check.contains_key("boundary"))
        {
            let boundary_val = check
                .get("boundary")
                .ok_or_else(|| format!("{what}.boundary is required when result is pass"))?;
            validate_rubric_text(
                boundary_val,
                &format!("{what}.boundary"),
                limits.note_chars,
                false,
            )?;
        }

        if check_name == "counterexamples" {
            if let Some(scen_val) = check.get("scenario") {
                let s = validate_rubric_text(
                    scen_val,
                    &format!("{what}.scenario"),
                    limits.note_chars,
                    false,
                )?;
                if !rubric_scenario_re().is_match(&s) {
                    return Err(format!(
                        "{what}.scenario must name a suite or module (letters, digits, _, space, ., / or -)"
                    ));
                }
            }
        }

        if result != "pass" {
            non_pass.push(format!("{check_name}:{result}:{reason_code}"));
        }
    }
    Ok((non_pass.is_empty(), non_pass))
}
