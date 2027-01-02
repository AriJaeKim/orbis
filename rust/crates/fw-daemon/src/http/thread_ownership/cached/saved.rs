//! Parsed message snapshots, bounded by the estimated heap that their JSON trees hold.
//! The total is kept as entries come and go, and the least recently used entry goes first.
use super::{Kept, Stamp, UNUSED, lock, settled, stamp};
use hashlink::LinkedHashMap;
use serde_json::Value;
use std::{
    mem::size_of,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};

/// Budget for parsed trees, which are about twice the size of their files.
pub(super) const MAX_BYTES: usize = 48 * 1024 * 1024;
/// A number keeps its digits in a short allocation of its own.
const NUMBER_BYTES: usize = 16;
/// The hash and the index slot an object keeps for each member.
const MEMBER_BYTES: usize = 2 * size_of::<usize>();

struct Saved {
    file: Kept<Arc<Value>>,
    bytes: usize,
}

pub(super) struct SavedCache {
    /// Least recently used first, so both expiry and eviction take from the front.
    entries: LinkedHashMap<PathBuf, Saved>,
    bytes: usize,
    max_bytes: usize,
}

impl SavedCache {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            entries: LinkedHashMap::new(),
            bytes: 0,
            max_bytes,
        }
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn get(&mut self, path: &Path, current: Option<Stamp>, now: Instant) -> Option<Arc<Value>> {
        self.expire(now);
        if Some(self.entries.get(path)?.file.stamp) != current {
            return None;
        }
        let saved = self.entries.to_back(path)?;
        saved.file.used = now;
        Some(Arc::clone(&saved.file.value))
    }

    fn remove(&mut self, path: &Path) {
        if let Some(old) = self.entries.remove(path) {
            self.bytes -= old.bytes;
        }
    }

    /// Keeps `value`, unless it alone is over the budget.
    fn insert(&mut self, path: PathBuf, stamp: Stamp, value: Arc<Value>, bytes: usize, now: Instant) {
        self.remove(&path);
        self.expire(now);
        if bytes > self.max_bytes {
            return;
        }
        while self.bytes + bytes > self.max_bytes {
            self.evict_oldest();
        }
        self.bytes += bytes;
        let file = Kept { stamp, used: now, value };
        self.entries.insert(path, Saved { file, bytes });
    }

    fn expire(&mut self, now: Instant) {
        while self
            .entries
            .front()
            .is_some_and(|(_, saved)| now.saturating_duration_since(saved.file.used) >= UNUSED)
        {
            self.evict_oldest();
        }
    }

    fn evict_oldest(&mut self) {
        if let Some((_, old)) = self.entries.pop_front() {
            self.bytes -= old.bytes;
        }
    }
}

/// An estimate of the heap one parsed tree holds, by allocated capacity.
fn heap_bytes(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) => 0,
        Value::Number(_) => NUMBER_BYTES,
        Value::String(text) => text.capacity(),
        Value::Array(items) => {
            items.capacity() * size_of::<Value>() + items.iter().map(heap_bytes).sum::<usize>()
        }
        Value::Object(members) => members
            .iter()
            .map(|(key, value)| {
                MEMBER_BYTES
                    + size_of::<String>()
                    + size_of::<Value>()
                    + key.capacity()
                    + heap_bytes(value)
            })
            .sum(),
    }
}

/// Load `path`, or share the last tree while the file is unchanged.
pub(super) fn load<E>(
    cache: &Mutex<SavedCache>,
    path: &Path,
    read: impl FnOnce() -> Result<Value, E>,
) -> Result<Arc<Value>, E> {
    let before = stamp(path);
    if let Some(value) = lock(cache).get(path, before, Instant::now()) {
        return Ok(value);
    }
    let value = Arc::new(read()?);
    // Keep the tree only if the file did not change while it was read.
    let keep = before.filter(|before| settled(before) && stamp(path) == Some(*before));
    // The walk is done before the lock is taken.
    let bytes = keep.map_or(0, |_| {
        size_of::<Saved>() + path.as_os_str().len() + size_of::<Value>() + heap_bytes(&value)
    });
    let mut cache = lock(cache);
    match keep {
        Some(stamp) => cache.insert(
            path.to_owned(),
            stamp,
            Arc::clone(&value),
            bytes,
            Instant::now(),
        ),
        None => cache.remove(path),
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn file(len: u64) -> Stamp {
        Stamp {
            len,
            modified: SystemTime::UNIX_EPOCH,
            created: None,
            inode: 0,
        }
    }

    fn put(cache: &mut SavedCache, name: &str, bytes: usize, now: Instant) {
        cache.insert(name.into(), file(1), Arc::new(Value::Null), bytes, now);
    }

    fn names(cache: &SavedCache) -> Vec<&str> {
        cache.entries.iter().filter_map(|(path, _)| path.to_str()).collect()
    }

    fn assert_total(cache: &SavedCache) {
        assert_eq!(cache.bytes, cache.entries.values().map(|saved| saved.bytes).sum::<usize>());
        assert!(cache.bytes <= cache.max_bytes);
    }

    #[test]
    fn the_byte_cap_evicts_the_least_recently_used_first() {
        let now = Instant::now();
        let mut cache = SavedCache::new(100);
        for name in ["a", "b", "c"] {
            put(&mut cache, name, 30, now);
        }
        assert!(cache.get(Path::new("a"), Some(file(1)), now).is_some());
        assert_eq!(names(&cache), ["b", "c", "a"]);
        put(&mut cache, "d", 30, now);
        assert_eq!(names(&cache), ["c", "a", "d"]);
        assert_total(&cache);
        // One large tree pushes out as many as it needs, oldest first.
        put(&mut cache, "e", 70, now);
        assert_eq!(names(&cache), ["d", "e"]);
        assert_total(&cache);
        // Replacing an entry counts only its new size.
        put(&mut cache, "e", 10, now);
        assert_eq!((names(&cache), cache.bytes), (vec!["d", "e"], 40));
        // A tree over the whole budget is not kept and does not empty the cache.
        put(&mut cache, "f", 101, now);
        assert_eq!(names(&cache), ["d", "e"]);
        assert_total(&cache);
    }

    #[test]
    fn unused_entries_expire_and_changed_files_are_not_served() {
        let start = Instant::now();
        let later = start + UNUSED - Duration::from_secs(1);
        let mut cache = SavedCache::new(100);
        put(&mut cache, "idle", 10, start);
        put(&mut cache, "used", 10, start);
        assert!(cache.get(Path::new("used"), Some(file(1)), later).is_some());
        assert!(cache.get(Path::new("used"), Some(file(2)), later).is_none());
        assert!(cache.get(Path::new("used"), None, later).is_none());
        assert!(cache.get(Path::new("idle"), Some(file(1)), start + UNUSED).is_none());
        assert_eq!((names(&cache), cache.bytes), (vec!["used"], 10));
        put(&mut cache, "new", 10, later + UNUSED);
        assert_eq!((names(&cache), cache.bytes), (vec!["new"], 10));
    }

    #[test]
    fn the_estimate_grows_with_what_a_tree_holds() {
        let text = "x".repeat(4096);
        assert!(heap_bytes(&Value::from(text.clone())) >= 4096);
        let row = serde_json::json!({ "content": text, "seq": 1 });
        assert!(heap_bytes(&row) > 4096 + 2 * size_of::<Value>());
        let rows = Value::Array(vec![row.clone(); 8]);
        assert!(heap_bytes(&rows) >= 8 * heap_bytes(&row));
    }
}
