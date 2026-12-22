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
const POLICY_SCHEMA_V3: u64 = 3;
const MIN_THRESHOLD_TOKENS: u64 = 4_000;
const MAX_THRESHOLD_TOKENS: u64 = 2_000_000;
const DEFAULT_COMPACT_PCT: u64 = 85;
const DEFAULT_CLEAR_PCT: u64 = 60;
const LEGACY_CLEAR_95_PCT: u64 = 95;
const MIN_COMPACT_PCT: u64 = 50;
const MAX_COMPACT_PCT: u64 = 95;
const MIN_CLEAR_PCT: u64 = 25;
const MAX_CLEAR_PCT: u64 = 94;

fn max_compact_for_window(window_k: Option<u64>) -> u64 {
    window_k.map_or(MAX_THRESHOLD_TOKENS, |k| {
        k.saturating_mul(1_000)
            .saturating_sub(1)
            .min(MAX_THRESHOLD_TOKENS)
    })
}

fn migrate_token_pair(
    compact: Option<u64>,
    clear: Option<u64>,
    max_compact: u64,
    implied_compact: Option<u64>,
) -> (Option<u64>, Option<u64>, bool) {
    match (compact, clear) {
        (Some(c), Some(cl)) => {
            if cl.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) <= c && c <= max_compact {
                return (Some(c), Some(cl), false);
            }
            if max_compact < MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS {
                return (None, None, true);
            }
            let max_clear = max_compact - MIN_CLEAR_COMPACT_HEADROOM_TOKENS;
            let raw_clear = c.min(cl).clamp(MIN_THRESHOLD_TOKENS, max_clear);
            let new_compact = c
                .max(cl)
                .max(raw_clear + MIN_CLEAR_COMPACT_HEADROOM_TOKENS)
                .min(max_compact);
            let new_clear = raw_clear.min(new_compact - MIN_CLEAR_COMPACT_HEADROOM_TOKENS);
            (Some(new_compact), Some(new_clear), true)
        }
        (Some(c), None) if c > max_compact => {
            if max_compact < MIN_THRESHOLD_TOKENS {
                (None, None, true)
            } else {
                (Some(max_compact), None, true)
            }
        }
        (None, Some(cl)) => {
            let cap = implied_compact.map(|ic| ic.min(max_compact));
            if let Some(target_compact) = cap {
                if cl.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) > target_compact {
                    let bounded = if target_compact
                        >= MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS
                    {
                        Some(target_compact - MIN_CLEAR_COMPACT_HEADROOM_TOKENS)
                    } else if max_compact >= MIN_THRESHOLD_TOKENS {
                        Some(cl.min(max_compact))
                    } else {
                        None
                    };
                    return (None, bounded, bounded != Some(cl));
                }
            } else if cl > max_compact {
                let bounded = (max_compact >= MIN_THRESHOLD_TOKENS).then_some(max_compact);
                return (None, bounded, true);
            }
            (None, Some(cl), false)
        }
        _ => (compact, clear, false),
    }
}

fn set_optional_u64(obj: &mut Map<String, Value>, key: &str, value: Option<u64>) {
    match value {
        Some(v) => {
            obj.insert(key.to_owned(), Value::from(v));
        }
        None => {
            obj.remove(key);
        }
    }
}

/// Apply the same deterministic v1/v2 -> v3 migration as `fw-daemon` before checking
/// a persisted `sessions/context-policy.json` in doctor or startup diagnostics.
///
/// Returns whether the file was on a legacy schema.
fn migrate_legacy_orbis_policy_json(policy: &mut Value) -> bool {
    let Some(obj) = policy.as_object_mut() else {
        return false;
    };
    let schema = obj
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if schema >= POLICY_SCHEMA_V3 {
        return false;
    }

    let compact_pct = obj
        .get("auto_compact_threshold_pct")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_COMPACT_PCT);
    if let Some(clear_pct) = obj.get("auto_clear_threshold_pct").and_then(Value::as_u64)
        && (clear_pct >= compact_pct || clear_pct > MAX_CLEAR_PCT)
    {
        if compact_pct == DEFAULT_COMPACT_PCT && clear_pct == LEGACY_CLEAR_95_PCT {
            obj.insert(
                "auto_clear_threshold_pct".to_owned(),
                Value::from(DEFAULT_CLEAR_PCT),
            );
        } else {
            let new_compact = clear_pct.clamp(MIN_COMPACT_PCT, MAX_COMPACT_PCT);
            let max_clear = new_compact.saturating_sub(1).min(MAX_CLEAR_PCT);
            let new_clear = compact_pct
                .min(new_compact.saturating_sub(25))
                .clamp(MIN_CLEAR_PCT, max_clear);
            obj.insert(
                "auto_compact_threshold_pct".to_owned(),
                Value::from(new_compact),
            );
            obj.insert(
                "auto_clear_threshold_pct".to_owned(),
                Value::from(new_clear),
            );
        }
    }

    let eff_compact_pct = obj
        .get("auto_compact_threshold_pct")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_COMPACT_PCT);
    let window_k = obj.get("context_window_k_tokens").and_then(parse_positive_u64);
    let max_compact = max_compact_for_window(window_k);
    let implied_compact = window_k.map(|k| {
        k.saturating_mul(1_000)
            .saturating_mul(eff_compact_pct)
            .div_ceil(100)
            .min(max_compact)
    });
    let global_compact = obj
        .get("auto_compact_threshold_tokens")
        .and_then(parse_positive_u64);
    let global_clear = obj
        .get("auto_clear_threshold_tokens")
        .and_then(parse_positive_u64);
    let (new_compact, new_clear, pair_changed) =
        migrate_token_pair(global_compact, global_clear, max_compact, implied_compact);
    if pair_changed {
        set_optional_u64(obj, "auto_compact_threshold_tokens", new_compact);
        set_optional_u64(obj, "auto_clear_threshold_tokens", new_clear);
    }

    let post_compact = obj
        .get("auto_compact_threshold_tokens")
        .and_then(parse_positive_u64);
    let post_clear = obj
        .get("auto_clear_threshold_tokens")
        .and_then(parse_positive_u64);
    if let Some(Value::Array(overrides)) = obj.get_mut("threshold_overrides") {
        let mut migrated = Vec::with_capacity(overrides.len());
        for mut ov in std::mem::take(overrides) {
            if let Some(ov_obj) = ov.as_object_mut() {
                let eff_c = ov_obj
                    .get("auto_compact_threshold_tokens")
                    .and_then(parse_positive_u64)
                    .or(post_compact);
                let eff_cl = ov_obj
                    .get("auto_clear_threshold_tokens")
                    .and_then(parse_positive_u64)
                    .or(post_clear);
                let (mc, mcl, ov_changed) =
                    migrate_token_pair(eff_c, eff_cl, max_compact, implied_compact);
                if ov_changed {
                    if mc.is_none() && mcl.is_none() {
                        continue;
                    }
                    set_optional_u64(ov_obj, "auto_compact_threshold_tokens", mc);
                    set_optional_u64(ov_obj, "auto_clear_threshold_tokens", mcl);
                }
            }
            migrated.push(ov);
        }
        *overrides = migrated;
    }

    obj.insert("schema_version".to_owned(), Value::from(POLICY_SCHEMA_V3));
    true
}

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

#[derive(Clone, Copy)]
struct GlobalPolicyContext {
    default_clear: u64,
    compact_tokens: Option<u64>,
    window_k: Option<u64>,
    compact_pct: u64,
    /// The saved global policy predates v3 (or none is saved), so thread overrides may be
    /// legacy pairs that `fw-daemon` upgrades on load.
    legacy_policy: bool,
}

fn check_profile(
    profile: &Map<String, Value>,
    global: GlobalPolicyContext,
    delegate_ids: &BTreeSet<String>,
    now: DateTime<Utc>,
    findings: &mut Vec<PrecedenceFinding>,
) {
    let overrides = profile.get("overrides").and_then(Value::as_object);
    let raw_ov_clear = overrides
        .and_then(|o| o.get("auto_clear_threshold_tokens"))
        .and_then(parse_positive_u64);
    let raw_ov_compact = overrides
        .and_then(|o| o.get("auto_compact_threshold_tokens"))
        .and_then(parse_positive_u64);
    let max_compact = max_compact_for_window(global.window_k);
    let implied_compact = global.window_k.map(|k| {
        k.saturating_mul(1_000)
            .saturating_mul(global.compact_pct)
            .div_ceil(100)
            .min(max_compact)
    });
    // Once the global policy is v3, report an invalid pair as saved instead of repairing it.
    let (ov_compact, ov_clear) = match (raw_ov_compact, raw_ov_clear) {
        (c, Some(cl)) if !global.legacy_policy => (c.or(global.compact_tokens), Some(cl)),
        (c, None) if !global.legacy_policy => (c, None),
        (Some(c), Some(cl)) => {
            let (mc, mcl, _) = migrate_token_pair(Some(c), Some(cl), max_compact, implied_compact);
            (mc, mcl)
        }
        (None, Some(cl)) => {
            let (mc, mcl, _) =
                migrate_token_pair(global.compact_tokens, Some(cl), max_compact, implied_compact);
            (mc, mcl)
        }
        (Some(c), None) => {
            let (mc, mcl, _) = migrate_token_pair(Some(c), None, max_compact, implied_compact);
            (mc, mcl)
        }
        (None, None) => (None, None),
    };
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
    let has_snapshot_receipt_fields =
        rt.contains_key("last_compact_snapshot") || rt.contains_key("last_compact_snapshot_sha");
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
            if has_snapshot_receipt_fields {
                findings.push(
                    PrecedenceFinding::new(
                        "orbis",
                        PrecedenceState::Blocked,
                        "compaction_without_verified_snapshot",
                    )
                    .with_detail(
                        "compaction occurred with no verified snapshot in the prior 10 min",
                    ),
                );
            } else {
                findings.push(
                    PrecedenceFinding::new(
                        "orbis",
                        PrecedenceState::Unknown,
                        "legacy_compaction_snapshot_unknown",
                    )
                    .with_detail(
                        "compaction record predates last_compact_snapshot receipt fields or ran on fallback path without snapshot",
                    ),
                );
            }
        }
    }

    let effective_clear = ov_clear.unwrap_or(global.default_clear);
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
    let mut global_compact = None;
    let mut global_window_k = None;
    let mut global_compact_pct = DEFAULT_COMPACT_PCT;
    let mut legacy_policy = true;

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
            let mut policy_val = doc
                .get("context_policy")
                .cloned()
                .unwrap_or(Value::Object(doc));
            legacy_policy = migrate_legacy_orbis_policy_json(&mut policy_val);
            evaluate_orbis_policy_value(&policy_val, findings);
            super::claude_codex::check_orbis_vs_native_compacts(&policy_val, paths, findings);
            if let Some(cl) = policy_val
                .get("auto_clear_threshold_tokens")
                .and_then(parse_positive_u64)
            {
                default_clear = cl;
            }
            global_compact = policy_val
                .get("auto_compact_threshold_tokens")
                .and_then(parse_positive_u64);
            global_window_k = policy_val
                .get("context_window_k_tokens")
                .and_then(parse_positive_u64);
            if let Some(pct) = policy_val
                .get("auto_compact_threshold_pct")
                .and_then(Value::as_u64)
            {
                global_compact_pct = pct;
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
                check_profile(
                    &profile,
                    GlobalPolicyContext {
                        default_clear,
                        compact_tokens: global_compact,
                        window_k: global_window_k,
                        compact_pct: global_compact_pct,
                        legacy_policy,
                    },
                    &delegate_ids,
                    now,
                    findings,
                );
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
