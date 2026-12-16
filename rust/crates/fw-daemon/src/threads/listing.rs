//! Select a page under the file lock. Never skip validation of discarded rows.
use super::{
    StoreError, ThreadRecord, ThreadStore, is_main_console, is_main_console_id, validate_id,
};
use chrono::Utc;
use std::{cmp::Reverse, collections::BTreeMap, fs};

impl ThreadStore {
    pub(crate) fn list_page(
        &self,
        project: Option<&str>,
        archived: Option<bool>,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        let lock = self.thread_lock()?;
        let max = limit.unwrap_or(usize::MAX);
        let matches = |row: &ThreadRecord| {
            project.is_none_or(|p| row.project_id.as_deref() == Some(p))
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
        let console = self.ensure_main_console_locked(Utc::now())?;
        if max > 0 && matches(&console) {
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
            let eligible = max > 0 && matches(&row);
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
