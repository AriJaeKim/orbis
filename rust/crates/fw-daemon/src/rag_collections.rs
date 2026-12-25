//! Local embedding exchange for indexers and retrieval clients. A project selects
//! a physical shard, never a post-filter over a shared top-K.
use crate::{
    concurrency::FileMutationQueue,
    dynamic_rag::{RagEngineKind, RagPolicyStore, validate_label, validate_slug_id},
    http::{Head, Response, json_response},
    live_routes::{system_time_to_rfc3339, vector_file_stats},
    rag_sqlite::{self, MAX_QUERY_TOP_K, SQLITE_BUSY_TIMEOUT_MS, SQLITE_QUERY_DEADLINE_MS},
    sqlite_pool,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use fw_core::rag_compact::{QuantizedIndex, QuantizedVector};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

pub(crate) const MAX_BODY_BYTES: usize = 128 * 1024;
const MAX_CATALOG_BYTES: usize = 256 * 1024;
const MAX_COLLECTIONS: usize = 384;
const MAX_VECTOR_FILE_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const AUTO_SHARD_VECTOR_CAP: usize = 50_000;
// Even at 4096 dimensions the contiguous code buffer stays at 4 MiB.
const SEARCH_BATCH: usize = 1024;
const MAX_KEY_BYTES: usize = 128;
const CATALOG_VERSION: u8 = 1;
const CATALOG: &str = "collections.json";
const UNAVAILABLE: &str = "collection_unavailable";
const INVALID: &str = "invalid_collection";
static ROOTS: LazyLock<FileMutationQueue> = LazyLock::new(FileMutationQueue::new);
type Result<T> = std::result::Result<T, &'static str>;

// Local subset of the RAG migration manifest. A capability is routing
// metadata only, never the storage key or permission to read a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CapabilitySlot {
    CodeAst,
    DocsSpec,
    ThreadHistory,
    Receipts,
    Custom,
}

impl CapabilitySlot {
    /// Default zero-dependency local runtime engine kind for this capability slot.
    #[must_use]
    pub const fn default_active_engine(self) -> RagEngineKind {
        match self {
            Self::CodeAst => RagEngineKind::SymbolAst,
            Self::DocsSpec | Self::ThreadHistory => RagEngineKind::DocThread,
            Self::Receipts | Self::Custom => RagEngineKind::Hybrid,
        }
    }
}

// Preserve the catalog migration's capability-slot aliases on input. Docs
// and threads share an engine, but must never resolve to the same file.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Domain {
    #[serde(alias = "code_ast")]
    Symbols,
    #[serde(alias = "docs_spec")]
    Docs,
    #[serde(alias = "thread_history")]
    Threads,
    Lessons,
    MemoryGlobal,
    MemoryProject,
    MemoryPatterns,
    Personal,
}
impl Domain {
    const ALL: [Self; 8] = [
        Self::Symbols,
        Self::Docs,
        Self::Threads,
        Self::Lessons,
        Self::MemoryGlobal,
        Self::MemoryProject,
        Self::MemoryPatterns,
        Self::Personal,
    ];
    fn allowed(self, project: Option<&str>) -> bool {
        match self {
            Self::MemoryGlobal => project.is_none(),
            Self::MemoryProject | Self::MemoryPatterns => project.is_some(),
            _ => true,
        }
    }
    fn policy(self) -> Value {
        let retention = match self {
            Self::Symbols | Self::Docs => "until_source_withdrawal",
            Self::Threads => "thread_lifecycle",
            Self::Lessons | Self::MemoryPatterns => "until_revoked",
            Self::Personal => "opt_in_until_withdrawal",
            Self::MemoryGlobal | Self::MemoryProject => "persistent_archive_tasks",
        };
        json!({"retention":retention,"cross_project":self==Self::MemoryPatterns,
            "scope":match self{Self::MemoryGlobal=>"global",Self::Personal=>"personal",_=>"exact"}})
    }
    fn slot(self) -> CapabilitySlot {
        match self {
            Self::Symbols => CapabilitySlot::CodeAst,
            Self::Docs => CapabilitySlot::DocsSpec,
            Self::Threads => CapabilitySlot::ThreadHistory,
            Self::Lessons => CapabilitySlot::Receipts,
            Self::MemoryGlobal | Self::MemoryProject | Self::MemoryPatterns | Self::Personal => {
                CapabilitySlot::Custom
            }
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Symbols => "symbols",
            Self::Docs => "docs",
            Self::Threads => "threads",
            Self::Lessons => "lessons",
            Self::MemoryGlobal => "memory_global",
            Self::MemoryProject => "memory_project",
            Self::MemoryPatterns => "memory_patterns",
            Self::Personal => "personal",
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Key {
    pub(crate) project_id: Option<String>,
    pub(crate) domain: Domain,
    id: Option<String>,
}

fn slug(s: &str) -> bool {
    // Canonical lower case prevents two catalog keys aliasing on Windows.
    validate_slug_id(s) && !s.ends_with('.') && crate::threads::validate_project_id(s).is_ok()
}

impl Key {
    fn validate(&self) -> Result<()> {
        if !self.domain.allowed(self.project_id.as_deref())
            || self.project_id.as_deref().is_some_and(|p| !slug(p))
            || self
                .id
                .as_deref()
                .is_some_and(|id| !slug(id) || self.project_id.is_none())
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn path(&self, root: &Path) -> Result<PathBuf> {
        self.part_path(root, 0)
    }

    fn part_path(&self, root: &Path, part: usize) -> Result<PathBuf> {
        self.validate()?;
        let dir = match &self.project_id {
            Some(project) => root.join("projects").join(project),
            None => root.to_owned(),
        };
        verify_dir_no_reparse(&dir).map_err(|_| UNAVAILABLE)?;
        let domain = self.domain.name();
        let stem = self
            .id
            .as_ref()
            .map_or_else(|| domain.to_owned(), |id| format!("{domain}.{id}"));
        // Keep the original file as logical p0. Put the suffix after .vectors
        // so a custom id ending in -p1 cannot alias a partition.
        let suffix = if part == 0 {
            String::new()
        } else {
            format!("-p{part}")
        };
        let path = dir.join(format!("{stem}.vectors{suffix}.sqlite3"));
        if !rag_sqlite::validate_sidecars_no_reparse(&path)
            || regular_exists_no_follow(&path).is_err()
        {
            return Err(UNAVAILABLE);
        }
        Ok(path)
    }
    fn parts(&self, root: &Path) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for part in 0..=MAX_COLLECTIONS {
            let path = self.part_path(root, part)?;
            if !regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)? {
                break;
            }
            if part == MAX_COLLECTIONS {
                return Err("collection_full");
            }
            paths.push(path);
        }
        Ok(paths)
    }

    fn shard_name(&self, part: usize, split: bool) -> String {
        let mut name = self.domain.name().to_owned();
        if let Some(project) = &self.project_id {
            name.push_str(&format!("-{project}"));
        }
        if let Some(id) = &self.id {
            name.push_str(&format!(".{id}"));
        }
        if split {
            name.push_str(&format!("-p{part}"));
        }
        name
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalMode {
    Lexical,
    Hybrid,
    TreeIndex,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    key: Key,
    name: String,
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieval_mode: Option<RetrievalMode>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u8,
    entries: Vec<Entry>,
}
impl Catalog {
    fn load(root: &Path) -> Result<Self> {
        verify_dir_no_reparse(root).map_err(|_| UNAVAILABLE)?;
        let path = root.join(CATALOG);
        if !regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)? {
            return Ok(Self {
                version: CATALOG_VERSION,
                entries: vec![],
            });
        }
        let bytes = read(&path, MAX_CATALOG_BYTES).map_err(|_| UNAVAILABLE)?;
        let catalog: Self = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
        let mut keys = BTreeSet::new();
        if catalog.version != CATALOG_VERSION
            || catalog.entries.len() > MAX_COLLECTIONS
            || catalog.entries.iter().any(|e| {
                e.key.validate().is_err() || !validate_label(&e.name) || !keys.insert(&e.key)
            })
        {
            return Err(UNAVAILABLE);
        }
        Ok(catalog)
    }

    fn upsert(&mut self, root: &Path, entry: Entry) -> Result<()> {
        entry.key.path(root)?;
        if !validate_label(&entry.name) {
            return Err(INVALID);
        }
        self.entries.retain(|e| e.key != entry.key);
        self.entries.push(entry);
        self.configure(root)
    }

    fn configure(&self, root: &Path) -> Result<()> {
        self.inventory(root)?;
        let bytes = serde_json::to_vec(self).map_err(|_| UNAVAILABLE)?;
        if bytes.len() > MAX_CATALOG_BYTES {
            return Err("catalog_full");
        }
        ensure_dir_no_reparse(root).map_err(|_| UNAVAILABLE)?;
        atomic(&root.join(CATALOG), &bytes, None).map_err(|_| UNAVAILABLE)
    }

    fn for_project(&self, project: Option<&str>) -> Vec<Entry> {
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .filter(|e| e.key.project_id.as_deref() == project)
            .cloned()
            .collect();
        for domain in Domain::ALL.into_iter().filter(|d| d.allowed(project)) {
            if !entries
                .iter()
                .any(|e| e.key.id.is_none() && e.key.domain == domain)
            {
                entries.push(Entry {
                    key: Key {
                        project_id: project.map(str::to_owned),
                        domain,
                        id: None,
                    },
                    name: domain.name().to_owned(),
                    enabled: domain != Domain::Personal,
                    retrieval_mode: None,
                });
            }
        }
        entries
    }

    fn inventory(&self, root: &Path) -> Result<Vec<Entry>> {
        let mut projects: BTreeSet<_> = self
            .entries
            .iter()
            .filter_map(|e| e.key.project_id.clone())
            .collect();
        let dir = root.join("projects");
        verify_dir_no_reparse(&dir).map_err(|_| UNAVAILABLE)?;
        match fs::read_dir(dir) {
            Ok(items) => {
                for (i, item) in items.enumerate() {
                    if i >= MAX_COLLECTIONS {
                        return Err("catalog_full");
                    }
                    let item = item.map_err(|_| UNAVAILABLE)?;
                    if let Some(name) = item.file_name().to_str()
                        && slug(name)
                        && item.file_type().is_ok_and(|t| t.is_dir())
                    {
                        projects.insert(name.to_owned());
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(UNAVAILABLE),
        }
        let mut all = self.for_project(None);
        for project in projects {
            all.extend(self.for_project(Some(&project)));
            if all.len() > MAX_COLLECTIONS {
                return Err("catalog_full");
            }
        }
        Ok(all)
    }
}

/// Visit only standard shards backed by the local inventory. Custom collections
/// have independent producers, even if they happen to use the same digest.
pub(crate) fn prune_shards(
    root: &Path,
    domain: &str,
    mut prune: impl FnMut(&Path, Option<&str>) -> Result<()>,
) -> Result<()> {
    let _guard = ROOTS.lock_file(root).map_err(|_| UNAVAILABLE)?;
    let mut entries = Catalog::load(root)?.inventory(root)?;
    // A project failure must leave all shared global shards untouched.
    entries.sort_by_key(|entry| entry.key.project_id.is_none());
    for entry in entries {
        if entry.key.domain.name() == domain && entry.key.id.is_none() {
            for path in entry.key.parts(root)? {
                prune(&path, entry.key.project_id.as_deref())?;
            }
        }
    }
    Ok(())
}

/// Map physical files to logical names without exposing paths to HTTP clients.
pub(crate) fn shard_files(root: &Path) -> Vec<(PathBuf, String, &'static str)> {
    let mut files = Vec::new();
    let Ok(entries) = Catalog::load(root).and_then(|c| c.inventory(root)) else {
        return files;
    };
    for entry in entries {
        let Ok(parts) = entry.key.parts(root) else {
            continue;
        };
        let split = parts.len() > 1;
        for (part, path) in parts.into_iter().enumerate() {
            files.push((
                path,
                entry.key.shard_name(part, split),
                entry.key.domain.name(),
            ));
            if files.len() == MAX_COLLECTIONS {
                return files;
            }
        }
    }
    files
}

/// The shared docs lexical index. It lives next to the `vectors` directory,
/// never inside it, so the catalog cannot find it by shard name.
const DOCS_INDEX_FILE: &str = "docs.sqlite3";

/// Global lexical counts are independent of dense shards. Unknown counts stay null.
fn docs_index_stats(entry: &Entry, root: &Path, deadline: Instant) -> Option<Value> {
    if entry.key.domain != Domain::Docs || entry.key.project_id.is_some() || entry.key.id.is_some()
    {
        return None;
    }
    let path = root.parent()?.join(DOCS_INDEX_FILE);
    if !rag_sqlite::validate_sidecars_no_reparse(&path)
        || !regular_exists_no_follow(&path).unwrap_or(false)
    {
        return None;
    }
    let (size, modified) = vector_file_stats(&path)?;
    let probe = (size <= MAX_VECTOR_FILE_BYTES && Instant::now() < deadline)
        .then(|| rag_sqlite::probe_sqlite_stats_native_until(&path, deadline))
        .flatten();
    Some(json!({
        "embedding_digests": probe.as_ref().and_then(|p| p.vectors),
        "indexed_chunks": probe.as_ref().and_then(|p| p.chunks),
        "on_disk_bytes": size,
        "updated_at": modified.and_then(system_time_to_rfc3339),
    }))
}

fn stats(
    entry: &Entry,
    index: Option<&Value>,
    path: Option<&Path>,
    shard: String,
    deadline: Instant,
) -> Value {
    let file = path.and_then(|path| {
        let (size, modified) = vector_file_stats(path)?;
        let stats = (size <= MAX_VECTOR_FILE_BYTES && Instant::now() < deadline)
            .then(|| rag_sqlite::vector_stats(path))
            .flatten()
            .unwrap_or_default();
        Some((size, modified.and_then(system_time_to_rfc3339), stats))
    });
    let slot = entry.key.domain.slot();
    let mut info = json!({
        "shard":shard, "dense_store_present":path.is_some(),
        "quantization":file.as_ref().and_then(|f| f.2.quantization),
        "capability_slot":slot, "default_engine":slot.default_active_engine(),
        "policy":entry.key.domain.policy(),
        "name":entry.name, "enabled":entry.enabled, "project_id":entry.key.project_id,
        "domain":entry.key.domain, "id":entry.key.id, "vectors":file.as_ref().and_then(|f| f.2.rows),
        "model":file.as_ref().and_then(|f| f.2.model.as_deref()),
        "dimensions":file.as_ref().and_then(|f| f.2.dimensions),
        "on_disk_bytes":file.as_ref().map(|f| f.0), "updated_at":file.and_then(|f| f.1)});
    if let Some(index) = index {
        info["embedding_digests"] = index["embedding_digests"].clone();
        info["indexed_chunks"] = index["indexed_chunks"].clone();
        if path.is_none() {
            info["on_disk_bytes"] = index["on_disk_bytes"].clone();
            info["updated_at"] = index["updated_at"].clone();
            info["stats_source"] = json!("docs_index");
        }
    }
    if let Some(mode) = entry.retrieval_mode {
        info["retrieval_mode"] = json!(mode);
    }
    info
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Configure {
        collection: Entry,
    },
    Upsert {
        key: Key,
        scope: String,
        digest: String,
        model: Option<String>,
        vector: Vec<f32>,
        #[serde(default)]
        include_personal: bool,
    },
    Search {
        project_id: Option<String>,
        domains: BTreeSet<Domain>,
        #[serde(default)]
        all_projects: bool,
        scope: String,
        vector: Vec<f32>,
        top_k: usize,
        #[serde(default)]
        include_personal: bool,
    },
}

fn valid_key(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= MAX_KEY_BYTES && !value.chars().any(char::is_control)
}

// Never resolve a shared pattern as a foreign document digest.
fn pattern(value: &str) -> bool {
    if value
        .strip_prefix("sanitized:sha256:")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return true;
    }
    matches!(
        value,
        "sanitized:boundary-tests"
            | "sanitized:retry-backoff"
            | "sanitized:validate-input"
            | "sanitized:atomic-write"
    )
}

fn upsert(
    root: &Path,
    key: &Key,
    scope: &str,
    digest: &str,
    model: Option<&str>,
    vector: &[f32],
    cap: usize,
) -> Result<()> {
    if model.is_some_and(|m| !valid_key(m)) {
        return Err("invalid_model");
    }
    if key.domain == Domain::MemoryPatterns && !pattern(digest) {
        return Err("invalid_pattern");
    }
    if !valid_key(scope) || !valid_key(digest) {
        return Err("invalid_vector");
    }
    let encoded = QuantizedVector::quantize(vector).map_err(|_| "invalid_vector")?;
    let parts = key.parts(root)?;
    let mut target = None;
    let mut producer = model.map(str::to_owned);
    let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
    for (part, path) in parts.iter().enumerate() {
        let conn = rag_sqlite::open_readonly_sqlite(path, deadline).ok_or(UNAVAILABLE)?;
        let dimensions: i64 = conn
            .query_row("SELECT dimensions FROM collection_info", [], |r| r.get(0))
            .map_err(|_| "unmanaged_collection")?;
        if dimensions != vector.len() as i64 {
            return Err("dimension_mismatch");
        }
        // Older managed shards contain only dimensions. Never label their
        // existing rows with the model from a single new embedding.
        let stored = conn
            .query_row(
                "SELECT model FROM collection_info WHERE length(CAST(model AS BLOB)) <= 128",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok();
        if let Some(expected) = &producer {
            if stored.as_ref().ok_or("model_unverified")? != expected {
                return Err("model_mismatch");
            }
        } else {
            producer = stored;
        }
        // A replacement must stay in its original partition even when full.
        let present: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM vectors WHERE scope=? AND digest=?)",
                params![scope, digest],
                |r| r.get(0),
            )
            .map_err(|_| UNAVAILABLE)?;
        if present
            || (part + 1 == parts.len()
                && conn
                    .query_row("SELECT count(*) FROM vectors", [], |r| r.get::<_, i64>(0))
                    .map_err(|_| UNAVAILABLE)?
                    < cap as i64)
        {
            target = Some((
                path.clone(),
                rag_sqlite::vector_encoding(&conn).ok_or("invalid_index")?,
            ));
            break;
        }
    }
    let existing = target.is_some();
    let (path, encoding) = match target {
        Some(pair) => pair,
        None => {
            if parts.len() >= MAX_COLLECTIONS {
                return Err("collection_full");
            }
            if producer.is_none() {
                return Err("model_required");
            }
            (key.part_path(root, parts.len())?, "i8")
        }
    };
    ensure_dir_no_reparse(path.parent().ok_or(INVALID)?).map_err(|_| UNAVAILABLE)?;
    if existing && vector_file_stats(&path).ok_or(UNAVAILABLE)?.0 >= MAX_VECTOR_FILE_BYTES {
        return Err("collection_full");
    }
    if regular_exists_no_follow(&path).is_err() || !rag_sqlite::validate_sidecars_no_reparse(&path)
    {
        return Err(UNAVAILABLE);
    }
    let sql = || -> rusqlite::Result<()> {
        let mut conn = Connection::open(&path)?;
        let busy = Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS);
        sqlite_pool::configure(&conn, busy, sqlite_pool::Durability::Full)?;
        // An existing file keeps the journal mode its indexer chose.
        if !existing {
            sqlite_pool::enable_wal(&conn, busy)?;
        }
        let page_size: i64 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        let max_pages = MAX_VECTOR_FILE_BYTES as i64 / page_size;
        conn.pragma_update(None, "max_page_count", max_pages)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Legacy files are readable but belong to their original indexer. Do not
        // mix model data or replace legacy rows in an unowned database.
        if !existing {
            tx.execute_batch(
                "CREATE TABLE vectors(scope TEXT NOT NULL, digest TEXT NOT NULL,
                vec BLOB NOT NULL, scale REAL NOT NULL, PRIMARY KEY(scope,digest));
                CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE VIEW collection_info AS SELECT
                    CAST((SELECT value FROM meta WHERE key='dimensions') AS INTEGER) AS dimensions,
                    (SELECT value FROM meta WHERE key='model_id') AS model;",
            )?;
            tx.execute(
                "INSERT INTO meta VALUES ('dimensions',?),('model_id',?),('quantization','i8')",
                params![vector.len().to_string(), producer],
            )?;
        }
        if encoding == "i8" {
            tx.execute(
                "INSERT INTO vectors(scope,digest,vec,scale) VALUES(?,?,?,?)
                ON CONFLICT(scope,digest) DO UPDATE SET vec=excluded.vec,scale=excluded.scale",
                params![
                    scope,
                    digest,
                    encoded
                        .codes()
                        .iter()
                        .map(|&code| code as u8)
                        .collect::<Vec<_>>(),
                    encoded.scale()
                ],
            )?;
        } else {
            let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_ne_bytes()).collect();
            tx.execute(
                "INSERT INTO vectors(scope,digest,vec) VALUES(?,?,?)
            ON CONFLICT(scope,digest) DO UPDATE SET vec=excluded.vec",
                params![scope, digest, bytes],
            )?;
        }
        tx.commit()
    };
    sql().map_err(|_| UNAVAILABLE)
}

#[derive(Serialize)]
struct Hit<'a> {
    key: &'a Key,
    digest: String,
    score: f32,
}

/// Bounded best-first accumulator shared by every batch of every shard. It never holds more
/// than `limit` hits, and a candidate that cannot enter the list costs no allocation.
/// Ranking: score descending, then collection key, then digest ascending.
struct TopK<'a> {
    limit: usize,
    hits: Vec<Hit<'a>>,
}

impl<'a> TopK<'a> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            hits: Vec::with_capacity(limit),
        }
    }

    /// `Less` when the candidate ranks strictly ahead of `held`, `Greater` when behind it.
    fn rank(held: &Hit<'_>, key: &Key, digest: &str, score: f32) -> Ordering {
        held.score
            .total_cmp(&score)
            .then_with(|| key.cmp(held.key))
            .then_with(|| digest.cmp(held.digest.as_str()))
    }

    fn offer(&mut self, key: &'a Key, digest: &str, score: f32) {
        let full = self.hits.len() == self.limit;
        if full
            && self
                .hits
                .last()
                .is_none_or(|worst| Self::rank(worst, key, digest, score) != Ordering::Less)
        {
            return;
        }
        // Equal candidates queue behind the ones already held, as a stable sort would.
        let position = self
            .hits
            .partition_point(|held| Self::rank(held, key, digest, score) != Ordering::Less);
        // A full list recycles the evicted hit's digest buffer.
        let mut owned = match full.then(|| self.hits.pop()).flatten() {
            Some(evicted) => evicted.digest,
            None => String::new(),
        };
        owned.clear();
        owned.push_str(digest);
        self.hits.insert(
            position,
            Hit {
                key,
                digest: owned,
                score,
            },
        );
    }
}

fn search<'a>(
    root: &Path,
    entries: &'a [Entry],
    scope: &str,
    vector: &[f32],
    top_k: usize,
    deadline: Instant,
) -> Result<Vec<Hit<'a>>> {
    if !valid_key(scope) || !(1..=MAX_QUERY_TOP_K).contains(&top_k) {
        return Err("invalid_query");
    }
    let query = QuantizedVector::quantize(vector).map_err(|_| "invalid_vector")?;
    let mut best = TopK::new(top_k);
    // Scratch buffers live for the whole search; every batch clears and refills them.
    let mut index = QuantizedIndex::new(query.dimensions()).map_err(|_| "invalid_vector")?;
    let mut digests = String::new();
    let mut digest_ends: Vec<usize> = Vec::with_capacity(SEARCH_BATCH);
    let mut floats: Vec<f32> = Vec::new();
    for entry in entries.iter().filter(|e| e.enabled) {
        for path in entry.key.parts(root)? {
            if Instant::now() >= deadline {
                return Err("scan_limit");
            }
            if vector_file_stats(&path).ok_or(UNAVAILABLE)?.0 > MAX_VECTOR_FILE_BYTES {
                return Err("collection_too_large");
            }
            let conn = rag_sqlite::open_readonly_sqlite(&path, deadline).ok_or(UNAVAILABLE)?;
            let compact = rag_sqlite::vector_encoding(&conn).ok_or("invalid_index")? == "i8";
            let width = if compact {
                vector.len()
            } else {
                std::mem::size_of_val(vector)
            };
            let scale = if compact { "scale" } else { "NULL" };
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT CASE WHEN length(CAST(digest AS BLOB)) <= ?1 THEN digest END,
                      CASE WHEN length(vec) = ?2 THEN vec END, {scale}
                      FROM vectors WHERE scope=?3 ORDER BY digest"
                ))
                .map_err(|_| UNAVAILABLE)?;
            let mut rows = stmt
                .query(params![MAX_KEY_BYTES as i64, width as i64, scope])
                .map_err(|_| UNAVAILABLE)?;
            loop {
                index.clear();
                digests.clear();
                digest_ends.clear();
                while digest_ends.len() < SEARCH_BATCH {
                    let Some(row) = rows.next().map_err(|_| UNAVAILABLE)? else {
                        break;
                    };
                    if Instant::now() >= deadline {
                        return Err("scan_limit");
                    }
                    let digest = row
                        .get_ref(0)
                        .map_err(|_| UNAVAILABLE)?
                        .as_str()
                        .map_err(|_| UNAVAILABLE)?;
                    let bytes = row
                        .get_ref(1)
                        .map_err(|_| UNAVAILABLE)?
                        .as_blob()
                        .map_err(|_| UNAVAILABLE)?;
                    if entry.key.domain == Domain::MemoryPatterns && !pattern(digest) {
                        continue;
                    }
                    if !valid_key(digest) || bytes.len() != width {
                        return Err("invalid_index");
                    }
                    if compact {
                        index
                            .push_encoded(bytes, row.get(2).map_err(|_| "invalid_index")?)
                            .map_err(|_| "invalid_index")?;
                    } else {
                        floats.clear();
                        floats.extend(
                            bytes
                                .as_chunks::<{ size_of::<f32>() }>()
                                .0
                                .iter()
                                .map(|&b| f32::from_ne_bytes(b)),
                        );
                        index.push(&floats).map_err(|_| "invalid_index")?;
                    }
                    digests.push_str(digest);
                    digest_ends.push(digests.len());
                }
                if Instant::now() >= deadline {
                    return Err("scan_limit");
                }
                for hit in index.search(&query, top_k).map_err(|_| UNAVAILABLE)? {
                    let end = digest_ends[hit.row];
                    let start = hit.row.checked_sub(1).map_or(0, |prev| digest_ends[prev]);
                    best.offer(&entry.key, &digests[start..end], hit.score);
                }
                if digest_ends.len() < SEARCH_BATCH {
                    break;
                }
            }
        }
    }
    Ok(best.hits)
}

/// A digest is only meaningful in its originating collection.
pub(crate) struct ShardHit {
    pub(crate) key: Key,
    pub(crate) digest: String,
    pub(crate) score: f32,
}

/// Why a sharded search produced no list; lets callers report an honest fallback.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ShardSearchError {
    /// No enabled, readable shard exists for the requested scope.
    NoShards,
    /// The shard scan hit its deadline.
    DeadlineExceeded,
    Failed,
}

pub(crate) struct ShardSelection<'a> {
    pub project: Option<&'a str>,
    pub cross_project: bool,
    pub domains: &'a [Domain],
}

/// Select exact project shards and optionally sanitized pattern shards before top-K.
pub(crate) fn search_sharded_until(
    root: &Path,
    selection: ShardSelection<'_>,
    scope: &str,
    vector: &[f32],
    top_k: usize,
    deadline: Instant,
) -> std::result::Result<Vec<ShardHit>, ShardSearchError> {
    let ShardSelection {
        project,
        cross_project,
        domains,
    } = selection;
    if project.is_some_and(|id| !slug(id)) {
        return Err(ShardSearchError::NoShards);
    }
    let _guard = ROOTS
        .lock_file_until(root, deadline)
        .map_err(|_| ShardSearchError::Failed)?
        .ok_or(ShardSearchError::DeadlineExceeded)?;
    let catalog = Catalog::load(root).map_err(|_| ShardSearchError::NoShards)?;
    let mut entries = if cross_project {
        catalog.inventory(root)
    } else {
        Ok(catalog.for_project(project))
    }
    .map_err(|_| ShardSearchError::NoShards)?;
    entries.retain(|e| {
        e.enabled
            && domains.contains(&e.key.domain)
            && !matches!(
                e.key.domain,
                Domain::Personal | Domain::MemoryGlobal | Domain::MemoryProject
            )
            && (e.key.project_id.as_deref() == project
                || (cross_project && e.key.domain == Domain::MemoryPatterns))
    });
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    // Missing shard files are the normal "never indexed" case, not a search failure.
    let mut populated = false;
    for entry in &entries {
        if Instant::now() >= deadline {
            return Err(ShardSearchError::DeadlineExceeded);
        }
        if entry.key.parts(root).is_ok_and(|parts| !parts.is_empty()) {
            populated = true;
            break;
        }
    }
    if !populated {
        return Err(ShardSearchError::NoShards);
    }
    search(root, &entries, scope, vector, top_k, deadline)
        .map(|hits| {
            hits.into_iter()
                .map(|hit| ShardHit {
                    key: hit.key.clone(),
                    digest: hit.digest,
                    score: hit.score,
                })
                .collect()
        })
        .map_err(|error| match error {
            _ if Instant::now() >= deadline => ShardSearchError::DeadlineExceeded,
            "scan_limit" => ShardSearchError::DeadlineExceeded,
            UNAVAILABLE | INVALID => ShardSearchError::NoShards,
            _ => ShardSearchError::Failed,
        })
}

/// Write one compact vector through the production upsert path (test fixtures only).
#[cfg(test)]
pub(crate) fn put_for_test(
    root: &Path,
    project: Option<&str>,
    domain: &str,
    scope: &str,
    digest: &str,
    vector: &[f32],
) {
    let key = Key {
        project_id: project.map(str::to_owned),
        domain: serde_json::from_value(json!(domain)).unwrap(),
        id: None,
    };
    upsert(
        root,
        &key,
        scope,
        digest,
        Some("synthetic/golden"),
        vector,
        AUTO_SHARD_VECTOR_CAP,
    )
    .unwrap();
}

fn execute(root: &Path, request: Option<Request>, personal_enabled: bool) -> Result<Value> {
    let _guard = ROOTS.lock_file(root).map_err(|_| UNAVAILABLE)?;
    let mut catalog = Catalog::load(root)?;
    match request {
        None => {
            let deadline =
                Instant::now() + Duration::from_millis(rag_sqlite::SQLITE_STATS_DEADLINE_MS);
            let mut collections = Vec::new();
            for entry in catalog.inventory(root)? {
                let parts = entry.key.parts(root)?;
                let index = docs_index_stats(&entry, root, deadline);
                for part in 0..parts.len().max(1) {
                    if collections.len() >= MAX_COLLECTIONS {
                        return Err("catalog_full");
                    }
                    collections.push(stats(
                        &entry,
                        index.as_ref(),
                        parts.get(part).map(PathBuf::as_path),
                        entry.key.shard_name(part, parts.len() > 1),
                        deadline,
                    ));
                }
            }
            Ok(json!({"collections":collections, "personal_enabled":personal_enabled}))
        }
        Some(Request::Configure { collection }) => {
            catalog.upsert(root, collection)?;
            Ok(json!({"ok":true}))
        }
        Some(Request::Upsert {
            key,
            scope,
            digest,
            model,
            vector,
            include_personal,
        }) => {
            key.validate()?;
            if key.domain == Domain::Personal && !(personal_enabled && include_personal) {
                return Err("personal_opt_in_required");
            }
            let entries = catalog.inventory(root)?;
            if let Some(entry) = entries.iter().find(|e| e.key == key) {
                if !entry.enabled {
                    return Err("collection_disabled_or_unknown");
                }
            } else {
                // A producer may create the first built-in shard for a new
                // project. Custom and private collections require configuration.
                if key.id.is_some() || key.domain == Domain::Personal {
                    return Err("collection_disabled_or_unknown");
                }
                if entries.len() + Domain::ALL.len() > MAX_COLLECTIONS {
                    return Err("catalog_full");
                }
            }
            upsert(
                root,
                &key,
                &scope,
                &digest,
                model.as_deref(),
                &vector,
                AUTO_SHARD_VECTOR_CAP,
            )?;
            Ok(json!({"ok":true}))
        }
        Some(Request::Search {
            project_id,
            domains,
            all_projects,
            scope,
            vector,
            top_k,
            include_personal,
        }) => {
            if domains.is_empty() || project_id.as_deref().is_some_and(|id| !slug(id)) {
                return Err(INVALID);
            }
            if domains.contains(&Domain::Personal) && !(personal_enabled && include_personal) {
                return Err("personal_opt_in_required");
            }
            let mut entries = if all_projects {
                if project_id.is_some() || domains.iter().any(|d| *d != Domain::MemoryPatterns) {
                    return Err(INVALID);
                }
                catalog.inventory(root)?
            } else {
                catalog.for_project(project_id.as_deref())
            };
            entries.retain(|e| domains.contains(&e.key.domain));
            entries.sort_by(|a, b| a.key.cmp(&b.key));
            Ok(
                json!({"hits":search(root, &entries, &scope, &vector, top_k, Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS))?}),
            )
        }
    }
}

pub(crate) fn respond(
    head: &Head<'_>,
    fw_dir: Option<&Path>,
    policy: Option<&RagPolicyStore>,
) -> Response {
    let Some(dir) = fw_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return json_response(503, &json!({"error":UNAVAILABLE}));
    };
    let request = if head.method == "POST" {
        match serde_json::from_slice(head.body) {
            Ok(req) => Some(req),
            Err(_) => return json_response(400, &json!({"error":"invalid_request"})),
        }
    } else {
        None
    };
    let personal = policy
        .and_then(|p| p.load().ok())
        .is_some_and(|p| p.pc_indexing_enabled);
    match execute(&dir.join("index/vectors"), request, personal) {
        Ok(body) => json_response(200, &body),
        Err(error) => json_response(
            if error == UNAVAILABLE { 503 } else { 400 },
            &json!({"error":error}),
        ),
    }
}

mod registration;
#[cfg(test)]
mod tests;
pub(crate) use registration::register_projects;

#[test]
fn expired_search_does_not_wait_for_collection_lock() {
    let root = crate::storage::tests::temp_root("busy-collection");
    let _busy = ROOTS.lock_file(&root).unwrap();
    let other = root.join("independent-collection");
    assert!(matches!(
        search_sharded_until(
            &other,
            ShardSelection {
                project: None,
                cross_project: false,
                domains: &Domain::ALL,
            },
            "model",
            &[1.0],
            1,
            Instant::now() + Duration::from_secs(2)
        ),
        Err(ShardSearchError::NoShards)
    ));
    let result = search_sharded_until(
        &root.join("."),
        ShardSelection {
            project: None,
            cross_project: false,
            domains: &Domain::ALL,
        },
        "model",
        &[1.0],
        1,
        Instant::now() + Duration::from_millis(3),
    );
    assert_eq!(result.err(), Some(ShardSearchError::DeadlineExceeded));
    fs::remove_dir(root).unwrap();
}
