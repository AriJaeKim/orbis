//! Manual, read-only, redacted diagnostics support-bundle export.
//!
//! Mirrors the Python `diagnostics_export.py` contract (`fleet-watch-diagnostics-v1`): a bounded
//! allowlist of files from a Fleet Watch skill folder is redacted and written as a deterministic
//! `.zip` (sorted entry paths, fixed timestamp, fixed permissions, LF/UTF-8 text) to an explicit
//! output path outside the skill folder. Every source is opened through [`VerifiedDir`], so
//! symlinks, junctions, reparse points and hard-linked files are refused, and the archive is
//! published with a same-directory stage-and-rename so a failure never touches a prior output.
//!
//! The archive is stored (no compression) because the crate carries no deflate implementation;
//! entry order, timestamps and attributes match the Python exporter.
use crate::redact::{
    REDACTED_UNAVAILABLE, scrub_diagnostics_text_fail_closed, scrub_diagnostics_value_fail_closed,
    serialize_diagnostics_json_fail_closed,
};
use crate::storage::{VerifiedDir, absolute_path, open_verified_dir};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub const SCHEMA_VERSION: &str = "fleet-watch-diagnostics-v1";
pub const METADATA_SCHEMA_VERSION: &str = "fleet-watch-diagnostics-metadata-v1";

pub const DEFAULT_MAX_FILE_BYTES: usize = 256 * 1024;
pub const DEFAULT_EVENTS_TAIL_BYTES: usize = 64 * 1024;
pub const DEFAULT_EVENTS_TAIL_LINES: usize = 100;
/// Cap on the summed uncompressed size of the collected source entries.
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 1024 * 1024;
pub const MAX_VERSION_FILE_BYTES: usize = 256;

/// Matches Python's `ZIP_FIXED_DATE_TIME = (2020, 1, 1, 0, 0, 0)`.
pub const ZIP_FIXED_DATE_TIME: (u16, u8, u8, u8, u8, u8) = (2020, 1, 1, 0, 0, 0);
const ZIP_UNIX_SYSTEM: u16 = 3;
const ZIP_VERSION: u16 = 20;
const ZIP_FILE_MODE: u32 = 0o644;
const ZIP_EXTERNAL_ATTR: u32 = ZIP_FILE_MODE << 16;
const ZIP_LOCAL_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_SIG: u32 = 0x0201_4b50;
const ZIP_END_SIG: u32 = 0x0605_4b50;

const READ_RETRY_ATTEMPTS: u32 = 4;
const READ_RETRY_BASE_DELAY_MS: u64 = 50;
// PEM/PGP private-key markers for plain-text tail lines; split so the literal marker never
// appears in source.
static PEM_BEGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        "-----BEGIN [A-Z0-9 ]*PRIVATE ",
        "KEY(?: BLOCK)?-----"
    ))
    .expect("valid PEM regex")
});
static PEM_END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        "-----END [A-Z0-9 ]*PRIVATE ",
        "KEY(?: BLOCK)?-----"
    ))
    .expect("valid PEM regex")
});
const PEM_REDACTED: &str = "<redacted>";
const SENSITIVE_KEY_PROBE: &str = "0000000000000000";
const DAEMON_DIR: &str = "daemon";
/// Mirrors the Python watcher-state staleness window (seconds).
const WATCHER_DEFAULT_INTERVAL_S: f64 = 120.0;
const WATCHER_INTERVAL_CAP_S: f64 = 600.0;
const WATCHER_STALE_MULTIPLIER: f64 = 3.0;
const WATCHER_STALE_MIN_S: f64 = 600.0;
const WATCHER_STALE_MAX_S: f64 = 1800.0;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Json,
    Tail,
    Text,
}
struct Source {
    dir: Option<&'static str>,
    name: &'static str,
    archive: &'static str,
    kind: Kind,
}
const SOURCES: &[Source] = &[
    Source {
        dir: None,
        name: "config.json",
        archive: "files/config.json",
        kind: Kind::Json,
    },
    Source {
        dir: Some(DAEMON_DIR),
        name: "status.json",
        archive: "files/daemon/status.json",
        kind: Kind::Json,
    },
    Source {
        dir: Some(DAEMON_DIR),
        name: "install.json",
        archive: "files/daemon/install.json",
        kind: Kind::Json,
    },
    Source {
        dir: Some(DAEMON_DIR),
        name: "events.jsonl",
        archive: "files/daemon/events.jsonl",
        kind: Kind::Tail,
    },
    Source {
        dir: None,
        name: "VERSION",
        archive: "files/VERSION",
        kind: Kind::Text,
    },
];

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub max_file_bytes: usize,
    pub max_tail_bytes: usize,
    pub max_tail_lines: usize,
    pub max_total_bytes: usize,
    /// RFC 3339 export stamp; `None` uses the current UTC time. Fix it for reproducible bundles.
    pub exported_at: Option<String>,
    /// Home folder to replace with `%USERPROFILE%`; `None` uses the `USERPROFILE`/`HOME` variable.
    pub home: Option<String>,
}
impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_tail_bytes: DEFAULT_EVENTS_TAIL_BYTES,
            max_tail_lines: DEFAULT_EVENTS_TAIL_LINES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            exported_at: None,
            home: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EntryReport {
    pub source: String,
    pub archive_path: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub included_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub included_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redacted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redactions: Option<u64>,
}
impl EntryReport {
    fn skipped(source: &Source, status: &str) -> Self {
        Self {
            source: source_rel(source),
            archive_path: source.archive.to_owned(),
            status: status.to_owned(),
            format: None,
            original_bytes: None,
            included_bytes: None,
            included_lines: None,
            truncated: None,
            redacted: None,
            redactions: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SkippedEntry {
    pub source: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExportSummary {
    pub schema: &'static str,
    pub path: PathBuf,
    pub sha256: String,
    pub zip_bytes: u64,
    /// Archive paths of the collected source files (manifest and metadata excluded).
    pub included: Vec<String>,
    /// Sources that were absent.
    pub missing: Vec<String>,
    /// Sources that exist but were refused (unsafe path, too large, changed, unreadable, cap).
    pub skipped: Vec<SkippedEntry>,
    /// Number of values or lines the redactor changed across all collected files.
    pub redacted_count: u64,
    pub entries: Vec<EntryReport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportErrorKind {
    InvalidOptions,
    SkillDir,
    OutputPath,
    Archive,
    Write,
}
/// Error whose message is fixed text plus already-redacted detail; it never carries file contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportError {
    kind: ExportErrorKind,
    message: String,
}
impl ExportError {
    fn new(kind: ExportErrorKind, message: &str) -> Self {
        Self {
            kind,
            message: scrub_diagnostics_text_fail_closed(message, None),
        }
    }
    pub fn kind(&self) -> ExportErrorKind {
        self.kind
    }
}
impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ExportError {}

fn source_rel(source: &Source) -> String {
    match source.dir {
        Some(dir) => format!("{dir}/{}", source.name),
        None => source.name.to_owned(),
    }
}

/// Collect a bounded, read-only, redacted diagnostics zip from `skill_dir` into `output`.
pub fn export_diagnostics(
    skill_dir: &Path,
    output: &Path,
    options: &ExportOptions,
) -> Result<ExportSummary, ExportError> {
    for (value, name) in [
        (options.max_file_bytes, "max_file_bytes"),
        (options.max_tail_bytes, "max_tail_bytes"),
        (options.max_tail_lines, "max_tail_lines"),
        (options.max_total_bytes, "max_total_bytes"),
    ] {
        if value == 0 {
            return Err(ExportError::new(
                ExportErrorKind::InvalidOptions,
                &format!("{name} must be a positive integer"),
            ));
        }
    }
    let home = options.home.clone().or_else(env_home);
    let home = home.as_deref();
    let stamp = match &options.exported_at {
        Some(s) => s.clone(),
        None => Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false),
    };

    let skill_root = resolve_skill_root(skill_dir)?;
    let (out_dir, out_name, out_path) = validate_output_path(output, &skill_root)?;

    let root_dir = VerifiedDir::strict(&skill_root);
    let daemon_dir = VerifiedDir::strict(&skill_root.join(DAEMON_DIR));
    let root_dir = root_dir.map_err(|_| {
        ExportError::new(
            ExportErrorKind::SkillDir,
            "skill_dir must not be a symlink or reparse point",
        )
    })?;

    let mut members: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut entries = Vec::new();
    let mut parsed_status: Option<Map<String, Value>> = None;
    let mut version_text: Option<String> = None;
    let mut total: usize = 0;
    let mut redacted_total: u64 = 0;

    for source in SOURCES {
        let dir = match source.dir {
            None => &root_dir,
            Some(_) => match &daemon_dir {
                Ok(d) => d,
                Err(e) => {
                    entries.push(EntryReport::skipped(source, read_state(e)));
                    continue;
                }
            },
        };
        let collected = match source.kind {
            Kind::Json => read_retry(|| dir.bounded_read(source.name, options.max_file_bytes))
                .map(|raw| collect_json(source, &raw, home, &mut parsed_status)),
            Kind::Text => read_retry(|| dir.bounded_read(source.name, MAX_VERSION_FILE_BYTES))
                .map(|raw| collect_text(source, &raw, home, &mut version_text)),
            Kind::Tail => read_retry(|| dir.bounded_tail(source.name, options.max_tail_bytes))
                .map(|(raw, size)| collect_tail(source, &raw, size, options.max_tail_lines, home)),
        };
        match collected {
            Err(e) => entries.push(EntryReport::skipped(source, read_state(&e))),
            Ok((bytes, report)) => {
                if total.saturating_add(bytes.len()) > options.max_total_bytes {
                    entries.push(EntryReport::skipped(source, "skipped_total_cap"));
                    continue;
                }
                total += bytes.len();
                redacted_total += report.redactions.unwrap_or(0);
                safe_archive_name(source.archive)?;
                members.insert(source.archive.to_owned(), bytes);
                entries.push(report);
            }
        }
    }

    if version_text.is_none()
        && let Some(v) = parsed_status
            .as_ref()
            .and_then(|s| s.get("version"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    {
        version_text = Some(scrub_text(v, home));
    }

    let metadata = json!({
        "schema": METADATA_SCHEMA_VERSION,
        "exported_at": stamp,
        "telemetry": "disabled",
        "fleet_watch_version": version_text,
        "watcher_state": watcher_state(parsed_status.as_ref(), &stamp),
        "runtime": {
            "engine": "rust",
            "crate": env!("CARGO_PKG_NAME"),
            "version": env!("CARGO_PKG_VERSION"),
        },
        "os": {
            "system": std::env::consts::OS,
            "family": std::env::consts::FAMILY,
            "machine": std::env::consts::ARCH, "architecture": crate::windows_host::architecture(),
        },
    });
    let metadata = scrub_json(&metadata, home, &mut 0);
    members.insert("metadata.json".to_owned(), serialize_pretty(&metadata));

    let manifest = json!({
        "schema": SCHEMA_VERSION,
        "exported_at": scrub_text(&stamp, home),
        "telemetry": "disabled",
        "read_only": true,
        "skill_dir": scrub_text(&display_path(&skill_root), home),
        "limits": {
            "max_file_bytes": options.max_file_bytes,
            "max_tail_bytes": options.max_tail_bytes,
            "max_tail_lines": options.max_tail_lines,
            "max_total_bytes": options.max_total_bytes,
        },
        "entries": entries,
    });
    members.insert("manifest.json".to_owned(), serialize_pretty(&manifest));

    let mut sink = HashingSink::default();
    write_stored_zip(&mut sink, &members)
        .map_err(|_| ExportError::new(ExportErrorKind::Archive, "failed to build zip archive"))?;
    let HashingSink { bytes, hasher } = sink;
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    out_dir
        .atomic_replace(&out_name, &bytes)
        .map_err(|_| ExportError::new(ExportErrorKind::Write, "failed to write output archive"))?;

    let included = entries
        .iter()
        .filter(|e| e.status == "included")
        .map(|e| e.archive_path.clone())
        .collect();
    let missing = entries
        .iter()
        .filter(|e| e.status == "missing")
        .map(|e| e.source.clone())
        .collect();
    let skipped = entries
        .iter()
        .filter(|e| e.status.starts_with("skipped_"))
        .map(|e| SkippedEntry {
            source: e.source.clone(),
            status: e.status.clone(),
        })
        .collect();
    Ok(ExportSummary {
        schema: SCHEMA_VERSION,
        path: out_path,
        sha256,
        zip_bytes: bytes.len() as u64,
        included,
        missing,
        skipped,
        redacted_count: redacted_total,
        entries,
    })
}

fn env_home() -> Option<String> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(var).ok().filter(|h| !h.trim().is_empty())
}

fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

/// Retries a locked file (Windows sharing violation) or one a busy daemon changed mid-read.
fn read_retry<T>(mut read: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempt = 0;
    loop {
        match read() {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::Interrupted
                ) && attempt + 1 < READ_RETRY_ATTEMPTS =>
            {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(
                    READ_RETRY_BASE_DELAY_MS * u64::from(attempt),
                ));
            }
            other => return other,
        }
    }
}

fn read_state(e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::NotFound => "missing",
        io::ErrorKind::InvalidInput
        | io::ErrorKind::IsADirectory
        | io::ErrorKind::NotADirectory => "skipped_unsafe_path",
        io::ErrorKind::InvalidData => "skipped_too_large",
        io::ErrorKind::Interrupted => "skipped_changed",
        _ => "skipped_unreadable",
    }
}

fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn resolve_skill_root(skill_dir: &Path) -> Result<PathBuf, ExportError> {
    let err = |m: &str| ExportError::new(ExportErrorKind::SkillDir, m);
    let abs = absolute_path(skill_dir).map_err(|_| err("skill_dir is not a valid local path"))?;
    let meta = std::fs::symlink_metadata(&abs).map_err(|_| err("skill_dir does not exist"))?;
    if is_link_or_reparse(&meta) {
        return Err(err("skill_dir must not be a symlink or reparse point"));
    }
    if !meta.is_dir() {
        return Err(err("skill_dir is not a directory"));
    }
    let resolved = abs
        .canonicalize()
        .map_err(|_| err("skill_dir does not exist"))?;
    let meta = std::fs::symlink_metadata(&resolved).map_err(|_| err("skill_dir does not exist"))?;
    if is_link_or_reparse(&meta) || !meta.is_dir() {
        return Err(err("skill_dir must not be a symlink or reparse point"));
    }
    Ok(resolved)
}

fn same_component(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}
fn path_within(candidate: &Path, root: &Path) -> bool {
    let mut c = candidate.components();
    for r in root.components() {
        match c.next() {
            Some(part) if same_component(part.as_os_str(), r.as_os_str()) => {}
            _ => return false,
        }
    }
    true
}

/// Returns the verified output directory, the output leaf name and the absolute output path.
fn validate_output_path(
    output: &Path,
    skill_root: &Path,
) -> Result<(VerifiedDir, String, PathBuf), ExportError> {
    let err = |m: &str| ExportError::new(ExportErrorKind::OutputPath, m);
    let abs = absolute_path(output).map_err(|_| err("output path is not a valid local path"))?;
    let name = abs
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| err("output path must name a file"))?
        .to_owned();
    let parent = abs
        .parent()
        .ok_or_else(|| err("output path must name a file"))?;
    match std::fs::symlink_metadata(&abs) {
        Ok(meta) if is_link_or_reparse(&meta) => {
            return Err(err("output path must not be a symlink or reparse point"));
        }
        Ok(meta) if meta.is_dir() => return Err(err("output path is an existing directory")),
        Ok(meta) if !meta.is_file() => return Err(err("output path is not a regular file")),
        _ => {}
    }
    // Resolve the nearest existing ancestor before creating anything, so a rejected output
    // inside the skill folder never creates directories there.
    let mut existing = parent.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        let Some(leaf) = existing.file_name().map(|s| s.to_owned()) else {
            return Err(err("output directory cannot be resolved"));
        };
        rest.push(leaf);
        if !existing.pop() {
            return Err(err("output directory cannot be resolved"));
        }
    }
    let mut resolved = existing
        .canonicalize()
        .map_err(|_| err("output directory cannot be resolved"))?;
    for leaf in rest.iter().rev() {
        resolved.push(leaf);
    }
    if path_within(&resolved, skill_root) {
        return Err(err("output path must not be inside skill_dir"));
    }
    std::fs::create_dir_all(&resolved).map_err(|_| err("output directory cannot be created"))?;
    let dir = open_verified_dir(&resolved)
        .map_err(|_| err("output directory must not contain a symlink or reparse point"))?;
    Ok((dir, name, abs))
}

fn safe_archive_name(name: &str) -> Result<(), ExportError> {
    let bad = name.is_empty()
        || name.starts_with('/')
        || name.contains(['\\', ':', '\0'])
        || name
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..");
    if bad {
        return Err(ExportError::new(
            ExportErrorKind::Archive,
            "unsafe archive entry name",
        ));
    }
    Ok(())
}

// ---- redaction -------------------------------------------------------------------------------

fn scrub_text(text: &str, home: Option<&str>) -> String {
    scrub_diagnostics_text_fail_closed(text, home)
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Key sensitivity comes from the shared redaction rules, as in the Python exporter.
/// Fails closed as `<redacted>` if redaction panics.
fn key_token(key: &str) -> Option<&'static str> {
    if key.trim().is_empty() {
        return None;
    }
    let probe = scrub_diagnostics_text_fail_closed(&format!("{key}: {SENSITIVE_KEY_PROBE}"), Some(""));
    if probe == REDACTED_UNAVAILABLE || probe.ends_with("<redacted>") {
        Some("<redacted>")
    } else if probe.ends_with("<session>") {
        Some("<session>")
    } else {
        None
    }
}

/// Redact a JSON value, sorting object keys; `count` grows by one per changed key or value.
/// Fails closed with `[REDACTED_UNAVAILABLE]` on any caught panic.
fn scrub_json(value: &Value, home: Option<&str>, count: &mut u64) -> Value {
    let mut local_count = *count;
    let out = scrub_diagnostics_value_fail_closed(|| {
        Ok::<Value, std::convert::Infallible>(scrub_json_inner(value, home, &mut local_count))
    });
    if out.as_str() == Some(REDACTED_UNAVAILABLE) {
        *count += 1;
    } else {
        *count = local_count;
    }
    out
}

fn scrub_json_inner(value: &Value, home: Option<&str>, count: &mut u64) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                let key = scrub_text(k, home);
                if key != *k {
                    *count += 1;
                }
                let out = match key_token(k) {
                    Some(t @ "<redacted>") if !v.is_null() => {
                        *count += 1;
                        Value::String(t.to_owned())
                    }
                    Some(t @ "<session>") if !v.is_null() && !v.is_object() && !v.is_array() => {
                        *count += 1;
                        Value::String(t.to_owned())
                    }
                    _ => scrub_json_inner(v, home, count),
                };
                sorted.insert(key, out);
            }
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| scrub_json_inner(v, home, count))
                .collect(),
        ),
        Value::String(s) => {
            let out = scrub_text(s, home);
            if out != *s {
                *count += 1;
            }
            Value::String(out)
        }
        other => other.clone(),
    }
}

fn sort_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<_, _> =
                map.iter().map(|(k, v)| (k.clone(), sort_keys(v))).collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

fn serialize_pretty(value: &Value) -> Vec<u8> {
    let mut out = serialize_diagnostics_json_fail_closed(&sort_keys(value), true).into_bytes();
    out.push(b'\n');
    out
}

fn included(
    source: &Source,
    format: &str,
    original: u64,
    bytes: &[u8],
    redactions: u64,
) -> EntryReport {
    EntryReport {
        format: Some(format.to_owned()),
        original_bytes: Some(original),
        included_bytes: Some(bytes.len() as u64),
        redacted: Some(true),
        redactions: Some(redactions),
        ..EntryReport::skipped(source, "included")
    }
}

fn collect_json(
    source: &Source,
    raw: &[u8],
    home: Option<&str>,
    parsed_status: &mut Option<Map<String, Value>>,
) -> (Vec<u8>, EntryReport) {
    let mut count = 0;
    let (bytes, format) = match std::str::from_utf8(raw)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    {
        Some(parsed) => {
            if source.dir == Some(DAEMON_DIR) && source.name == "status.json" {
                *parsed_status = parsed.as_object().cloned();
            }
            (
                serialize_pretty(&scrub_json(&parsed, home, &mut count)),
                "json",
            )
        }
        None => {
            let text = normalize_newlines(&String::from_utf8_lossy(raw));
            let out = scrub_text(&text, home);
            if out != text {
                count += 1;
            }
            (out.into_bytes(), "raw_text_fallback")
        }
    };
    let report = included(source, format, raw.len() as u64, &bytes, count);
    (bytes, report)
}

fn collect_text(
    source: &Source,
    raw: &[u8],
    home: Option<&str>,
    version_text: &mut Option<String>,
) -> (Vec<u8>, EntryReport) {
    let text = normalize_newlines(&String::from_utf8_lossy(raw));
    let scrubbed = scrub_text(&text, home);
    let count = u64::from(scrubbed != text);
    let cleaned = scrubbed.trim();
    if !cleaned.is_empty() {
        *version_text = Some(cleaned.to_owned());
    }
    let bytes = if cleaned.is_empty() {
        Vec::new()
    } else {
        format!("{cleaned}\n").into_bytes()
    };
    let report = included(source, "text", raw.len() as u64, &bytes, count);
    (bytes, report)
}

fn collect_tail(
    source: &Source,
    raw: &[u8],
    total_size: u64,
    max_lines: usize,
    home: Option<&str>,
) -> (Vec<u8>, EntryReport) {
    let truncated_head = (raw.len() as u64) < total_size;
    let text = normalize_newlines(&String::from_utf8_lossy(raw));
    let mut lines: Vec<&str> = text.lines().collect();
    if truncated_head && !lines.is_empty() {
        lines.remove(0);
    }
    let truncated_lines = lines.len() > max_lines;
    if truncated_lines {
        lines.drain(..lines.len() - max_lines);
    }
    let mut count = 0;
    let mut out: Vec<String> = Vec::new();
    // Plain-text private-key blocks span lines, so per-line redaction alone would leak the body.
    let mut in_pem = false;
    // Output index just past the last JSON event line: an END with no BEGIN in the window
    // (the tail started mid-key) redacts every plain-text line back to here.
    let mut plain_start = 0;
    for line in lines.into_iter().filter(|l| !l.trim().is_empty()) {
        let mut rest = line;
        if in_pem {
            let Some(end) = PEM_END.find(line) else {
                continue;
            };
            rest = &line[end.end()..];
        } else if let Ok(obj) = serde_json::from_str::<Value>(line) {
            let scrubbed = scrub_json(&obj, home, &mut count);
            out.push(serialize_diagnostics_json_fail_closed(&sort_keys(&scrubbed), false));
            if obj.is_object() || obj.is_array() {
                plain_start = out.len();
            }
            continue;
        } else if let Some(end) = orphan_pem_end(line) {
            out.truncate(plain_start);
            out.push(PEM_REDACTED.to_owned());
            count += 1;
            rest = &line[end..];
        }
        in_pem = opens_pem_block(rest);
        if rest.trim().is_empty() {
            continue;
        }
        let s = scrub_text(rest, home);
        if s != rest {
            count += 1;
        }
        out.push(s);
    }
    let bytes = if out.is_empty() {
        Vec::new()
    } else {
        format!("{}\n", out.join("\n")).into_bytes()
    };
    let mut report = included(source, "jsonl_tail", total_size, &bytes, count);
    report.included_lines = Some(out.len() as u64);
    report.truncated = Some(truncated_head || truncated_lines);
    (bytes, report)
}

/// Byte offset just past a PEM END marker that comes before any BEGIN marker on the line.
fn orphan_pem_end(line: &str) -> Option<usize> {
    let end = PEM_END.find(line)?;
    match PEM_BEGIN.find(line) {
        Some(begin) if begin.start() < end.start() => None,
        _ => Some(end.end()),
    }
}

/// True when the line's last PEM BEGIN marker has no END after it.
fn opens_pem_block(line: &str) -> bool {
    let Some(begin) = PEM_BEGIN.find_iter(line).last() else {
        return false;
    };
    PEM_END
        .find_iter(line)
        .last()
        .is_none_or(|end| end.start() < begin.start())
}

fn parse_stamp(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    let raw = raw.strip_suffix('Z').unwrap_or(raw);
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(raw, f).ok())
        .map(|n| n.and_utc())
}

/// Watcher liveness relative to the export stamp (so a fixed stamp gives a fixed bundle).
fn watcher_state(status: Option<&Map<String, Value>>, stamp: &str) -> &'static str {
    let (Some(st), Some(now)) = (status, parse_stamp(stamp)) else {
        return "unknown";
    };
    let Some(updated) = st
        .get("updated_at")
        .and_then(Value::as_str)
        .and_then(parse_stamp)
    else {
        return "unknown";
    };
    let age = (now - updated).num_milliseconds() as f64 / 1000.0;
    if age < 0.0 {
        return "unknown";
    }
    let interval = st
        .get("interval_s")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(WATCHER_DEFAULT_INTERVAL_S);
    let limit = (WATCHER_STALE_MULTIPLIER * interval.min(WATCHER_INTERVAL_CAP_S))
        .clamp(WATCHER_STALE_MIN_S, WATCHER_STALE_MAX_S);
    if age < limit {
        "running"
    } else {
        "not running"
    }
}

// ---- deterministic stored ZIP ----------------------------------------------------------------

#[derive(Default)]
struct HashingSink {
    bytes: Vec<u8>,
    hasher: Sha256,
}
impl io::Write for HashingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.hasher.update(buf);
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// Standard CRC-32 (IEEE 802.3, as used by ZIP).
pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| {
        CRC32_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

/// MS-DOS (time, date) words for [`ZIP_FIXED_DATE_TIME`].
pub fn dos_date_time() -> (u16, u16) {
    let (y, mo, d, h, mi, s) = ZIP_FIXED_DATE_TIME;
    let time = (u16::from(h) << 11) | (u16::from(mi) << 5) | (u16::from(s) / 2);
    let date = ((y - 1980) << 9) | (u16::from(mo) << 5) | u16::from(d);
    (time, date)
}

fn too_big() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "archive exceeds ZIP32 limits")
}

/// Write `members` as an uncompressed ZIP with sorted names and fixed metadata.
pub fn write_stored_zip(
    out: &mut impl io::Write,
    members: &BTreeMap<String, Vec<u8>>,
) -> io::Result<()> {
    let (time, date) = dos_date_time();
    let count = u16::try_from(members.len()).map_err(|_| too_big())?;
    let mut central = Vec::new();
    let mut offset: u32 = 0;
    for (name, data) in members {
        let name_len = u16::try_from(name.len()).map_err(|_| too_big())?;
        let size = u32::try_from(data.len()).map_err(|_| too_big())?;
        let crc = crc32(data);
        let flags: u16 = if name.is_ascii() { 0 } else { 0x0800 };
        let mut local = Vec::with_capacity(30 + name.len());
        local.extend_from_slice(&ZIP_LOCAL_SIG.to_le_bytes());
        for v in [ZIP_VERSION, flags, 0, time, date] {
            local.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, size, size] {
            local.extend_from_slice(&v.to_le_bytes());
        }
        local.extend_from_slice(&name_len.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(name.as_bytes());
        out.write_all(&local)?;
        out.write_all(data)?;

        central.extend_from_slice(&ZIP_CENTRAL_SIG.to_le_bytes());
        for v in [
            (ZIP_UNIX_SYSTEM << 8) | ZIP_VERSION,
            ZIP_VERSION,
            flags,
            0,
            time,
            date,
        ] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, size, size] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        for v in [name_len, 0, 0, 0, 0] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        central.extend_from_slice(&ZIP_EXTERNAL_ATTR.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());

        let advance = u32::try_from(local.len() + data.len()).map_err(|_| too_big())?;
        offset = offset.checked_add(advance).ok_or_else(too_big)?;
    }
    let central_len = u32::try_from(central.len()).map_err(|_| too_big())?;
    offset.checked_add(central_len).ok_or_else(too_big)?;
    out.write_all(&central)?;
    let mut end = Vec::with_capacity(22);
    end.extend_from_slice(&ZIP_END_SIG.to_le_bytes());
    for v in [0u16, 0, count, count] {
        end.extend_from_slice(&v.to_le_bytes());
    }
    end.extend_from_slice(&central_len.to_le_bytes());
    end.extend_from_slice(&offset.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    out.write_all(&end)
}
