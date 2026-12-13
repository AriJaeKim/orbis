//! Local vector SQLite store statistics and collection scanning.
use super::helpers::{has_parent_dir, system_time_to_rfc3339};
use super::rag::RagContentsReport;
use crate::storage::{regular_exists_no_follow, verify_dir_no_reparse};
use fw_core::secrets::redact_string;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_VECTOR_COLLECTIONS: usize = 32;

pub(crate) fn vector_file_stats(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    let mut size_bytes = meta.len();
    let mut latest_mtime = meta.modified().ok();
    let wal_path = PathBuf::from(format!("{}-wal", path.display()));
    if regular_exists_no_follow(&wal_path).unwrap_or(false)
        && let Ok(wal_meta) = std::fs::metadata(&wal_path)
        && wal_meta.len() > 0
    {
        size_bytes = size_bytes.saturating_add(wal_meta.len());
        if let Ok(wal_m) = wal_meta.modified()
            && latest_mtime.is_none_or(|cur| wal_m > cur)
        {
            latest_mtime = Some(wal_m);
        }
    }
    Some((size_bytes, latest_mtime))
}

pub(super) fn populate_vector_stats(report: &mut RagContentsReport, fw_dir: Option<&Path>) {
    if report.collections.is_empty() {
        report.collections = fw_dir.map(scan_vector_collections).unwrap_or_default();
    }
    if report.vectors.is_none() {
        report.vectors = report.collections.iter()
            .filter_map(|col| col.get("vectors")?.as_u64())
            .reduce(u64::saturating_add);
    }
}

pub(crate) fn scan_vector_collections(fw_dir: &Path) -> Vec<Value> {
    if fw_dir.as_os_str().is_empty() || has_parent_dir(fw_dir) {
        return Vec::new();
    }
    if verify_dir_no_reparse(fw_dir).is_err() {
        return Vec::new();
    }
    let index_dir = fw_dir.join("index");
    if verify_dir_no_reparse(&index_dir).is_err() {
        return Vec::new();
    }
    let vectors_dir = index_dir.join("vectors");
    if verify_dir_no_reparse(&vectors_dir).is_err() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&vectors_dir) else {
        return Vec::new();
    };
    // Preserve producer-owned legacy files outside the managed catalog.
    let mut files = crate::rag_collections::shard_files(&vectors_dir);
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(stem) = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|s| s.strip_suffix(".vectors.sqlite3"))
        else {
            continue;
        };
        if !stem.is_empty()
            && !files.iter().any(|(p, _, _)| p == &path)
            && regular_exists_no_follow(&path).unwrap_or(false)
        {
            files.push((path.clone(), redact_string(stem), ""));
        }
    }
    let mut candidates = files
        .into_iter()
        .filter_map(|(path, name, domain)| {
            let (size, mtime) = vector_file_stats(&path)?;
            Some((redact_string(&name), path, domain, size, mtime))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.truncate(MAX_VECTOR_COLLECTIONS);
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates
        .into_iter()
        .map(|(name, path, domain, size, mtime)| {
            let stats = crate::rag_sqlite::vector_stats(&path).unwrap_or_default();
            json!({
                "domain": if domain.is_empty() { &name } else { domain },
                "name": name,
                "quantization": stats.quantization,
                "vectors": stats.rows,
                "model": stats.model,
                "dimensions": stats.dimensions,
                "on_disk_bytes": size,
                "updated_at": mtime.and_then(system_time_to_rfc3339),
            })
        })
        .collect()
}
