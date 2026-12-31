//! Derived validation results, never authoritative. Always re-open without following
//! links, hash all bytes and read the current metadata, preferences and clear audit.
//! File timestamps cannot identify an in-place edit, even under the advisory lock.
use super::{StoreError, ThreadMessage, ThreadRecord, ThreadStore};
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{Read, Seek},
    sync::{Arc, Mutex},
};

const MAX_REVISIONS: usize = 4096;
const MAX_HOT_LOGS: usize = 8;
// Searching more than eight conversations in order would evict every log
// before reuse. Keep the same byte and message ceilings for the RAG store.
const MAX_SEARCH_LOGS: usize = 256;
const MAX_HOT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_HOT_MESSAGES: usize = 32_768;

pub(super) type LogCache = Arc<Mutex<Cache>>;
#[derive(Default)]
pub(super) struct Cache {
    search: bool,
    revisions: HashMap<String, Revision>,
    hot: std::collections::VecDeque<(String, Hot)>,
    #[cfg(test)]
    pub(super) parsed: usize,
}
// Avoid printing message content through ThreadStore::Debug.
impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogCache")
            .field("entries", &self.revisions.len())
            .finish()
    }
}
#[derive(Clone, Copy)]
struct Revision {
    bytes: u64,
    count: usize,
    digest: blake3::Hash,
}
struct Hot {
    stamp: Option<crate::storage::FileStamp>,
    bytes: u64,
    messages: Vec<ThreadMessage>,
    ids: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Prefix {
    pub(super) end: u64,
    pub(super) last_start: u64,
    pub(super) last_line_start: u64,
    pub(super) hash: blake3::Hasher,
    pub(super) ids: HashSet<String>,
}

impl ThreadStore {
    #[cfg(test)]
    pub(crate) fn search_parse_count(&self) -> usize {
        self.logs.lock().unwrap().parsed
    }

    pub(crate) fn enable_search_cache(&self) {
        self.logs.lock().unwrap_or_else(|e| e.into_inner()).search = true;
    }

    pub(super) fn forget_log(&self, id: &str) {
        let mut cache = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        cache.hot.retain(|(key, _)| key != id);
        cache.revisions.remove(id);
    }

    fn verified_hash(
        &self,
        file: &File,
        id: &str,
        count: usize,
    ) -> Result<Option<blake3::Hasher>, StoreError> {
        let revision = self
            .logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .revisions
            .get(id)
            .copied();
        let Some(r) = revision else { return Ok(None) };
        if count != r.count
            || r.bytes > self.max_thread_log_bytes
            || file.metadata()?.len() != r.bytes
        {
            return Ok(None);
        }
        let mut hash = blake3::Hasher::new();
        let n = std::io::copy(&mut file.take(r.bytes + 1), &mut hash)?;
        if n == r.bytes && hash.finalize() == r.digest {
            return Ok(Some(hash));
        }
        let mut file = file;
        file.rewind()?;
        Ok(None)
    }

    pub(super) fn verified_unchanged(&self, id: &str, count: usize) -> Result<bool, StoreError> {
        if !self
            .logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .revisions
            .contains_key(id)
        {
            return Ok(false);
        }
        let (file, _) =
            self.open_message_log(&self.messages_path(id), OpenOptions::new().read(true))?;
        if self.verified_hash(&file, id, count)?.is_none()
            || crate::storage::regular_exists_no_follow(&self.pending_clear_events_path(id)?)?
        {
            return Ok(false);
        }
        self.read_clear_events(id)?;
        Ok(true)
    }

    pub(super) fn cached_prefix(
        &self,
        file: &File,
        row: &mut ThreadRecord,
        count: usize,
    ) -> Result<Option<Prefix>, StoreError> {
        let mut cache = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(index) = cache.hot.iter().position(|(id, _)| id == &row.id) else {
            return Ok(None);
        };
        let (_, hot) = cache.hot.remove(index).unwrap();
        drop(cache);
        if let Some(stamp) = hot.stamp
            && crate::storage::file_stamp(&self.messages_path(&row.id)) != Some(stamp)
        {
            return Ok(None);
        }
        let Some(hash) = self.verified_hash(file, &row.id, count)? else {
            return Ok(None);
        };
        row.messages = hot.messages;
        // Snapshots never enter the cache. last_start is only needed for orphan repair.
        Ok(Some(Prefix {
            end: hot.bytes,
            last_start: 0,
            last_line_start: 0,
            hash,
            ids: hot.ids,
        }))
    }

    pub(super) fn remember(&self, row: &ThreadRecord, prefix: Prefix, hot: bool) {
        if row
            .messages
            .last()
            .is_some_and(ThreadMessage::is_handoff_snapshot)
        {
            return;
        }
        let mut cache = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        if cache.revisions.len() >= MAX_REVISIONS && !cache.revisions.contains_key(&row.id) {
            cache.revisions.clear();
            cache.hot.clear();
        }
        cache.hot.retain(|(id, _)| id != &row.id);
        cache.revisions.insert(
            row.id.clone(),
            Revision {
                bytes: prefix.end,
                count: row.messages.len(),
                digest: prefix.hash.finalize(),
            },
        );
        if !hot || prefix.end > MAX_HOT_BYTES || row.messages.len() > MAX_HOT_MESSAGES {
            return;
        }
        let limit = if cache.search {
            MAX_SEARCH_LOGS
        } else {
            MAX_HOT_LOGS
        };
        let stamp = if cache.search {
            let Some(stamp) = crate::storage::file_stamp(&self.messages_path(&row.id)) else {
                return;
            };
            Some(stamp)
        } else {
            None
        };
        while cache.hot.len() >= limit
            || cache.hot.iter().map(|(_, v)| v.bytes).sum::<u64>() + prefix.end > MAX_HOT_BYTES
            || cache
                .hot
                .iter()
                .map(|(_, v)| v.messages.len())
                .sum::<usize>()
                + row.messages.len()
                > MAX_HOT_MESSAGES
        {
            cache.hot.pop_front();
        }
        cache.hot.push_back((
            row.id.clone(),
            Hot {
                stamp,
                bytes: prefix.end,
                messages: row.messages.clone(),
                ids: prefix.ids,
            },
        ));
    }
}
