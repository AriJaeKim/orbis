//! Shared bounded I/O, time formatting, and numeric helpers for `live_routes`.
use crate::storage::{read as storage_read, regular_exists_no_follow, verify_parent_no_reparse};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const KIB_BYTES: usize = 1024;
pub(super) const MIB_BYTES: usize = 1024 * KIB_BYTES;
#[cfg(windows)]
pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub(super) const GIB_BYTES: f64 = 1024.0 * 1024.0 * 1024.0;

pub(crate) fn system_time_to_rfc3339(ts: SystemTime) -> Option<String> {
    let dur = ts.duration_since(UNIX_EPOCH).ok()?;
    let dt = DateTime::<Utc>::from_timestamp(dur.as_secs() as i64, dur.subsec_nanos())?;
    Some(dt.to_rfc3339())
}

pub(super) fn epoch_f64_to_rfc3339(epoch: Option<f64>) -> Option<String> {
    let ts = epoch.filter(|v| v.is_finite() && *v >= 0.0)?;
    if ts > i64::MAX as f64 {
        return None;
    }
    let secs = ts.trunc() as i64;
    let nanos = ((ts.fract() * 1_000_000_000.0).round() as u32).min(999_999_999);
    DateTime::<Utc>::from_timestamp(secs, nanos).map(|dt| dt.to_rfc3339())
}

pub(super) fn has_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::ParentDir))
}

pub(crate) fn default_home_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home))
}

pub(super) fn default_fw_dir() -> Option<PathBuf> {
    Some(default_home_dir()?.join(".fleet-watch"))
}

pub(super) fn round_dp(val: f64, decimals: i32) -> Option<f64> {
    if !val.is_finite() {
        return None;
    }
    let scale = 10_f64.powi(decimals);
    let rounded = (val * scale).round() / scale;
    Some(if rounded == 0.0 { 0.0 } else { rounded })
}

pub(crate) fn read_bounded_json_object(path: &Path, max_bytes: usize, max_depth: usize) -> Option<Value> {
    if path.as_os_str().is_empty() || has_parent_dir(path) {
        return None;
    }
    verify_parent_no_reparse(path).ok()?;
    if !regular_exists_no_follow(path).ok()? {
        return None;
    }
    let bytes = storage_read(path, max_bytes).ok()?;
    let val = parse_strict(
        &bytes,
        Limits {
            max_bytes,
            max_depth,
        },
    )
    .ok()?;
    val.is_object().then_some(val)
}

pub(super) fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
