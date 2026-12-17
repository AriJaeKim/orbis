//! Local embedding exchange for indexers and retrieval clients. A project selects
//! a physical shard, never a post-filter over a shared top-K.
use crate::{
    concurrency::FileMutationQueue,
    dynamic_rag::{RagEngineKind, RagPolicyStore, validate_label, validate_slug_id},
    http::{Head, Response, json_response},
    live_routes::{system_time_to_rfc3339, vector_file_stats},
    rag_sqlite::{self, MAX_QUERY_TOP_K, SQLITE_BUSY_TIMEOUT_MS, SQLITE_QUERY_DEADLINE_MS},
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use fw_core::rag_compact::{QuantizedIndex, QuantizedVector};
use rusqlite::{Connection, params};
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
#[serde(rename_all = "lowercase")]
pub(crate) enum Domain {
    #[serde(alias = "code_ast")]
    Symbols,
    #[serde(alias = "docs_spec")]
    Docs,
    #[serde(alias = "thread_history")]
    Threads,
    Lessons,
    Personal,
}
impl Domain {
    const ALL: [Self; 5] = [
        Self::Symbols,
        Self::Docs,
        Self::Threads,
        Self::Lessons,
        Self::Personal,
    ];
    fn slot(self) -> CapabilitySlot {
        match self {
            Self::Symbols => CapabilitySlot::CodeAst,
            Self::Docs => CapabilitySlot::DocsSpec,
            Self::Threads => CapabilitySlot::ThreadHistory,
            Self::Lessons => CapabilitySlot::Receipts,
            Self::Personal => CapabilitySlot::Custom,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Symbols => "symbols",
            Self::Docs => "docs",
            Self::Threads => "threads",
            Self::Lessons => "lessons",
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
        if self.project_id.as_deref().is_some_and(|p| !slug(p))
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

    fn configure(&mut self, root: &Path, entry: Entry) -> Result<()> {
        entry.key.path(root)?;
        if !validate_label(&entry.name) {
            return Err(INVALID);
        }
        self.entries.retain(|e| e.key != entry.key);
        self.entries.push(entry);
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
        for domain in Domain::ALL {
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
    let sql = || -> rusqlite::Result<()> {
        let mut conn = Connection::open(&path)?;
        conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        let page_size: i64 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        conn.pragma_update(
            None,
            "max_page_count",
            MAX_VECTOR_FILE_BYTES as i64 / page_size,
        )?;
        let tx = conn.transaction()?;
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

/// Search enabled non-personal shards of one project (or, with `cross_project`,
/// of the global scope plus every project) and merge by cosine score. A project
/// selects physical shards; it is never a post-filter over a shared top-K.
pub(crate) fn search_sharded_until(
    root: &Path,
    selection: ShardSelection<'_>,
    scope: &str,
    vector: &[f32],
    top_k: usize,
    deadline: Instant,
) -> std::result::Result<Vec<ShardHit>, ShardSearchError> {
    let ShardSelection { project, cross_project, domains } = selection;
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
    // Filter before top K so unrelated domains cannot displace usable candidates.
    entries.retain(|e| {
        e.enabled && e.key.domain != Domain::Personal && domains.contains(&e.key.domain)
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
    upsert(root, &key, scope, digest, Some("synthetic/golden"), vector, AUTO_SHARD_VECTOR_CAP)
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
            catalog.configure(root, collection)?;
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
                if project_id.is_some() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{RedirectGuard, temp_root};

    fn run(root: &Path, body: Value, personal: bool) -> Result<Value> {
        execute(root, Some(serde_json::from_value(body).unwrap()), personal)
    }

    fn docs_row(list: &Value) -> &Value {
        list["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["domain"] == "docs" && v["project_id"].is_null() && v["id"].is_null())
            .unwrap()
    }

    #[test]
    fn global_docs_collection_reports_real_docs_index_stats_and_threads_stay_unknown() {
        let fw = temp_root("docs-index-stats");
        let root = fw.join("index/vectors");
        fs::create_dir_all(&root).unwrap();
        // Nothing indexed yet: every stat is genuinely unknown, never zero.
        let list = execute(&root, None, false).unwrap();
        let docs = docs_row(&list);
        for field in ["vectors", "indexed_chunks", "on_disk_bytes", "updated_at"] {
            assert!(docs[field].is_null(), "{field} must stay unknown: {docs}");
        }
        assert!(docs.get("stats_source").is_none());

        let conn = Connection::open(fw.join("index").join(DOCS_INDEX_FILE)).unwrap();
        conn.execute_batch(
            "CREATE TABLE files(path TEXT);
            CREATE TABLE chunks(file TEXT, embed_digest TEXT NOT NULL DEFAULT '');
            INSERT INTO chunks VALUES ('a','d1'),('a','d2'),('b','');",
        )
        .unwrap();
        drop(conn);
        let list = execute(&root, None, false).unwrap();
        let docs = docs_row(&list);
        assert!(docs["vectors"].is_null());
        assert_eq!(docs["embedding_digests"], 2);
        for row in list["collections"].as_array().unwrap() {
            assert_eq!(row["dense_store_present"], false);
        }
        assert_eq!(docs["indexed_chunks"], 3);
        assert_eq!(docs["stats_source"], "docs_index");
        assert!(docs["on_disk_bytes"].as_u64().unwrap() > 0);
        assert!(docs["updated_at"].is_string());
        // Threads have no persisted vector index, so they must remain unknown.
        let threads = list["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["domain"] == "threads")
            .unwrap();
        for field in ["vectors", "on_disk_bytes", "updated_at"] {
            assert!(threads[field].is_null(), "{field}: {threads}");
        }
        // A real vector shard always wins over the lexical-index fallback.
        let key: Key = serde_json::from_value(json!({"domain":"docs"})).unwrap();
        upsert(&root, &key, "model", "x", Some("org/demo"), &[0., 1.], 2).unwrap();
        let list = execute(&root, None, false).unwrap();
        let docs = docs_row(&list);
        assert_eq!(docs["vectors"], 1);
        assert_eq!(docs["dense_store_present"], true);
        assert_eq!(docs["indexed_chunks"], 3);
        assert_eq!(docs["embedding_digests"], 2);
        assert!(docs.get("stats_source").is_none());
        let _ = fs::remove_dir_all(&fw);
    }

    #[test]
    fn retrieval_mode_round_trips_without_changing_legacy_entries() {
        let legacy = json!({"key":{"domain":"docs","project_id":"a","id":"guides"},
                            "name":"Guides","enabled":true});
        let mut entry: Entry = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(entry.retrieval_mode, None);
        assert_eq!(json!(entry), legacy);
        entry.retrieval_mode = Some(RetrievalMode::TreeIndex);
        let root = temp_root("collection-mode");
        run(&root, json!({"action":"configure","collection":entry}), false).unwrap();
        let loaded = Catalog::load(&root).unwrap();
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.entries[0].retrieval_mode, Some(RetrievalMode::TreeIndex));
        let list = execute(&root, None, false).unwrap();
        assert!(list["collections"].as_array().unwrap().iter().any(|item|
            item["id"] == "guides" && item["retrieval_mode"] == "tree_index"));
        assert_eq!(RagEngineKind::parse("tree_index"), Some(RagEngineKind::TreeIndex));
        assert_eq!(RagEngineKind::TreeIndex.as_str(), "tree_index");
    }

    fn configure(root: &Path, key: &Value, name: &str, enabled: bool) {
        run(
            root,
            json!({"action":"configure","collection":{"key":key,"name":name,"enabled":enabled}}),
            false,
        )
        .unwrap();
    }

    fn put(root: &Path, key: &Value, digest: &str, vector: [f32; 2]) {
        run(
            root,
            json!({"action":"upsert","key":key,"scope":"model","model":"org/demo","digest":digest,
            "vector":vector,"include_personal":true}),
            true,
        )
        .unwrap();
    }

    fn query(project: Option<&str>, domains: &[&str]) -> Value {
        json!({"action":"search","project_id":project,"domains":domains,"scope":"model","vector":[1,0],"top_k":1})
    }

    #[test]
    fn resolves_only_canonical_project_and_domain_paths() {
        let root = temp_root("collection-path");
        for domain in Domain::ALL {
            let mut key = Key {
                project_id: Some("app-1".into()),
                domain,
                id: None,
            };
            assert_eq!(
                key.path(&root).unwrap(),
                root.join("projects/app-1")
                    .join(format!("{}.vectors.sqlite3", domain.name()))
            );
            for invalid in [
                "",
                "..",
                "../a",
                "a/b",
                r"a\b",
                "c:",
                "A",
                "nul",
                "com1.txt",
                "a.",
                &"x".repeat(crate::dynamic_rag::MAX_SOURCE_ID_LEN + 1),
            ] {
                key.project_id = Some(invalid.into());
                assert!(key.path(&root).is_err(), "{invalid}");
                key.project_id = Some("app".into());
                key.id = Some(invalid.into());
                assert!(key.path(&root).is_err());
                key.id = None;
            }
        }
        let _link = RedirectGuard::new(root.join("projects"), &temp_root("collection-outside"));
        assert!(
            Key {
                project_id: Some("app".into()),
                domain: Domain::Docs,
                id: None
            }
            .path(&root)
            .is_err()
        );
    }

    #[test]
    fn project_and_domain_selection_precedes_cosine_top_k() {
        let root = temp_root("collection-isolation");
        for (project, domain, digest, vector) in [
            ("a", "docs", "a-doc", [0., 1.]),
            ("b", "docs", "b-doc", [1., 0.]),
            ("a", "threads", "a-thread", [1., 0.]),
        ] {
            let key = json!({"project_id":project,"domain":domain});

            put(&root, &key, digest, vector);
        }
        put(&root, &json!({"domain":"docs"}), "global", [1., 0.]);
        let hits = run(&root, query(Some("a"), &["docs"]), false).unwrap();
        assert_eq!(hits["hits"][0]["digest"], "a-doc");
        let both = run(&root, query(Some("a"), &["docs", "threads"]), false).unwrap();
        assert_eq!(both["hits"][0]["digest"], "a-thread");
        assert_eq!(both["hits"].as_array().unwrap().len(), 1);
        assert_eq!(
            run(&root, query(Some("missing"), &["docs"]), false).unwrap()["hits"],
            json!([])
        );
        let mut invalid = query(Some("a"), &["docs"]);
        invalid["top_k"] = json!(MAX_QUERY_TOP_K + 1);
        assert!(run(&root, invalid, false).is_err());
    }

    #[test]
    fn personal_requires_domain_policy_and_explicit_request() {
        let root = temp_root("collection-private");
        let key = json!({"project_id":"work","domain":"personal","id":"notes"});
        configure(&root, &key, "Notes", true);
        put(&root, &key, "private", [1., 0.]);
        let work = query(Some("work"), &["symbols", "docs", "threads", "lessons"]);
        assert_eq!(run(&root, work, true).unwrap()["hits"], json!([]));
        let mut personal = query(Some("work"), &["docs", "personal"]);
        assert_eq!(
            run(&root, personal.clone(), true),
            Err("personal_opt_in_required")
        );
        personal["include_personal"] = json!(true);
        assert_eq!(
            run(&root, personal.clone(), false),
            Err("personal_opt_in_required")
        );
        assert_eq!(
            run(&root, personal, true).unwrap()["hits"][0]["digest"],
            "private"
        );
    }

    #[test]
    fn custom_edits_preserve_rows_and_null_until_indexed() {
        let root = temp_root("collection-custom");
        let key = json!({"project_id":"a","domain":"docs_spec","id":"guides"});
        let lookup = || {
            execute(&root, None, false).unwrap()["collections"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["id"] == "guides")
                .unwrap()
                .clone()
        };
        configure(&root, &key, "Guides", true);
        assert_eq!(lookup()["vectors"], Value::Null);
        put(&root, &key, "guide", [1., 0.]);
        put(&root, &key, "guide", [0., 1.]);
        configure(&root, &key, "Renamed", false);
        let entry = lookup();
        assert_eq!(entry["name"], "Renamed");
        assert_eq!(entry["domain"], "docs");
        assert_eq!(entry["vectors"], 1);
        assert!(entry["on_disk_bytes"].as_u64().unwrap() > 0 && entry["updated_at"].is_string());
        let q = query(Some("a"), &["docs"]);
        assert_eq!(run(&root, q.clone(), false).unwrap()["hits"], json!([]));
        configure(&root, &key, "Renamed", true);
        assert_eq!(run(&root, q, false).unwrap()["hits"][0]["score"], 0.0);
    }

    #[test]
    fn persists_producer_metadata_and_rejects_mixed_models() {
        let root = temp_root("vector-meta");
        let key = json!({"domain":"docs"});
        let mut req =
            json!({"action":"upsert","key":key,"scope":"opaque","digest":"one","vector":[1,0]});
        assert_eq!(run(&root, req.clone(), false), Err("model_required"));
        req["model"] = json!("org/a");
        run(&root, req.clone(), false).unwrap();
        let stats = rag_sqlite::vector_stats(&root.join("docs.vectors.sqlite3")).unwrap();
        assert_eq!(stats.model.as_deref(), Some("org/a"));
        assert_eq!(stats.dimensions, Some(2));
        req["model"] = json!("org/b");
        assert_eq!(run(&root, req, false), Err("model_mismatch"));
    }

    #[test]
    fn failed_updates_leave_index_and_policy_intact() {
        let root = temp_root("collection-reject");
        let key = json!({"domain":"docs","project_id":"demo"});
        put(&root, &key, "one", [1., 0.]);
        let wrong_width = json!({"action":"upsert","key":key,"scope":"model",
            "digest":"one","vector":[1,0,0]});
        assert_eq!(run(&root, wrong_width, false), Err("dimension_mismatch"));
        let q = query(Some("demo"), &["docs"]);
        assert_eq!(
            run(&root, q.clone(), false).unwrap()["hits"][0]["digest"],
            "one"
        );
        fs::write(root.join(CATALOG), b"broken").unwrap();
        assert_eq!(run(&root, q, false), Err(UNAVAILABLE));
        let update =
            json!({"action":"configure","collection":{"key":key,"name":"Docs","enabled":true}});
        assert_eq!(run(&root, update, false), Err(UNAVAILABLE));
        assert_eq!(fs::read(root.join(CATALOG)).unwrap(), b"broken");
    }

    #[test]
    fn scoped_symbols_and_explicit_global_merge() {
        let fw = temp_root("repo-shards");
        let root = fw.join("index/vectors");
        for (project, vector) in [("orbis", [0., 1.]), ("pmi", [1., 0.])] {
            put(
                &root,
                &json!({"domain":"symbols","project_id":project}),
                project,
                vector,
            );
            let hits = run(&root, query(Some(project), &["symbols"]), false).unwrap();
            assert_eq!(hits["hits"][0]["digest"], project);
        }
        let mut req = query(None, &["symbols"]);
        assert_eq!(run(&root, req.clone(), false).unwrap()["hits"], json!([]));
        req["all_projects"] = json!(true);
        req["top_k"] = json!(2);
        let hits = run(&root, req.clone(), false).unwrap();
        assert_eq!(hits["hits"][0]["digest"], "pmi");
        assert_eq!(hits["hits"][1]["digest"], "orbis");
        req["project_id"] = json!("orbis");
        assert_eq!(run(&root, req, false), Err(INVALID));
        let live = crate::live_routes::scan_vector_collections(&fw);
        assert_eq!(live.len(), 2);
        for (row, name) in live.iter().zip(["symbols-orbis", "symbols-pmi"]) {
            assert_eq!(row["name"], name);
            assert_eq!(row["domain"], "symbols");
            assert_eq!(row["quantization"], "i8");
            assert_eq!(row["vectors"], 1);
            assert_eq!(row["model"], "org/demo");
            assert_eq!(row["dimensions"], 2);
            assert!(row["on_disk_bytes"].as_u64().unwrap() > 0);
        }
    }

    #[test]
    fn split_and_replace_by_digest_across_partitions() {
        assert_eq!(AUTO_SHARD_VECTOR_CAP, 50_000);
        let fw = temp_root("split-shards");
        let root = fw.join("index/vectors");
        let key: Key =
            serde_json::from_value(json!({"domain":"symbols","project_id":"orbis"})).unwrap();
        for digest in ["a", "b", "c", "d", "e"] {
            upsert(&root, &key, "model", digest, Some("org/demo"), &[0., 1.], 2).unwrap();
        }
        upsert(&root, &key, "model", "c", None, &[1., 0.], 2).unwrap();
        let hits = run(&root, query(Some("orbis"), &["symbols"]), false).unwrap();
        assert_eq!(hits["hits"][0]["digest"], "c");
        let listing = execute(&root, None, false).unwrap();
        let live = crate::live_routes::scan_vector_collections(&fw);
        assert_eq!(live.len(), 3);
        for (part, count) in [2, 2, 1].into_iter().enumerate() {
            let name = format!("symbols-orbis-p{part}");
            let row = listing["collections"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["shard"] == name)
                .unwrap();
            assert_eq!(row["vectors"], count);
            assert_eq!(row["quantization"], "i8");
            assert_eq!(live[part]["name"], name);
            assert_eq!(live[part]["vectors"], count);
        }
    }

    #[test]
    fn managed_float_shard_keeps_its_format_and_merges_batches() {
        let root = temp_root("managed-float");
        let path = root.join("symbols.vectors.sqlite3");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE collection_info(dimensions INTEGER, model TEXT);
            INSERT INTO collection_info VALUES(2,'org/demo');
            CREATE TABLE vectors(scope TEXT,digest TEXT,vec BLOB,PRIMARY KEY(scope,digest));",
        )
        .unwrap();
        let bytes: Vec<_> = [0f32, 1.].into_iter().flat_map(f32::to_ne_bytes).collect();
        conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?)
            INSERT INTO vectors SELECT 'model', CAST(x AS TEXT), ? FROM n",
            params![SEARCH_BATCH as i64, bytes],
        )
        .unwrap();
        put(&root, &json!({"domain":"symbols"}), "winner", [1., 0.]);
        let hit = run(&root, query(None, &["symbols"]), false).unwrap();
        assert_eq!(hit["hits"][0]["digest"], "winner");
        let stored: Vec<u8> = conn
            .query_row("SELECT vec FROM vectors WHERE digest='winner'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            stored,
            [1f32, 0.]
                .into_iter()
                .flat_map(f32::to_ne_bytes)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn compact_blobs_round_trip_with_float_ranking() {
        let root = temp_root("compact-roundtrip");
        let key = json!({"domain":"lessons"});
        let query_vec: Vec<f32> = (0..384).map(|i| (i as f32).sin()).collect();
        let mut expected = Vec::new();
        for (digest, offset) in [("a", 1.0), ("b", 0.1), ("c", 2.5)] {
            let values: Vec<f32> = (0..384).map(|i| (i as f32 + offset).sin()).collect();
            expected.push((
                digest,
                fw_core::rag_compact::cosine_f32(&query_vec, &values).unwrap(),
            ));
            run(&root,json!({"action":"upsert","key":key,"model":"demo","scope":"model","digest":digest,"vector":values}),false).unwrap();
        }
        let path = root.join("lessons.vectors.sqlite3");
        let conn = Connection::open(&path).unwrap();
        let bytes: i64 = conn
            .query_row("SELECT sum(length(vec)) FROM vectors", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bytes * 4, 3 * 384 * 4);
        let mut req = query(None, &["lessons"]);
        req["vector"] = json!(query_vec);
        req["top_k"] = json!(3);
        let hits = run(&root, req.clone(), false).unwrap();
        expected.sort_by(|a, b| b.1.total_cmp(&a.1));
        assert_eq!(hits["hits"].as_array().unwrap().len(), 3);
        for (hit, (digest, score)) in hits["hits"].as_array().unwrap().iter().zip(expected) {
            assert_eq!(hit["digest"], digest);
            assert!((hit["score"].as_f64().unwrap() - f64::from(score)).abs() < 0.005);
        }
        conn.execute("UPDATE vectors SET scale=-1", []).unwrap();
        assert_eq!(run(&root, req, false), Err("invalid_index"));
    }

    #[test]
    fn legacy_files_are_scope_filtered_read_only_and_never_project_fallbacks() {
        let root = temp_root("collection-legacy");
        for domain in ["symbols", "lessons"] {
            let path = root.join(format!("{domain}.vectors.sqlite3"));
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE vectors(scope TEXT NOT NULL,digest TEXT NOT NULL,vec BLOB NOT NULL,PRIMARY KEY(scope,digest));").unwrap();
            for (scope, vector) in [("model", [0f32, 1.]), ("outside", [1f32, 0.])] {
                let bytes: Vec<_> = vector.into_iter().flat_map(f32::to_ne_bytes).collect();
                conn.execute(
                    "INSERT INTO vectors VALUES(?,?,?)",
                    params![scope, scope, bytes],
                )
                .unwrap();
            }
            drop(conn);
            let before = fs::read(&path).unwrap();
            assert_eq!(
                rag_sqlite::vector_stats(&path).unwrap().quantization,
                Some("f32")
            );
            assert_eq!(
                run(&root, query(None, &[domain]), false).unwrap()["hits"][0]["digest"],
                "model"
            );
            assert_eq!(
                run(&root, query(Some("app"), &[domain]), false).unwrap()["hits"],
                json!([])
            );
            assert!(run(&root,json!({"action":"upsert","key":{"domain":domain},"scope":"model","digest":"new","vector":[1,0]}),false).is_err());
            assert_eq!(fs::read(path).unwrap(), before);
        }
    }

    /// Exhaustive single-pass ranking over every row, in `(key, digest)` order so the index's
    /// lower-row-first tie rule equals the production tie-break.
    fn reference_top_k(
        rows: &mut [(Key, String, Vec<f32>)],
        query: &[f32],
        top_k: usize,
    ) -> Vec<(String, f32)> {
        rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut index = QuantizedIndex::new(query.len()).unwrap();
        for (_, _, vector) in rows.iter() {
            index.push(vector).unwrap();
        }
        let query = QuantizedVector::quantize(query).unwrap();
        index
            .search(&query, top_k)
            .unwrap()
            .into_iter()
            .map(|hit| (rows[hit.row].1.clone(), hit.score))
            .collect()
    }

    fn shard_hits(
        root: &Path,
        project: Option<&str>,
        cross_project: bool,
        query: &[f32],
        top_k: usize,
    ) -> Vec<(String, f32)> {
        // Unoptimized parallel runs measure ranking parity, not the release latency budget.
        let budget = if cfg!(debug_assertions) {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(SQLITE_QUERY_DEADLINE_MS)
        };
        let deadline = Instant::now() + budget;
        search_sharded_until(
            root,
            ShardSelection { project, cross_project, domains: &Domain::ALL },
            "model",
            query,
            top_k,
            deadline,
        )
        .unwrap()
        .into_iter()
        .map(|hit| (hit.digest, hit.score))
        .collect()
    }

    fn test_key(project: Option<&str>, domain: &str) -> Key {
        serde_json::from_value(json!({"project_id":project,"domain":domain})).unwrap()
    }

    const TIE_FIXTURE_ROWS_PER_KEY: usize = 12;
    // Small enough that every key spreads over several physical partitions.
    const TIE_FIXTURE_PARTITION_CAP: usize = 3;
    // Large enough that fixture shards never split into extra partitions.
    const UNSPLIT_PARTITION_CAP: usize = 50;

    #[test]
    fn multi_shard_top_k_matches_exhaustive_ranking_with_cross_shard_ties() {
        let root = temp_root("shard-top-k");
        let tie_vectors: [[f32; 2]; 5] = [[1., 0.], [2., 0.], [1., 1.], [0., 1.], [-1., 0.]];
        let mut rows: Vec<(Key, String, Vec<f32>)> = Vec::new();
        let populated = [
            test_key(None, "symbols"),
            test_key(Some("orbis"), "symbols"),
            test_key(Some("orbis"), "docs"),
            test_key(Some("alpha"), "symbols"),
        ];
        for key in &populated {
            for n in 0..TIE_FIXTURE_ROWS_PER_KEY {
                let digest = format!("d{n:02}");
                let vector = tie_vectors[n % tie_vectors.len()];
                upsert(
                    &root,
                    key,
                    "model",
                    &digest,
                    Some("org/demo"),
                    &vector,
                    TIE_FIXTURE_PARTITION_CAP,
                )
                .unwrap();
                rows.push((key.clone(), digest, vector.to_vec()));
            }
        }
        // Equal scores in different shards: the lower key wins even with the larger digest.
        for (key, digest) in [
            (test_key(None, "symbols"), "zz-global"),
            (test_key(Some("orbis"), "symbols"), "aa-orbis"),
        ] {
            upsert(
                &root,
                &key,
                "model",
                digest,
                Some("org/demo"),
                &[1., 0.],
                UNSPLIT_PARTITION_CAP,
            )
            .unwrap();
            rows.push((key, digest.to_owned(), vec![1., 0.]));
        }
        // A shard holding rows for another scope only, and shards with no file at all
        // (orbis threads, lessons), contribute nothing.
        upsert(
            &root,
            &test_key(Some("orbis"), "threads"),
            "other-scope",
            "stranger",
            Some("org/demo"),
            &[1., 0.],
            UNSPLIT_PARTITION_CAP,
        )
        .unwrap();
        let query = [1., 0.];
        for top_k in [
            1,
            2,
            TIE_FIXTURE_ROWS_PER_KEY,
            MAX_QUERY_TOP_K,
            MAX_QUERY_TOP_K.min(rows.len()),
        ] {
            let all = reference_top_k(&mut rows.clone(), &query, top_k);
            assert_eq!(shard_hits(&root, None, true, &query, top_k), all);
            let mut orbis: Vec<_> = rows
                .iter()
                .filter(|r| r.0.project_id.as_deref() == Some("orbis"))
                .cloned()
                .collect();
            let want = reference_top_k(&mut orbis, &query, top_k);
            assert_eq!(shard_hits(&root, Some("orbis"), false, &query, top_k), want);
        }
        let ranked = shard_hits(&root, None, true, &query, MAX_QUERY_TOP_K);
        let position = |digest: &str| ranked.iter().position(|hit| hit.0 == digest).unwrap();
        assert_eq!(
            ranked[position("zz-global")].1,
            ranked[position("aa-orbis")].1
        );
        assert!(position("zz-global") < position("aa-orbis"));
        // Fewer matches than top_k returns them all and never pads.
        let narrow = shard_hits(&root, Some("orbis"), false, &[-1., 0.], MAX_QUERY_TOP_K);
        assert!(narrow.len() < MAX_QUERY_TOP_K);
        assert_eq!(narrow.len(), 2 * TIE_FIXTURE_ROWS_PER_KEY + 1);
        // An all-empty selection still reports no shards instead of an empty list.
        assert_eq!(
            search_sharded_until(
                &root,
                ShardSelection { project: Some("missing"), cross_project: false, domains: &Domain::ALL },
                "model",
                &query,
                3,
                Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS)
            )
            .err(),
            Some(ShardSearchError::NoShards)
        );
    }

    const LATENCY_DIMENSIONS: usize = 384;
    const LATENCY_SHARDS: usize = 4;
    // Two full batches plus a partial third batch per shard.
    const LATENCY_ROWS_PER_SHARD: usize = 2 * SEARCH_BATCH + 421;
    const LATENCY_RUNS: usize = 15;
    const LATENCY_CODE_SPAN: u64 = 255;
    const LATENCY_CODE_OFFSET: i64 = 127;
    const LATENCY_STEP_SCALE: f32 = 0.01;

    #[test]
    fn multi_shard_latency_fixture_matches_exhaustive_ranking() {
        let root = temp_root("shard-latency");
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next_code = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            // Stays inside -127..=127: -128 is not a valid persisted code.
            ((state % LATENCY_CODE_SPAN) as i64 - LATENCY_CODE_OFFSET) as i8
        };
        // (key, digest, codes, step) for every stored row, seed rows included.
        let mut stored: Vec<(Key, String, Vec<i8>, f32)> = Vec::new();
        let seed = QuantizedVector::quantize(&[1.; LATENCY_DIMENSIONS]).unwrap();
        for domain in ["symbols", "docs", "threads", "lessons"]
            .into_iter()
            .take(LATENCY_SHARDS)
        {
            let key = test_key(Some("orbis"), domain);
            // The production upsert creates the shard schema and its first row.
            upsert(
                &root,
                &key,
                "model",
                "seed",
                Some("org/demo"),
                &[1.; LATENCY_DIMENSIONS],
                UNSPLIT_PARTITION_CAP,
            )
            .unwrap();
            stored.push((
                key.clone(),
                "seed".into(),
                seed.codes().to_vec(),
                seed.scale(),
            ));
            let mut conn = Connection::open(key.path(&root).unwrap()).unwrap();
            let tx = conn.transaction().unwrap();
            {
                let mut insert = tx
                    .prepare("INSERT INTO vectors(scope,digest,vec,scale) VALUES('model',?,?,?)")
                    .unwrap();
                for n in 0..LATENCY_ROWS_PER_SHARD {
                    let codes: Vec<i8> = (0..LATENCY_DIMENSIONS).map(|_| next_code()).collect();
                    let digest = format!("r{n:06}");
                    let bytes: Vec<u8> = codes.iter().map(|&c| c as u8).collect();
                    insert
                        .execute(params![digest, bytes, LATENCY_STEP_SCALE])
                        .unwrap();
                    stored.push((key.clone(), digest, codes, LATENCY_STEP_SCALE));
                }
            }
            tx.commit().unwrap();
        }
        // The exhaustive reference ranks in the production (key, digest) order.
        stored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut exhaustive = QuantizedIndex::new(LATENCY_DIMENSIONS).unwrap();
        for (_, _, codes, step) in &stored {
            let bytes: Vec<u8> = codes.iter().map(|&c| c as u8).collect();
            exhaustive.push_encoded(&bytes, *step).unwrap();
        }
        let query: Vec<f32> = (0..LATENCY_DIMENSIONS)
            .map(|i| ((i * 7 % 13) as f32) - 6.)
            .collect();
        let want: Vec<(String, f32)> = exhaustive
            .search(&QuantizedVector::quantize(&query).unwrap(), MAX_QUERY_TOP_K)
            .unwrap()
            .into_iter()
            .map(|hit| (stored[hit.row].1.clone(), hit.score))
            .collect();
        let mut timings = Vec::with_capacity(LATENCY_RUNS);
        for _ in 0..LATENCY_RUNS {
            let started = Instant::now();
            let got = shard_hits(&root, Some("orbis"), false, &query, MAX_QUERY_TOP_K);
            timings.push(started.elapsed());
            assert_eq!(got, want);
        }
        timings.sort();
        eprintln!(
            "search_sharded latency, {LATENCY_SHARDS} shards x {} rows x {LATENCY_DIMENSIONS} dims, top_k {MAX_QUERY_TOP_K}: min {:?}, median {:?}, max {:?}",
            LATENCY_ROWS_PER_SHARD + 1,
            timings[0],
            timings[LATENCY_RUNS / 2],
            timings[LATENCY_RUNS - 1],
        );
    }
}

#[test]
fn expired_search_does_not_wait_for_collection_lock() {
    let root = crate::storage::tests::temp_root("busy-collection");
    let _busy = ROOTS.lock_file(&root).unwrap();
    let other = root.join("independent-collection");
    assert!(matches!(
        search_sharded_until(
            &other,
            ShardSelection { project: None, cross_project: false, domains: &Domain::ALL },
            "model",
            &[1.0],
            1,
            Instant::now() + Duration::from_secs(2)
        ),
        Err(ShardSearchError::NoShards)
    ));
    let result = search_sharded_until(
        &root.join("."),
        ShardSelection { project: None, cross_project: false, domains: &Domain::ALL },
        "model",
        &[1.0],
        1,
        Instant::now() + Duration::from_millis(3),
    );
    assert_eq!(result.err(), Some(ShardSearchError::DeadlineExceeded));
    fs::remove_dir(root).unwrap();
}
