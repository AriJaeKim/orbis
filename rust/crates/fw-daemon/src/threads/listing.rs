//! Take a metadata snapshot or select a fully validated page under the file lock.
use super::{
    MAIN_CONSOLE_THREAD_ID, StoreError, ThreadRecord, ThreadStore, is_main_console,
    is_main_console_id, validate_id,
};
use crate::storage::FileStamp;
use chrono::Utc;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::SystemTime,
};

type Flight = OnceLock<Option<Vec<ThreadMetadata>>>;

/// Only readers already waiting on this scan may reuse its result. Never let
/// a display-only stamp hit satisfy a reader that needs validated bytes.
#[derive(Debug, Default)]
pub(super) struct Snapshots {
    flights: [Mutex<Weak<Flight>>; 2],
    #[cfg(test)]
    enumerations: std::sync::atomic::AtomicUsize,
}

impl ThreadStore {
    fn thread_entries(&self) -> std::io::Result<fs::ReadDir> {
        #[cfg(test)]
        self.snapshots.enumerations.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        fs::read_dir(&self.threads_dir)
    }
}

/// Stamps of every file that feeds one metadata row.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RowStamp {
    record: FileStamp,
    preferences: Option<FileStamp>,
    permission_ceiling: Option<FileStamp>,
}

/// One bulk directory read for a summary list, taken before any file is opened.
/// It replaces three opens and hashes per thread when nothing changed.
struct Stamps {
    taken: SystemTime,
    threads: HashMap<String, FileStamp>,
    ceilings: HashMap<String, FileStamp>,
}

impl Stamps {
    /// `None` when any entry cannot be stamped. The caller then hashes every file.
    fn take(store: &ThreadStore) -> Option<Self> {
        let scan = |entries: fs::ReadDir| {
            let mut stamps = HashMap::new();
            for entry in entries {
                let entry = entry.ok()?;
                // Directories hold no row data. A redirected file must reach the
                // guarded open, which reports it.
                let meta = entry.metadata().ok()?;
                if meta.is_dir() && !crate::storage::is_reparse_or_symlink(&meta)
                    && !entry.file_name().to_str()?.ends_with(".json")
                {
                    continue;
                }
                stamps.insert(
                    entry.file_name().into_string().ok()?,
                    FileStamp::from_metadata(&meta)?,
                );
            }
            Some(stamps)
        };
        Some(Self {
            taken: SystemTime::now(),
            threads: scan(store.thread_entries().ok()?)?,
            ceilings: scan(fs::read_dir(&store.permission_ceilings_dir).ok()?)?,
        })
    }

    /// The row's stamp, once every file behind it has been quiet long enough.
    fn row(&self, id: &str) -> Option<RowStamp> {
        let row = RowStamp {
            record: *self.threads.get(&format!("{id}.json"))?,
            preferences: self.threads.get(&format!("{id}.preferences")).copied(),
            permission_ceiling: self.ceilings.get(&format!("{id}.json")).copied(),
        };
        [Some(row.record), row.preferences, row.permission_ceiling]
            .iter()
            .flatten()
            .all(|stamp| stamp.settled(self.taken))
            .then_some(row)
    }

    fn log_is_empty(&self, id: &str) -> bool {
        self.threads
            .get(&format!("{id}.messages.jsonl"))
            .is_some_and(FileStamp::is_empty)
    }
}

struct Entry {
    stamp: Option<RowStamp>,
    seen: bool,
    record: blake3::Hash,
    preferences: Option<blake3::Hash>,
    permission_ceiling: Option<blake3::Hash>,
    row: ThreadRecord,
    count: Option<usize>,
}

#[derive(Default)]
pub(super) struct ListingCache {
    entries: HashMap<String, Entry>,
    #[cfg(test)]
    hits: usize,
    #[cfg(test)]
    bodies_read: usize,
}

impl std::fmt::Debug for ListingCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListingCache")
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl ListingCache {
    // The thread file lock serializes clones. Keep the mutex out of disk I/O,
    // and discard the snapshot on errors so the next read revalidates it.
    fn take(store: &ThreadStore) -> Self {
        std::mem::take(&mut *store.listing.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn publish(mut self, store: &ThreadStore) {
        self.entries.retain(|_, entry| std::mem::take(&mut entry.seen));
        *store.listing.lock().unwrap_or_else(|e| e.into_inner()) = self;
    }

    /// Reuse a row whose files are unchanged by stamp. Only summary lists may
    /// call this: anything that acts on a row reads and hashes it instead.
    fn unchanged(&mut self, id: &str, stamp: RowStamp) -> Option<(ThreadRecord, Option<usize>)> {
        let entry = self.entries.get_mut(id)?;
        if entry.stamp != Some(stamp) {
            return None;
        }
        entry.seen = true;
        #[cfg(test)]
        {
            self.hits += 1;
        }
        Some((entry.row.clone(), entry.count))
    }

    fn read(
        &mut self,
        store: &ThreadStore,
        id: &str,
        path: &Path,
        stamp: Option<RowStamp>,
    ) -> Result<(ThreadRecord, Option<usize>), StoreError> {
        #[cfg(test)]
        {
            self.bodies_read += 1;
        }
        // Hash the exact bytes we validate, including preference and ceiling changes from peer stores.
        let raw = ThreadStore::thread_bytes(id, path)?;
        let prefs = store.preference_bytes(id)?;
        let ceiling = store.permission_ceiling_bytes(id)?;
        let record = blake3::hash(&raw);
        let preferences = prefs.as_deref().map(blake3::hash);
        let permission_ceiling = ceiling.as_deref().map(blake3::hash);
        if let Some(entry) = self.entries.get_mut(id)
            && entry.record == record
            && entry.preferences == preferences
            && entry.permission_ceiling == permission_ceiling
        {
            entry.seen = true;
            // The bytes still match, so an earlier stamp still describes them.
            entry.stamp = stamp.or(entry.stamp);
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return Ok((entry.row.clone(), entry.count));
        }
        let (row, count) = ThreadStore::thread_record(
            ThreadStore::parse_thread_file(id, &raw)?,
            ThreadStore::parse_preferences(prefs.as_deref())?,
            ThreadStore::parse_permission_ceiling_safe(ceiling.as_deref()),
        );
        // Never retain inline legacy messages, reconciled logs or clear audit data.
        const MAX_RECORDS: usize = 4096;
        self.entries.remove(id);
        if row.messages.is_empty() && self.entries.len() < MAX_RECORDS {
            self.entries.insert(
                id.to_owned(),
                Entry {
                    stamp,
                    seen: true,
                    record,
                    preferences,
                    permission_ceiling,
                    row: row.clone(),
                    count,
                },
            );
        }
        Ok((row, count))
    }
}

/// Lightweight thread metadata snapshot for callers that do not need message payloads.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct ThreadMetadata {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub model: String,
    #[serde(flatten)]
    pub permission_ceiling: Option<super::model::ThreadCeiling>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub role: Option<String>,
    pub project_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub pinned: bool,
    pub settled: bool,
    pub starred: bool,
    pub archived: bool,
    pub message_count: Option<usize>,
    #[serde(skip)]
    pub(crate) main: bool,
}

// Full pages need owned keys for the bounded map. Metadata can sort by reference.
fn list_key<T>(
    archived: Option<bool>,
    pinned: bool,
    main: bool,
    updated_at: T,
    id: T,
) -> (bool, bool, Reverse<T>, T) {
    (
        archived.is_some() && !pinned,
        !main,
        Reverse(updated_at),
        id,
    )
}

fn matches_list(
    project: Option<&str>,
    archived: Option<bool>,
    row_project: Option<&str>,
    row_archived: bool,
) -> bool {
    project.is_none_or(|p| row_project == Some(p)) && archived.is_none_or(|a| row_archived == a)
}

impl ThreadStore {
    /// Listed record bodies read so far. The main console is read outside the cache.
    #[cfg(test)]
    pub(crate) fn listed_bodies_read(&self) -> usize {
        self.listing.lock().unwrap().bodies_read
    }

    fn metadata_row(
        &self,
        (row, committed): (ThreadRecord, Option<usize>),
        stamps: Option<&Stamps>,
    ) -> ThreadMetadata {
        // JSONL sync commits before metadata replacement. Even a saved zero can
        // be stale. Only an inline record or a confirmed empty log proves a count
        // without parsing history. Leave recovery and audit reconciliation to detail.
        let message_count = match committed {
            None => Some(row.messages.len()),
            Some(0) if stamps.is_some_and(|s| s.log_is_empty(&row.id)) => Some(0),
            Some(0) if stamps.is_some() => None,
            Some(0) => fs::symlink_metadata(self.messages_path(&row.id))
                .ok()
                .filter(|m| {
                    m.is_file() && !crate::storage::is_reparse_or_symlink(m) && m.len() == 0
                })
                .map(|_| 0),
            Some(_) => None,
        };
        ThreadMetadata {
            main: is_main_console(&row),
            id: row.id,
            title: row.title,
            provider: row.provider,
            model: row.model,
            permission_ceiling: row.permission_ceiling,
            effort: row.effort,
            role: row.role,
            project_id: row.project_id,
            created_at: row.created_at,
            updated_at: row.updated_at,
            pinned: row.pinned,
            settled: row.settled,
            starred: row.starred,
            archived: row.archived,
            message_count,
        }
    }

    /// Snapshot only thread metadata under the file lock without reading `.jsonl` message logs.
    /// Every record is read and hashed, so callers may act on the result.
    pub(crate) fn list_metadata(&self) -> Result<Vec<ThreadMetadata>, StoreError> {
        self.metadata_snapshot(false)
    }

    fn metadata_snapshot(&self, trust_stamps: bool) -> Result<Vec<ThreadMetadata>, StoreError> {
        let slot = &self.snapshots.flights[usize::from(trust_stamps)];
        loop {
            let flight = {
                let mut current = slot.lock().unwrap_or_else(|e| e.into_inner());
                current.upgrade().unwrap_or_else(|| {
                    let flight = Arc::new(Flight::new());
                    *current = Arc::downgrade(&flight);
                    flight
                })
            };
            let mut error = None;
            flight.get_or_init(|| {
                let lock = self.thread_lock();
                let result = match lock {
                    Ok(ref _file) => self.scan_metadata(trust_stamps),
                    Err(e) => Err(e),
                };
                // Detach before releasing the file lock. A reader arriving
                // after a subsequent write must take a fresh snapshot.
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Weak::new();
                result.map_err(|e| error = Some(e)).ok()
            });
            if let Some(e) = error {
                return Err(e);
            }
            // Move the rows out for a solitary poll. On failure waiters retry
            // under the lock so each caller gets its original StoreError.
            if let Some(rows) = Arc::unwrap_or_clone(flight).into_inner().flatten() {
                return Ok(rows);
            }
        }
    }

    fn scan_metadata(&self, trust_stamps: bool) -> Result<Vec<ThreadMetadata>, StoreError> {
        let stamps = trust_stamps.then(|| Stamps::take(self)).flatten();
        let stamps = stamps.as_ref();
        let mut cache = ListingCache::take(self);
        let mut out = Vec::new();
        let main_path = self.thread_path(MAIN_CONSOLE_THREAD_ID)?;
        let console = if crate::storage::regular_exists_no_follow(&main_path)? {
            self.read_thread_record(MAIN_CONSOLE_THREAD_ID, &main_path)?
        } else {
            (self.ensure_main_console_locked(Utc::now())?, Some(0))
        };
        out.push(self.metadata_row(console, stamps));
        let mut leads = super::project_assignment::NativeLeads::default();
        let names: Box<dyn Iterator<Item = Result<_, StoreError>> + '_> = match stamps {
            Some(s) => Box::new(s.threads.keys().map(|name| Ok(std::borrow::Cow::Borrowed(name.as_str())))),
            None => Box::new(self.thread_entries()?.map(|entry| {
                entry?.file_name().into_string().map(std::borrow::Cow::Owned)
                    .map_err(|_| StoreError::Corrupt("non-UTF-8 thread filename".into()))
            })),
        };
        for name in names {
            let name = name?;
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if is_main_console_id(id) {
                continue;
            }
            validate_id(id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
            let stamp = stamps.and_then(|s| s.row(id));
            let (mut row, committed) = match stamp.and_then(|s| cache.unchanged(id, s)) {
                Some(hit) => hit,
                None => cache.read(self, id, &self.threads_dir.join(name.as_ref()), stamp)?,
            };
            leads.apply(self, &mut row)?;
            out.push(self.metadata_row((row, committed), stamps));
        }
        cache.publish(self);
        Ok(out)
    }

    /// Display rows for a poll. An unchanged file is recognized by its stamp, so a
    /// steady list opens no thread, preference, ceiling or message file.
    pub(crate) fn list_summaries(
        &self,
        project: Option<&str>,
        archived: Option<bool>,
    ) -> Result<Vec<ThreadMetadata>, StoreError> {
        let mut rows = self.metadata_snapshot(true)?;
        rows.retain(|row| matches_list(project, archived, row.project_id.as_deref(), row.archived));
        rows.sort_unstable_by(|a, b| {
            list_key(archived, a.pinned, a.main, &a.updated_at, &a.id).cmp(&list_key(
                archived,
                b.pinned,
                b.main,
                &b.updated_at,
                &b.id,
            ))
        });
        Ok(rows)
    }

    pub(crate) fn list_page(
        &self,
        project: Option<&str>,
        archived: Option<bool>,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        let lock = self.thread_lock()?;
        let mut cache = ListingCache::take(self);
        let max = limit.unwrap_or(usize::MAX);
        let matches = |row: &ThreadRecord, lead: Option<&str>| {
            matches_list(project, archived, row.project_id.as_deref().or(lead), row.archived)
        };
        // Only archive-filtered routes have the stable pinned-first sort.
        let key = |row: &ThreadRecord| {
            list_key(
                archived,
                row.pinned,
                is_main_console(row),
                row.updated_at.clone(),
                row.id.clone(),
            )
        };
        let mut page = BTreeMap::new();
        let safe_audit_dir = crate::storage::verify_dir_no_reparse(&self.clear_events_dir).is_ok();
        let mut leads = super::project_assignment::NativeLeads::default();
        let console = self.ensure_main_console_locked(Utc::now())?;
        if max > 0 && matches(&console, None) {
            page.insert(key(&console), console);
        }
        for entry in fs::read_dir(&self.threads_dir)? {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return Err(StoreError::Corrupt("non-UTF-8 thread filename".into()));
            };
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if is_main_console_id(id) {
                continue;
            }
            validate_id(id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
            let (mut row, count) = cache.read(self, id, &path, None)?;
            let lead = leads.project(self, &row)?;
            let eligible = max > 0 && matches(&row, lead);
            let outside = !eligible
                || (page.len() == max
                    && page
                        .last_key_value()
                        .is_some_and(|(worst, _)| key(&row) >= *worst));
            // A zero-length log has no bytes to hash or recover. Still open it
            // through the regular-file guard and check both audit files.
            let empty = count == Some(0)
                && self
                    .open_message_log(&self.messages_path(id), fs::OpenOptions::new().read(true))?
                    .1
                    .len()
                    == 0
                && safe_audit_dir
                && !crate::storage::regular_exists_no_follow(&self.pending_clear_events_path(id)?)?
                && !crate::storage::regular_exists_no_follow(&self.clear_events_path(id)?)?;
            if let Some(count) = count.filter(|_| !empty) {
                // A cache miss may recover a newer timestamp. Decide again after reading.
                if outside && self.verified_unchanged(id, count)? {
                    continue;
                }
                self.load_log(&mut row, count, !outside)?;
            } else if count.is_none() {
                row.clear_events = self.reconcile_clear(&row, None)?;
            }
            if eligible {
                if let Some(id) = lead {
                    row.project_id = Some(id.to_owned());
                }
                page.insert(key(&row), row);
                if page.len() > max {
                    page.pop_last();
                }
            }
        }
        cache.publish(self);
        drop(lock);
        Ok(page.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        storage::tests::temp_root,
        threads::{NewThread, ThreadPatch},
    };

    #[test]
    fn overlapping_polls_share_one_warm_directory_scan() {
        let root = crate::storage::tests::TempDir::new("listing-flight");
        let store = ThreadStore::open(root.path()).unwrap();
        let expected = store.list_summaries(None, None).unwrap();
        let count = || store.snapshots.enumerations.load(std::sync::atomic::Ordering::Relaxed);
        let before = count();
        let lock = store.thread_lock().unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| assert_eq!(store.list_summaries(None, None).unwrap(), expected));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while store.snapshots.flights[1].lock().unwrap().strong_count() != 8 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            drop(lock);
        });
        assert_eq!(count() - before, 1);
        store.list_summaries(None, None).unwrap();
        assert_eq!(count() - before, 2);
    }

    #[test]
    fn unstamped_json_directory_still_fails_guarded_read() {
        let root = crate::storage::tests::TempDir::new("listing-fallback");
        let store = ThreadStore::open(root.path()).unwrap();
        fs::create_dir(store.threads_dir.join("redirect.json")).unwrap();
        assert!(store.list_summaries(None, None).is_err());
        assert_eq!(store.snapshots.enumerations.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[test]
    fn poll_reuses_metadata_and_observes_external_changes() {
        let root = temp_root("listing-cache");
        let store = ThreadStore::open(&root).unwrap();
        let writer = ThreadStore::open(&root).unwrap();
        let create = |id: &str| {
            writer
                .create_thread(
                    NewThread {
                        id: Some(id.into()),
                        title: "Original".into(),
                        provider: "codex".into(),
                        model: "m".into(),
                        project_id: None,
                    },
                    Utc::now(),
                )
                .unwrap()
        };
        create("alpha");
        let first = store.list_threads().unwrap();
        // A clone shares the cache.
        let clone = || store.clone();
        assert_eq!(clone().list_threads().unwrap(), first);
        assert_eq!(store.listing.lock().unwrap().hits, 1);
        let before = store.logs.lock().unwrap().parsed;
        let summary = store.list_summaries(None, None).unwrap();
        assert!(summary.iter().any(|m| m.id == "alpha" && m.title == "Original"));
        assert_eq!(store.listing.lock().unwrap().hits, 2);
        assert_eq!(store.logs.lock().unwrap().parsed, before);
        let path = writer.thread_path("alpha").unwrap();
        let body = fs::read_to_string(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, body.replace("Original", "Modified")).unwrap();
        fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        create("bravo");
        let next = store.list_threads().unwrap();
        assert_eq!(next, writer.list_threads().unwrap());
        assert!(next.iter().any(|r| r.title == "Modified"));
        assert!(next.iter().any(|r| r.id == "bravo"));
        writer
            .patch_thread(
                "alpha",
                ThreadPatch {
                    archived: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            store.list_page(None, Some(true), None).unwrap()[0].id,
            "alpha"
        );
        fs::remove_file(writer.thread_path("bravo").unwrap()).unwrap();
        assert!(
            !store
                .list_threads()
                .unwrap()
                .iter()
                .any(|r| r.id == "bravo")
        );
        assert!(!store.listing.lock().unwrap().entries.contains_key("bravo"));
        fs::write(&path, b"bad").unwrap();
        assert!(matches!(
            store.list_page(None, Some(false), Some(0)),
            Err(StoreError::Corrupt(_))
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn summary_counts_only_proven_history_and_never_parses_jsonl() {
        use crate::threads::{
            STORE_SCHEMA_VERSION,
            model::{StoredThread, StoredThreadBody},
        };
        let root = crate::storage::tests::TempDir::new("fw-summary-counts");
        let store = ThreadStore::open(root.path()).unwrap();
        let row = store
            .create_thread_with_user_message(
                NewThread {
                    id: Some("positive".into()),
                    title: "Count".into(),
                    provider: "codex".into(),
                    model: "test".into(),
                    project_id: None,
                },
                "secret body",
                false,
                Utc::now(),
            )
            .unwrap();
        let mut inline = StoredThreadBody::from(&row);
        inline.id = "legacy".into();
        fs::write(
            store.thread_path("legacy").unwrap(),
            serde_json::to_vec(&StoredThread {
                schema_version: STORE_SCHEMA_VERSION,
                thread: inline,
                message_count: None,
            })
            .unwrap(),
        )
        .unwrap();
        let before = store.logs.lock().unwrap().parsed;
        let rows = store.list_summaries(None, None).unwrap();
        assert_eq!(store.logs.lock().unwrap().parsed, before);
        let count = |id: &str| rows.iter().find(|r| r.id == id).unwrap().message_count;
        assert_eq!(count("positive"), None);
        assert_eq!(count("legacy"), Some(1));
        assert_eq!(count(MAIN_CONSOLE_THREAD_ID), Some(0));
        assert!(
            !serde_json::to_string(&rows)
                .unwrap()
                .contains("secret body")
        );
    }
}
