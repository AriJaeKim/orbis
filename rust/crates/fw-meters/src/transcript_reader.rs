// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
#![forbid(unsafe_code)]

//! Incremental ledger scans that resume from a versioned on-disk cache.
//!
//! Transcripts and rollouts are append-only JSONL. After a scan, the cache keeps
//! the byte offset just past the last newline-terminated record, the projection
//! state at that offset, and guards over the bytes already consumed:
//!
//! * the file identity (device and inode on Unix, creation time on Windows),
//! * SHA-256 hashes of the first and last [`GUARD_BYTES`] consumed bytes,
//! * a SHA-256 of all consumed bytes through the resume offset.
//!
//! Identity, length and the two edge hashes reject common replacements quickly.
//! A truncate and regrow can preserve both edges, so a resume also streams the
//! interior to verify the entire consumed range without parsing it again.
//!
//! A final line without `\n` may still be mid-write, so it is never projected and
//! the offset never moves past it until its newline arrives.
//!
//! A missing, oversized, corrupt or wrong-version cache file loads as an empty
//! cache, so every file is scanned in full. A cached entry that fails validation
//! is dropped on its own. Neither case panics or reports a partial total.
//!
//! The cache file holds local transcript paths. Keep it beside other private
//! local state; it is not part of the normalized meter output.

use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::io::read_line;
use crate::ledger::{
    LEDGER_READ_BUFFER_BYTES, Ledger, LedgerError, LedgerFormat, LedgerReader, MAX_RECORD_BYTES,
    ReaderSnapshot, line_error, strip_bom,
};

mod guards;
pub use guards::GUARD_BYTES;
use guards::GuardWindows;
#[cfg(test)]
use guards::{TAIL_BUFFER_MAX_BYTES, TAIL_HASH_WINDOW_BYTES};

/// On-disk format version. Bump it, and the file name, whenever the layout or
/// the meaning of cached projection state changes.
pub const SCAN_CACHE_VERSION: u32 = 2;

/// Versioned cache file name, so an older build never reads a newer layout.
pub const SCAN_CACHE_FILE_NAME: &str = "usage-scan-cache-v2.json";

/// A cache file larger than this is ignored on load and trimmed on save.
pub const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Most files kept in the cache; the least recently scanned are evicted first.
pub const MAX_CACHED_FILES: usize = 4096;

const SHA256_HEX_LEN: usize = 64;

/// Result of one incremental scan.
#[derive(Debug, PartialEq)]
pub struct IncrementalScan {
    /// Projection of every newline-terminated record in the file.
    pub ledger: Ledger,
    /// Byte offset the scan started reading at; 0 for a full scan.
    pub resumed_from: u64,
    /// Bytes read past `resumed_from`, including any held-back tail but excluding guard checks.
    pub bytes_read: u64,
    /// Bytes of an unterminated final line that were not projected.
    pub pending_tail_bytes: u64,
}

/// How [`ScanCache::load`] treated the cache file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheLoad {
    /// Created empty, without reading a file.
    #[default]
    New,
    /// No cache file existed.
    Missing,
    /// The cache file was read. Entries that failed validation were dropped.
    Loaded { dropped: usize },
    /// The cache file was unreadable, oversized, corrupt, or another version.
    Discarded,
}

/// Per-file identity that survives appends but changes when the path is
/// pointed at a different file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    created: u64,
}

impl FileIdentity {
    #[cfg(unix)]
    fn of(metadata: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            created: 0,
        }
    }

    // Stable std exposes no volume serial or file index on Windows. Creation
    // time changes when a file is replaced; the guard hashes cover the rest.
    #[cfg(windows)]
    fn of(metadata: &Metadata) -> Self {
        use std::os::windows::fs::MetadataExt;
        Self {
            dev: 0,
            ino: 0,
            created: metadata.creation_time(),
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn of(_metadata: &Metadata) -> Self {
        Self::default()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedFile {
    path: String,
    format: LedgerFormat,
    identity: FileIdentity,
    offset: u64,
    prefix_sha256: String,
    tail_sha256: String,
    consumed_sha256: String,
    seq: u64,
    state: ReaderSnapshot,
}

impl CachedFile {
    fn is_well_formed(&self) -> bool {
        let hex = |s: &str| {
            s.len() == SHA256_HEX_LEN && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        };
        !self.path.is_empty()
            && hex(&self.prefix_sha256)
            && hex(&self.tail_sha256)
            && hex(&self.consumed_sha256)
    }
}

#[derive(Deserialize)]
struct CacheHeader {
    version: u64,
}

#[derive(Serialize, Deserialize)]
struct CacheDocument {
    version: u32,
    files: Vec<CachedFile>,
}

type CacheKey = (PathBuf, LedgerFormat);

/// Incremental scan state for many transcripts, keyed by path and format.
#[derive(Debug, Default)]
pub struct ScanCache {
    files: HashMap<CacheKey, CachedFile>,
    next_seq: u64,
    status: CacheLoad,
}

/// The daemon supplies its WAL implementation. Standalone meters retain
/// the v0.9 codec and need no daemon or SQLite dependency.
pub trait ScanCacheStore: Sync {
    fn load(&self, path: &Path) -> io::Result<Option<ScanCache>>;
    fn save(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
}

static STORE: std::sync::OnceLock<&'static dyn ScanCacheStore> = std::sync::OnceLock::new();

pub fn install_scan_cache_store(store: &'static dyn ScanCacheStore) {
    STORE.get_or_init(|| store);
}

fn store_for(path: &Path) -> Option<&'static dyn ScanCacheStore> {
    match path.file_name()?.to_str()? {
        SCAN_CACHE_FILE_NAME | "ledger_scan_cache.json" => STORE.get().copied(),
        _ => None,
    }
}

impl ScanCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads a cache file. Never fails: anything unusable yields an empty cache,
    /// which makes the next scan of every file a full scan.
    pub fn load(path: &Path) -> Self {
        if let Some(store) = store_for(path) {
            return match store.load(path) {
                Ok(Some(cache)) => cache,
                Ok(None) => Self::with_status(CacheLoad::Missing),
                Err(_) => Self::with_status(CacheLoad::Discarded),
            };
        }
        let document = match read_document::<CacheDocument>(path) {
            Ok(Some(document)) => document,
            Ok(None) => return Self::with_status(CacheLoad::Discarded),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Self::with_status(CacheLoad::Missing);
            }
            Err(_) => return Self::with_status(CacheLoad::Discarded),
        };
        Self::from_document(document)
    }

    /// Decode an already bounded snapshot using the same entry validation as load.
    pub fn decode(bytes: &[u8]) -> Self {
        if bytes.len() as u64 > MAX_CACHE_BYTES {
            return Self::with_status(CacheLoad::Discarded);
        }
        let Ok(document) = serde_json::from_slice::<CacheDocument>(bytes) else {
            return Self::with_status(CacheLoad::Discarded);
        };
        Self::from_document(document)
    }

    fn from_document(document: CacheDocument) -> Self {
        if document.version != SCAN_CACHE_VERSION {
            return Self::with_status(CacheLoad::Discarded);
        }
        let mut cache = Self::new();
        let mut dropped = 0;
        for entry in document.files {
            if !entry.is_well_formed() || LedgerReader::restore(entry.state.clone()).is_none() {
                dropped += 1;
                continue;
            }
            cache.next_seq = cache.next_seq.max(entry.seq.saturating_add(1));
            let key = (PathBuf::from(&entry.path), entry.format);
            match cache.files.get(&key) {
                Some(existing) if existing.seq >= entry.seq => dropped += 1,
                Some(_) => {
                    dropped += 1;
                    cache.files.insert(key, entry);
                }
                None => {
                    cache.files.insert(key, entry);
                }
            }
        }
        cache.status = CacheLoad::Loaded { dropped };
        cache
    }

    /// Loads [`SCAN_CACHE_FILE_NAME`] from `dir`.
    pub fn load_dir(dir: &Path) -> Self {
        Self::load(&dir.join(SCAN_CACHE_FILE_NAME))
    }

    fn with_status(status: CacheLoad) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    pub fn load_status(&self) -> CacheLoad {
        self.status
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Drops the cached state for one file, forcing its next scan to be full.
    pub fn forget(&mut self, path: &Path, format: LedgerFormat) {
        self.files.remove(&(path.to_path_buf(), format));
    }

    /// Scans `path`, resuming from cached state when the file is provably the
    /// same file, grown only by appends. Totals always equal a full scan of the
    /// newline-terminated records. On error the file's cached state is dropped.
    pub fn scan_file(
        &mut self,
        path: &Path,
        format: LedgerFormat,
    ) -> Result<IncrementalScan, LedgerError> {
        let key = (path.to_path_buf(), format);
        let result = self.scan_once(&key);
        match result {
            Ok((scan, entry)) => {
                match entry {
                    Some(entry) => self.files.insert(key, entry),
                    None => self.files.remove(&key),
                };
                Ok(scan)
            }
            Err(error) => {
                self.files.remove(&key);
                Err(error)
            }
        }
    }

    fn scan_once(
        &mut self,
        key: &CacheKey,
    ) -> Result<(IncrementalScan, Option<CachedFile>), LedgerError> {
        let (path, format) = (&key.0, key.1);
        let mut file = File::open(path).map_err(|_| LedgerError::Unavailable)?;
        let metadata = file.metadata().map_err(|_| LedgerError::Unavailable)?;
        let identity = FileIdentity::of(&metadata);

        let resumed = self
            .files
            .get(key)
            .and_then(|cached| resume_point(&mut file, &metadata, &identity, cached));
        // No resume point means a full scan from byte 0 with empty state.
        let (mut reader, mut windows, mut consumed, start) = resumed.unwrap_or_default();

        file.seek(SeekFrom::Start(start))
            .map_err(|_| LedgerError::Unavailable)?;
        let mut stream = BufReader::with_capacity(LEDGER_READ_BUFFER_BYTES, file);
        let mut line = Vec::new();
        let mut offset = start;
        let mut pending_tail_bytes = 0;
        loop {
            let n = read_line(&mut stream, &mut line, MAX_RECORD_BYTES).map_err(line_error)?;
            if n == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                pending_tail_bytes = n as u64;
                break;
            }
            let record = if offset == 0 { strip_bom(&line) } else { &line };
            reader.feed(record, format)?;
            windows.push(&line);
            consumed.update(&line);
            offset += n as u64;
        }

        let ledger = reader.ledger()?;
        let scan = IncrementalScan {
            ledger,
            resumed_from: start,
            bytes_read: offset - start + pending_tail_bytes,
            pending_tail_bytes,
        };
        let entry = path.to_str().map(|path_text| CachedFile {
            path: path_text.to_owned(),
            format,
            identity,
            offset,
            prefix_sha256: sha256_hex(&windows.prefix),
            tail_sha256: sha256_hex(windows.tail_window()),
            consumed_sha256: format!("{:x}", consumed.finalize()),
            seq: self.bump_seq(),
            state: reader.snapshot(),
        });
        Ok((scan, entry))
    }

    fn bump_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    /// Writes the cache atomically: a sibling temp file is fully written and
    /// synced, then renamed over `path`. Keeps at most [`MAX_CACHED_FILES`]
    /// entries and [`MAX_CACHE_BYTES`] bytes, evicting the least recently scanned.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut files: Vec<&CachedFile> = self.files.values().collect();
        files.sort_by_key(|entry| std::cmp::Reverse(entry.seq));
        files.truncate(MAX_CACHED_FILES);
        let bytes = loop {
            let document = CacheDocumentRef {
                version: SCAN_CACHE_VERSION,
                files: &files,
            };
            let bytes = serde_json::to_vec(&document).map_err(io::Error::other)?;
            if bytes.len() as u64 <= MAX_CACHE_BYTES || files.is_empty() {
                break bytes;
            }
            // Drop the oldest quarter per pass to keep trimming linear-ish.
            let keep = files.len() - files.len().div_ceil(4);
            files.truncate(keep);
        };
        if let Some(store) = store_for(path) {
            return store.save(path, &bytes);
        }
        // Keep the lock on a stable sibling: rename replaces the cache inode.
        // All schema versions using an explicit shared path take this lock.
        let mut lock_name = path.as_os_str().to_owned();
        lock_name.push(".lock");
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_name)?;
        lock.lock()?;
        match read_document::<CacheHeader>(path) {
            Ok(header) => Self::check_version(header)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        write_atomic(path, &bytes)
    }

    /// Corrupt or older caches can be rebuilt. Never replace a future schema.
    pub fn check_replaceable(existing: &[u8]) -> io::Result<()> {
        Self::check_version(serde_json::from_slice(existing).ok())
    }

    fn check_version(header: Option<CacheHeader>) -> io::Result<()> {
        if header.is_some_and(|header| header.version > u64::from(SCAN_CACHE_VERSION))
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "scan cache uses a newer schema",
            ));
        }
        Ok(())
    }

    /// Saves to [`SCAN_CACHE_FILE_NAME`] in `dir`.
    pub fn save_dir(&self, dir: &Path) -> io::Result<()> {
        self.save(&dir.join(SCAN_CACHE_FILE_NAME))
    }
}

#[derive(Serialize)]
struct CacheDocumentRef<'a> {
    version: u32,
    files: &'a [&'a CachedFile],
}

/// Returns the restored reader, guards, digest and offset when `cached` can be
/// resumed; `None` means scan from byte 0.
fn resume_point(
    file: &mut File,
    metadata: &Metadata,
    identity: &FileIdentity,
    cached: &CachedFile,
) -> Option<(LedgerReader, GuardWindows, Sha256, u64)> {
    let offset = cached.offset;
    if cached.identity != *identity || metadata.len() < offset {
        return None;
    }
    let len = offset.min(GUARD_BYTES);
    let tail_start = offset - len;
    let tail = read_exact_at(file, tail_start, len).ok()?;
    let prefix = read_exact_at(file, 0, len).ok()?;
    if sha256_hex(&prefix) != cached.prefix_sha256 || sha256_hex(&tail) != cached.tail_sha256 {
        return None;
    }
    // The file is positioned just past the prefix. Hash each consumed byte
    // once, even when the two windows overlap, then extend this digest on append.
    let mut consumed = Sha256::new_with_prefix(&prefix);
    let gap = tail_start.saturating_sub(len);
    if gap > 0 && io::copy(&mut file.take(gap), &mut consumed).ok()? != gap {
        return None;
    }
    let overlap = len.saturating_sub(tail_start) as usize;
    consumed.update(&tail[overlap..]);
    if format!("{:x}", consumed.clone().finalize()) != cached.consumed_sha256 {
        return None;
    }
    let reader = LedgerReader::restore(cached.state.clone())?;
    Some((reader, GuardWindows { prefix, tail }, consumed, offset))
}

fn read_exact_at(file: &mut File, start: u64, len: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = vec![0; usize::try_from(len).map_err(io::Error::other)?];
    file.read_exact(&mut buffer)?;
    Ok(buffer)
}

fn read_document<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_CACHE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut reader = BufReader::new(file.take(MAX_CACHE_BYTES + 1));
    let result = serde_json::from_reader(&mut reader);
    // A writer can grow the file after metadata(). Even malformed exports
    // must pass the byte bound before the save path may replace them.
    if let Err(err) = &result && err.is_io() {
        return Err(err.io_error_kind().unwrap_or(io::ErrorKind::Other).into());
    }
    io::copy(&mut reader, &mut io::sink())?;
    if reader.into_inner().limit() == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(result.ok())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let mut temp_name = name.to_os_string();
    temp_name.push(format!(".tmp-{}-{nonce}", std::process::id()));
    let temp = path.with_file_name(temp_name);
    let mut file = File::create_new(&temp)?;
    let written = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(SHA256_HEX_LEN), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

#[cfg(test)]
#[path = "scan_cache_tests.rs"]
mod tests;
