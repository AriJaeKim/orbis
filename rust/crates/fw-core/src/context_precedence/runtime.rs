use super::{
    ContextPrecedencePaths, MAX_DELEGATED_CHILD_COMPACTIONS, MIN_CLEAR_COMPACT_HEADROOM_TOKENS,
    PrecedenceFinding, PrecedenceState, SNAPSHOT_AND_RECEIPT_WINDOW_SECS, check_threshold_pair,
    providers::{parse_positive_u64, read_json_object},
};
use crate::storage;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MAX_SCAN_FILES: usize = 256;
const DEFAULT_ORBIS_CLEAR_FALLBACK: u64 = 120_000;
const DELEGATE_ROLES: [&str; 5] = ["delegate", "worker", "subagent", "reviewer", "child"];

fn parse_rfc3339(val: Option<&Value>) -> Option<DateTime<Utc>> {
    val.and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// Validate a single Orbis `ContextPolicy` JSON object against the flipped invariant.
pub(super) fn evaluate_orbis_policy_value(policy: &Value, findings: &mut Vec<PrecedenceFinding>) {
    let Some(obj) = policy.as_object() else {
        findings.push(PrecedenceFinding::new(
            "orbis",
            PrecedenceState::Blocked,
            "orbis_policy_invalid",
        ));
        return;
    };
    let window = obj
        .get("context_window_k_tokens")
        .and_then(parse_positive_u64)
        .map(|k| k.saturating_mul(1_000));
    let global_clear = obj
        .get("auto_clear_threshold_tokens")
        .and_then(parse_positive_u64);
    let global_compact = obj
        .get("auto_compact_threshold_tokens")
        .and_then(parse_positive_u64);
    if let Some(finding) = check_threshold_pair("orbis", global_clear, global_compact, window) {
        findings.push(finding);
    }

    let compact_pct = obj
        .get("auto_compact_threshold_pct")
        .and_then(Value::as_u64);
    let clear_pct = obj.get("auto_clear_threshold_pct").and_then(Value::as_u64);
    if let (Some(cl_pct), Some(co_pct)) = (clear_pct, compact_pct)
        && cl_pct >= co_pct
    {
        findings.push(
            PrecedenceFinding::new(
                "orbis",
                PrecedenceState::Blocked,
                "clear_compact_pct_inverted",
            )
            .with_detail(format!(
                "auto_clear_threshold_pct ({cl_pct}%) must be less than auto_compact_threshold_pct ({co_pct}%)"
            )),
        );
    }

    let auto_clear_enabled = obj
        .get("auto_clear_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let trigger_is_manual = obj
        .get("auto_clear_trigger")
        .and_then(Value::as_str)
        .is_some_and(|t| t == "manual_only");
    if auto_clear_enabled
        && trigger_is_manual
        && global_clear.is_none()
        && clear_pct.is_none()
    {
        findings.push(
            PrecedenceFinding::new("orbis", PrecedenceState::Blocked, "clear_cannot_fire")
                .with_detail(
                    "auto_clear_enabled is true with manual_only trigger and no clear threshold",
                ),
        );
    }

    if let Some(overrides) = obj.get("threshold_overrides").and_then(Value::as_array) {
        for ov in overrides {
            let Some(ov_obj) = ov.as_object() else {
                continue;
            };
            let eff_clear = ov_obj
                .get("auto_clear_threshold_tokens")
                .and_then(parse_positive_u64)
                .or(global_clear);
            let eff_compact = ov_obj
                .get("auto_compact_threshold_tokens")
                .and_then(parse_positive_u64)
                .or(global_compact);
            if let Some(finding) = check_threshold_pair("orbis", eff_clear, eff_compact, window) {
                findings.push(finding);
            }
        }
    }
}

fn read_verified_json_files(dir: &Path) -> Result<Option<Vec<PathBuf>>, &'static str> {
    match storage::open_verified_dir(dir) {
        Ok(_verified) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("dir_unreadable"),
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("dir_unreadable"),
    };
    let mut files = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return Err("dir_unreadable");
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            files.push(path);
        }
    }
    files.sort();
    files.truncate(MAX_SCAN_FILES);
    Ok(Some(files))
}

fn collect_delegated_child_ids(
    sessions_dir: &Path,
    findings: &mut Vec<PrecedenceFinding>,
) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let delegates_dir = sessions_dir.join("delegates");
    let files = match read_verified_json_files(&delegates_dir) {
        Ok(Some(files)) => files,
        Ok(None) => return ids,
        Err(_) => {
            findings.push(
                PrecedenceFinding::new("orbis", PrecedenceState::Unknown, "delegates_dir_unreadable")
                    .with_detail("sessions/delegates directory is unreadable or redirected"),
            );
            return ids;
        }
    };
    for path in files {
        let Ok(Some(doc)) = read_json_object(&path) else {
            continue;
        };
        let has_parent = doc
            .get("parent_thread_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !has_parent {
            continue;
        }
        for key in ["child_thread_id", "thread_id", "id"] {
            if let Some(id) = doc.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                ids.insert(id.to_owned());
                ids.insert(format!("orbis:{id}"));
                ids.insert(format!("t3:{id}"));
            }
        }
    }
    ids
}

fn is_delegated_child(profile: &Map<String, Value>, delegate_ids: &BTreeSet<String>) -> bool {
    if let Some(role) = profile
        .get("bindings")
        .and_then(Value::as_object)
        .and_then(|b| b.get("role"))
        .and_then(Value::as_str)
        && DELEGATE_ROLES
            .iter()
            .any(|candidate| role.eq_ignore_ascii_case(candidate))
    {
        return true;
    }
    profile
        .get("thread_key")
        .and_then(Value::as_str)
        .is_some_and(|key| {
            delegate_ids.contains(key)
                || key
                    .strip_prefix("orbis:")
                    .or_else(|| key.strip_prefix("t3:"))
                    .is_some_and(|bare| delegate_ids.contains(bare))
        })
}

fn check_profile(
    profile: &Map<String, Value>,
    default_clear: u64,
    delegate_ids: &BTreeSet<String>,
    now: DateTime<Utc>,
    findings: &mut Vec<PrecedenceFinding>,
) {
    let overrides = profile.get("overrides").and_then(Value::as_object);
    let ov_clear = overrides
        .and_then(|o| o.get("auto_clear_threshold_tokens"))
        .and_then(parse_positive_u64);
    let ov_compact = overrides
        .and_then(|o| o.get("auto_compact_threshold_tokens"))
        .and_then(parse_positive_u64);
    if let (Some(cl), Some(co)) = (ov_clear, ov_compact)
        && cl.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) > co
    {
        findings.push(
            PrecedenceFinding::new(
                "orbis",
                PrecedenceState::Blocked,
                "clear_compact_headroom_violated",
            )
            .with_thresholds(Some(cl), Some(co), None)
            .with_detail("thread profile override violates clear + 40000 <= compact"),
        );
    }

    let Some(rt) = profile.get("runtime").and_then(Value::as_object) else {
        return;
    };

    let last_compact = parse_rfc3339(rt.get("last_compact"));
    let last_compact_snapshot = parse_rfc3339(rt.get("last_compact_snapshot"));
    let has_compact_snapshot_sha = rt
        .get("last_compact_snapshot_sha")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let last_bookmark = parse_rfc3339(rt.get("last_bookmark"));
    let has_bookmark_sha = rt
        .get("last_bookmark_sha")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let backstop_alert = rt
        .get("last_bookmark_warning")
        .and_then(Value::as_str)
        .is_some_and(|w| w == "snapshot_failed_backstop_alert");

    if backstop_alert {
        findings.push(
            PrecedenceFinding::new(
                "orbis",
                PrecedenceState::Blocked,
                "compaction_without_verified_snapshot",
            )
            .with_detail("backstop compaction ran after snapshot failure"),
        );
    } else if let Some(compact_at) = last_compact {
        let within_window = |ts: DateTime<Utc>| {
            ts <= compact_at
                && compact_at.signed_duration_since(ts).num_seconds()
                    <= SNAPSHOT_AND_RECEIPT_WINDOW_SECS
        };
        let verified_prior = (has_compact_snapshot_sha
            && last_compact_snapshot.is_some_and(within_window))
            || (has_bookmark_sha && last_bookmark.is_some_and(within_window));
        if !verified_prior {
            findings.push(
                PrecedenceFinding::new(
                    "orbis",
                    PrecedenceState::Blocked,
                    "compaction_without_verified_snapshot",
                )
                .with_detail("compaction occurred with no verified snapshot in the prior 10 min"),
            );
        }
    }

    let effective_clear = ov_clear.unwrap_or(default_clear);
    let observed_tokens = rt.get("observed_tokens").and_then(Value::as_u64);
    let updated_at = parse_rfc3339(profile.get("updated_at"));
    let last_clear = parse_rfc3339(rt.get("last_clear"));

    if let (Some(tokens), Some(obs_at)) = (observed_tokens, updated_at)
        && tokens >= effective_clear
        && now.signed_duration_since(obs_at).num_seconds() >= SNAPSHOT_AND_RECEIPT_WINDOW_SECS
        && last_clear.is_none_or(|c| c < obs_at)
    {
        findings.push(
            PrecedenceFinding::new(
                "orbis",
                PrecedenceState::Warn,
                "thread_over_clear_limit_no_receipt",
            )
            .with_thresholds(Some(effective_clear), None, None)
            .with_detail(format!(
                "thread observed at {tokens} tokens (>= {effective_clear}) for 10+ min with no clear receipt"
            )),
        );
    }

    let prior_compactions = rt
        .get("prior_compactions")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    if prior_compactions >= MAX_DELEGATED_CHILD_COMPACTIONS
        && is_delegated_child(profile, delegate_ids)
    {
        findings.push(
            PrecedenceFinding::new(
                "orbis",
                PrecedenceState::Warn,
                "delegated_child_compacted_repeatedly",
            )
            .with_detail(format!(
                "delegated child compacted {prior_compactions} times (threshold: {MAX_DELEGATED_CHILD_COMPACTIONS})"
            )),
        );
    }

    let revision = profile
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let token_source_unknown = rt
        .get("token_source")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "unknown");
    let has_lifecycle_activity = last_compact.is_some()
        || last_clear.is_some()
        || rt.get("observed_context_pct").is_some_and(|v| !v.is_null());
    if revision > 0
        && token_source_unknown
        && observed_tokens.is_none()
        && has_lifecycle_activity
    {
        findings.push(
            PrecedenceFinding::new("orbis", PrecedenceState::Unknown, "token_count_unreadable")
                .with_detail("active thread profile has unknown/unreadable token count"),
        );
    }
}

pub(super) fn check_orbis(
    paths: &ContextPrecedencePaths,
    now: DateTime<Utc>,
    override_policy: Option<&Value>,
    findings: &mut Vec<PrecedenceFinding>,
    checked: &mut Vec<String>,
) {
    let mut default_clear = DEFAULT_ORBIS_CLEAR_FALLBACK;

    if let Some(policy_val) = override_policy {
        checked.push("orbis".to_owned());
        evaluate_orbis_policy_value(policy_val, findings);
        return;
    }

    let Some(state_dir) = paths.state_dir.as_deref() else {
        return;
    };
    let sessions_dir = state_dir.join("sessions");
    let policy_path = sessions_dir.join("context-policy.json");

    match read_json_object(&policy_path) {
        Ok(Some(doc)) => {
            checked.push("orbis".to_owned());
            let policy_val = doc
                .get("context_policy")
                .cloned()
                .unwrap_or(Value::Object(doc));
            evaluate_orbis_policy_value(&policy_val, findings);
            if let Some(cl) = policy_val
                .get("auto_clear_threshold_tokens")
                .and_then(parse_positive_u64)
            {
                default_clear = cl;
            }
        }
        Ok(None) => {}
        Err(_) => {
            checked.push("orbis".to_owned());
            findings.push(PrecedenceFinding::new(
                "orbis",
                PrecedenceState::Blocked,
                "orbis_policy_unreadable",
            ));
        }
    }

    let delegate_ids = collect_delegated_child_ids(&sessions_dir, findings);
    let profiles_dir = sessions_dir.join("profiles");
    let profile_files = match read_verified_json_files(&profiles_dir) {
        Ok(Some(files)) => files,
        Ok(None) => return,
        Err(_) => {
            if !checked.iter().any(|p| p == "orbis") {
                checked.push("orbis".to_owned());
            }
            findings.push(
                PrecedenceFinding::new("orbis", PrecedenceState::Unknown, "profiles_dir_unreadable")
                    .with_detail("sessions/profiles directory is unreadable or redirected"),
            );
            return;
        }
    };
    let mut scanned = false;
    for path in profile_files {
        scanned = true;
        match read_json_object(&path) {
            Ok(Some(profile)) => {
                check_profile(&profile, default_clear, &delegate_ids, now, findings);
            }
            Ok(None) => {}
            Err(_) => {
                findings.push(PrecedenceFinding::new(
                    "orbis",
                    PrecedenceState::Unknown,
                    "thread_profile_unreadable",
                ));
            }
        }
    }
    if scanned && !checked.iter().any(|p| p == "orbis") {
        checked.push("orbis".to_owned());
    }
}
