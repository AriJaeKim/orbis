//! Bounded hook output spill (>10,000 chars) with mandatory pre-spill redaction.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License, Copyright (c) 2025 Nous Research)
//! — `agent/hook_output_spill.py` and `utils/spill_safety.py`.
//!
//! Hook `additionalContext` output rides subsequent model turns, so oversized blobs inflate
//! context and break prompt-cache prefixes. When output exceeds `max_chars` (default 10,000),
//! this module redacts the full text first (fail-closed + optional exact-value scrubbing),
//! writes ONLY the redacted output to an owner-only, symlink-refusing spill file, and returns a
//! bounded head+tail preview pointing at the spill path. Disk errors never fail the hook.

#![forbid(unsafe_code)]

use crate::core_compat::json::{parse_strict, JsonLimits, NonFinitePolicy};
use fw_core::redact::{
    ExactValueStreamScrubber, REDACTED_UNAVAILABLE, scrub_diagnostics_text_fail_closed,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default character ceiling above which hook context spills to disk.
pub const DEFAULT_MAX_CHARS: usize = 10_000;
/// Default leading characters kept in the inline preview.
pub const DEFAULT_PREVIEW_HEAD: usize = 500;
/// Default trailing characters kept in the inline preview.
pub const DEFAULT_PREVIEW_TAIL: usize = 500;
/// Default spill enabled switch.
pub const DEFAULT_ENABLED: bool = true;
/// Default subdirectory under `skill_dir` for spilled hook outputs.
pub const SPILL_SUBDIR: &str = "hook_outputs";

const CONFIG_FILES: [&str; 2] = ["config.json", "hooks-config.json"];
const MAX_CONFIG_BYTES: usize = 1 << 20;
const MAX_CONFIG_DEPTH: usize = 64;
const MAX_SESSION_SEGMENT_LEN: usize = 64;
const SPILL_HEX_LEN: usize = 32;
const SPILL_CREATE_RETRIES: usize = 8;

static SPILL_SEQ: AtomicU64 = AtomicU64::new(0);

/// Resolved hook output-spill configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSpillConfig {
    pub enabled: bool,
    pub max_chars: usize,
    pub preview_head: usize,
    pub preview_tail: usize,
    pub directory: Option<PathBuf>,
}

impl Default for HookSpillConfig {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_ENABLED,
            max_chars: DEFAULT_MAX_CHARS,
            preview_head: DEFAULT_PREVIEW_HEAD,
            preview_tail: DEFAULT_PREVIEW_TAIL,
            directory: None,
        }
    }
}

impl HookSpillConfig {
    /// Parse `hooks.output_spill` (or top-level `output_spill`) from a JSON config document.
    /// Any missing, mistyped, or out-of-range field falls back to its default.
    #[must_use]
    pub fn from_value(doc: &Value) -> Self {
        let mut cfg = Self::default();
        let section = doc
            .get("hooks")
            .and_then(|h| h.get("output_spill"))
            .or_else(|| doc.get("output_spill"))
            .and_then(Value::as_object);
        let Some(section) = section else {
            return cfg;
        };
        if let Some(enabled) = section.get("enabled").and_then(Value::as_bool) {
            cfg.enabled = enabled;
        }
        if let Some(max_chars) = section
            .get("max_chars")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&v| v > 0)
        {
            cfg.max_chars = max_chars;
        }
        if let Some(head) = section
            .get("preview_head")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            cfg.preview_head = head;
        }
        if let Some(tail) = section
            .get("preview_tail")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            cfg.preview_tail = tail;
        }
        if let Some(dir) = section
            .get("directory")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('\0'))
        {
            cfg.directory = Some(PathBuf::from(dir));
        }
        cfg
    }

    /// Load spill settings from `<skill_dir>/config.json` (falling back to `hooks-config.json`).
    /// Never fails or panics; returns defaults if unavailable.
    #[must_use]
    pub fn load(skill_dir: Option<&Path>) -> Self {
        let Some(root) = skill_dir else {
            return Self::default();
        };
        for name in CONFIG_FILES {
            let path = root.join(name);
            let Ok(file) = File::open(&path) else {
                continue;
            };
            let mut bytes = Vec::new();
            if file
                .take(MAX_CONFIG_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() > MAX_CONFIG_BYTES
            {
                continue;
            }
            let limits = JsonLimits {
                max_bytes: MAX_CONFIG_BYTES,
                max_depth: MAX_CONFIG_DEPTH,
                allow_bom: true,
                reject_duplicate_keys: true,
                non_finite: NonFinitePolicy::Reject,
                max_int_digits: None,
                reject_out_of_range_ints: false,
            };
            if let Ok(doc) = parse_strict(&bytes, limits) {
                let has_section = doc
                    .get("hooks")
                    .and_then(|h| h.get("output_spill"))
                    .or_else(|| doc.get("output_spill"))
                    .is_some();
                if has_section {
                    return Self::from_value(&doc);
                }
            }
        }
        Self::default()
    }
}

fn sanitize_session_segment(session_id: Option<&str>) -> String {
    let raw = session_id.map(str::trim).unwrap_or("");
    if raw.is_empty() {
        return "no-session".to_owned();
    }
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_SESSION_SEGMENT_LEN)
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        "no-session".to_owned()
    } else {
        cleaned
    }
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn verify_dir_safe(path: &Path) -> io::Result<()> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "spill path contains parent traversal",
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "spill directory is not a real directory",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn ensure_private_spill_dir(base: &Path, session_seg: &str) -> io::Result<PathBuf> {
    verify_dir_safe(base)?;
    fs::create_dir_all(base)?;
    verify_dir_safe(base)?;

    let spill_dir = base.join(session_seg);
    verify_dir_safe(&spill_dir)?;
    fs::create_dir_all(&spill_dir)?;

    let meta = fs::symlink_metadata(&spill_dir)?;
    if is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "spill directory is not a real directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&spill_dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(spill_dir)
}

fn next_spill_filename() -> String {
    let pid = std::process::id();
    let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let mut hasher = Sha256::new();
    hasher.update(pid.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(nanos.to_le_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("{}.txt", &hex[..SPILL_HEX_LEN])
}

fn write_spill_file_exclusive(spill_dir: &Path, content: &str) -> io::Result<PathBuf> {
    let mut last_err = None;
    for _ in 0..SPILL_CREATE_RETRIES {
        let candidate = spill_dir.join(next_spill_filename());
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        match opts.open(&candidate) {
            Ok(mut file) => {
                file.write_all(content.as_bytes())?;
                if !content.ends_with('\n') {
                    file.write_all(b"\n")?;
                }
                file.flush()?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate unique spill file",
        )
    }))
}

fn resolve_spill_base(cfg: &HookSpillConfig, skill_dir: Option<&Path>) -> PathBuf {
    if let Some(ref dir) = cfg.directory {
        return dir.clone();
    }
    if let Some(root) = skill_dir {
        return root.join(SPILL_SUBDIR);
    }
    std::env::temp_dir().join("orbis-hook-outputs")
}

/// Redact and spill `text` to an owner-only spill file when its Unicode scalar length exceeds
/// `cfg.max_chars`, returning a head+tail preview plus the saved path notice.
///
/// Under cap, empty, or disabled: returns `text` unchanged. Never spills raw unredacted secrets,
/// and never panics or fails on disk I/O errors.
pub fn spill_if_oversized(
    text: &str,
    session_id: Option<&str>,
    source: &str,
    cfg: &HookSpillConfig,
    skill_dir: Option<&Path>,
) -> String {
    spill_if_oversized_with_secrets(text, session_id, source, cfg, skill_dir, &[])
}

/// Like [`spill_if_oversized`], additionally running [`ExactValueStreamScrubber`] over any
/// caller-supplied `exact_secrets` before spilling or constructing the preview.
pub fn spill_if_oversized_with_secrets(
    text: &str,
    session_id: Option<&str>,
    source: &str,
    cfg: &HookSpillConfig,
    skill_dir: Option<&Path>,
    exact_secrets: &[&str],
) -> String {
    if text.is_empty() || !cfg.enabled {
        return text.to_owned();
    }
    let max_chars = if cfg.max_chars == 0 {
        DEFAULT_MAX_CHARS
    } else {
        cfg.max_chars
    };
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }

    // Fail-closed redaction MUST run before any bytes touch disk or the preview.
    let mut redacted = scrub_diagnostics_text_fail_closed(text, None);
    if redacted == REDACTED_UNAVAILABLE {
        return REDACTED_UNAVAILABLE.to_owned();
    }
    if !exact_secrets.is_empty() {
        let mut scrubber = ExactValueStreamScrubber::new(exact_secrets.iter().copied());
        let mut scrubbed = scrubber.feed(&redacted);
        scrubbed.push_str(&scrubber.finish());
        redacted = scrubbed;
    }

    let base = resolve_spill_base(cfg, skill_dir);
    let session_seg = sanitize_session_segment(session_id);
    let saved_path = ensure_private_spill_dir(&base, &session_seg)
        .and_then(|dir| write_spill_file_exclusive(&dir, &redacted))
        .ok();

    let total = redacted.chars().count();
    let label = if source.trim().is_empty() {
        "hook"
    } else {
        source.trim()
    };
    let header = match saved_path {
        Some(ref path) => format!(
            "[{label} output truncated — {total} chars; full content saved to {}]",
            path.display()
        ),
        None => format!(
            "[{label} output truncated — {total} chars; full content unavailable — spill write failed]"
        ),
    };

    let mut parts = vec![header];
    if cfg.preview_head > 0 {
        let head_str: String = redacted.chars().take(cfg.preview_head).collect();
        if !head_str.is_empty() {
            parts.push("--- head ---".to_owned());
            parts.push(head_str);
        }
    }
    if cfg.preview_tail > 0 && total > cfg.preview_head {
        let skip = total.saturating_sub(cfg.preview_tail);
        let tail_str: String = redacted.chars().skip(skip).collect();
        if !tail_str.is_empty() {
            parts.push("--- tail ---".to_owned());
            parts.push(tail_str);
        }
    }
    parts.join("\n")
}

/// Apply [`spill_if_oversized`] in-place to `hookSpecificOutput.additionalContext` when present.
pub fn spill_hook_envelope_context(
    envelope: &mut Value,
    session_id: Option<&str>,
    source: &str,
    skill_dir: Option<&Path>,
) {
    let Some(context) = envelope
        .get_mut("hookSpecificOutput")
        .and_then(Value::as_object_mut)
        .and_then(|inner| inner.get_mut("additionalContext"))
    else {
        return;
    };
    let Some(raw) = context.as_str() else {
        return;
    };
    let cfg = HookSpillConfig::load(skill_dir);
    let updated = spill_if_oversized(raw, session_id, source, &cfg, skill_dir);
    if updated != raw {
        *context = Value::String(updated);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_spill_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fw-hook-spill-{tag}-{}-{}",
            std::process::id(),
            SPILL_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn empty_under_cap_and_disabled_are_unchanged() {
        let dir = temp_spill_root("noop");
        let cfg = HookSpillConfig {
            directory: Some(dir.clone()),
            ..HookSpillConfig::default()
        };
        assert_eq!(spill_if_oversized("", Some("s1"), "hook", &cfg, None), "");

        let exact_cap = "a".repeat(DEFAULT_MAX_CHARS);
        assert_eq!(
            spill_if_oversized(&exact_cap, Some("s1"), "hook", &cfg, None),
            exact_cap
        );

        let over = "b".repeat(DEFAULT_MAX_CHARS + 50);
        let disabled = HookSpillConfig {
            enabled: false,
            directory: Some(dir.clone()),
            ..HookSpillConfig::default()
        };
        assert_eq!(
            spill_if_oversized(&over, Some("s1"), "hook", &disabled, None),
            over
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_output_redacts_secrets_before_spilling_and_returns_preview() {
        let dir = temp_spill_root("redact");
        let cfg = HookSpillConfig {
            enabled: true,
            max_chars: DEFAULT_MAX_CHARS,
            preview_head: 120,
            preview_tail: 120,
            directory: Some(dir.clone()),
        };

        let sk = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat();
        let exact = "opaque-hook-secret-42xyz";
        let middle = "payload ".repeat(1_500);
        let full = format!("HEAD_MARKER api_key={sk} {middle} {exact} TAIL_MARKER");
        assert!(full.chars().count() > DEFAULT_MAX_CHARS);

        let preview = spill_if_oversized_with_secrets(
            &full,
            Some("sess/../escape"),
            "usage_hook",
            &cfg,
            None,
            &[exact],
        );
        assert!(preview.contains("[usage_hook output truncated"));
        assert!(preview.contains("full content saved to "));
        assert!(preview.contains("--- head ---"));
        assert!(preview.contains("--- tail ---"));
        assert!(preview.contains("HEAD_MARKER"));
        assert!(preview.contains("TAIL_MARKER"));
        assert!(!preview.contains(&sk), "preview leaked API key");
        assert!(!preview.contains(exact), "preview leaked exact secret");

        // Extract spill path from header and verify file contents + permissions.
        let header = preview.lines().next().unwrap();
        let saved = header
            .split("full content saved to ")
            .nth(1)
            .unwrap()
            .trim_end_matches(']');
        let spill_path = PathBuf::from(saved);
        assert!(spill_path.starts_with(&dir), "path escaped spill root: {spill_path:?}");
        let disk_text = fs::read_to_string(&spill_path).unwrap();
        assert!(!disk_text.contains(&sk), "spill file leaked raw API key");
        assert!(!disk_text.contains(exact), "spill file leaked raw exact secret");
        assert!(disk_text.contains("HEAD_MARKER"));
        assert!(disk_text.contains("TAIL_MARKER"));
        assert!(disk_text.contains("<redacted>"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&spill_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = fs::metadata(spill_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn spill_io_failure_still_returns_redacted_preview_without_panicking() {
        let dir = temp_spill_root("fail");
        // Occupy the target spill base path with a regular file so directory creation fails.
        let blocked_base = dir.join("not-a-dir");
        fs::write(&blocked_base, b"blocker").unwrap();

        let cfg = HookSpillConfig {
            enabled: true,
            max_chars: 100,
            preview_head: 24,
            preview_tail: 24,
            directory: Some(blocked_base),
        };
        let sk = ["ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8"].concat();
        let text = format!("START {sk} {} END", "x".repeat(200));
        let preview = spill_if_oversized(&text, Some("s1"), "rag_inject", &cfg, None);
        assert!(preview.contains("unavailable — spill write failed"));
        assert!(preview.contains("START"));
        assert!(preview.contains("END"));
        assert!(!preview.contains(&sk));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_config_from_json_with_safe_fallbacks() {
        let doc = serde_json::json!({
            "hooks": {
                "output_spill": {
                    "enabled": true,
                    "max_chars": 12000,
                    "preview_head": 300,
                    "preview_tail": 250
                }
            }
        });
        let cfg = HookSpillConfig::from_value(&doc);
        assert!(cfg.enabled);
        assert_eq!(cfg.max_chars, 12_000);
        assert_eq!(cfg.preview_head, 300);
        assert_eq!(cfg.preview_tail, 250);
    }
}
