//! Share compression and representation validators. The caller still validates
//! the path, file type, size and MIME on every disk access. Never key on mtime.
use super::{Arc, Coding, etag};
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
};

const MAX_ENTRIES: usize = 384;
const MAX_ENCODED_BYTES: usize = 8 * 1024 * 1024;
static CACHE: LazyLock<Mutex<Variants>> = LazyLock::new(Default::default);

#[derive(Default)]
struct Variants {
    entries: VecDeque<Arc<Representation>>,
    bytes: usize,
}
pub(super) struct Representation {
    digest: blake3::Hash,
    coding: Option<Coding>,
    encoded: Option<Vec<u8>>,
    tag: String,
}
impl Representation {
    pub(super) fn parts<'a>(&'a self, raw: &'a [u8]) -> (&'a [u8], Option<Coding>, String) {
        (
            self.encoded.as_deref().unwrap_or(raw),
            self.coding,
            self.tag.clone(),
        )
    }
    pub(super) fn cache_control(
        &self,
        version: Option<&str>,
        unversioned: &'static str,
    ) -> &'static str {
        super::asset_versions::cache_control(version, &self.digest, unversioned)
    }
    fn bytes(&self) -> usize {
        self.encoded.as_ref().map_or(0, Vec::capacity)
    }
}

pub(super) fn representation(raw: &[u8], requested: Option<Coding>) -> Arc<Representation> {
    let digest = blake3::hash(raw);
    let matches = |v: &&Arc<Representation>| v.digest == digest && v.coding == requested;
    let lock = || CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = lock().entries.iter().find(matches).cloned() {
        return hit;
    }
    let encoded = requested.and_then(|coding| coding.compress(raw).ok());
    let tag = etag(encoded.as_deref().unwrap_or(raw));
    let coding = requested.filter(|_| encoded.is_some());
    let entry = Arc::new(Representation {
        digest,
        coding,
        encoded,
        tag,
    });
    if entry.bytes() <= MAX_ENCODED_BYTES && coding == requested {
        let mut cache = lock();
        if let Some(hit) = cache.entries.iter().find(matches) {
            return Arc::clone(hit);
        }
        while cache.entries.len() >= MAX_ENTRIES || cache.bytes + entry.bytes() > MAX_ENCODED_BYTES
        {
            let evicted = cache.entries.pop_front().unwrap();
            cache.bytes -= evicted.bytes();
        }
        cache.bytes += entry.bytes();
        cache.entries.push_back(Arc::clone(&entry));
    }
    entry
}

#[test]
fn reuse_only_matching_bytes_and_coding() {
    let data = vec![12; 4096];
    for coding in [None, Some(Coding::Gzip), Some(Coding::Zstd)] {
        let a = representation(&data, coding);
        let b = representation(&data, coding);
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.tag, etag(a.parts(&data).0));
        assert_eq!(a.coding, coding);
        assert_ne!(a.tag, representation(&vec![13; 4096], coding).tag);
    }
}
