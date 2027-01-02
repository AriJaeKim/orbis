//! Configuration loading and no-reparse path guards for `lesson_prompt_inject`.

use super::*;
use crate::core_compat::json::{parse_strict, JsonLimits, NonFinitePolicy};
use crate::core_compat::storage::{abspath, read_bytes_bounded};
use serde_json::Value;
use std::io;
use std::path::{Component, Path, PathBuf};

pub(crate) fn strict_limits(max_bytes: usize) -> JsonLimits {
    JsonLimits {
        max_bytes,
        max_depth: MAX_JSON_DEPTH,
        allow_bom: true,
        reject_duplicate_keys: true,
        non_finite: NonFinitePolicy::Reject,
        max_int_digits: None,
        reject_out_of_range_ints: false,
    }
}

pub(crate) fn is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink()
            || (meta.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn to_absolute_no_collapse(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    let has_root_or_prefix = path
        .components()
        .next()
        .is_some_and(|c| matches!(c, Component::Prefix(_) | Component::RootDir));
    if has_root_or_prefix {
        std::path::absolute(path).ok()
    } else {
        std::env::current_dir().ok().map(|cwd| cwd.join(path))
    }
}

/// Reject symlinks and Windows reparse points (including NTFS junctions) at `dir`
/// or any existing ancestor component, without collapsing `..` via `canonicalize()`.
pub(crate) fn verify_dir_no_reparse(dir: &Path) -> bool {
    let Some(abs) = to_absolute_no_collapse(dir) else {
        return false;
    };
    let mut cur = PathBuf::new();
    let mut missing = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                if missing {
                    return false;
                }
                cur.push(comp.as_os_str());
            }
            Component::RootDir | Component::Normal(_) => {
                if missing {
                    continue;
                }
                cur.push(comp.as_os_str());
            }
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    return false;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(_) => return false,
        }
    }
    true
}

fn path_root_anchor(abs: &Path) -> Option<PathBuf> {
    let mut anchor = PathBuf::new();
    let mut has_root = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => anchor.push(p.as_os_str()),
            Component::RootDir => {
                anchor.push(comp.as_os_str());
                has_root = true;
            }
            _ => break,
        }
    }
    if has_root {
        Some(anchor)
    } else {
        None
    }
}

/// Validate every ancestor component of `abs` against symlinks/reparse points and return the
/// filesystem root anchor so `read_bytes_bounded` re-checks the full path chain on every read.
pub(crate) fn safe_ancestor_root(abs: &Path) -> Option<PathBuf> {
    if abs.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let parent = abs.parent()?;
    if !verify_dir_no_reparse(parent) {
        return None;
    }
    path_root_anchor(abs)
}

pub(crate) fn read_json_file(path: &Path, root: Option<&Path>, max_bytes: usize) -> Option<Value> {
    let (raw, _) = read_bytes_bounded(path, root, max_bytes);
    parse_strict(&raw?, strict_limits(max_bytes)).ok()
}

pub(super) fn validate_safe_path(raw: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let path = Path::new(trimmed);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
        return None;
    }
    base_dir.map(|base| base.join(path))
}

/// Parse `lesson_prompt_inject` configuration from a parsed JSON document
/// (`hooks-config.json` or `<skill_dir>/config.json`).
pub fn parse_config_value(doc: &Value, cli_skill_dir: Option<&Path>) -> LessonInjectConfig {
    let Some(root) = doc.as_object() else {
        return LessonInjectConfig::default();
    };

    let (enabled, opts) = if let Some(modules) = root.get("modules").and_then(Value::as_object) {
        let root_on = root.get("enabled").and_then(Value::as_bool) == Some(true);
        let mod_obj = modules.get(MODULE_NAME).and_then(Value::as_object);
        let mod_on = mod_obj
            .and_then(|m| m.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true);
        (root_on && mod_on, mod_obj)
    } else if let Some(block) = root.get(MODULE_NAME).and_then(Value::as_object) {
        let root_off = root.get("enabled").and_then(Value::as_bool) == Some(false);
        let block_on = block.get("enabled").and_then(Value::as_bool) == Some(true);
        (!root_off && block_on, Some(block))
    } else if let Some(coach) = root
        .get("workflow_rules")
        .and_then(|v| v.get("coach"))
        .and_then(Value::as_object)
    {
        let mode_on = coach.get("mode").and_then(Value::as_str) != Some("off");
        let lm = coach.get("lesson_match").and_then(Value::as_object);
        let lm_on = lm
            .and_then(|m| m.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true);
        (mode_on && lm_on, lm)
    } else {
        (false, None)
    };

    let mut cfg = LessonInjectConfig {
        enabled,
        ..LessonInjectConfig::default()
    };

    if let Some(output_bytes) = root
        .get("limits")
        .and_then(|v| v.get("output_bytes"))
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
    {
        if (MIN_OUTPUT_BYTES..=MAX_OUTPUT_BYTES).contains(&output_bytes) {
            cfg.output_bytes = output_bytes;
        }
    }

    if let Some(dir) = cli_skill_dir {
        cfg.skill_dir = Some(abspath(dir));
    } else if let Some(raw_dir) = opts.and_then(|o| o.get("skill_dir")).and_then(Value::as_str) {
        if let Some(validated) = validate_safe_path(raw_dir, None) {
            if validated.is_absolute() {
                cfg.skill_dir = Some(validated);
            }
        }
    }

    if let Some(opts) = opts {
        if let Some(lim) = opts
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            if (MIN_LIMIT..=MAX_LIMIT).contains(&lim) {
                cfg.limit = lim;
            }
        }
        if let Some(max_c) = opts
            .get("max_chars")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            if (MIN_MAX_CHARS..=MAX_CHARS_CEILING).contains(&max_c) {
                cfg.max_chars = max_c;
            }
        }
        if let Some(raw_store) = opts
            .get("store_path")
            .or_else(|| opts.get("snapshot_path"))
            .and_then(Value::as_str)
        {
            cfg.store_path = validate_safe_path(raw_store, cfg.skill_dir.as_deref());
        }
        if let Some(ms) = opts.get("min_score_milli").and_then(Value::as_u64) {
            if let Ok(v) = usize::try_from(ms) {
                cfg.min_score_milli = v;
            }
        } else if let Some(ms_f) = opts.get("min_score").and_then(Value::as_f64) {
            if ms_f.is_finite() && (0.0..=100.0).contains(&ms_f) {
                cfg.min_score_milli = (ms_f * 1000.0).round() as usize;
            }
        }
    }

    cfg
}
