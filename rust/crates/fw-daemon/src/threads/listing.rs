//! Select a page under the file lock. Never skip validation of discarded rows.
use super::{
    MAIN_CONSOLE_THREAD_ID, StoreError, ThreadRecord, ThreadStore, is_main_console,
    is_main_console_id, validate_id,
};
use chrono::Utc;
use std::{cmp::Reverse, collections::BTreeMap, fs};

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
            self.read_thread_record(MAIN_CONSOLE_THREAD_ID, &main_path)?.0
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
            let (mut row, count) = self.read_thread_record(id, &path)?;
            let lead = leads.project(self, &row)?;
            let eligible = max > 0 && matches(&row, lead);
            let outside = !eligible
                || (page.len() == max
                    && page
                        .last_key_value()
                        .is_some_and(|(worst, _)| key(&row) >= *worst));
            if let Some(count) = count {
                // A cache miss may recover a newer timestamp. Decide again after reading.
                if outside && self.verified_unchanged(id, count)? {
                    continue;
                }
                self.load_log(&mut row, count, !outside)?;
            } else {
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
        drop(lock);
        Ok(page.into_values().collect())
    }
}
