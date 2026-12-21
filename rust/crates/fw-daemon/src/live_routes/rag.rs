//! Read-only SQLite RAG contents and probe backends.
use super::helpers::{default_home_dir, has_parent_dir, round_dp, system_time_to_rfc3339};
use super::probes::elapsed_ms;
use crate::storage::{regular_exists_no_follow, verify_parent_no_reparse};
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
}

impl RagContentsReport {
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
    fn search_local(&self, _terms: &[String], _project_id: Option<&str>, _limit: usize)
        -> Option<Vec<RawRagProbeHit>>
    {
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

    fn query_symbols(&self, path: &Path, terms: &[String], limit: usize) -> Option<Vec<RawRagProbeHit>> {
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

/// Raw hit returned by [`RagSqliteProbeRunner::query_terms`] before Rust-side scrubbing and ranking.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawRagProbeHit {
    pub path: String,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default = "default_hit_lines")]
    pub lines: u64,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub tokens_est: u64,
    #[serde(default)]
    pub file_tokens_est: Option<u64>,
}

fn default_hit_lines() -> u64 {
    1
}

pub use crate::rag_sqlite::NativeSqliteRagProber;

/// Backwards-compatible wrapper around [`NativeSqliteRagProber`]; executes read-only SQLite
/// queries in-process via `rusqlite` with zero Python subprocess overhead.
#[derive(Debug, Default, Clone, Copy)]
pub struct PythonSqliteRagProber;

impl RagSqliteProbeRunner for PythonSqliteRagProber {
    fn query_symbols(&self, path: &Path, terms: &[String], limit: usize) -> Option<Vec<RawRagProbeHit>> {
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
}

/// Local RAG backend with file-metadata inspection plus a 60s-cached, non-blocking,
/// single-flight background SQLite read-only probe. Fails closed if index is absent or invalid.
#[derive(Clone)]
pub struct LocalRagBackend {
    index_path: PathBuf,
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

fn merge_rag_sqlite_stats(mut primary: RagSqliteStats, secondary: RagSqliteStats) -> RagSqliteStats {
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

impl LocalRagBackend {
    pub fn new(index_path: impl Into<PathBuf>) -> Self {
        Self::with_prober_and_ttl(
            index_path,
            Some(Arc::new(NativeSqliteRagProber)),
            RAG_CACHE_TTL,
        )
    }

    #[must_use]
    pub fn with_prober_and_ttl(
        index_path: impl Into<PathBuf>,
        prober: Option<Arc<dyn RagSqliteProbeRunner>>,
        ttl: Duration,
    ) -> Self {
        Self {
            index_path: index_path.into(),
            prober,
            ttl,
            state: Arc::new(Mutex::new(RagStatsCacheState::default())),
            search_cache: Arc::default(),
        }
    }

    fn validated_path(&self) -> Option<&Path> {
        if self.index_path.as_os_str().is_empty() || has_parent_dir(&self.index_path) {
            return None;
        }
        verify_parent_no_reparse(&self.index_path).ok()?;
        match regular_exists_no_follow(&self.index_path) {
            Ok(true) => Some(self.index_path.as_path()),
            _ => None,
        }
    }

    fn cached_or_spawn_probe(&self, path: &Path, force_refresh: bool) -> Option<RagSqliteStats> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = force_refresh
            || guard
                .cached_at
                .is_none_or(|ts| ts.elapsed() >= self.ttl);
        if stale && !guard.in_flight && let Some(prober) = self.prober.clone() {
            guard.in_flight = true;
            let state = Arc::clone(&self.state);
            let owned_path = path.to_path_buf();
            if thread::Builder::new()
                .name("fw-rag-probe".into())
                .spawn(move || {
                    let primary = prober.probe_sqlite(&owned_path);
                    let secondary = sibling_docs_path(&owned_path)
                        .ok()
                        .flatten()
                        .and_then(|docs_path| prober.probe_sqlite(&docs_path));
                    let probed = match (primary, secondary) {
                        (Some(p), Some(s)) => Some(merge_rag_sqlite_stats(p, s)),
                        (Some(p), None) | (None, Some(p)) => Some(p),
                        (None, None) => None,
                    };
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.in_flight = false;
                    guard.cached_at = Some(Instant::now());
                    guard.stats = probed;
                })
                .is_err()
            {
                guard.in_flight = false;
            }
        }
        guard.stats.clone()
    }
    fn search_paths(&self, include_docs: bool) -> Option<(&Path, Option<PathBuf>)> {
        let path = self.validated_path()?;
        if !validate_sqlite_sidecars_no_reparse(path) {
            return None;
        }
        let docs_path = if !include_docs {
            None
        } else {
            sibling_docs_path(path).ok()?
        };
        Some((path, docs_path))
    }

    fn probe_with_docs(
        &self,
        terms: &[String],
        include_docs: bool,
        project: Option<&str>,
    ) -> RagProbeReport {
        let started = Instant::now();
        let bounded_terms: Vec<String> = terms
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .take(crate::rag_sqlite::MAX_PROBE_TERMS)
            .map(|t| truncate_term_utf8(t, crate::rag_sqlite::MAX_PROBE_TERM_BYTES))
            .collect();
        if bounded_terms.is_empty() {
            return RagProbeReport::unavailable(terms.to_vec());
        }
        let Some(prober) = self.prober.as_deref() else {
            return RagProbeReport::unavailable(terms.to_vec());
        };
        let Some((path, docs_path)) = self.search_paths(include_docs) else {
            return RagProbeReport::unavailable(terms.to_vec());
        };
        use crate::rag_sqlite::read_cache::{Key, Mode};
        let key = Key {
            index: path, docs: docs_path.as_deref(), terms: &bounded_terms,
            limit: RAG_PROBE_TOP_K, project,
            mode: if include_docs { Mode::Probe } else { Mode::Symbols },
        };
        let raw = self.search_cache.get_or_query(key, || match project {
            Some(id) => crate::rag_sqlite::query(
                path,
                docs_path.as_deref(),
                &bounded_terms,
                RAG_PROBE_TOP_K,
                Some(id),
                false,
                include_docs,
            ),
            None if !include_docs => prober.query_symbols(path, &bounded_terms, RAG_PROBE_TOP_K),
            None => prober.query_terms(path, docs_path.as_deref(), &bounded_terms, RAG_PROBE_TOP_K),
        });
        let Some(raw_hits) = raw else {
            return RagProbeReport::unavailable(terms.to_vec());
        };

        let home = default_home_dir().map(|p| p.to_string_lossy().into_owned());
        let mut ranked: Vec<(RagProbeHit, Option<u64>)> = raw_hits
            .into_iter()
            .filter_map(|raw| {
                let clean_path = scrub_rag_probe_field(raw.path.trim(), home.as_deref());
                if clean_path.is_empty() {
                    return None;
                }
                let clean_source = scrub_rag_probe_field(raw.source.trim(), home.as_deref());
                let clean_kind = scrub_rag_probe_field(raw.kind.trim(), home.as_deref());
                let score = raw.score.filter(|s| s.is_finite()).and_then(|s| round_dp(s, 4));
                let hit = RagProbeHit {
                    path: clean_path,
                    source: if clean_source.is_empty() {
                        "symbols".to_owned()
                    } else {
                        clean_source
                    },
                    kind: if clean_kind.is_empty() {
                        "symbol".to_owned()
                    } else {
                        clean_kind
                    },
                    lines: raw.lines.max(1),
                    score,
                    tokens_est: raw.tokens_est.max(1),
                };
                Some((hit, raw.file_tokens_est.filter(|&v| v > 0)))
            })
            .collect();

        ranked.sort_by(|(a, _), (b, _)| {
            b.score
                .unwrap_or(0.0)
                .total_cmp(&a.score.unwrap_or(0.0))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        ranked.truncate(RAG_PROBE_TOP_K);

        let (topk_tokens_est, full_file_tokens_est, savings_pct_est) = if ranked.is_empty() {
            (None, None, None)
        } else {
            let topk = ranked
                .iter()
                .map(|(h, _)| h.tokens_est)
                .fold(0u64, u64::saturating_add);
            let mut per_file: BTreeMap<(String, String), (u64, Option<u64>)> = BTreeMap::new();
            let mut all_known = true;
            for (hit, file_tok) in &ranked {
                let entry = per_file
                    .entry((hit.source.clone(), hit.path.clone()))
                    .or_insert((0, *file_tok));
                entry.0 = entry.0.saturating_add(hit.tokens_est);
                if entry.1.is_none() {
                    entry.1 = *file_tok;
                }
            }
            for &(_, ft) in per_file.values() {
                if ft.is_none() {
                    all_known = false;
                    break;
                }
            }
            if all_known && !per_file.is_empty() {
                let full = per_file
                    .values()
                    .map(|&(hit_sum, ft)| ft.unwrap_or(0).max(hit_sum))
                    .fold(0u64, u64::saturating_add);
                let savings = if full > 0 {
                    let saved = full.saturating_sub(topk);
                    round_dp((saved as f64 / full as f64) * 100.0, 1)
                        .map(|v| v.clamp(0.0, 100.0))
                } else {
                    None
                };
                (Some(topk), (full > 0).then_some(full), savings)
            } else {
                (Some(topk), None, None)
            }
        };

        let hits = ranked.into_iter().map(|(h, _)| h).collect();
        RagProbeReport {
            available: true,
            terms: terms.to_vec(),
            k: RAG_PROBE_TOP_K,
            hits,
            latency_ms: Some(elapsed_ms(started)),
            topk_tokens_est,
            full_file_tokens_est,
            savings_pct_est,
        }
    }
}

impl RagBackend for LocalRagBackend {
    fn probe_project(&self, terms: &[String], project: &str, include_docs: bool) -> RagProbeReport {
        self.probe_with_docs(terms, include_docs, Some(project))
    }

    fn search_local(&self, terms: &[String], project_id: Option<&str>, limit: usize)
        -> Option<Vec<RawRagProbeHit>>
    {
        let (path, docs_path) = self.search_paths(true)?;
        self.search_cache.query(path, docs_path.as_deref(), terms, limit, project_id)
    }

    fn sync_path(&self) -> Option<&Path> {
        self.validated_path()
            .filter(|p| p.ends_with("symbols.sqlite3") || p.ends_with("docs.sqlite3"))
    }

    fn symbol_rebuild_path(&self) -> Option<&Path> {
        self.validated_path()
            .filter(|p| p.ends_with("symbols.sqlite3"))
    }

    fn contents(&self, force_refresh: bool) -> RagContentsReport {
        let Some(path) = self.validated_path() else {
            return RagContentsReport::unavailable();
        };
        let Ok(meta) = std::fs::metadata(path) else {
            return RagContentsReport::unavailable();
        };
        let mut size_bytes = meta.len();
        let mut latest_mtime = meta.modified().ok();
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        if let Ok(wal_meta) = std::fs::metadata(&wal_path)
            && wal_meta.is_file()
            && wal_meta.len() > 0
        {
            size_bytes = size_bytes.saturating_add(wal_meta.len());
            if let Ok(wal_m) = wal_meta.modified()
                && latest_mtime.is_none_or(|cur| wal_m > cur)
            {
                latest_mtime = Some(wal_m);
            }
        }
        let updated_at = latest_mtime.and_then(system_time_to_rfc3339);
        let stats = self.cached_or_spawn_probe(path, force_refresh);
        let (total_files, total_chunks, vectors, sources, files, files_truncated, languages, backend) = match stats {
            Some(s) => (
                s.files_indexed,
                s.chunks,
                s.vectors,
                s.sources,
                s.files,
                s.files_truncated,
                (!s.languages.is_empty()).then_some(s.languages),
                Some("sqlite-ro".to_owned()),
            ),
            None => (
                None,
                None,
                None,
                Vec::new(),
                Vec::new(),
                false,
                None,
                Some("sqlite-file-meta".to_owned()),
            ),
        };
        let (db_bytes, wal_bytes) = crate::rag_sqlite::sqlite_db_and_wal_bytes(path);
        RagContentsReport {
            available: true,
            index_path: path.file_name().map(|n| n.to_string_lossy().into_owned()),
            size_bytes: Some(size_bytes),
            db_bytes,
            wal_bytes,
            total_files,
            total_chunks,
            vectors,
            updated_at,
            sources,
            collections: Vec::new(),
            files,
            files_truncated,
            languages,
            backend,
        }
    }

    fn probe(&self, terms: &[String]) -> RagProbeReport {
        self.probe_with_docs(terms, true, None)
    }

    fn probe_symbols_only(&self, terms: &[String]) -> RagProbeReport {
        self.probe_with_docs(terms, false, None)
    }
}

/// Extract bounded ASCII alphanumeric / `_` / `-` terms (length >= 2) from a probe query.
pub fn extract_rag_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            if current.len() < 48 {
                current.push(ch);
            }
        } else if !current.is_empty() {
            if current.len() >= 2 && !terms.contains(&current) {
                terms.push(std::mem::take(&mut current));
                if terms.len() >= MAX_RAG_TERMS {
                    return terms;
                }
            } else {
                current.clear();
            }
        }
    }
    if current.len() >= 2 && !terms.contains(&current) && terms.len() < MAX_RAG_TERMS {
        terms.push(current);
    }
    terms
}
