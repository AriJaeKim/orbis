//! Colab warm-server profile scanning and live Colab pacing projections.
use super::helpers::{KIB_BYTES, has_parent_dir, read_bounded_json_object, round_dp};
use crate::{
    colab_keepwarm::read_colab_balance_for_dir,
    colab_pacing::{
        ColabPacingConfig, default_budget_paths_in, evaluate_colab_pacing_snapshot, period_id_utc,
        live_budget_snapshot,
    },
    storage::{regular_exists_no_follow, verify_dir_no_reparse, verify_parent_no_reparse},
};
use chrono::{DateTime, Timelike, Utc};
use fw_core::secrets::redact_string;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Maximum byte size read for each Colab warm-server `last-result.json` (64 KiB).
pub const MAX_COLAB_PROFILE_FILE_BYTES: usize = 64 * KIB_BYTES;

const COLAB_PROFILE_DIRS: &[(&str, &[&str])] = &[
    ("a100-abliterated", &["qwen4-abliterated-colab-a100-warm"]),
    ("l4-abliterated", &["qwen4-abliterated-colab-l4-warm"]),
    ("h100-abliterated", &["qwen4-abliterated-colab-h100-warm"]),
    ("g4-abliterated", &["qwen4-abliterated-colab-g4-warm"]),
    ("t4-abliterated", &["qwen4-abliterated-colab-t4-warm"]),
    ("h100", &["qwen4-colab-h100-warm"]),
    ("g4", &["qwen4-colab-g4-warm"]),
    ("a100", &["qwen4-colab-a100-warm"]),
    ("l4", &["qwen4-colab-warm", "qwen4-colab-l4-warm"]),
    ("t4", &["qwen-colab-t4-warm", "qwen4-colab-t4-warm"]),
];

/// Live summary of one local `~/.fleet-watch/qwen4-*` Colab warm-server profile.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ColabProfileSummary {
    pub status: Option<String>,
    pub model: Option<String>,
    pub settled_cu: Option<f64>,
    pub cap_cu: Option<f64>,
    pub idle_timeout_s: Option<u64>,
    pub reason: Option<String>,
    pub gpu_name: Option<String>,
    pub gen_tok_s: Option<f64>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
}

/// Scan local `~/.fleet-watch/qwen4-*` warm-server profile directories fail-closed
/// (no reparse/symlink traversal, bounded read) for `coach_loop.colab_profiles`.
#[must_use]
pub fn scan_colab_profiles(fw_dir: &Path) -> BTreeMap<String, ColabProfileSummary> {
    let mut out = BTreeMap::new();
    if fw_dir.as_os_str().is_empty()
        || has_parent_dir(fw_dir)
        || verify_dir_no_reparse(fw_dir).is_err()
    {
        return out;
    }
    for &(profile_name, candidates) in COLAB_PROFILE_DIRS {
        for &folder in candidates {
            let profile_dir = fw_dir.join(folder);
            if verify_dir_no_reparse(&profile_dir).is_err() {
                continue;
            }
            let result_path = profile_dir.join("last-result.json");
            let Some(val) = read_bounded_json_object(&result_path, MAX_COLAB_PROFILE_FILE_BYTES, 16)
            else {
                continue;
            };
            let gpu = val.get("gpu").and_then(Value::as_object);
            let settled_cu = val
                .get("settled_cu")
                .and_then(Value::as_f64)
                .and_then(|v| round_dp(v, 2));
            let cap_cu = val.get("cap_cu").and_then(Value::as_f64).filter(|v| v.is_finite());
            let idle_timeout_s = val.get("idle_timeout_s").and_then(Value::as_u64);
            let status = val
                .get("status")
                .and_then(Value::as_str)
                .map(redact_string);
            let model = val
                .get("model")
                .and_then(Value::as_str)
                .map(redact_string);
            let reason = val
                .get("reason")
                .and_then(Value::as_str)
                .map(redact_string);
            let gpu_name = gpu
                .and_then(|g| g.get("gpu"))
                .or_else(|| val.get("gpu_name"))
                .and_then(Value::as_str)
                .map(redact_string);
            let gen_tok_s = gpu
                .and_then(|g| g.get("warmup_gen_tok_s").or_else(|| g.get("gen_tok_s")))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
                .and_then(|v| round_dp(v, 1));
            let vram_used_mb = gpu.and_then(|g| g.get("vram_used_mb")).and_then(Value::as_u64);
            let vram_total_mb = gpu
                .and_then(|g| g.get("vram_total_mb"))
                .and_then(Value::as_u64);

            out.insert(
                profile_name.to_owned(),
                ColabProfileSummary {
                    status,
                    model,
                    settled_cu,
                    cap_cu,
                    idle_timeout_s,
                    reason,
                    gpu_name,
                    gen_tok_s,
                    vram_used_mb,
                    vram_total_mb,
                },
            );
            break;
        }
    }
    out
}

/// Activity & Controls prefers the abliterated profile. Only update the view;
/// endpoint reachability grants no budget, controller state, or model readiness.
pub(super) fn live_profiles(dir: &Path) -> BTreeMap<String, ColabProfileSummary> {
    let mut profiles = scan_colab_profiles(dir);
    project_t4(&mut profiles, crate::colab_routes::t4_server_health());
    profiles
}

fn project_t4(profiles: &mut BTreeMap<String, ColabProfileSummary>, health: &str) {
    // The UI can fall back to the legacy profile when the primary is absent.
    if health != "healthy" {
        for key in ["t4-abliterated", "t4"] {
            if let Some(profile) = profiles.get_mut(key)
                && profile.status.as_deref() == Some("ready")
            {
                profile.status = Some("unknown".into());
                profile.reason = Some(format!("Server probe: {health}"));
            }
        }
    }
    let (status, reason) = match health {
        "healthy" => ("ready", None),
        "authorization required" => ("running", Some("Server responding; authorization required".into())),
        _ => return,
    };
    let profile = profiles.entry("t4-abliterated".into()).or_default();
    if profile.status.as_deref() != Some("starting") {
        profile.status = Some(status.into());
        profile.reason = reason;
    }
}

#[test]
fn colab_t4_live_projection_supersedes_stopped_without_inventing_readiness_or_cu() {
    let mut profiles = BTreeMap::new();
    let key = "t4-abliterated";
    profiles.insert(key.to_owned(), ColabProfileSummary {
        status: Some("stopped".into()), reason: Some("idle".into()),
        settled_cu: Some(2.5), ..Default::default()
    });
    project_t4(&mut profiles, "unreachable");
    assert_eq!(profiles[key].status.as_deref(), Some("stopped"));
    project_t4(&mut profiles, "authorization required");
    assert_eq!(profiles[key].status.as_deref(), Some("running"));
    assert_eq!(profiles[key].settled_cu, Some(2.5));
    project_t4(&mut profiles, "healthy");
    assert_eq!(profiles[key].status.as_deref(), Some("ready"));
    assert!(profiles[key].reason.is_none());
    profiles.clear();
    project_t4(&mut profiles, "healthy");
    assert_eq!(profiles[key].settled_cu, None);
}

#[test]
fn colab_t4_failed_probe_revokes_fallback_with_or_without_primary() {
    for health in ["unreachable", "unavailable", "unverified", "authorization required"] {
        for include_primary in [false, true] {
            let mut profiles = BTreeMap::new();
            for key in ["t4", "t4-abliterated"].into_iter().take(1 + usize::from(include_primary)) {
                profiles.insert(key.into(), ColabProfileSummary {
                    status: Some("ready".into()), settled_cu: Some(1.5), ..Default::default()
                });
            }
            project_t4(&mut profiles, health);
            assert_eq!(profiles["t4"].status.as_deref(), Some("unknown"));
            assert_eq!(profiles["t4"].settled_cu, Some(1.5));
            if health != "authorization required" {
                assert_eq!(profiles.contains_key("t4-abliterated"), include_primary);
            }
        }
    }
}

#[test]
fn colab_t4_failed_probe_revokes_persisted_readiness() {
    let key = "t4-abliterated";
    for health in ["unreachable", "unavailable", "unverified", "authorization required"] {
        let mut profiles = BTreeMap::from([(key.into(), ColabProfileSummary {
            status: Some("ready".into()), settled_cu: Some(2.5), ..Default::default()
        })]);
        project_t4(&mut profiles, health);
        let expected = if health == "authorization required" { "running" } else { "unknown" };
        assert_eq!(profiles[key].status.as_deref(), Some(expected));
        assert!(profiles[key].reason.as_ref().unwrap().contains(health));
        assert_eq!(profiles[key].settled_cu, Some(2.5));
    }
}

pub(crate) fn build_live_colab_pacing(
    fw_dir: Option<&Path>,
    daemon_dir: Option<&Path>,
    toggles: Option<&crate::toggles::ToggleState>,
    now: DateTime<Utc>,
) -> Value {
    let mut expected = 0;
    let mut verified_paths = Vec::new();
    if let Some(dir) = fw_dir
        && !dir.as_os_str().is_empty()
        && !has_parent_dir(dir)
        && verify_dir_no_reparse(dir).is_ok()
    {
        for candidate in default_budget_paths_in(dir) {
            expected += 1;
            if verify_parent_no_reparse(&candidate).is_ok()
                && regular_exists_no_follow(&candidate).unwrap_or(false)
                && std::fs::symlink_metadata(&candidate)
                    .is_ok_and(|m| m.len() <= MAX_COLAB_PROFILE_FILE_BYTES as u64)
            {
                verified_paths.push(candidate);
            }
        }
    }
    let refs: Vec<&Path> = verified_paths.iter().map(PathBuf::as_path).collect();
    let mut snapshot = live_budget_snapshot(&refs, &period_id_utc(now));
    snapshot.coverage_complete &=
        refs.len() == expected && snapshot.sources_out_of_period.is_empty();
    snapshot.commitment_coverage_complete &= snapshot.coverage_complete;
    // Never expose absolute ledger paths through the live route.
    snapshot.sources_included.clear();
    snapshot.sources_missing_or_unreadable.clear();
    let verified_balance_cu = daemon_dir.and_then(read_colab_balance_for_dir);
    let mut config = ColabPacingConfig::default();
    let (effective_used_cu, balance_source) = if let Some(bal) = verified_balance_cu {
        if bal > config.monthly_banked_cu {
            config.monthly_banked_cu = bal;
        }
        (
            (config.monthly_banked_cu - bal).max(0.0),
            "colab_balance_json",
        )
    } else {
        (snapshot.used_cu, "local_budget_ledgers")
    };
    snapshot.used_cu = effective_used_cu;
    let report = evaluate_colab_pacing_snapshot(&snapshot, &config, now);
    let day_elapsed_pct = round_dp(
        (f64::from(now.num_seconds_from_midnight()) / 86_400.0) * 100.0,
        1,
    )
    .unwrap_or(0.0);
    let daily_used_cu = if report.used_cu > 0.0 {
        round_dp(report.used_cu.min(report.daily_target_cu), 2).unwrap_or(0.0)
    } else {
        0.0
    };
    let daily_used_pct = if report.daily_target_cu > 0.0 {
        round_dp(
            ((daily_used_cu / report.daily_target_cu) * 100.0).min(100.0),
            1,
        )
        .unwrap_or(0.0)
    } else {
        0.0
    };
    let mut val = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        let settings = toggles.map(crate::colab_routes::colab_settings);
        obj.insert(
            "always_active".into(),
            json!(settings.map(|(active, _)| active)),
        );
        obj.insert("daily_cu_cap".into(), json!(settings.map(|(_, cap)| cap)));
        obj.insert("total_cu".into(), Value::Null);
        obj.insert("day_elapsed_pct".into(), json!(day_elapsed_pct));
        obj.insert("daily_used_cu".into(), json!(daily_used_cu));
        obj.insert("daily_used_pct".into(), json!(daily_used_pct));
        obj.insert("balance_source".into(), json!(balance_source));
        if let Some(bal) = verified_balance_cu {
            obj.insert("verified_provider_balance_cu".into(), json!(bal));
        }
    }
    val
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_colab_pacing_requires_all_ledgers_and_counts_active_commitments() {
        let root = crate::storage::tests::temp_root("live-colab-coverage");
        let now = Utc::now();
        let report = || build_live_colab_pacing(Some(&root), None, None, now);
        let paths = default_budget_paths_in(&root);
        for path in &paths {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                json!({"period_id":period_id_utc(now),"spent":0}).to_string(),
            )
            .unwrap();
        }
        std::fs::write(
            &paths[0],
            json!({"period_id":period_id_utc(now),"spent":1,
            "active":{"committed_cu":1.25}})
            .to_string(),
        )
        .unwrap();
        let live = report();
        assert_eq!(live["coverage_complete"], true);
        assert_eq!(live["committed_cu"], 1.25);
        assert_eq!(live["active_runtimes"], 1);
        std::fs::remove_file(&paths[1]).unwrap();
        let partial = report();
        assert_eq!(partial["coverage_complete"], false);
        assert_eq!(partial["commitment_coverage_complete"], false);
        assert_eq!(partial["dispatch_recommended"], false);
        assert!(partial["available_headroom_cu"].is_null());
    }
}
