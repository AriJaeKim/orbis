//! Per-file incremental transcript reader and bounded directory walker.
use super::index::ScanDelta;
use super::parse::{Record, parse_line};
use super::{FileIdentity, file_identity};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    num::NonZeroU128,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Bytes of a transcript's head and tail remembered to tell an append from a rewrite.
pub(super) const SAMPLE_BYTES: usize = 128;
/// One transcript line is read up to this size; a longer one cannot be an assistant row.
const MAX_LINE_BYTES: u64 = 64 * 1024 * 1024;
// At the cap, discard the cache entry and rescan on demand. Forgetting just
// the IDs could count later duplicates in this file or another transcript.
pub(super) const MAX_PRUNED_IDS: usize = 65_536;

#[derive(Debug)]
pub(super) struct FileState {
    pub(super) identity: Option<FileIdentity>,
    pub(super) size: u64,
    pub(super) modified: SystemTime,
    /// End of the last complete line parsed.
    pub(super) offset: u64,
    pub(super) head: Vec<u8>,
    pub(super) tail: Vec<u8>,
    pub(super) records: Vec<Record>,
    /// Compacted message IDs from records strictly older than `pruned_before`.
    pub(super) pruned_ids: HashSet<NonZeroU128>,
    pub(super) pruned_none_id: bool,
    pub(super) pruned_before: Option<f64>,
    /// Rows of a final line with no newline yet: counted now, parsed again next time.
    pub(super) partial: Vec<Record>,
    #[cfg(test)]
    pub(super) last_start_offset: u64,
    #[cfg(test)]
    pub(super) last_lines_parsed: usize,
}

impl FileState {
    /// Evict records strictly older than `cutoff` into compact ID-only dedup state
    /// so long-lived transcripts do not retain full `Record` entries in RAM.
    /// Returns `true` if `MAX_PRUNED_IDS` overflowed and invalidated this cache entry.
    pub(super) fn prune_before(&mut self, cutoff: f64) -> bool {
        let mut overflow = false;
        'outer: for list in [&mut self.records, &mut self.partial] {
            let mut write = 0usize;
            for read in 0..list.len() {
                let record = list[read];
                if record.at_opt().is_some_and(|at| at < cutoff) {
                    match record.id {
                        Some(_) if self.pruned_ids.len() == MAX_PRUNED_IDS => {
                            overflow = true;
                            break 'outer;
                        }
                        Some(id) => {
                            self.pruned_ids.insert(id);
                        }
                        None => self.pruned_none_id = true,
                    }
                } else {
                    list[write] = record;
                    write += 1;
                }
            }
            if write < list.len() {
                list.truncate(write);
                if list.capacity() > 1024 && list.capacity() > write * 4 {
                    list.shrink_to_fit();
                }
            }
        }
        if overflow {
            self.identity = None;
            self.pruned_ids = HashSet::new();
            self.records = Vec::new();
            self.partial = Vec::new();
            return true;
        }
        self.pruned_before = Some(self.pruned_before.map_or(cutoff, |prev| prev.max(cutoff)));
        false
    }
}

fn sample_matches(file: &mut File, at: u64, sample: &[u8]) -> io::Result<bool> {
    let mut buf = vec![0; sample.len()];
    file.seek(SeekFrom::Start(at))?;
    Ok(file.read_exact(&mut buf).is_ok() && buf == sample)
}

pub(super) fn scan_file(
    path: &Path,
    cached: Option<FileState>,
) -> io::Result<(FileState, ScanDelta)> {
    let (mut file, meta) = crate::storage::regular(path, fs::OpenOptions::new().read(true))?;
    let size = meta.len();
    let modified = meta.modified()?;
    let identity = file_identity(&file, &meta);
    let cached = match (identity, cached) {
        (Some(id), Some(state))
            if state.identity == Some(id) && state.size == size && state.modified == modified =>
        {
            #[cfg(test)]
            {
                let mut state = state;
                state.last_lines_parsed = 0;
                return Ok((state, ScanDelta::Unchanged));
            }
            #[cfg(not(test))]
            return Ok((state, ScanDelta::Unchanged));
        }
        (_, other) => other,
    };
    // A transcript only grows: reuse the parsed rows when the handle identity and
    // bytes already read are still in place, else read it again from the start.
    let resumed = match (identity, cached) {
        (Some(id), Some(state))
            if state.identity == Some(id)
                && state.offset > 0
                && size > state.size
                && modified >= state.modified
                && sample_matches(&mut file, 0, &state.head)?
                && sample_matches(
                    &mut file,
                    state.offset - state.tail.len() as u64,
                    &state.tail,
                )? =>
        {
            Some(state)
        }
        _ => None,
    };
    let is_resumed = resumed.is_some();
    let mut state = resumed.unwrap_or(FileState {
        identity,
        size: 0,
        modified,
        offset: 0,
        head: Vec::new(),
        tail: Vec::new(),
        records: Vec::new(),
        pruned_ids: HashSet::new(),
        pruned_none_id: false,
        pruned_before: None,
        partial: Vec::new(),
        #[cfg(test)]
        last_start_offset: 0,
        #[cfg(test)]
        last_lines_parsed: 0,
    });
    let had_partial_before = !state.partial.is_empty();
    let prev_records_len = state.records.len();
    state.partial.clear();
    #[cfg(test)]
    let start_offset = state.offset;
    #[cfg(test)]
    let mut lines_parsed = 0usize;
    file.seek(SeekFrom::Start(state.offset))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut line = Vec::new();
    // Rebuild per-file dedup set only while parsing newly appended bytes, then drop it.
    let mut seen: Option<HashSet<Option<NonZeroU128>>> = None;
    loop {
        line.clear();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        #[cfg(test)]
        {
            lines_parsed += 1;
        }
        let complete = line.ends_with(b"\n");
        if !complete && read as u64 == MAX_LINE_BYTES {
            return Err(io::Error::other("transcript line too long"));
        }
        let record = parse_line(&line).filter(|r| {
            let set = seen.get_or_insert_with(|| {
                let mut s = HashSet::with_capacity(
                    state.records.len()
                        + state.pruned_ids.len()
                        + usize::from(state.pruned_none_id),
                );
                s.extend(state.records.iter().map(|rec| rec.id));
                s.extend(state.pruned_ids.iter().copied().map(Some));
                if state.pruned_none_id {
                    s.insert(None);
                }
                s
            });
            !set.contains(&r.id)
        });
        if complete {
            state.offset += read as u64;
            if state.head.len() < SAMPLE_BYTES {
                let want = SAMPLE_BYTES - state.head.len();
                state.head.extend_from_slice(&line[..want.min(line.len())]);
            }
            if line.len() >= SAMPLE_BYTES {
                state.tail.clear();
                state
                    .tail
                    .extend_from_slice(&line[line.len() - SAMPLE_BYTES..]);
            } else {
                let keep = SAMPLE_BYTES - line.len();
                let excess = state.tail.len().saturating_sub(keep);
                state.tail.drain(..excess);
                state.tail.extend_from_slice(&line);
            }
            if let Some(record) = record {
                if let Some(set) = seen.as_mut() {
                    set.insert(record.id);
                }
                state.records.push(record);
            }
        } else if let Some(record) = record {
            state.partial.push(record);
        }
    }
    let delta = if is_resumed && !had_partial_before && state.partial.is_empty() {
        ScanDelta::Appended(state.records[prev_records_len..].to_vec())
    } else {
        ScanDelta::Replaced
    };
    state.head.shrink_to_fit();
    state.tail.shrink_to_fit();
    if state.records.capacity() > 1024 && state.records.capacity() > state.records.len() * 4 {
        state.records.shrink_to_fit();
    }
    state.partial.shrink_to_fit();
    state.identity = identity;
    state.size = size;
    state.modified = modified;
    #[cfg(test)]
    {
        state.last_start_offset = start_offset;
        state.last_lines_parsed = lines_parsed;
    }
    Ok((state, delta))
}

pub(super) fn walk(
    dir: &Path,
    since: SystemTime,
    out: &mut Vec<PathBuf>,
    depth: usize,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if crate::storage::is_reparse_or_symlink(&meta) {
            continue;
        }
        if meta.is_dir() {
            if depth < 32 {
                walk(&entry.path(), since, out, depth + 1)?;
            }
        } else if meta.is_file()
            && Path::new(&entry.file_name())
                .extension()
                .is_some_and(|e| e == "jsonl")
            && meta.modified()? >= since
        {
            out.push(entry.path());
        }
    }
    Ok(())
}
