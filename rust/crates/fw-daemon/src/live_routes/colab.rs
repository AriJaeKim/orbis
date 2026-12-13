//! Colab warm-server profile scanning and live Colab pacing projections.
use super::helpers::{KIB_BYTES, has_parent_dir, read_bounded_json_object, round_dp};
use crate::storage::verify_dir_no_reparse;
use fw_core::secrets::redact_string;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Maximum byte size read for each Colab warm-server `last-result.json` (64 KiB).
pub const MAX_COLAB_PROFILE_FILE_BYTES: usize = 64 * KIB_BYTES;

const COLAB_PROFILE_DIRS: &[(&str, &[&str])] = &[
    ("a100-abliterated", &["qwen4-abliterated-colab-a100-warm"]),
    ("l4-abliterated", &["qwen4-abliterated-colab-l4-warm"]),
    ("h100-abliterated", &["qwen4-abliterated-colab-h100-warm"]),
    ("g4-abliterated", &["qwen4-abliterated-colab-g4-warm"]),
    ("t4-abliterated", &["qwen4-abliterated-colab-t4-warm"]),
    ("a100", &["qwen4-colab-a100-warm"]),
    ("l4", &["qwen4-colab-warm", "qwen4-colab-l4-warm"]),
    ("t4", &["qwen-colab-t4-warm", "qwen4-colab-t4-warm"]),
];

/// Live summary of one local `~/.fleet-watch/qwen4-*` Colab warm-server profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
