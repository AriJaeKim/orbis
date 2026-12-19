//! Select a page under the file lock. Never skip validation of discarded rows.
use super::{
    MAIN_CONSOLE_THREAD_ID, StoreError, ThreadRecord, ThreadStore, is_main_console,
    is_main_console_id, validate_id,
};
use chrono::Utc;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
    fs,
    path::Path,
};

struct Entry {
    seen: bool,
    record: blake3::Hash,
    preferences: Option<blake3::Hash>,
    row: ThreadRecord,
    count: Option<usize>,
}

#[derive(Default)]
pub(super) struct ListingCache {
    entries: HashMap<String, Entry>,
    #[cfg(test)]
    hits: usize,
}

impl std::fmt::Debug for ListingCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListingCache")
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl ListingCache {
    fn read(
        &mut self,
        store: &ThreadStore,
        id: &str,
        path: &Path,
    ) -> Result<(ThreadRecord, Option<usize>), StoreError> {
        // Hash the exact bytes we validate, including preference changes from peer stores.
        let raw = ThreadStore::thread_bytes(id, path)?;
        let prefs = store.preference_bytes(id)?;
        let record = blake3::hash(&raw);
        let preferences = prefs.as_deref().map(blake3::hash);
        if let Some(entry) = self.entries.get_mut(id)
            && entry.record == record
            && entry.preferences == preferences
        {
            entry.seen = true;
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return Ok((entry.row.clone(), entry.count));
        }
        let (row, count) = ThreadStore::thread_record(
            ThreadStore::parse_thread_file(id, &raw)?,
            ThreadStore::parse_preferences(prefs.as_deref())?,
        );
        // Never retain inline legacy messages, reconciled logs or clear audit data.
        const MAX_RECORDS: usize = 4096;
        self.entries.remove(id);
        if row.messages.is_empty() && self.entries.len() < MAX_RECORDS {
            self.entries.insert(
                id.to_owned(),
                Entry {
                    seen: true,
                    record,
                    preferences,
                    row: row.clone(),
                    count,
                },
            );
        }
        Ok((row, count))
    }
}

/// Lightweight thread metadata snapshot for callers that do not need message payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThreadMetadata {
    pub id: String,
    pub title: String,
    pub project_id: Option<String>,
    pub archived: bool,
    pub updated_at: String,
}

impl ThreadMetadata {
    fn from_record(row: ThreadRecord) -> Self {
        Self {
            id: row.id,
            title: row.title,
            project_id: row.project_id,
            archived: row.archived,
            updated_at: row.updated_at,
        }
    }
}

impl ThreadStore {
    /// Snapshot only thread metadata under the file lock without reading `.jsonl` message logs.
    pub(crate) fn list_metadata(&self) -> Result<Vec<ThreadMetadata>, StoreError> {
        let lock = self.thread_lock()?;
        let mut out = Vec::new();
        let main_path = self.thread_path(MAIN_CONSOLE_THREAD_ID)?;
        let console = if crate::storage::regular_exists_no_follow(&main_path)? {
            self.read_thread_record(MAIN_CONSOLE_THREAD_ID, &main_path)?
                .0
        } else {
            self.ensure_main_console_locked(Utc::now())?
        };
        out.push(ThreadMetadata::from_record(console));
        let mut leads = super::project_assignment::NativeLeads::default();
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
            let (mut row, _) = self.read_thread_record(id, &path)?;
            leads.apply(self, &mut row)?;
            out.push(ThreadMetadata::from_record(row));
        }
        drop(lock);
        Ok(out)
    }

    pub(crate) fn list_page(
        &self,
        project: Option<&str>,
        archived: Option<bool>,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        let lock = self.thread_lock()?;
        // The file lock serializes cloned stores. Keep the cache mutex out of disk I/O.
        // On an error discard this snapshot so a retry validates everything again.
        let mut cache =
            std::mem::take(&mut *self.listing.lock().unwrap_or_else(|e| e.into_inner()));
        let max = limit.unwrap_or(usize::MAX);
        let matches = |row: &ThreadRecord, lead: Option<&str>| {
            project.is_none_or(|p| row.project_id.as_deref().or(lead) == Some(p))
                && archived.is_none_or(|a| row.archived == a)
        };
        // Only archive-filtered routes have the stable pinned-first sort.
        let key = |row: &ThreadRecord| {
            (
                archived.is_some() && !row.pinned,
                !is_main_console(row),
                Reverse(row.updated_at.clone()),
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
            let (mut row, count) = cache.read(self, id, &path)?;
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
        cache
            .entries
            .retain(|_, entry| std::mem::take(&mut entry.seen));
        *self.listing.lock().unwrap_or_else(|e| e.into_inner()) = cache;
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
        assert_eq!(store.clone().list_threads().unwrap(), first);
        assert_eq!(store.listing.lock().unwrap().hits, 1);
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
}
