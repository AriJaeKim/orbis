//! `fleet-watch diagnostics [--json] [--export PATH] [--skill-dir DIR]`
//!
//! Manual, read-only, redacted diagnostics inspector and deterministic `.zip` bundle exporter.
//! Every run also checks the daemon's SQLite databases for damage. An export path that ends
//! in `.sqlite` gets a copy of the local trace database instead of the bundle. That copy
//! holds only timings, counts and fixed labels.
//! Optional read-only local trace view. No network calls or Python/Tkinter dependencies.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[cfg(windows)]
use caseless::default_case_fold_str;
use chrono::{DateTime, FixedOffset, Utc};
use fw_core::coach_sqlite::{self, Health};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::json_strict;
use crate::path_safety::{self, ReadErrorKind};
use crate::redact;
use crate::status;
use crate::zip_writer;

pub const DIAGNOSTICS_SCHEMA: &str = "fleet-watch-diagnostics-v1";
pub const METADATA_SCHEMA: &str = "fleet-watch-diagnostics-metadata-v1";
pub const DIAGNOSTICS_SCHEMA_VERSION: u32 = 1;

pub const DEFAULT_MAX_FILE_BYTES: usize = 256 * 1024;
pub const DEFAULT_EVENTS_TAIL_BYTES: usize = 64 * 1024;
pub const DEFAULT_EVENTS_TAIL_LINES: usize = 100;
const MAX_VERSION_FILE_BYTES: usize = 256;

const JSON_SOURCES: &[(&str, &str)] = &[
    ("config.json", "files/config.json"),
    ("daemon/status.json", "files/daemon/status.json"),
    ("daemon/install.json", "files/daemon/install.json"),
];
const TAIL_SOURCES: &[(&str, &str)] = &[("daemon/events.jsonl", "files/daemon/events.jsonl")];
const TEXT_SOURCES: &[(&str, &str)] = &[("VERSION", "files/VERSION")];
const TRACE_DB: &str = "daemon/telemetry.sqlite";
const SQLITE_STORES: &[&str] = &[
    TRACE_DB,
    "daemon/analytics.sqlite3",
    "daemon/backlog.sqlite3",
    "daemon/completion-outbox.sqlite3",
    "daemon/execution-unknown.sqlite3",
    "daemon/token-economics-rates.sqlite3",
    "daemon/usage-scan-cache-v2.sqlite3",
    "daemon/ledger_scan_cache.sqlite3",
    "daemon/delivery-obligations.sqlite3",
    "daemon/prompt-turns.sqlite3",
    "daemon/provider-outages.sqlite3",
    "daemon/schedule-state.sqlite3",
    "daemon/trace-history.sqlite3",
    "daemon/index/binary_compact.sqlite3",
    "daemon/index/docs.sqlite3",
    "daemon/index/symbols.sqlite3",
];
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(500);
/// Per database. A larger one is reported as unchecked.
const QUICK_CHECK_BUDGET: Duration = Duration::from_millis(150);
/// A copy must be checked in full before it is handed over.
const SNAPSHOT_CHECK_BUDGET: Duration = Duration::from_secs(30);

pub struct DiagnosticsConfig {
    pub max_file_bytes: usize,
    pub max_tail_bytes: usize,
    pub max_tail_lines: usize,
}

impl Default for DiagnosticsConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_tail_bytes: DEFAULT_EVENTS_TAIL_BYTES,
            max_tail_lines: DEFAULT_EVENTS_TAIL_LINES,
        }
    }
}

pub struct DiagnosticsOutcome {
    pub exit_code: i32,
    pub json_output: Value,
    pub text_output: String,
}

struct TraceRow {
    id: i64,
    parent: Option<i64>,
    op: String,
    start: i64,
    duration: u32,
    failed: bool,
}

/// Reject untrusted labels and never echo SQLite errors or user paths.
pub fn render_trace(dir: &Path, selector: &str) -> Result<String, &'static str> {
    const ERROR: &str = "local trace unavailable";
    let id = match selector {
        "latest" => None,
        value => Some(
            value
                .parse::<i64>()
                .map_err(|_| "expected a trace ID or latest")?,
        ),
    };
    if dir.to_string_lossy().starts_with(r"\\") || dir.to_string_lossy().starts_with("//") {
        return Err(ERROR);
    }
    let path = dir.join(TRACE_DB);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let file = path.with_file_name(format!("telemetry.sqlite{suffix}"));
        let (_, exists) = path_safety::prepare_safe_path(&file, false).map_err(|_| ERROR)?;
        if (suffix.is_empty() || exists) && !file.is_file() {
            return Err(ERROR);
        }
    }
    let db = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| ERROR)?;
    db.execute_batch("PRAGMA trusted_schema=OFF")
        .and_then(|()| db.busy_timeout(SQLITE_BUSY_TIMEOUT))
        .map_err(|_| ERROR)?;
    let mut query=db.prepare("SELECT trace,id,parent,op,start_ms,duration_ms,failed FROM spans
         WHERE trace=coalesce(?1,(SELECT trace FROM spans ORDER BY start_ms DESC,rowid DESC LIMIT 1))
         ORDER BY start_ms,id LIMIT 513").map_err(|_|ERROR)?;
    let rows = query
        .query_map([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                TraceRow {
                    id: r.get(1)?,
                    parent: r.get(2)?,
                    op: r.get(3)?,
                    start: r.get(4)?,
                    duration: r.get(5)?,
                    failed: r.get(6)?,
                },
            ))
        })
        .map_err(|_| ERROR)?;
    let mut spans = Vec::new();
    let mut trace = None;
    for row in rows {
        let (key, span) = row.map_err(|_| ERROR)?;
        if span.start < 0 || !matches!(span.op.as_str(), "heartbeat" | "poll" | "meter" | "model") {
            return Err(ERROR);
        }
        trace = Some(key);
        spans.push(span);
    }
    if spans.len() > 512 {
        return Err("trace exceeds 512 spans");
    }
    let trace = trace.ok_or("trace not found")?;
    let mut output = format!("Trace {trace}\n");
    let origin = spans[0].start;
    let mut children = BTreeMap::new();
    for span in &spans {
        children
            .entry(span.parent)
            .or_insert_with(Vec::new)
            .push(span);
    }
    // Treat missing parents as roots. A second pass covers cycles without recursion.
    let ids: std::collections::BTreeSet<_> = spans.iter().map(|s| s.id).collect();
    let mut seen = std::collections::BTreeSet::new();
    for root in spans
        .iter()
        .filter(|s| s.parent.is_none_or(|p| !ids.contains(&p)))
        .chain(&spans)
    {
        let mut stack = vec![(root, 0)];
        while let Some((span, depth)) = stack.pop() {
            if !seen.insert(span.id) {
                continue;
            }
            let marker = if span.failed { "ERR" } else { "OK" };
            output.push_str(&format!(
                "{}+- [{}] {} #{} +{}ms {}ms\n",
                "  ".repeat(depth),
                marker,
                span.op,
                span.id,
                span.start - origin,
                span.duration
            ));
            if let Some(nodes) = children.get(&Some(span.id)) {
                stack.extend(nodes.iter().rev().map(|&child| (child, depth + 1)));
            }
        }
    }
    Ok(output)
}

fn map_read_state(kind: ReadErrorKind) -> &'static str {
    match kind {
        ReadErrorKind::Missing => "missing",
        ReadErrorKind::UnsafePath => "skipped_unsafe_path",
        ReadErrorKind::TooLarge => "skipped_too_large",
        ReadErrorKind::Unreadable => "skipped_unreadable",
        ReadErrorKind::ChangedDuringRead => "skipped_changed",
    }
}

fn serialize_pretty_sorted(value: &Value) -> Vec<u8> {
    let mut s = json_strict::to_pretty_sorted_json(value).unwrap_or_else(|_| "{}".to_owned());
    s.push('\n');
    s.into_bytes()
}

fn scrub_jsonl_tail(raw: &[u8], truncated_head: bool, max_lines: usize) -> (Vec<u8>, usize, bool) {
    let decoded = String::from_utf8_lossy(raw);
    let mut lines: Vec<&str> = decoded.lines().collect();
    if truncated_head && !lines.is_empty() {
        lines.remove(0);
    }
    let truncated_lines = lines.len() > max_lines;
    if truncated_lines {
        let drop_n = lines.len() - max_lines;
        lines.drain(0..drop_n);
    }
    let mut out_lines = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(val) = json_strict::parse_strict(line.as_bytes()) {
            let scrubbed = redact::scrub_json_value(&val, None);
            if let Ok(compact) = json_strict::to_canonical_json_bytes(&scrubbed) {
                if let Ok(text) = String::from_utf8(compact) {
                    out_lines.push(text);
                    continue;
                }
            }
        }
        // Unquoted paths redact through end of line because names may contain
        // spaces. The scrubber also masks high-entropy tokens of 32+ characters.
        let text = redact::scrub(line, None);
        out_lines
            .push(fw_core::feedback_scrub::scrub_feedback_fail_closed(&text, &[], usize::MAX).text);
    }
    let count = out_lines.len();
    let text = if out_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", out_lines.join("\n"))
    };
    (text.into_bytes(), count, truncated_head || truncated_lines)
}

static EXPORT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
fn path_component_eq(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    use std::path::{Component, Prefix};
    match (a, b) {
        (Component::Prefix(pa), Component::Prefix(pb)) => match (pa.kind(), pb.kind()) {
            (
                Prefix::Disk(da) | Prefix::VerbatimDisk(da),
                Prefix::Disk(db) | Prefix::VerbatimDisk(db),
            ) => da.eq_ignore_ascii_case(&db),
            _ => {
                default_case_fold_str(&pa.as_os_str().to_string_lossy())
                    == default_case_fold_str(&pb.as_os_str().to_string_lossy())
            }
        },
        (Component::RootDir, Component::RootDir)
        | (Component::CurDir, Component::CurDir)
        | (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(na), Component::Normal(nb)) => {
            default_case_fold_str(&na.to_string_lossy())
                == default_case_fold_str(&nb.to_string_lossy())
        }
        _ => false,
    }
}

fn path_is_within(candidate: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut root_iter = root.components();
        let Some(first_root) = root_iter.next() else {
            return false;
        };
        let mut cand_iter = candidate.components();
        match cand_iter.next() {
            Some(first_cand) if path_component_eq(first_cand, first_root) => {}
            _ => return false,
        }
        for root_comp in root_iter {
            match cand_iter.next() {
                Some(cand_comp) if path_component_eq(cand_comp, root_comp) => {}
                _ => return false,
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        candidate.starts_with(root)
    }
}

fn canonicalize_nearest_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = path;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::canonicalize(cur) {
            Ok(mut resolved) => {
                for part in tail.into_iter().rev() {
                    resolved.push(part);
                }
                return Some(resolved);
            }
            Err(_) => {
                let name = cur.file_name()?.to_os_string();
                tail.push(name);
                cur = cur.parent()?;
            }
        }
    }
}

fn validate_export_path(output_path: &Path, skill_root: &Path) -> Result<PathBuf, String> {
    let (abs_out, exists) = path_safety::prepare_safe_path(output_path, false).map_err(|e| match e {
        ReadErrorKind::UnsafePath => "output path must not be a symlink, reparse point, or device path".to_owned(),
        _ => "output path is unreadable".to_owned(),
    })?;
    if exists && fs::symlink_metadata(&abs_out).is_ok_and(|m| m.is_dir()) {
        return Err("output path is an existing directory".to_owned());
    }
    if path_is_within(&abs_out, skill_root) {
        return Err("output path must not be inside skill_dir".to_owned());
    }
    if let Ok(resolved_skill) = fs::canonicalize(skill_root) {
        let resolved_out = canonicalize_nearest_ancestor(&abs_out)
            .ok_or_else(|| "output path has no existing ancestor".to_owned())?;
        if path_is_within(&resolved_out, &resolved_skill) {
            return Err("output path must not be inside skill_dir".to_owned());
        }
    }
    Ok(abs_out)
}

#[cfg(windows)]
pub(crate) fn replace_file_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};

    let src_wide: Vec<u16> = src.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let dst_wide: Vec<u16> = dst.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `src_wide` and `dst_wide` are valid NUL-terminated UTF-16 buffers for the duration of the call.
    let ok = unsafe { MoveFileExW(src_wide.as_ptr(), dst_wide.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn replace_file_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::rename(src, dst)
}

fn create_exclusive_tmp(parent: &Path, prefix: &str) -> Result<(PathBuf, File), std::io::Error> {
    let pid = std::process::id();
    let stamp = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let mut last_err = None;
    for _ in 0..8 {
        let seq = EXPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!("{prefix}-{pid}-{stamp}-{seq}.tmp.zip");
        let candidate = parent.join(tmp_name);
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.write(true).create_new(true).open(&candidate) {
            Ok(f) => return Ok((candidate, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "temporary export file already exists",
        )
    }))
}

/// Open one of the daemon's databases read-only. `Err` is its status in the report.
fn open_store(root: &Path, rel_path: &str) -> Result<Connection, &'static str> {
    let path = match path_safety::prepare_safe_path(&root.join(rel_path), false) {
        Ok((path, true)) => path,
        Ok((_, false)) => return Err("missing"),
        Err(kind) => return Err(map_read_state(kind)),
    };
    let unreadable = |_| map_read_state(ReadErrorKind::Unreadable);
    let db = coach_sqlite::open(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(unreadable)?;
    db.busy_timeout(SQLITE_BUSY_TIMEOUT).map_err(unreadable)?;
    Ok(db)
}

fn sqlite_health(root: &Path) -> Vec<Value> {
    let check = |rel_path: &str| {
        let mut db = match open_store(root, rel_path) {
            Ok(db) => db,
            Err(status) => return status,
        };
        match coach_sqlite::quick_check(&mut db, QUICK_CHECK_BUDGET) {
            Ok(Health::Healthy) => "healthy",
            Ok(Health::Damaged) => "damaged",
            Ok(Health::Unchecked) => "unchecked",
            Err(_) => map_read_state(ReadErrorKind::Unreadable),
        }
    };
    let row = |rel_path: &&str| json!({"source": rel_path, "status": check(rel_path)});
    SQLITE_STORES.iter().map(row).collect()
}

/// Copy the trace database without blocking the daemon, check the copy, then move it into
/// place. Returns the copy's bytes.
fn export_snapshot(root: &Path, output_path: &Path) -> Result<Vec<u8>, String> {
    let db = open_store(root, TRACE_DB).map_err(|status| format!("trace database: {status}"))?;
    let (tmp_path, file) = create_export_tmp(output_path)?;
    // SQLite fills the empty file, which keeps its owner-only permissions.
    drop(file);
    let copy = || -> rusqlite::Result<Health> {
        db.execute("VACUUM INTO ?1", [tmp_path.to_string_lossy()])?;
        let mut copy = coach_sqlite::open(&tmp_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        coach_sqlite::quick_check(&mut copy, SNAPSHOT_CHECK_BUDGET)
    };
    let bytes = match copy() {
        Ok(Health::Healthy) => fs::read(&tmp_path).map_err(|e| e.to_string()),
        Ok(_) => Err("the copy did not pass its integrity check".to_owned()),
        Err(e) => Err(e.to_string()),
    };
    match bytes {
        Ok(bytes) => finalize_export(&tmp_path, output_path).map(|()| bytes),
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            Err(format!("cannot copy the trace database: {e}"))
        }
    }
}

fn run_snapshot_export(root: &Path, output_path: &Path) -> DiagnosticsOutcome {
    let bytes = match export_snapshot(root, output_path) {
        Ok(bytes) => bytes,
        Err(msg) => return fail_closed_diagnostics(&msg),
    };
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let output = output_path.to_string_lossy();
    DiagnosticsOutcome {
        exit_code: 0,
        json_output: json!({
            "ok": true,
            "schema": DIAGNOSTICS_SCHEMA,
            "schema_version": DIAGNOSTICS_SCHEMA_VERSION,
            "exported": true,
            "source": TRACE_DB,
            "output": output,
            "snapshot_bytes": bytes.len(),
            "sha256": sha256,
        }),
        text_output: format!("Trace database copy: {output}\nSize: {} bytes\nSHA256: {sha256}", bytes.len()),
    }
}

fn create_export_tmp(output_path: &Path) -> Result<(PathBuf, File), String> {
    let parent = output_path
        .parent()
        .ok_or_else(|| "output path has no parent directory".to_owned())?;
    fs::create_dir_all(parent).map_err(|e| format!("cannot create output directory: {e}"))?;
    create_exclusive_tmp(parent, ".diagnostics-export")
        .map_err(|e| format!("cannot write diagnostics archive: {e}"))
}

fn write_atomic_zip(output_path: &Path, data: &[u8]) -> Result<(), String> {
    let (tmp_path, mut f) = create_export_tmp(output_path)?;

    let write_res = (|| -> Result<(), std::io::Error> {
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    drop(f);

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("cannot write diagnostics archive: {e}"));
    }
    finalize_export(&tmp_path, output_path)
}

/// Move a finished file into place, or delete it.
fn finalize_export(tmp_path: &Path, output_path: &Path) -> Result<(), String> {
    match path_safety::is_reparse_or_symlink(output_path) {
        Ok(true) => {
            let _ = fs::remove_file(tmp_path);
            return Err("output path became an unsafe reparse point".to_owned());
        }
        Ok(false) | Err(ReadErrorKind::Missing) => {}
        Err(_) => {
            let _ = fs::remove_file(tmp_path);
            return Err("output path is unreadable".to_owned());
        }
    }

    if let Err(e) = replace_file_atomic(tmp_path, output_path) {
        let _ = fs::remove_file(tmp_path);
        return Err(format!("cannot finalize diagnostics archive: {e}"));
    }
    Ok(())
}

fn fail_closed_diagnostics(message: &str) -> DiagnosticsOutcome {
    let scrubbed = redact::scrub(message, None);
    DiagnosticsOutcome {
        exit_code: crate::EXIT_RUNTIME,
        json_output: json!({
            "ok": false,
            "schema": DIAGNOSTICS_SCHEMA,
            "schema_version": DIAGNOSTICS_SCHEMA_VERSION,
            "error": scrubbed,
        }),
        text_output: format!("fleet-watch diagnostics: {scrubbed}"),
    }
}

pub fn run_diagnostics(
    skill_dir: &Path,
    export_path: Option<&Path>,
    now_fixed: DateTime<FixedOffset>,
    cfg: &DiagnosticsConfig,
) -> DiagnosticsOutcome {
    if cfg.max_file_bytes == 0 || cfg.max_tail_bytes == 0 || cfg.max_tail_lines == 0 {
        return fail_closed_diagnostics("diagnostics size and line limits must be positive");
    }

    let safe_root = match path_safety::prepare_safe_path(skill_dir, true) {
        Ok((root, true)) => root,
        Ok((_, false)) | Err(ReadErrorKind::Missing) => {
            return fail_closed_diagnostics("skill_dir does not exist");
        }
        Err(ReadErrorKind::UnsafePath) => {
            return fail_closed_diagnostics("skill_dir must not be a symlink, reparse point, or device path");
        }
        Err(_) => {
            return fail_closed_diagnostics("skill_dir is unreadable");
        }
    };

    let validated_export = match export_path {
        Some(p) => match validate_export_path(p, &safe_root) {
            Ok(valid) => Some(valid),
            Err(msg) => return DiagnosticsOutcome { exit_code: crate::EXIT_REFUSED, ..fail_closed_diagnostics(&msg) },
        },
        None => None,
    };
    if let Some(path) = validated_export.as_deref() {
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("sqlite")) {
            return run_snapshot_export(&safe_root, path);
        }
    }

    let stamp = now_fixed.to_rfc3339();
    let now_utc = now_fixed.with_timezone(&Utc);

    let mut members: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut entries: Vec<Value> = Vec::new();
    let mut parsed_status: Option<Map<String, Value>> = None;
    let mut version_text: Option<String> = None;

    for (rel_path, arcname) in JSON_SOURCES {
        let target = safe_root.join(rel_path);
        let raw = match path_safety::read_bytes_safe(&target, Some(&safe_root), cfg.max_file_bytes) {
            Ok(b) => b,
            Err(kind) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": map_read_state(kind),
                }));
                continue;
            }
        };
        let (scrubbed_bytes, parse_note) = match json_strict::parse_strict(&raw) {
            Ok(val) => {
                if *rel_path == "daemon/status.json" {
                    if let Value::Object(ref m) = val {
                        parsed_status = Some(m.clone());
                    }
                }
                let scrubbed_obj = redact::scrub_json_value(&val, None);
                (serialize_pretty_sorted(&scrubbed_obj), "json")
            }
            Err(_) => {
                let text = redact::scrub(&String::from_utf8_lossy(&raw), None);
                (text.into_bytes(), "raw_text_fallback")
            }
        };
        let included_bytes = scrubbed_bytes.len();
        members.insert((*arcname).to_owned(), scrubbed_bytes);
        entries.push(json!({
            "source": rel_path,
            "archive_path": arcname,
            "status": "included",
            "format": parse_note,
            "original_bytes": raw.len(),
            "included_bytes": included_bytes,
            "redacted": true,
        }));
    }

    for (rel_path, arcname) in TAIL_SOURCES {
        let target = safe_root.join(rel_path);
        let tail = match path_safety::read_tail_bytes_safe(&target, &safe_root, cfg.max_tail_bytes) {
            Ok(t) => t,
            Err(kind) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": map_read_state(kind),
                }));
                continue;
            }
        };
        let (scrubbed_bytes, line_count, truncated) =
            scrub_jsonl_tail(&tail.bytes, tail.truncated_head, cfg.max_tail_lines);
        let included_bytes = scrubbed_bytes.len();
        members.insert((*arcname).to_owned(), scrubbed_bytes);
        entries.push(json!({
            "source": rel_path,
            "archive_path": arcname,
            "status": "included",
            "format": "jsonl_tail",
            "original_bytes": tail.total_size,
            "included_bytes": included_bytes,
            "included_lines": line_count,
            "truncated": truncated,
            "redacted": true,
        }));
    }

    for (rel_path, arcname) in TEXT_SOURCES {
        let target = safe_root.join(rel_path);
        let raw = match path_safety::read_bytes_safe(&target, Some(&safe_root), MAX_VERSION_FILE_BYTES) {
            Ok(b) => b,
            Err(kind) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": map_read_state(kind),
                }));
                continue;
            }
        };
        let cleaned = redact::scrub(&String::from_utf8_lossy(&raw), None).trim().to_owned();
        if *rel_path == "VERSION" && !cleaned.is_empty() {
            version_text = Some(cleaned.clone());
        }
        let scrubbed_bytes = if cleaned.is_empty() {
            Vec::new()
        } else {
            format!("{cleaned}\n").into_bytes()
        };
        let included_bytes = scrubbed_bytes.len();
        members.insert((*arcname).to_owned(), scrubbed_bytes);
        entries.push(json!({
            "source": rel_path,
            "archive_path": arcname,
            "status": "included",
            "format": "text",
            "original_bytes": raw.len(),
            "included_bytes": included_bytes,
            "redacted": true,
        }));
    }

    if version_text.is_none() {
        if let Some(ref st) = parsed_status {
            if let Some(v) = st.get("version").and_then(Value::as_str).map(str::trim) {
                if !v.is_empty() {
                    version_text = Some(redact::scrub(v, None));
                }
            }
        }
    }

    let watcher = status::watcher_state(parsed_status.as_ref(), now_utc);
    let metadata = redact::scrub_json_value(
        &json!({
            "schema": METADATA_SCHEMA,
            "exported_at": stamp,
            "telemetry": "disabled",
            "fleet_watch_version": version_text.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned()),
            "watcher_state": watcher,
            "runtime": {
                "engine": "rust",
                "binary": "fleet-watch",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "os": {
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH, "architecture": fw_core::windows_host::architecture(),
                "family": std::env::consts::FAMILY,
            },
        }),
        None,
    );
    members.insert("metadata.json".to_owned(), serialize_pretty_sorted(&metadata));

    let scrubbed_skill = redact::scrub_paths(&safe_root.to_string_lossy(), None);
    let sqlite_health = sqlite_health(&safe_root);
    let count = |status: &str| sqlite_health.iter().filter(|row| row["status"] == status).count();
    let sqlite_line = format!(
        "SQLite: {} healthy | {} damaged | {} unreadable | {} too large to check",
        count("healthy"),
        count("damaged"),
        count(map_read_state(ReadErrorKind::Unreadable)),
        count("unchecked")
    );
    let manifest = json!({
        "schema": DIAGNOSTICS_SCHEMA,
        "exported_at": stamp,
        "telemetry": "disabled",
        "read_only": true,
        "skill_dir": scrubbed_skill,
        "limits": {
            "max_file_bytes": cfg.max_file_bytes,
            "max_tail_bytes": cfg.max_tail_bytes,
            "max_tail_lines": cfg.max_tail_lines,
        },
        "entries": entries,
        "sqlite_health": sqlite_health,
    });
    members.insert("manifest.json".to_owned(), serialize_pretty_sorted(&manifest));

    let included_count = entries.iter().filter(|e| e["status"] == "included").count();
    let missing_count = entries.iter().filter(|e| e["status"] == "missing").count();
    let skipped_count = entries
        .iter()
        .filter(|e| e["status"].as_str().is_some_and(|s| s.starts_with("skipped_")))
        .count();

    if let Some(out_path) = validated_export {
        let zip_bytes = match zip_writer::build_deterministic_zip(&members) {
            Ok(z) => z,
            Err(e) => return fail_closed_diagnostics(&format!("failed to build zip archive: {e}")),
        };
        if let Err(msg) = write_atomic_zip(&out_path, &zip_bytes) {
            return fail_closed_diagnostics(&msg);
        }
        let sha256 = hex::encode(Sha256::digest(&zip_bytes));
        let out_str = out_path.to_string_lossy().to_string();
        let json_output = json!({
            "ok": true,
            "schema": DIAGNOSTICS_SCHEMA,
            "schema_version": DIAGNOSTICS_SCHEMA_VERSION,
            "exported": true,
            "output": out_str,
            "zip_bytes": zip_bytes.len(),
            "sha256": sha256,
            "included_count": included_count,
            "missing_count": missing_count,
            "skipped_count": skipped_count,
            "entries": entries,
            "sqlite_health": sqlite_health,
        });
        let text_output = format!(
            "Diagnostics bundle: {out_str}\nIncluded: {included_count} | Skipped: {skipped_count} | Missing: {missing_count} | Size: {} bytes\nSHA256: {sha256}\n{sqlite_line}",
            zip_bytes.len()
        );
        DiagnosticsOutcome {
            exit_code: 0,
            json_output,
            text_output,
        }
    } else {
        let json_output = json!({
            "ok": true,
            "schema": DIAGNOSTICS_SCHEMA,
            "schema_version": DIAGNOSTICS_SCHEMA_VERSION,
            "exported": false,
            "telemetry": "disabled",
            "read_only": true,
            "skill_dir": scrubbed_skill,
            "watcher_state": watcher,
            "included_count": included_count,
            "missing_count": missing_count,
            "skipped_count": skipped_count,
            "entries": entries,
            "sqlite_health": sqlite_health,
            "metadata": metadata,
        });
        let text_output = format!(
            "Diagnostics summary (read-only, telemetry disabled)\nWatcher: {watcher} | Included: {included_count} | Skipped: {skipped_count} | Missing: {missing_count}\n{sqlite_line}"
        );
        DiagnosticsOutcome {
            exit_code: 0,
            json_output,
            text_output,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_masks_typed_password_in_text_and_json_events() {
        let field = r#"field password: CONCEALED = "my-secret-value""#;
        let events = format!("{field}\n{}\n", json!({"note": field}));
        let (bytes, count, cut) = scrub_jsonl_tail(events.as_bytes(), false, 2);
        assert_eq!((count, cut), (2, false));
        let output = String::from_utf8(bytes).unwrap();
        for line in output.lines() {
            assert!(line.contains("field password"));
            assert!(line.contains("<redacted>"));
            assert!(!line.contains("my-secret-value"));
        }
    }

    #[test]
    fn malformed_event_scrubs_quoted_path_and_preserves_adjacent_json() {
        let prefix = "event ".repeat(60);
        let input = format!("{prefix}'/tmp/private/a.log' ops@example.com done\n{{\"id\":1}}\n");
        let (bytes, count, cut) = scrub_jsonl_tail(input.as_bytes(), false, 2);
        assert_eq!((count, cut), (2, false));
        let output = String::from_utf8(bytes).unwrap();
        assert_eq!(output, format!("{prefix}'[redacted]' <email> done\n{{\"id\":1}}\n"));
    }

    #[test]
    fn malformed_event_redacts_unquoted_path_through_end_of_line() {
        let input = b"open /var/log/orbis/x.log failed: EACCES (code 13)\n";
        let (bytes, _, _) = scrub_jsonl_tail(input, false, 1);
        assert_eq!(bytes, b"open [redacted]\n");
    }

    #[test]
    fn trace_cli_orders_children_and_rejects_untrusted_labels() {
        let td = DiagTestDir::new("trace");
        let dir = td.path.join("daemon");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("telemetry.sqlite");
        assert!(render_trace(&td.path, "latest").is_err());
        assert!(!path.exists());
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE spans(trace,id,parent,op,start_ms,duration_ms,failed);
            INSERT INTO spans VALUES (7,3,1,'model',12,4,1),(7,1,NULL,'poll',10,6,0),
             (7,2,1,'meter',12,3,0),(4,1,NULL,'heartbeat',1,1,0);",
        )
        .unwrap();
        let expected="Trace 7\n+- [OK] poll #1 +0ms 6ms\n  +- [OK] meter #2 +2ms 3ms\n  +- [ERR] model #3 +2ms 4ms\n";
        assert_eq!(render_trace(&td.path, "7").unwrap(), expected);
        let mut args = vec![
            "diagnostics".into(),
            "--trace".into(),
            "latest".into(),
            "--skill-dir".into(),
            td.path.display().to_string(),
        ];
        assert_eq!(crate::run_args(&args).stdout, expected);
        args.push("--json".into());
        assert_ne!(crate::run_args(&args).exit_code, 0);
        args.pop();
        args.extend([
            "--export".into(),
            td.path.join("export.zip").display().to_string(),
        ]);
        assert_ne!(crate::run_args(&args).exit_code, 0);
        assert!(!td.path.join("export.zip").exists());
        db.execute_batch("UPDATE spans SET op='private prompt' WHERE trace=7")
            .unwrap();
        assert_eq!(render_trace(&td.path, "7"), Err("local trace unavailable"));
        assert_eq!(
            render_trace(&td.path, "4").unwrap(),
            "Trace 4\n+- [OK] heartbeat #1 +0ms 1ms\n"
        );
    }

    static DIAG_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct DiagTestDir {
        path: PathBuf,
    }

    impl DiagTestDir {
        fn new(label: &str) -> Self {
            let seq = DIAG_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "fw-diag-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create diag test dir");
            Self { path }
        }
    }

    impl Drop for DiagTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn validate_export_path_rejects_nested_nonexistent_and_case_variants_inside_skill_dir() {
        let td = DiagTestDir::new("contain");
        let skill = td.path.join("SkillDir");
        fs::create_dir_all(&skill).unwrap();

        // Non-existent nested subdirectories inside skill_dir must be rejected.
        let nested = skill.join("new_sub").join("deeper").join("bundle.zip");
        let err = validate_export_path(&nested, &skill).unwrap_err();
        assert!(err.contains("inside skill_dir"), "unexpected error: {err}");

        // Sibling with shared prefix must be allowed even when parent does not exist yet.
        let sibling = td.path.join("SkillDirOther").join("nested").join("bundle.zip");
        assert!(validate_export_path(&sibling, &skill).is_ok());

        #[cfg(windows)]
        {
            let upper_skill = PathBuf::from(skill.to_string_lossy().to_ascii_uppercase());
            let lower_skill = PathBuf::from(skill.to_string_lossy().to_ascii_lowercase());

            let upper_nested = upper_skill.join("MissingSub").join("out.zip");
            let err_upper = validate_export_path(&upper_nested, &skill).unwrap_err();
            assert!(
                err_upper.contains("inside skill_dir"),
                "uppercase variant should be rejected: {err_upper}"
            );

            let lower_nested = lower_skill.join("missing_sub").join("out.zip");
            let err_lower = validate_export_path(&lower_nested, &upper_skill).unwrap_err();
            assert!(
                err_lower.contains("inside skill_dir"),
                "lowercase variant should be rejected: {err_lower}"
            );
        }
    }

    fn diagnose(td: &DiagTestDir, export: Option<&Path>) -> DiagnosticsOutcome {
        let now = DateTime::parse_from_rfc3339("2026-12-25T00:00:00+00:00").unwrap();
        run_diagnostics(&td.path, export, now, &DiagnosticsConfig::default())
    }

    /// A write connection to a new database with `rows` rows of 2 KB, kept in WAL mode.
    fn seed_db(path: &Path, rows: i64) -> Connection {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
        let db = coach_sqlite::open(path, flags).unwrap();
        coach_sqlite::enable_wal(&db, Duration::ZERO).unwrap();
        db.execute_batch("CREATE TABLE spans(x)").unwrap();
        db.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
             INSERT INTO spans SELECT randomblob(2000) FROM n",
            [rows],
        )
        .unwrap();
        db
    }

    #[test]
    fn diagnostics_reports_healthy_damaged_and_missing_databases() {
        let td = DiagTestDir::new("health");
        let healthy = seed_db(&td.path.join(TRACE_DB), 10);
        let damaged = td.path.join("daemon/backlog.sqlite3");
        drop(seed_db(&damaged, 200));
        let mut bytes = fs::read(&damaged).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle..middle + 8192].fill(0xA5);
        fs::write(&damaged, bytes).unwrap();

        let outcome = diagnose(&td, None);
        assert_eq!(outcome.exit_code, 0);
        let rows = outcome.json_output["sqlite_health"].as_array().unwrap();
        assert_eq!(rows.len(), SQLITE_STORES.len());
        let status = |rel: &str| rows.iter().find(|row| row["source"] == rel).unwrap()["status"].clone();
        assert_eq!(status(TRACE_DB), "healthy");
        assert_eq!(status("daemon/backlog.sqlite3"), "damaged");
        assert_eq!(status("daemon/analytics.sqlite3"), "missing");
        assert_eq!(status("daemon/completion-outbox.sqlite3"), "missing");
        assert_eq!(status("daemon/execution-unknown.sqlite3"), "missing");
        assert_eq!(status("daemon/token-economics-rates.sqlite3"), "missing");
        assert_eq!(status("daemon/usage-scan-cache-v2.sqlite3"), "missing");
        assert_eq!(status("daemon/ledger_scan_cache.sqlite3"), "missing");
        assert!(outcome.text_output.contains("SQLite: 1 healthy | 1 damaged"));
        drop(healthy);
    }

    #[test]
    fn sqlite_export_copies_the_trace_database_while_it_is_being_written() {
        let td = DiagTestDir::new("snapshot-src");
        let out = DiagTestDir::new("snapshot-out");
        // The quote would break a path pasted into the SQL text.
        let target = out.path.join("it's a copy.sqlite");
        assert_eq!(diagnose(&td, Some(&target)).exit_code, crate::EXIT_RUNTIME);
        assert!(!target.exists());

        let writer = seed_db(&td.path.join(TRACE_DB), 50);
        writer.execute_batch("BEGIN IMMEDIATE; INSERT INTO spans VALUES('uncommitted')").unwrap();
        for _ in 0..2 {
            let outcome = diagnose(&td, Some(&target));
            assert_eq!(outcome.exit_code, 0, "{}", outcome.text_output);
            let bytes = fs::read(&target).unwrap();
            assert_eq!(outcome.json_output["snapshot_bytes"], bytes.len());
            assert_eq!(outcome.json_output["sha256"], hex::encode(Sha256::digest(&bytes)));
        }
        let mut copy = coach_sqlite::open(&target, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(coach_sqlite::quick_check(&mut copy, SNAPSHOT_CHECK_BUDGET).unwrap(), Health::Healthy);
        let rows = copy.query_row("SELECT count(*) FROM spans", [], |r| r.get::<_, i64>(0));
        assert_eq!(rows.unwrap(), 50);
        drop(copy);
        assert_eq!(fs::read_dir(&out.path).unwrap().count(), 1, "a temporary file was left");
    }

    #[test]
    fn write_atomic_zip_overwrites_existing_and_cleans_temp_files() {
        let td = DiagTestDir::new("atomic");
        let out_dir = td.path.join("exports");
        let out_path = out_dir.join("diag.zip");

        write_atomic_zip(&out_path, b"first-archive-bytes").expect("first write");
        assert_eq!(fs::read(&out_path).unwrap(), b"first-archive-bytes");

        write_atomic_zip(&out_path, b"second-archive-bytes-replaced").expect("overwrite");
        assert_eq!(
            fs::read(&out_path).unwrap(),
            b"second-archive-bytes-replaced"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&out_path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let occupied = out_dir.join("occupied");
        fs::create_dir(&occupied).unwrap();
        assert!(write_atomic_zip(&occupied, b"failed").is_err());
        let leftover: Vec<_> = fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp.zip"))
            .collect();
        assert!(
            leftover.is_empty(),
            "unexpected temporary files remained: {leftover:?}"
        );
    }

    #[test]
    fn create_exclusive_tmp_creates_unique_files_without_overwriting() {
        let td = DiagTestDir::new("exclusive-tmp");
        let (p1, f1) = create_exclusive_tmp(&td.path, ".diagnostics-export").unwrap();
        let (p2, f2) = create_exclusive_tmp(&td.path, ".diagnostics-export").unwrap();
        drop(f1);
        drop(f2);
        assert_ne!(p1, p2);
        assert!(p1.exists());
        assert!(p2.exists());
    }
}
