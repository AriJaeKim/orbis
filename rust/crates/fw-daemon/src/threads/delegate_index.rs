//! Slim, display-only index of every delegate run.
//!
//! Delegate files hold task packets, receipts and checkpoints of up to 256 KiB
//! each, and a busy orchestrator owns thousands of them. Lists need a few short
//! fields, so this index keeps only those and rereads a file only when its
//! directory entry changed. Creates, updates and deletes from any process show
//! up on the next read. Never authorize an action from a row: read the run.
use super::{
    model::{DelegateRun, DelegateState, StoreError},
    store::ThreadStore,
    validation::validate_id,
};
use crate::storage::{FileStamp, dir_stamp, verify_dir_no_reparse};
use chrono::DateTime;
use std::{
    cmp::Reverse,
    collections::HashMap,
    fs,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant, SystemTime},
};

const MAX_TITLE_CHARS: usize = 160;
const MAX_SUMMARY_CHARS: usize = 240;
/// Writes from other processes replace files, which moves the directory stamp.
/// Rescan this often anyway, so an edit made in place by hand still shows up.
const MAX_SCAN_AGE: Duration = Duration::from_secs(30);

pub(super) type IndexCache = Arc<Mutex<Cached>>;

/// What a scan saw. The index stays current until one of these moves on.
#[derive(Clone, Copy)]
struct Scan {
    dir: SystemTime,
    /// `ThreadStore::delegate_writes`, so our own writes never depend on how
    /// finely the filesystem stamps a directory.
    writes: u64,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Cached {
    entries: HashMap<String, (Option<FileStamp>, Arc<DelegateRow>)>,
    index: Arc<DelegateIndex>,
    /// Entries differ from `index`. Survives a refresh that failed part way.
    dirty: bool,
    /// The last scan that found only settled files.
    scanned: Option<Scan>,
    #[cfg(test)]
    pub(super) scans: usize,
    #[cfg(test)]
    pub(super) parsed: usize,
}

impl std::fmt::Debug for Cached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegateIndex")
            .field("entries", &self.entries.len())
            .finish()
    }
}

/// One list row. Prompts, packets, receipts, checkpoints and the whole summary
/// stay on `GET /v1/delegates/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct DelegateRow {
    pub id: String,
    pub parent_thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub provider: String,
    pub model: String,
    pub worktree: Option<String>,
    pub state: DelegateState,
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub summary_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    pub updated_at: String,
    pub execution_role: fw_contract::delegation_contract::ExecutionRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seat_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub delegation_depth: u8,
    #[serde(skip)]
    updated: i64,
}

impl DelegateRow {
    fn new(run: DelegateRun) -> Self {
        let clip = |text: &str, max: usize| {
            let clean = crate::harness_api::redact_text(text);
            let end = clean
                .char_indices()
                .nth(max)
                .map_or(clean.len(), |(at, _)| at);
            (clean[..end].to_owned(), end < clean.len())
        };
        let title = run
            .task_packet
            .as_ref()
            .map(|packet| clip(&packet.objective, MAX_TITLE_CHARS).0);
        let (summary, summary_truncated) = run
            .summary
            .as_deref()
            .map(|text| clip(text, MAX_SUMMARY_CHARS))
            .unzip();
        Self {
            updated: nanos(&run.updated_at),
            id: run.id,
            parent_thread_id: run.parent_thread_id,
            title,
            provider: run.provider,
            model: run.model,
            worktree: run.worktree,
            state: run.state,
            summary,
            summary_truncated: summary_truncated.unwrap_or(false),
            started_at: run.started_at,
            updated_at: run.updated_at,
            execution_role: run.execution_role,
            seat_id: run.seat_id,
            root_task_id: run.root_task_id,
            parent_run_id: run.parent_run_id,
            delegation_depth: run.delegation_depth,
        }
    }

    pub(crate) fn key(&self) -> DelegateKey {
        DelegateKey {
            finished: false,
            updated: Reverse(self.updated),
            id: self.id.clone(),
        }
    }

    /// Running children sort ahead of finished ones under their parent.
    fn child_key(&self) -> DelegateKey {
        DelegateKey {
            finished: self.state.is_terminal(),
            ..self.key()
        }
    }
}

/// Unix nanoseconds, so equal instants written with other offsets still sort together.
pub(crate) fn nanos(stamp: &str) -> i64 {
    DateTime::parse_from_rfc3339(stamp)
        .ok()
        .and_then(|at| at.timestamp_nanos_opt())
        .unwrap_or(i64::MIN)
}

/// Total list order, newest first. A cursor names the last row already sent, so
/// a page stays valid when rows are added, updated or removed around it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DelegateKey {
    finished: bool,
    updated: Reverse<i64>,
    id: String,
}

impl DelegateKey {
    pub(crate) fn new(updated_at: &str, id: &str) -> Self {
        Self {
            finished: false,
            updated: Reverse(nanos(updated_at)),
            id: id.to_owned(),
        }
    }

    pub(crate) fn encode(&self) -> String {
        hex::encode(format!(
            "{}:{}:{}",
            u8::from(self.finished),
            self.updated.0,
            self.id
        ))
    }

    pub(crate) fn decode(raw: &str) -> Option<Self> {
        const MAX_CURSOR_BYTES: usize = 1024;
        if raw.len() > MAX_CURSOR_BYTES {
            return None;
        }
        let text = String::from_utf8(hex::decode(raw).ok()?).ok()?;
        let mut parts = text.splitn(3, ':');
        let finished = match parts.next()? {
            "0" => false,
            "1" => true,
            _ => return None,
        };
        let updated = Reverse(parts.next()?.parse().ok()?);
        let id = parts.next().filter(|id| !id.is_empty())?.to_owned();
        Some(Self {
            finished,
            updated,
            id,
        })
    }
}

#[derive(Default)]
struct Children {
    /// Positions in `rows`, running first, then newest first.
    rows: Vec<usize>,
    running: usize,
}

/// Immutable snapshot shared by every reader until a file changes.
#[derive(Default)]
pub(crate) struct DelegateIndex {
    rows: Vec<Arc<DelegateRow>>,
    parents: HashMap<String, Children>,
}

/// One page of a parent's subthreads.
pub(crate) struct ChildPage<'a> {
    pub rows: Vec<&'a DelegateRow>,
    pub total: usize,
    pub running: usize,
    pub next: Option<DelegateKey>,
}

impl DelegateIndex {
    fn build(mut rows: Vec<Arc<DelegateRow>>) -> Self {
        rows.sort_unstable_by(|a, b| (b.updated, &a.id).cmp(&(a.updated, &b.id)));
        let mut parents = HashMap::<String, Children>::new();
        for (at, row) in rows.iter().enumerate() {
            if !parents.contains_key(&row.parent_thread_id) {
                parents.insert(row.parent_thread_id.clone(), Children::default());
            }
            let children = parents.get_mut(&row.parent_thread_id).expect("inserted");
            children.running += usize::from(!row.state.is_terminal());
            children.rows.push(at);
        }
        for children in parents.values_mut() {
            // Stable: each group keeps the newest-first order of `rows`.
            children
                .rows
                .sort_by_key(|&at| rows[at].state.is_terminal());
        }
        Self { rows, parents }
    }

    pub(crate) fn total(&self) -> usize {
        self.rows.len()
    }

    /// Exact `(total, running)` counts for one parent thread.
    pub(crate) fn counts(&self, parent: &str) -> (usize, usize) {
        self.parents
            .get(parent)
            .map_or((0, 0), |children| (children.rows.len(), children.running))
    }

    /// Runs after `after`, newest first.
    pub(crate) fn after<'a>(
        &'a self,
        after: Option<&DelegateKey>,
    ) -> impl Iterator<Item = &'a DelegateRow> + use<'a> {
        let start = after.map_or(0, |key| self.rows.partition_point(|row| row.key() <= *key));
        self.rows[start..].iter().map(Arc::as_ref)
    }

    /// Without a cursor: running children (at most `max_running`) and the
    /// newest `limit` others. With one: the next `limit` rows.
    pub(crate) fn children(
        &self,
        parent: &str,
        after: Option<&DelegateKey>,
        limit: usize,
        max_running: usize,
    ) -> ChildPage<'_> {
        static NONE: Children = Children {
            rows: Vec::new(),
            running: 0,
        };
        let children = self.parents.get(parent).unwrap_or(&NONE);
        let (start, take) = match after {
            None => (0, children.running.min(max_running) + limit),
            Some(key) => (
                children
                    .rows
                    .partition_point(|&at| self.rows[at].child_key() <= *key),
                limit,
            ),
        };
        let end = (start + take).min(children.rows.len());
        let rows: Vec<_> = children.rows[start..end]
            .iter()
            .map(|&at| self.rows[at].as_ref())
            .collect();
        ChildPage {
            next: rows
                .last()
                .filter(|_| end < children.rows.len())
                .map(|row| row.child_key()),
            total: children.rows.len(),
            running: children.running,
            rows,
        }
    }
}

impl ThreadStore {
    /// The current index. Costs one stat while the directory is quiet, and one
    /// directory read when no delegate file changed.
    pub(crate) fn delegate_index(&self) -> Result<Arc<DelegateIndex>, StoreError> {
        // Hold the lock across a refresh so concurrent polls share one cold scan.
        let mut cache = self
            .delegate_index
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        verify_dir_no_reparse(&self.delegates_dir)?;
        let now = SystemTime::now();
        // Both taken before the scan: a write during it moves them again.
        let writes = self.delegate_writes.load(Ordering::Acquire);
        let dir = dir_stamp(&self.delegates_dir, now);
        let started = Instant::now();
        if let Some(last) = cache.scanned
            && dir == Some(last.dir)
            && writes == last.writes
            && started.duration_since(last.at) < MAX_SCAN_AGE
        {
            return Ok(Arc::clone(&cache.index));
        }
        cache.scanned = None;
        #[cfg(test)]
        {
            cache.scans += 1;
        }
        let mut settled = true;
        let mut seen = 0;
        let mut changed = Vec::new();
        for entry in fs::read_dir(&self.delegates_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(StoreError::Corrupt("non-UTF-8 delegate filename".into()));
            };
            if name.starts_with(".fw-") && name.ends_with(".tmp") {
                continue;
            }
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            seen += 1;
            let stamp = entry
                .metadata()
                .ok()
                .and_then(|meta| FileStamp::from_metadata(&meta))
                .filter(|stamp| stamp.settled(now));
            settled &= stamp.is_some();
            if stamp.is_none() || cache.entries.get(id).is_none_or(|(old, _)| *old != stamp) {
                validate_id(id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
                changed.push((id.to_owned(), entry.path(), stamp));
            }
        }
        for (id, path, stamp) in changed {
            let bytes = match Self::delegate_bytes(&id, &path) {
                // Deleted since the directory read.
                Err(StoreError::NotFound(_)) => {
                    seen -= 1;
                    cache.dirty |= cache.entries.remove(&id).is_some();
                    continue;
                }
                bytes => bytes?,
            };
            let row = DelegateRow::new(Self::parse_delegate(&id, &bytes)?.delegate);
            #[cfg(test)]
            {
                cache.parsed += 1;
            }
            match cache.entries.get_mut(&id) {
                // Rewritten with nothing a list shows: keep the shared snapshot.
                Some((old, kept)) if **kept == row => *old = stamp,
                _ => {
                    cache.dirty = true;
                    cache.entries.insert(id, (stamp, Arc::new(row)));
                }
            }
        }
        // Every listed file has an entry now, so extra entries were deleted.
        if cache.entries.len() != seen {
            cache.dirty = true;
            let mut listed = std::collections::HashSet::with_capacity(seen);
            for entry in fs::read_dir(&self.delegates_dir)? {
                if let Ok(name) = entry?.file_name().into_string()
                    && let Some(id) = name.strip_suffix(".json")
                {
                    listed.insert(id.to_owned());
                }
            }
            cache.entries.retain(|id, _| listed.contains(id));
        }
        if cache.dirty {
            let rows = cache.entries.values().map(|(_, row)| Arc::clone(row));
            cache.index = Arc::new(DelegateIndex::build(rows.collect()));
            cache.dirty = false;
        }
        cache.scanned = dir.filter(|_| settled).map(|dir| Scan {
            dir,
            writes,
            at: started,
        });
        Ok(Arc::clone(&cache.index))
    }
}

#[cfg(test)]
#[path = "tests/delegate_index.rs"]
mod tests;
