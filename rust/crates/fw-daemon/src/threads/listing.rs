//! Take a metadata snapshot or select a fully validated page under the file lock.
use super::{
    MAIN_CONSOLE_THREAD_ID, StoreError, ThreadRecord, ThreadStore, is_main_console,
    is_main_console_id, validate_id,
};
use chrono::Utc;
use std::{cmp::Reverse, collections::BTreeMap, fs};

/// Lightweight thread metadata snapshot for callers that do not need message payloads.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ThreadMetadata {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub model: String,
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
    main: bool,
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
    fn metadata_row(&self, (row, committed): (ThreadRecord, Option<usize>)) -> ThreadMetadata {
        // JSONL sync commits before metadata replacement. Even a saved zero can
        // be stale. Only an inline record or a confirmed empty log proves a count
        // without parsing history. Leave recovery and audit reconciliation to detail.
        let message_count = match committed {
            None => Some(row.messages.len()),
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
    pub(crate) fn list_metadata(&self) -> Result<Vec<ThreadMetadata>, StoreError> {
        let lock = self.thread_lock()?;
        let mut out = Vec::new();
        let main_path = self.thread_path(MAIN_CONSOLE_THREAD_ID)?;
        let console = if crate::storage::regular_exists_no_follow(&main_path)? {
            self.read_thread_record(MAIN_CONSOLE_THREAD_ID, &main_path)?
        } else {
            (self.ensure_main_console_locked(Utc::now())?, Some(0))
        };
        out.push(self.metadata_row(console));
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
            out.push(self.metadata_row(self.read_thread_record(id, &path)?));
        }
        drop(lock);
        Ok(out)
    }

    pub(crate) fn list_summaries(
        &self,
        project: Option<&str>,
        archived: Option<bool>,
    ) -> Result<Vec<ThreadMetadata>, StoreError> {
        let mut rows = self.list_metadata()?;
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
        let max = limit.unwrap_or(usize::MAX);
        let matches = |row: &ThreadRecord| {
            matches_list(project, archived, row.project_id.as_deref(), row.archived)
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

#[cfg(test)]
#[test]
fn summary_counts_only_proven_history_and_never_parses_jsonl() {
    use super::{
        NewThread, STORE_SCHEMA_VERSION,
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
