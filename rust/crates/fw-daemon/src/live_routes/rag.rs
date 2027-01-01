//! Read-only SQLite RAG contents and probe backends.
use super::helpers::{default_home_dir, has_parent_dir, round_dp, system_time_to_rfc3339};
use super::probes::elapsed_ms;
use crate::storage::{regular_exists_no_follow, verify_parent_no_reparse};
use fw_core::rag_directory::{
    MAX_FILES_PER_FOLDER, MAX_FOLDERS, ROOT_FOLDER, RagDirectorySnapshot, RagFileInput,
    build_directory_snapshot, sanitize_relative_path,
};
use fw_core::{redact::scrub_for_export, secrets::redact_string};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum raw query length accepted by `GET /v1/rag/probe?q=...`.
pub const MAX_RAG_QUERY_BYTES: usize = 256;
/// Maximum extracted search terms for `GET /v1/rag/probe`.
pub const MAX_RAG_TERMS: usize = 8;
/// Default top-K hit cap for `GET /v1/rag/probe`.
pub const RAG_PROBE_TOP_K: usize = 8;
/// Maximum number of individual file entries returned in `/v1/rag/contents` `files[]`.
pub const MAX_RAG_CONTENT_FILES: usize = 500;
/// Cache TTL for live RAG SQLite stats probes (60 seconds).
pub const RAG_CACHE_TTL: Duration = Duration::from_secs(60);

/// Summary of a RAG index returned by `GET /v1/rag/contents`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(remote = "Self")]
pub struct RagContentsReport {
    pub available: bool,
    pub index_path: Option<String>,
    pub size_bytes: Option<u64>,
    /// Main `symbols.sqlite3` bytes (lstat; `None` if missing or a symlink, never `0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_bytes: Option<u64>,
    /// `-wal` sidecar bytes (lstat; `None` if missing or a symlink, never `0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_bytes: Option<u64>,
    pub total_files: Option<u64>,
    pub total_chunks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vectors: Option<u64>,
    pub updated_at: Option<String>,
    pub sources: Vec<Value>,
    pub collections: Vec<Value>,
    #[serde(default)]
    pub files: Vec<Value>,
    #[serde(default)]
    pub files_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<BTreeMap<String, u64>>,
    pub backend: Option<String>,
    /// True when serving last-known valid SQLite stats after a transient probe failure.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stats_stale: bool,
}

/// Adds the derived `directory` tree to every serialized report.
impl Serialize for RagContentsReport {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(flatten, serialize_with = "RagContentsReport::serialize")]
            report: &'a RagContentsReport,
            #[serde(skip_serializing_if = "Option::is_none")]
            directory: Option<RagDirectorySnapshot>,
        }
        let directory = self.directory();
        Wire { report: self, directory }.serialize(serializer)
    }
}

impl RagContentsReport {
    /// Folder view of `files`, or `None` when no index is readable. A disclosure policy
    /// clears `index_path`, and its hidden files must not be inferable from folder counts.
    fn directory(&self) -> Option<RagDirectorySnapshot> {
        if !self.available || self.index_path.is_none() {
            return None;
        }
        let mut inputs = Vec::new();
        let mut folders: BTreeMap<String, (usize, bool)> = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        // True once some indexed file is not shown, which makes the totals unknown.
        let mut partial = self.files_truncated;
        for file in &self.files {
            let clean = file["path"].as_str().and_then(|raw| sanitize_relative_path(raw).ok());
            let Some(path) = clean.filter(|path| seen.insert(path.clone())) else {
                partial = true;
                continue;
            };
            let folder = path.rsplit_once('/').map_or(ROOT_FOLDER, |(dir, _)| dir);
            if folders.len() == MAX_FOLDERS && !folders.contains_key(folder) {
                partial = true;
                continue;
            }
            let (listed, cut) = folders.entry(folder.to_owned()).or_default();
            if *listed == MAX_FILES_PER_FOLDER {
                *cut = true;
                continue;
            }
            *listed += 1;
            inputs.push((path, file["chunks"].as_u64()));
        }
        let inputs: Vec<_> = inputs
            .iter()
            .map(|(path, chunks)| RagFileInput { path, chunks: *chunks })
            .collect();
        let mut tree = build_directory_snapshot(&inputs).ok()?;
        for folder in &mut tree.folders {
            if partial || folders.get(&folder.path).is_some_and(|(_, cut)| *cut) {
                (folder.file_count, folder.chunk_count) = (None, None);
                (tree.total_files, tree.total_chunks) = (None, None);
            }
        }
        if partial {
            (tree.total_files, tree.total_chunks) = (None, None);
        }
        Some(tree)
    }

    pub fn unavailable() -> Self {
        Self {
            available: false,
            index_path: None,
            size_bytes: None,
            db_bytes: None,
            wal_bytes: None,
            total_files: None,
            total_chunks: None,
            vectors: None,
            updated_at: None,
            sources: Vec::new(),
            collections: Vec::new(),
            files: Vec::new(),
            files_truncated: false,
            languages: None,
            backend: None,
            stats_stale: false,
        }
    }
}

/// Single metadata-only hit returned by `GET /v1/rag/probe` (never raw chunk text).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RagProbeHit {
    pub path: String,
    pub source: String,
    pub kind: String,
    pub lines: u64,
    pub score: Option<f64>,
    pub tokens_est: u64,
}

/// Result returned by `GET /v1/rag/probe`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RagProbeReport {
    pub available: bool,
    pub terms: Vec<String>,
    pub k: usize,
    pub hits: Vec<RagProbeHit>,
    pub latency_ms: Option<f64>,
    pub topk_tokens_est: Option<u64>,
    pub full_file_tokens_est: Option<u64>,
    pub savings_pct_est: Option<f64>,
}

impl RagProbeReport {
    pub fn unavailable(terms: Vec<String>) -> Self {
        Self {
            available: false,
            terms,
            k: RAG_PROBE_TOP_K,
            hits: Vec::new(),
            latency_ms: None,
            topk_tokens_est: None,
            full_file_tokens_est: None,
            savings_pct_est: None,
        }
    }
}

/// Pluggable read-only RAG index backend for `/v1/rag/contents` and `/v1/rag/probe`.
pub trait RagBackend: Send + Sync {
    fn contents(&self, force_refresh: bool) -> RagContentsReport;
    fn probe(&self, terms: &[String]) -> RagProbeReport;

    fn probe_project(&self, terms: &[String], project: &str, include_docs: bool) -> RagProbeReport {
        let mut report = if include_docs {
            self.probe(terms)
        } else {
            self.probe_symbols_only(terms)
        };
        report.hits.retain(|hit| hit.source == project);
        report
    }

    /// Query indexed text without a stats refresh, provider call, or index write.
    fn search_local(
        &self,
        _terms: &[String],
        _project_id: Option<&str>,
        _limit: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        None
    }

    fn sync_path(&self) -> Option<&Path> {
        self.symbol_rebuild_path()
    }

    fn symbol_rebuild_path(&self) -> Option<&Path> {
        None
    }

    /// Probe only the primary symbol index (`symbols.sqlite3`) without scanning sibling
    /// documentation stores (`docs.sqlite3`). Defaults to [`RagBackend::probe`].
    fn probe_symbols_only(&self, terms: &[String]) -> RagProbeReport {
        self.probe(terms)
    }
}

/// Real SQLite metadata stats extracted from `symbols.sqlite3` via read-only probe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RagSqliteStats {
    pub files_indexed: Option<u64>,
    pub chunks: Option<u64>,
    pub vectors: Option<u64>,
    #[serde(default)]
    pub sources: Vec<Value>,
    #[serde(default)]
    pub files: Vec<Value>,
    #[serde(default)]
    pub files_truncated: bool,
    #[serde(default)]
    pub languages: BTreeMap<String, u64>,
}

/// Injectable read-only SQLite stats probe runner for [`LocalRagBackend`].
pub trait RagSqliteProbeRunner: Send + Sync {
    fn probe_sqlite(&self, db_path: &Path) -> Option<RagSqliteStats>;

    fn query_symbols(
        &self,
        path: &Path,
        terms: &[String],
        limit: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        self.query_terms(path, None, terms, limit)
    }

    /// Execute a bounded read-only term search against `db_path` (and optional `docs_path`).
    /// Returns `None` when the DB cannot be queried or the runner does not support term search.
    fn query_terms(
        &self,
        _db_path: &Path,
        _docs_path: Option<&Path>,
        _terms: &[String],
        _top_k: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        None
    }
}

pub use crate::ports::retrieval::RawRagProbeHit;

pub use crate::rag_sqlite::NativeSqliteRagProber;

/// Backwards-compatible wrapper around [`NativeSqliteRagProber`]; executes read-only SQLite
/// queries in-process via `rusqlite` with zero Python subprocess overhead.
#[derive(Debug, Default, Clone, Copy)]
pub struct PythonSqliteRagProber;

impl RagSqliteProbeRunner for PythonSqliteRagProber {
    fn query_symbols(
        &self,
        path: &Path,
        terms: &[String],
        limit: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        NativeSqliteRagProber.query_symbols(path, terms, limit)
    }

    fn probe_sqlite(&self, db_path: &Path) -> Option<RagSqliteStats> {
        NativeSqliteRagProber.probe_sqlite(db_path)
    }

    fn query_terms(
        &self,
        db_path: &Path,
        docs_path: Option<&Path>,
        terms: &[String],
        top_k: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        NativeSqliteRagProber.query_terms(db_path, docs_path, terms, top_k)
    }
}

fn validate_sqlite_sidecars_no_reparse(db_path: &Path) -> bool {
    for suffix in ["-wal", "-shm"] {
        let mut sidecar_os = db_path.as_os_str().to_os_string();
        sidecar_os.push(suffix);
        let sidecar = PathBuf::from(sidecar_os);
        if regular_exists_no_follow(&sidecar).is_err() {
            return false;
        }
    }
    true
}

pub(crate) fn scrub_rag_probe_field(raw: &str, home: Option<&str>) -> String {
    let scrubbed = scrub_for_export(raw, home);
    redact_string(&scrubbed)
}

fn truncate_term_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[derive(Debug, Default)]
struct RagStatsCacheState {
    cached_at: Option<Instant>,
    in_flight: bool,
    stats: Option<RagSqliteStats>,
    stats_stale: bool,
}

struct RagProbeInFlightGuard {
    state: Arc<Mutex<RagStatsCacheState>>,
}

impl Drop for RagProbeInFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.in_flight = false;
    }
}

/// Local RAG backend with file-metadata inspection plus a 60s-cached, non-blocking,
/// single-flight background SQLite read-only probe. Fails closed if index is absent or invalid.
#[derive(Clone)]
pub struct LocalRagBackend {
    index_path: PathBuf,
    owned_root: Option<PathBuf>,
    prober: Option<Arc<dyn RagSqliteProbeRunner>>,
    ttl: Duration,
    state: Arc<Mutex<RagStatsCacheState>>,
    search_cache: Arc<crate::rag_sqlite::read_cache::SearchCache>,
}

impl fmt::Debug for LocalRagBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalRagBackend")
            .field("index_path", &self.index_path)
            .field("has_prober", &self.prober.is_some())
            .field("ttl", &self.ttl)
            .finish()
    }
}

fn merge_opt_u64(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.saturating_add(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn merge_rag_sqlite_stats(
    mut primary: RagSqliteStats,
    secondary: RagSqliteStats,
) -> RagSqliteStats {
    primary.files_indexed = merge_opt_u64(primary.files_indexed, secondary.files_indexed);
    primary.chunks = merge_opt_u64(primary.chunks, secondary.chunks);
    primary.vectors = merge_opt_u64(primary.vectors, secondary.vectors);

    for (lang, cnt) in secondary.languages {
        *primary.languages.entry(lang).or_insert(0) += cnt;
    }

    let mut by_source: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for entry in primary.sources.into_iter().chain(secondary.sources) {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let files = entry.get("files").and_then(Value::as_u64).unwrap_or(0);
        let chunks = entry.get("chunks").and_then(Value::as_u64).unwrap_or(0);
        let slot = by_source.entry(name).or_insert((0, 0));
        slot.0 = slot.0.saturating_add(files);
        slot.1 = slot.1.saturating_add(chunks);
    }
    primary.sources = by_source
        .into_iter()
        .map(|(name, (files, chunks))| {
            serde_json::json!({ "name": name, "files": files, "chunks": chunks })
        })
        .collect();

    primary.files_truncated |= secondary.files_truncated;
    primary.files.extend(secondary.files);
    if primary.files.len() > MAX_RAG_CONTENT_FILES {
        primary.files.truncate(MAX_RAG_CONTENT_FILES);
        primary.files_truncated = true;
    }
    primary
}

fn sibling_docs_path(path: &Path) -> Result<Option<PathBuf>, ()> {
    if path.file_name() == Some(OsStr::new("docs.sqlite3")) {
        return Ok(None);
    }
    let Some(dp) = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|parent| parent.join("docs.sqlite3"))
        .filter(|p| p != path)
    else {
        return Ok(None);
    };
    match regular_exists_no_follow(&dp) {
        Ok(true) => {
            if !validate_sqlite_sidecars_no_reparse(&dp) {
                return Err(());
            }
            Ok(Some(dp))
        }
        Ok(false) => Ok(None),
        Err(_) => Err(()),
    }
}

include!("rag/backend.rs");

#[cfg(test)]
mod directory_tests {
    use super::*;
    use serde_json::json;

    fn report(files: &[(&str, Value)]) -> RagContentsReport {
        let entry = |(path, chunks): &(&str, Value)| json!({"path": path, "chunks": chunks});
        RagContentsReport {
            available: true,
            index_path: Some("symbols.sqlite3".into()),
            files: files.iter().map(entry).collect(),
            ..RagContentsReport::unavailable()
        }
    }

    #[test]
    fn directory_counts_every_file_and_keeps_unknown_chunks_unknown() {
        let files = [("src/lib.rs", json!(4)), ("src\\main.rs", json!(3)), ("README.md", json!(1))];
        let whole = json!(report(&files));
        assert_eq!(whole["files"].as_array().unwrap().len(), 3, "existing fields stay");
        let tree = &whole["directory"];
        assert_eq!((&tree["total_files"], &tree["total_chunks"]), (&json!(3), &json!(8)));
        assert_eq!(tree["folders"][0]["path"], "src");
        assert_eq!(tree["folders"][0]["files"][1], json!({"name": "main.rs", "chunks": 3}));

        let unknown = json!(report(&[("src/lib.rs", Value::Null)]));
        assert!(unknown["directory"]["folders"][0]["chunk_count"].is_null());
        assert_eq!(unknown["directory"]["total_files"], 1);
    }

    #[test]
    fn directory_omits_unsafe_paths_and_admits_missing_files() {
        let unsafe_paths = ["../../etc/passwd", "C:/Users/me/a.rs", "/etc/shadow", "cfg/.env"];
        let mut files = vec![("src/lib.rs", json!(4))];
        files.extend(unsafe_paths.map(|path| (path, json!(1))));
        let tree = json!(report(&files))["directory"].take();
        assert!(!tree.to_string().contains("etc") && !tree.to_string().contains(".env"), "{tree}");
        assert_eq!(tree["folders"].as_array().unwrap().len(), 1);
        assert!(tree["total_files"].is_null() && tree["folders"][0]["file_count"].is_null());

        // A crowded folder is cut at the listing limit without claiming a full count.
        let names: Vec<_> = (0..20).map(|n| format!("big/f{n:02}.rs")).collect();
        let crowded: Vec<_> = names.iter().map(|name| (name.as_str(), json!(1))).collect();
        let tree = json!(report(&crowded))["directory"].take();
        assert_eq!(tree["folders"][0]["files"].as_array().unwrap().len(), MAX_FILES_PER_FOLDER);
        assert!(tree["folders"][0]["file_count"].is_null() && tree["total_files"].is_null());
    }

    #[test]
    fn directory_is_absent_when_the_report_is_restricted_or_unavailable() {
        let mut restricted = report(&[("src/lib.rs", json!(4))]);
        restricted.index_path = None;
        assert!(json!(restricted).get("directory").is_none());
        assert!(json!(RagContentsReport::unavailable()).get("directory").is_none());
    }
}
