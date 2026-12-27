//! Bounded hook output spill (>10,000 chars) with mandatory pre-spill redaction.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License, Copyright (c) 2025 Nous Research)
//! — `agent/hook_output_spill.py` and `utils/spill_safety.py`.
//!
//! Hook `additionalContext` output rides subsequent model turns, so oversized blobs inflate
//! context and break prompt-cache prefixes. When output exceeds `max_chars` (default 10,000),
//! this module redacts the full text first (exact-value scrubbing then regex redaction inside a
//! single fail-closed boundary), writes only redacted output to an exclusively created spill file,
//! and returns a bounded non-overlapping head+tail preview pointing at the spill path.
//! Unix requests mode 0600 and O_NOFOLLOW. Windows uses FILE_FLAG_OPEN_REPARSE_POINT
//! and relies on inherited permissions. Disk errors never fail the hook.

#![forbid(unsafe_code)]

use crate::core_compat::json::{parse_strict, JsonLimits, NonFinitePolicy};
use fw_core::redact::{
    ExactValueStreamScrubber, REDACTED_UNAVAILABLE, redact_or_unavailable, scrub_for_export,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs::{self, DirBuilder, File, OpenOptions};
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

fn resolve_home_dir() -> Option<PathBuf> {
    std::env::var_os(fw_core::skill_dir::HOME_ENV)
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn expand_tilde_with_home(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~" {
        return home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(raw));
    }
    if let (Some(rest), Some(h)) = (
        raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")),
        home,
    ) {
        return if rest.is_empty() {
            h.to_path_buf()
        } else {
            h.join(rest)
        };
    }
    PathBuf::from(raw)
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
            let home = resolve_home_dir();
            cfg.directory = Some(expand_tilde_with_home(dir, home.as_deref()));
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

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9'))
        })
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
        return "no-session".to_owned();
    }
    if is_windows_reserved_device_name(raw) || is_windows_reserved_device_name(&cleaned) {
        let prefixed = format!("session-{cleaned}");
        return prefixed.chars().take(MAX_SESSION_SEGMENT_LEN).collect();
    }
    cleaned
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

fn verify_dir_and_ancestors_safe(path: &Path) -> io::Result<()> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "spill path contains parent traversal",
        ));
    }
    let mut prefix = PathBuf::new();
    for comp in path.components() {
        prefix.push(comp.as_os_str());
        if !matches!(comp, Component::Normal(_)) {
            continue;
        }
        #[cfg(target_os = "macos")]
        if prefix == Path::new("/var") || prefix == Path::new("/tmp") {
            continue;
        }
        match fs::symlink_metadata(&prefix) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "spill path traverses symlink or non-directory",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn enforce_unix_dir_private(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)?;
    let meta = handle.metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "spill directory is not a real directory",
        ));
    }
    if fs::metadata("/proc/self").is_ok_and(|self_meta| meta.uid() != self_meta.uid()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "spill directory is not owned by current user",
        ));
    }
    handle.set_permissions(fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn create_dir_chain_safe(path: &Path) -> io::Result<()> {
    verify_dir_and_ancestors_safe(path)?;
    let mut prefix = PathBuf::new();
    for comp in path.components() {
        prefix.push(comp.as_os_str());
        if !matches!(comp, Component::Normal(_)) {
            continue;
        }
        #[cfg(target_os = "macos")]
        if prefix == Path::new("/var") || prefix == Path::new("/tmp") {
            continue;
        }
        match fs::symlink_metadata(&prefix) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "spill directory is not a real directory",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                #[cfg(unix)]
                let mut builder = DirBuilder::new();
                #[cfg(not(unix))]
                let builder = DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(&prefix) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err),
                }
                let meta = fs::symlink_metadata(&prefix)?;
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "spill directory is not a real directory",
                    ));
                }
            }
            Err(e) => return Err(e),
        }
    }
    #[cfg(unix)]
    enforce_unix_dir_private(path)?;
    Ok(())
}

fn ensure_private_spill_dir(base: &Path, session_seg: &str) -> io::Result<PathBuf> {
    create_dir_chain_safe(base)?;
    let spill_dir = base.join(session_seg);
    create_dir_chain_safe(&spill_dir)?;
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
                let write_res = (|| -> io::Result<()> {
                    file.write_all(content.as_bytes())?;
                    if !content.ends_with('\n') {
                        file.write_all(b"\n")?;
                    }
                    file.flush()?;
                    file.sync_all()?;
                    Ok(())
                })();
                drop(file);
                if let Err(err) = write_res {
                    let _ = fs::remove_file(&candidate);
                    return Err(err);
                }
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

#[cfg(unix)]
fn unix_fallback_dir_name() -> String {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = fs::metadata("/proc/self") {
        return format!("orbis-hook-outputs-{}", meta.uid());
    }
    if let Some(user) = std::env::var("USER")
        .ok()
        .or_else(|| std::env::var("LOGNAME").ok())
        .map(|u| sanitize_session_segment(Some(&u)))
        .filter(|u| u != "no-session")
    {
        return format!("orbis-hook-outputs-{user}");
    }
    format!("orbis-hook-outputs-pid-{}", std::process::id())
}

fn resolve_spill_base(cfg: &HookSpillConfig, skill_dir: Option<&Path>) -> PathBuf {
    if let Some(ref dir) = cfg.directory {
        return dir.clone();
    }
    if let Some(root) = skill_dir {
        return root.join(SPILL_SUBDIR);
    }
    let tmp = std::env::temp_dir();
    #[cfg(unix)]
    {
        tmp.join(unix_fallback_dir_name())
    }
    #[cfg(not(unix))]
    {
        tmp.join("orbis-hook-outputs")
    }
}

/// Redact and spill `text` to a new spill file when its Unicode scalar length exceeds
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
/// caller-supplied `exact_secrets` BEFORE regex redaction inside the same fail-closed boundary.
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
    // Exact-value scrubbing runs BEFORE regex redaction inside the same catch_unwind boundary so
    // regex partial-rewrites cannot break an exact secret and leak its tail.
    let redacted = redact_or_unavailable(|| {
        let exact_scrubbed = if exact_secrets.is_empty() {
            Cow::Borrowed(text)
        } else {
            let mut scrubber = ExactValueStreamScrubber::new(exact_secrets.iter().copied());
            let mut scrubbed = scrubber.feed(text);
            scrubbed.push_str(&scrubber.finish());
            Cow::Owned(scrubbed)
        };
        Ok::<String, std::convert::Infallible>(scrub_for_export(&exact_scrubbed, None))
    });
    if redacted == REDACTED_UNAVAILABLE {
        return REDACTED_UNAVAILABLE.chars().take(max_chars).collect();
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

    // Never present a partial file path. Count both labels, separators and
    // the full header against the same budget as the redacted preview.
    let Some(room) = max_chars.checked_sub(header.chars().count()) else {
        let short = if saved_path.is_some() { "[output truncated; saved]" } else { "[spill write failed]" };
        return short.chars().take(max_chars).collect();
    };
    let head = cfg.preview_head.min(total);
    let tail = cfg.preview_tail.min(total.saturating_sub(head));
    let labels = usize::from(head > 0) * "\n--- head ---\n".len()
        + usize::from(tail > 0) * "\n--- tail ---\n".len();
    let room = room.saturating_sub(labels);
    let head = head.min(room.saturating_sub(tail.min(room / 2)));
    let tail = tail.min(room - head);
    let mut parts = vec![header];
    if head > 0 {
        let head_str: String = redacted.chars().take(head).collect();
        if !head_str.is_empty() {
            parts.push("--- head ---".to_owned());
            parts.push(head_str);
        }
    }
    if tail > 0 {
        let skip = total - tail;
        let tail_str: String = redacted.chars().skip(skip).collect();
        if !tail_str.is_empty() {
            parts.push("--- tail ---".to_owned());
            parts.push(tail_str);
        }
    }
    parts.join("\n")
}

/// Fit the final JSON string (including quotes and escaping) without
/// cutting a UTF-8 scalar. The caller reserves the envelope and newline.
pub(crate) fn fit_context(envelope: &mut Value, quoted_bytes: usize) -> Option<()> {
    use crate::core_compat::json::to_python_json_compact;
    let context = envelope.pointer_mut("/hookSpecificOutput/additionalContext")?;
    if to_python_json_compact(context).len() <= quoted_bytes {
        return Some(());
    }
    let text = context.as_str()?;
    let mut ends: Vec<_> = text.char_indices().map(|(start, _)| start).collect();
    ends.push(text.len());
    let count = ends.partition_point(|&end| {
        to_python_json_compact(&Value::String(text[..end].into())).len() <= quoted_bytes
    });
    let end = *ends.get(count.checked_sub(1)?)?;
    if end == 0 { return None; }
    let mut prefix = &text[..end];
    // The path may itself hold brackets: keep it only if the whole header line fits.
    let header = text.lines().next()?;
    if header.contains("full content saved to ") && end < header.len() {
        prefix = "[output truncated]";
        if prefix.len() + 2 > quoted_bytes { return None; }
    }
    *context = Value::String(prefix.to_owned());
    Some(())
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
#[path = "output_spill_tests.rs"]
mod tests;
