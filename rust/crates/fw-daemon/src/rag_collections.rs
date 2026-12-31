//! Local embedding exchange for indexers and retrieval clients. A project selects
//! a physical shard, never a post-filter over a shared top-K.
use crate::{
    concurrency::FileMutationQueue,
    dynamic_rag::{RagEngineKind, RagPolicyStore, validate_label, validate_slug_id},
    live_routes::{system_time_to_rfc3339, vector_file_stats},
    rag_sqlite::{self, MAX_QUERY_TOP_K, SQLITE_BUSY_TIMEOUT_MS, SQLITE_QUERY_DEADLINE_MS},
    sqlite_pool,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use fw_core::rag_compact::{QuantizedIndex, QuantizedVector};
use fw_http_proto::{Head, Response, json_response};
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

mod registration;
#[cfg(test)]
mod tests;
pub(crate) use registration::register_projects;

include!("rag_collections/requests.rs");

include!("rag_collections/execution.rs");
