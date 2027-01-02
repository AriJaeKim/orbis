//! Weighted token spend from Claude Code transcripts (`usage_ledger.load`).
//!
//! Each assistant message counts once across all transcripts (first occurrence
//! wins), weighted by model family. A usage this cannot count fails the whole
//! load: unknown spend is never reported as 0.
mod file_scan;
mod index;
mod parse;

use file_scan::{FileState, scan_file, walk};
#[cfg(test)]
use file_scan::{MAX_PRUNED_IDS, SAMPLE_BYTES};
use index::{AppendOutcome, DedupIndex, INVALID_TIMESTAMP_ERR, INVALID_USAGE_ERR, ScanDelta};
use parse::Record;
#[cfg(test)]
use parse::{ASSISTANT, BOM, USAGE, id_key, model_weight, parse_line};
#[cfg(windows)]
use std::io;
use std::sync::Arc;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    num::NonZeroU128,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(windows)]
use std::time::Instant;

/// Maximum age of a cached `VerifiedDir::strict` stamp when `DirChangeWatch` reports clean.
#[cfg(windows)]
pub(crate) const VERIFIED_DIR_RECHECK_INTERVAL_SECS: u64 = 5;

/// The Claude Code transcripts folder: `$CLAUDE_CONFIG_DIR/projects`, else `~/.claude/projects`.
pub(crate) fn transcripts_root() -> Option<PathBuf> {
    let home = || {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
    };
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            let dir = match dir.strip_prefix("~") {
                Ok(rest) => home()?.join(rest),
                Err(_) => dir,
            };
            Some(dir.join("projects"))
        }
        None => Some(home()?.join(".claude").join("projects")),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileIdentity {
    #[cfg(windows)]
    volume_serial_number: u32,
    #[cfg(windows)]
    file_index_high: u32,
    #[cfg(windows)]
    file_index_low: u32,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "reads the file identity through Win32")]
pub(crate) fn file_identity(file: &File, _meta: &fs::Metadata) -> Option<FileIdentity> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file.as_raw_handle()` is an open handle owned by `file` for the
    // duration of the call, and `&mut info` points to writable initialized storage.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0) {
        return None;
    }
    Some(FileIdentity {
        volume_serial_number: info.dwVolumeSerialNumber,
        file_index_high: info.nFileIndexHigh,
        file_index_low: info.nFileIndexLow,
    })
}

#[cfg(unix)]
pub(crate) fn file_identity(_file: &File, meta: &fs::Metadata) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    Some(FileIdentity {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn file_identity(_file: &File, _meta: &fs::Metadata) -> Option<FileIdentity> {
    None
}

pub(crate) type Events = Arc<[(f64, f64)]>;

#[cfg(windows)]
struct VerifiedStamp {
    root_id: (u64, u64),
    chain_ids: Vec<(u64, u64)>,
    verified_at: Instant,
}

#[cfg(windows)]
#[derive(Debug)]
struct WatchState {
    watcher: fw_core::windows_host::DirChangeWatch,
    root_id: (u64, u64),
    chain_ids: Vec<(u64, u64)>,
    verified_at: Instant,
    verified_path: PathBuf,
}

/// Incremental reader of every transcript under one projects folder.
#[derive(Debug)]
pub(crate) struct Scanner {
    root: PathBuf,
    files: HashMap<PathBuf, FileState>,
    events: Option<(f64, Events)>,
    index: Option<DedupIndex>,
    #[cfg(windows)]
    watch: Option<WatchState>,
    #[cfg(test)]
    full_scans: usize,
    #[cfg(test)]
    index_rebuilds: usize,
    #[cfg(test)]
    incremental_appends: usize,
    #[cfg(test)]
    fail_next_watch_poll: bool,
    #[cfg(all(test, windows))]
    fail_next_root_check: bool,
    #[cfg(all(test, windows))]
    verified_dir_walks: usize,
}

impl Scanner {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            files: HashMap::new(),
            events: None,
            index: None,
            #[cfg(windows)]
            watch: None,
            #[cfg(test)]
            full_scans: 0,
            #[cfg(test)]
            index_rebuilds: 0,
            #[cfg(test)]
            incremental_appends: 0,
            #[cfg(test)]
            fail_next_watch_poll: false,
            #[cfg(all(test, windows))]
            fail_next_root_check: false,
            #[cfg(all(test, windows))]
            verified_dir_walks: 0,
        }
    }

    #[cfg(windows)]
    fn verify_root_stamp(&mut self) -> Result<VerifiedStamp, String> {
        #[cfg(test)]
        {
            self.verified_dir_walks += 1;
        }
        fw_core::storage::VerifiedDir::strict(&self.root)
            .and_then(|dir| Ok((dir.dir_id()?, dir.chain_ids().to_vec())))
            .map(|(root_id, chain_ids)| VerifiedStamp {
                root_id,
                chain_ids,
                verified_at: Instant::now(),
            })
            .map_err(|e| {
                self.watch = None;
                self.events = None;
                self.index = None;
                self.files.clear();
                format!("transcripts unavailable: {e}")
            })
    }

    fn clear_cache(&mut self) {
        #[cfg(windows)]
        {
            self.watch = None;
        }
        self.events = None;
        self.index = None;
    }

    fn reuse_cached(&mut self, cutoff: f64, since: SystemTime, events: Events) -> Option<Events> {
        let expired = events.partition_point(|(at, _)| *at < cutoff);
        let mut any_overflow = false;
        let events = if expired == 0 {
            events
        } else {
            for state in self.files.values_mut() {
                if state.prune_before(cutoff) {
                    any_overflow = true;
                }
            }
            Events::from(&events[expired..])
        };
        // A full walk skips transcripts last modified before the cutoff. One still holding
        // records stays, so the next full walk sees it go and rebuilds the aggregate.
        // Evicting an entry with compacted dedup IDs can expose duplicates in newer
        // transcripts, so invalidate the cached aggregate and fall back to a rebuild.
        let mut evicted_dedupe = false;
        self.files.retain(|_, state| {
            let had_dedupe = !state.pruned_ids.is_empty() || state.pruned_none_id;
            if state.modified < since && expired == 0 && state.prune_before(cutoff) {
                any_overflow = true;
            }
            let keep =
                state.modified >= since || !state.records.is_empty() || !state.partial.is_empty();
            if !keep
                && (had_dedupe
                    || !state.pruned_ids.is_empty()
                    || state.pruned_none_id
                    || state.identity.is_none())
            {
                evicted_dedupe = true;
            }
            keep
        });
        if any_overflow {
            self.index = None;
        }
        if evicted_dedupe {
            self.events = None;
            self.index = None;
            return None;
        }
        if let Some(idx) = self.index.as_mut() {
            idx.advance_cutoff(cutoff);
        }
        self.events = Some((cutoff, Arc::clone(&events)));
        Some(events)
    }

    /// `(unix seconds, weighted tokens)` of every counted message at or after
    /// `cutoff`, oldest first, from transcripts modified since then. Only bytes
    /// appended since the last call are parsed again.
    pub(crate) fn load(&mut self, cutoff: f64) -> Result<Events, String> {
        let since = UNIX_EPOCH
            .checked_add(Duration::try_from_secs_f64(cutoff.max(0.0)).map_err(|e| e.to_string())?)
            .ok_or("transcript cutoff out of range")?;
        // The closure releases `VerifiedDir`'s non-delete-sharing handles before a directory
        // change watch is armed, so `FindFirstChangeNotificationW` never hits a sharing violation.
        #[cfg(windows)]
        let mut verified: Option<VerifiedStamp> = None;
        #[cfg(windows)]
        {
            let recheck_interval = Duration::from_secs(VERIFIED_DIR_RECHECK_INTERVAL_SECS);
            let mut action = None;
            if let Some(ref mut ws) = self.watch {
                if ws.verified_path != self.root {
                    action = Some(Err(()));
                } else {
                    #[cfg(test)]
                    let injected = std::mem::take(&mut self.fail_next_watch_poll);
                    #[cfg(not(test))]
                    let injected = false;
                    let poll = if injected {
                        Err(io::Error::other("injected watch poll failure"))
                    } else {
                        ws.watcher.poll_changed()
                    };
                    let fresh = ws.verified_at.elapsed() < recheck_interval;
                    action = Some(poll.map(|changed| (changed, fresh)).map_err(|_| ()));
                }
            }
            match action {
                Some(Ok((false, true))) => {
                    if let Some((since_cached, ref events)) = self.events
                        && since_cached <= cutoff
                    {
                        let events = Arc::clone(events);
                        if let Some(reused) = self.reuse_cached(cutoff, since, events) {
                            return Ok(reused);
                        }
                    }
                }
                Some(Ok((false, false))) => {
                    let stamp = self.verify_root_stamp()?;
                    let matches = self.watch.as_ref().is_some_and(|ws| {
                        ws.root_id == stamp.root_id && ws.chain_ids == stamp.chain_ids
                    });
                    if matches {
                        if let Some(ws) = self.watch.as_mut() {
                            ws.verified_at = stamp.verified_at;
                        }
                        if let Some((since_cached, ref events)) = self.events
                            && since_cached <= cutoff
                        {
                            let events = Arc::clone(events);
                            if let Some(reused) = self.reuse_cached(cutoff, since, events) {
                                return Ok(reused);
                            }
                        }
                    } else {
                        self.watch = None;
                    }
                    verified = Some(stamp);
                }
                Some(Ok((true, _))) => {
                    let stamp = self.verify_root_stamp()?;
                    let matches = self.watch.as_ref().is_some_and(|ws| {
                        ws.root_id == stamp.root_id && ws.chain_ids == stamp.chain_ids
                    });
                    if matches {
                        if let Some(ws) = self.watch.as_mut() {
                            ws.verified_at = stamp.verified_at;
                        }
                    } else {
                        self.watch = None;
                    }
                    verified = Some(stamp);
                }
                Some(Err(())) => {
                    self.watch = None;
                }
                None => {}
            }
        }
        #[cfg(windows)]
        let VerifiedStamp {
            root_id,
            chain_ids,
            verified_at,
        } = match verified {
            Some(stamp) => stamp,
            None => {
                let stamp = self.verify_root_stamp()?;
                if let Some(ws) = self.watch.as_mut() {
                    if ws.root_id == stamp.root_id && ws.chain_ids == stamp.chain_ids {
                        ws.verified_at = stamp.verified_at;
                    } else {
                        self.watch = None;
                    }
                }
                stamp
            }
        };
        #[cfg(test)]
        {
            self.full_scans += 1;
        }
        // Arm a fresh watcher BEFORE walking so changes during the scan signal the next poll.
        #[cfg(windows)]
        let armed_watch = if self.watch.is_some() {
            None
        } else {
            fw_core::windows_host::DirChangeWatch::new_subtree(&self.root)
                .ok()
                .map(|watcher| WatchState {
                    watcher,
                    root_id,
                    chain_ids: chain_ids.clone(),
                    verified_at,
                    verified_path: self.root.clone(),
                })
        };
        let mut paths = Vec::new();
        crate::storage::verify_dir_no_reparse(&self.root)
            .and_then(|()| walk(&self.root, since, &mut paths, 0))
            .map_err(|e| {
                self.clear_cache();
                format!("transcripts unavailable: {e}")
            })?;
        // Never reuse an aggregate after a partial scan, even if the next
        // directory walk happens to match the partially updated file set.
        let prior = self.events.take();
        let mut prior_index = self.index.take();
        let mut changed = false;
        let mut single_append: Option<(PathBuf, Vec<Record>)> = None;
        let mut can_apply_append = true;
        let mut previous = std::mem::take(&mut self.files);
        for path in paths {
            let cached = previous
                .remove(&path)
                .filter(|state| state.pruned_before.is_none_or(|p| cutoff >= p));
            let (state, delta) = scan_file(&path, cached).map_err(|e| {
                self.clear_cache();
                format!("transcript unreadable: {e}")
            })?;
            match delta {
                ScanDelta::Unchanged => {}
                ScanDelta::Appended(records) => {
                    changed = true;
                    if can_apply_append && single_append.is_none() {
                        single_append = Some((path.clone(), records));
                    } else {
                        can_apply_append = false;
                        single_append = None;
                    }
                }
                ScanDelta::Replaced => {
                    changed = true;
                    can_apply_append = false;
                    single_append = None;
                }
            }
            self.files.insert(path, state);
        }
        #[cfg(windows)]
        let root_unchanged = {
            #[cfg(test)]
            {
                self.verified_dir_walks += 1;
            }
            fw_core::storage::VerifiedDir::strict(&self.root)
                .and_then(|fresh| Ok(fresh.dir_id()? == root_id && fresh.chain_ids() == chain_ids))
                .unwrap_or(false)
        };
        #[cfg(all(test, windows))]
        let root_unchanged = root_unchanged && !std::mem::take(&mut self.fail_next_root_check);
        #[cfg(windows)]
        if !root_unchanged {
            // These files may belong to another tree. `events` and `index` are already taken,
            // so dropping the parsed files leaves nothing for the next load to reuse.
            self.watch = None;
            self.files.clear();
            return Err("transcripts unavailable: folder replaced during scan".to_owned());
        }
        #[cfg(windows)]
        if let Some(ws) = armed_watch {
            self.watch = Some(ws);
        }
        if !changed && previous.is_empty() {
            if let Some((since_cached, events)) = prior
                && since_cached <= cutoff
            {
                self.index = prior_index;
                if let Some(reused) = self.reuse_cached(cutoff, since, events) {
                    return Ok(reused);
                }
            }
        } else if can_apply_append
            && previous.is_empty()
            && let Some((ref changed_path, ref appended)) = single_append
            && let Some((prior_cutoff, ref prior_events)) = prior
            && let Some(idx) = prior_index.as_mut()
        {
            match idx.apply_single_append(
                cutoff,
                self.files.len(),
                prior_cutoff,
                prior_events,
                changed_path,
                appended,
            ) {
                AppendOutcome::Applied {
                    events,
                    needs_changed_prune,
                    needs_all_prune,
                } => {
                    let mut overflow = false;
                    if needs_all_prune {
                        for state in self.files.values_mut() {
                            if state.prune_before(cutoff) {
                                overflow = true;
                            }
                        }
                    } else if needs_changed_prune
                        && let Some(state) = self.files.get_mut(changed_path)
                        && state.prune_before(cutoff)
                    {
                        overflow = true;
                    }
                    #[cfg(test)]
                    {
                        self.incremental_appends += 1;
                    }
                    if !overflow {
                        self.index = prior_index;
                    }
                    self.events = Some((cutoff, Arc::clone(&events)));
                    return Ok(events);
                }
                AppendOutcome::Failed(reason) => {
                    self.clear_cache();
                    return Err(reason.to_owned());
                }
                AppendOutcome::FallbackRebuild => {}
            }
        }
        #[cfg(test)]
        {
            self.index_rebuilds += 1;
        }
        let mut seen: HashSet<Option<NonZeroU128>> = HashSet::new();
        let mut events = Vec::new();
        let mut failure = None;
        let mut order: Vec<&PathBuf> = self.files.keys().collect();
        order.sort();
        let last_path = order.last().copied().cloned();
        for path in order {
            let state = &self.files[path];
            if state.pruned_none_id {
                seen.insert(None);
            }
            for &id in &state.pruned_ids {
                seen.insert(Some(id));
            }
            for record in state.records.iter().chain(&state.partial) {
                if !seen.insert(record.id) {
                    continue;
                }
                let Some(at) = record.at_opt() else {
                    failure.get_or_insert(INVALID_TIMESTAMP_ERR);
                    continue;
                };
                if at < cutoff {
                    continue;
                }
                match record.weighted_opt() {
                    Some(weighted) => events.push((at, weighted)),
                    None => {
                        failure.get_or_insert(INVALID_USAGE_ERR);
                    }
                }
            }
        }
        let mut any_overflow = false;
        for state in self.files.values_mut() {
            if state.prune_before(cutoff) {
                any_overflow = true;
            }
        }
        if let Some(reason) = failure {
            self.clear_cache();
            return Err(reason.to_owned());
        }
        events.sort_by(|a, b| a.0.total_cmp(&b.0));
        let events = Events::from(events);
        if !any_overflow {
            self.index = DedupIndex::from_rebuild(cutoff, self.files.len(), last_path, seen);
        }
        self.events = Some((cutoff, Arc::clone(&events)));
        Ok(events)
    }
}

#[cfg(test)]
#[path = "tokens/perf_tests.rs"]
mod perf_tests;

#[cfg(test)]
#[path = "tokens_watch_tests.rs"]
mod watch_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_filters_match_sliding_windows() {
        for finder in [&*ASSISTANT, &*USAGE] {
            let needle = finder.needle();
            for text in [
                "",
                "usage",
                "\"assistant\"",
                "\"usage\"usage\"",
                "é\"assistant\"中\"usage\"",
                "\"usage\"🙂",
            ] {
                let bytes = text.as_bytes();
                assert_eq!(
                    finder.find(bytes),
                    bytes.windows(needle.len()).position(|w| w == needle)
                );
            }
        }
    }

    #[test]
    fn cached_id_uses_stable_little_endian_prefix() {
        assert_eq!(id_key("abc").get(), 0xb58d3a27753bb6ff_33514638acb33764);
        assert_ne!(id_key("abc"), id_key("abc\0"));
    }
    use crate::storage::tests::temp_root;
    use serde_json::{Value, json};
    use std::io::Write;

    const T0: f64 = 1_796_421_600.0; // 2026-12-04T22:00:00Z

    fn row(id: &str, at: &str, model: &str, usage: Value) -> String {
        json!({"type": "assistant", "timestamp": at, "requestId": "req",
               "message": {"id": id, "model": model, "usage": usage}})
        .to_string()
            + "\n"
    }

    fn usage(input: u64, output: u64, write: u64, read: u64) -> Value {
        json!({"input_tokens": input, "output_tokens": output,
               "cache_creation_input_tokens": write, "cache_read_input_tokens": read})
    }

    fn scanner(prefix: &str) -> (PathBuf, Scanner) {
        let root = temp_root(prefix);
        fs::create_dir_all(root.join("proj-a")).unwrap();
        fs::create_dir_all(root.join("proj-b").join("nested")).unwrap();
        (root.clone(), Scanner::new(root))
    }

    #[test]
    fn weights_tokens_by_kind_and_model_family() {
        let (root, mut scan) = scanner("fw-tokens-weights");
        let body = [
            // 100 + 5*10 + 1.25*40 + 0.1*1000 = 300
            row(
                "m1",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                usage(100, 10, 40, 1000),
            ),
            row(
                "m2",
                "2026-12-04T22:00:02.500Z",
                "claude-sonnet-5-5",
                usage(100, 10, 40, 1000),
            ),
            row(
                "m3",
                "2026-12-04T14:00:03-08:00",
                "claude-haiku-5-5",
                usage(100, 10, 40, 1000),
            ),
            row(
                "m4",
                "2026-12-04T22:00:04Z",
                "claude-fable-5-2",
                usage(100, 0, 0, 0),
            ),
            row(
                "m5",
                "2026-12-04T22:00:05Z",
                "some-other-model",
                json!({"input_tokens": 7}),
            ),
            row(
                "m6",
                "2026-12-04T22:00:06Z",
                "claude-opus-5-5",
                json!({"output_tokens": null, "input_tokens": 1.5}),
            ),
        ]
        .concat();
        fs::write(root.join("proj-a").join("s1.jsonl"), body).unwrap();
        let events = scan.load(T0).unwrap();
        let expected = [
            (T0 + 1.0, 300.0),
            (T0 + 2.5, 180.0),
            (T0 + 3.0, 60.0),
            (T0 + 4.0, 100.0),
            (T0 + 5.0, 7.0),
            (T0 + 6.0, 1.5),
        ];
        assert_eq!(events.len(), expected.len());
        for (got, want) in events.iter().zip(expected) {
            assert_eq!(got.0, want.0);
            assert!((got.1 - want.1).abs() < 1e-9, "{got:?} {want:?}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn each_message_counts_once_across_files_and_the_cutoff_applies_after() {
        let (root, mut scan) = scanner("fw-tokens-dedupe");
        fs::write(
            root.join("proj-a").join("s1.jsonl"),
            [
                row(
                    "dup",
                    "2026-12-04T22:00:01Z",
                    "claude-opus-5-5",
                    usage(100, 0, 0, 0),
                ),
                // The same message written again per content block.
                row(
                    "dup",
                    "2026-12-04T22:00:01Z",
                    "claude-opus-5-5",
                    usage(100, 0, 0, 0),
                ),
                row(
                    "old",
                    "2026-12-04T21:59:59Z",
                    "claude-opus-5-5",
                    usage(999, 0, 0, 0),
                ),
            ]
            .concat(),
        )
        .unwrap();
        // A resumed session copies earlier rows into a new transcript.
        fs::write(
            root.join("proj-b").join("nested").join("s2.jsonl"),
            [
                row("dup", "2026-12-04T22:00:09Z", "claude-opus-5-5", usage(555, 0, 0, 0)),
                row("new", "2026-12-04T22:00:10Z", "claude-opus-5-5", usage(20, 0, 0, 0)),
                "not json \"assistant\" \"usage\"\n".to_owned(),
                json!({"type": "user", "note": "\"assistant\" \"usage\"", "timestamp": "x"}).to_string() + "\n",
                json!({"type": "assistant", "timestamp": "2026-12-04T22:00:11Z", "message": {"id": "nousage"}}).to_string() + "\n",
                json!(["assistant", "usage"]).to_string() + "\n",
            ]
            .concat(),
        )
        .unwrap();
        fs::write(root.join("proj-a").join("notes.txt"), "ignored").unwrap();
        assert_eq!(
            scan.load(T0).unwrap().as_ref(),
            [(T0 + 1.0, 100.0), (T0 + 10.0, 20.0)]
        );
        // A later cutoff drops the earlier message; an earlier one admits the old row.
        assert_eq!(scan.load(T0 + 5.0).unwrap().as_ref(), [(T0 + 10.0, 20.0)]);
        assert_eq!(scan.load(T0 - 60.0).unwrap().len(), 3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn appended_rows_are_picked_up_and_a_rewrite_is_read_again() {
        let (root, mut scan) = scanner("fw-tokens-append");
        let path = root.join("proj-a").join("s1.jsonl");
        fs::write(
            &path,
            row(
                "m1",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                usage(10, 0, 0, 0),
            ),
        )
        .unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
        // A row still being written (no newline yet) counts now and is not doubled later.
        let partial = row(
            "m2",
            "2026-12-04T22:00:02Z",
            "claude-opus-5-5",
            usage(20, 0, 0, 0),
        );
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(partial.trim_end().as_bytes()).unwrap();
        file.flush().unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]);
        file.write_all(b"\n").unwrap();
        file.write_all(
            row(
                "m3",
                "2026-12-04T22:00:03Z",
                "claude-opus-5-5",
                usage(30, 0, 0, 0),
            )
            .as_bytes(),
        )
        .unwrap();
        drop(file);
        assert_eq!(
            scan.load(T0).unwrap().as_ref(),
            [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0), (T0 + 3.0, 30.0)]
        );
        // Rewritten with other content: nothing of the old file survives.
        fs::write(
            &path,
            row(
                "m9",
                "2026-12-04T22:00:09Z",
                "claude-opus-5-5",
                usage(90, 0, 0, 0),
            ) + &row(
                "m8",
                "2026-12-04T22:00:08Z",
                "claude-opus-5-5",
                usage(80, 0, 0, 0),
            ) + &" ".repeat(600)
                + "\n",
        )
        .unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 8.0, 80.0), (T0 + 9.0, 90.0)]);
        // Deleted: gone from the totals.
        fs::remove_file(&path).unwrap();
        assert!(scan.load(T0).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn uncountable_usage_or_time_fails_closed_instead_of_counting_zero() {
        for bad in [
            json!({"input_tokens": -1}),
            json!({"input_tokens": true}),
            json!({"input_tokens": "12"}),
            json!({"output_tokens": [1]}),
            json!("lots"),
            json!([1, 2]),
        ] {
            let (root, mut scan) = scanner("fw-tokens-bad");
            fs::write(
                root.join("proj-a").join("s1.jsonl"),
                [
                    row(
                        "ok",
                        "2026-12-04T22:00:01Z",
                        "claude-opus-5-5",
                        usage(10, 0, 0, 0),
                    ),
                    row(
                        "bad",
                        "2026-12-04T22:00:02Z",
                        "claude-opus-5-5",
                        bad.clone(),
                    ),
                ]
                .concat(),
            )
            .unwrap();
            let error = scan.load(T0).unwrap_err();
            assert!(error.contains("token usage"), "{bad}: {error}");
            // Before the cutoff it is not part of the week: no failure.
            assert!(scan.load(T0 + 3.0).unwrap().is_empty(), "{bad}");
            let _ = fs::remove_dir_all(&root);
        }
        let (root, mut scan) = scanner("fw-tokens-badtime");
        fs::write(
            root.join("proj-a").join("s1.jsonl"),
            row("m1", "yesterday", "claude-opus-5-5", usage(10, 0, 0, 0)),
        )
        .unwrap();
        assert!(scan.load(T0).unwrap_err().contains("timestamp"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_root_is_unknown_and_old_transcripts_are_excluded() {
        let root = temp_root("fw-tokens-missing");
        let mut scan = Scanner::new(root.join("absent"));
        assert!(scan.load(T0).is_err());
        // A transcript last written before the cutoff is not opened at all.
        fs::create_dir_all(root.join("absent")).unwrap();
        fs::write(
            root.join("absent").join("s1.jsonl"),
            row(
                "m1",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                json!("uncountable"),
            ),
        )
        .unwrap();
        let future = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + 3600.0;
        assert!(scan.load(future).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn redirected_transcript_entries_and_roots_are_never_scanned() {
        use crate::storage::tests::{RedirectFixture, RedirectGuard};

        let fixture = RedirectFixture::new("fw-tokens-redirect");
        let projects = fixture.root.join("projects");
        let nested = fixture.target.join("nested");
        fs::create_dir(&projects).unwrap();
        fs::create_dir(&nested).unwrap();
        let outside = nested.join("outside.jsonl");
        fs::write(
            &outside,
            row(
                "outside",
                "2026-12-04T22:00:02Z",
                "claude-opus-5-5",
                usage(99, 0, 0, 0),
            ),
        )
        .unwrap();
        fs::write(
            projects.join("local.jsonl"),
            row(
                "local",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                usage(10, 0, 0, 0),
            ),
        )
        .unwrap();
        let _junction = RedirectGuard::new(projects.join("redirect"), &fixture.target);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, projects.join("redirect.jsonl")).unwrap();

        assert_eq!(Scanner::new(projects).load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
        assert!(Scanner::new(fixture.link.clone()).load(T0).is_err());
        assert!(Scanner::new(fixture.link.join("nested")).load(T0).is_err());
    }

    #[test]
    fn empty_and_falsy_usage_rows_are_not_usage() {
        for usage in [json!({}), json!(null), json!(0), json!(""), json!(false)] {
            let line = row(
                "m1",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                usage.clone(),
            );
            assert!(parse_line(line.as_bytes()).is_none(), "{usage}");
        }
        // A UTF-8 byte order mark opening the transcript is not part of the JSON.
        let line = row(
            "m1",
            "2026-12-04T22:00:01Z",
            "claude-opus-5-5",
            usage(1, 0, 0, 0),
        );
        let with_bom = [BOM, line.as_bytes()].concat();
        assert_eq!(parse_line(&with_bom).unwrap().weighted_opt(), Some(1.0));
        // The id falls back to the request id, then the row uuid.
        let line = json!({"type": "assistant", "timestamp": "2026-12-04T22:00:01Z", "uuid": "u1",
                          "requestId": "", "message": {"usage": {"input_tokens": 2}}})
        .to_string();
        let record = parse_line(line.as_bytes()).unwrap();
        assert_eq!(record.id, Some(id_key("u1")));
        assert_eq!(record.at_opt(), Some(T0 + 1.0));
        assert_eq!(model_weight(None), 1.0);
        assert_eq!(model_weight(Some("Claude-HAIKU-x")), 0.2);
    }

    #[test]
    fn equal_size_replacement_with_identical_mtime_invalidates_cache() {
        let (root, mut scan) = scanner("fw-tokens-replace-same-size");
        let path = root.join("proj-a").join("s1.jsonl");
        let first = row(
            "m1",
            "2026-12-04T22:00:01Z",
            "claude-opus-5-5",
            usage(10, 0, 0, 0),
        );
        let second = row(
            "m2",
            "2026-12-04T22:00:01Z",
            "claude-opus-5-5",
            usage(99, 0, 0, 0),
        );
        assert_eq!(first.len(), second.len());

        fs::write(&path, &first).unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
        let old_meta = fs::metadata(&path).unwrap();
        let old_mtime = old_meta.modified().unwrap();
        let old_id = scan.files[&path].identity.unwrap();

        let tmp = root.join("proj-a").join("s1.tmp");
        fs::write(&tmp, &second).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_modified(old_mtime)
            .unwrap();
        fs::rename(&tmp, &path).unwrap();

        let new_meta = fs::metadata(&path).unwrap();
        assert_eq!(new_meta.len(), old_meta.len());
        assert_eq!(new_meta.modified().unwrap(), old_mtime);

        let incremental = scan.load(T0).unwrap();
        assert_ne!(scan.files[&path].identity.unwrap(), old_id);
        assert_eq!(scan.files[&path].last_start_offset, 0);
        let cold = Scanner::new(root.clone()).load(T0).unwrap();
        assert_eq!(incremental, cold);
        assert_eq!(incremental.as_ref(), [(T0 + 1.0, 99.0)]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn larger_replacement_invalidates_append_fast_path() {
        let (root, mut scan) = scanner("fw-tokens-replace-larger");
        let path = root.join("proj-a").join("s1.jsonl");
        let header = row(
            "m1",
            "2026-12-04T22:00:01Z",
            "claude-opus-5-5",
            usage(10, 0, 0, 0),
        );
        let middle_old = row(
            "m2",
            "2026-12-04T22:00:02Z",
            "claude-opus-5-5",
            usage(20, 0, 0, 0),
        );
        let footer = row(
            "m3",
            "2026-12-04T22:00:03Z",
            "claude-opus-5-5",
            usage(30, 0, 0, 0),
        );
        assert!(header.len() >= SAMPLE_BYTES);
        assert!(footer.len() >= SAMPLE_BYTES);

        let first = format!("{header}{middle_old}{footer}");
        fs::write(&path, &first).unwrap();
        assert_eq!(
            scan.load(T0).unwrap().as_ref(),
            [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0), (T0 + 3.0, 30.0)]
        );
        let old_id = scan.files[&path].identity.unwrap();

        // Preserve both the head and the tail window at the old offset while changing
        // a middle row and growing total file size so this would otherwise look like an append.
        let middle_new = row(
            "m2",
            "2026-12-04T22:00:02Z",
            "claude-opus-5-5",
            usage(99, 0, 0, 0),
        );
        let extra = row(
            "m4",
            "2026-12-04T22:00:04Z",
            "claude-opus-5-5",
            usage(40, 0, 0, 0),
        );
        let second = format!("{header}{middle_new}{footer}{extra}");
        assert!(second.len() > first.len());

        let tmp = root.join("proj-a").join("s1.tmp");
        fs::write(&tmp, &second).unwrap();
        fs::rename(&tmp, &path).unwrap();

        let incremental = scan.load(T0).unwrap();
        assert_ne!(scan.files[&path].identity.unwrap(), old_id);
        assert_eq!(scan.files[&path].last_start_offset, 0);
        let cold = Scanner::new(root.clone()).load(T0).unwrap();
        assert_eq!(incremental, cold);
        assert_eq!(
            incremental.as_ref(),
            [
                (T0 + 1.0, 10.0),
                (T0 + 2.0, 99.0),
                (T0 + 3.0, 30.0),
                (T0 + 4.0, 40.0),
            ]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn advancing_cutoff_reuses_events_until_one_expires() {
        let (root, mut scan) = scanner("fw-tokens-cutoff");
        let path = root.join("proj-a").join("s1.jsonl");
        fs::write(
            path,
            row(
                "m1",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                usage(10, 0, 0, 0),
            ),
        )
        .unwrap();
        let first = scan.load(T0).unwrap();
        assert!(Arc::ptr_eq(&first, &scan.load(T0 + 1.0).unwrap()));
        assert!(scan.load(T0 + 2.0).unwrap().is_empty());
        assert_eq!(scan.load(T0).unwrap(), first);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn same_file_append_parses_only_newly_appended_rows() {
        let (root, mut scan) = scanner("fw-tokens-same-file-append");
        let path = root.join("proj-a").join("s1.jsonl");
        let initial = [
            row(
                "m1",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                usage(10, 0, 0, 0),
            ),
            row(
                "m2",
                "2026-12-04T22:00:02Z",
                "claude-opus-5-5",
                usage(20, 0, 0, 0),
            ),
        ]
        .concat();
        fs::write(&path, &initial).unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]);
        let first_id = scan.files[&path].identity.unwrap();
        let first_offset = scan.files[&path].offset;
        assert_eq!(scan.files[&path].last_start_offset, 0);
        assert_eq!(scan.files[&path].last_lines_parsed, 2);

        // Unchanged poll reuses the sorted aggregate as well as the parsed rows.
        let original = Arc::clone(&scan.events.as_ref().unwrap().1);
        let hit = scan.load(T0).unwrap();
        assert!(Arc::ptr_eq(&original, &hit));
        assert_eq!(hit.as_ref(), [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]);
        assert_eq!(scan.files[&path].last_lines_parsed, 0);

        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(
            row(
                "m3",
                "2026-12-04T22:00:03Z",
                "claude-opus-5-5",
                usage(30, 0, 0, 0),
            )
            .as_bytes(),
        )
        .unwrap();
        drop(file);

        let incremental = scan.load(T0).unwrap();
        assert_eq!(scan.files[&path].identity.unwrap(), first_id);
        assert_eq!(scan.files[&path].last_start_offset, first_offset);
        assert_eq!(scan.files[&path].last_lines_parsed, 1);
        assert_eq!(incremental, Scanner::new(root.clone()).load(T0).unwrap());
        assert_eq!(
            incremental.as_ref(),
            [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0), (T0 + 3.0, 30.0)]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn absent_cached_identity_fails_closed_to_full_scan() {
        let (root, mut scan) = scanner("fw-tokens-absent-id");
        let path = root.join("proj-a").join("s1.jsonl");
        fs::write(
            &path,
            row(
                "m1",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                usage(10, 0, 0, 0),
            ),
        )
        .unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);

        // Absent cached identity must not use the unchanged fast path.
        scan.files.get_mut(&path).unwrap().identity = None;
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0)]);
        assert_eq!(scan.files[&path].last_start_offset, 0);
        assert_eq!(scan.files[&path].last_lines_parsed, 1);
        assert!(scan.files[&path].identity.is_some());

        // Absent cached identity must not use the incremental-append fast path either.
        scan.files.get_mut(&path).unwrap().identity = None;
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(
            row(
                "m2",
                "2026-12-04T22:00:02Z",
                "claude-opus-5-5",
                usage(20, 0, 0, 0),
            )
            .as_bytes(),
        )
        .unwrap();
        drop(file);

        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]);
        assert_eq!(scan.files[&path].last_start_offset, 0);
        assert_eq!(scan.files[&path].last_lines_parsed, 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn metadata_only_and_all_null_usage_rows_trigger_unavailable_calibration() {
        for (label, payload) in [
            ("metadata-only", json!({"service_tier": "standard", "ephemeral_5m_input_tokens": 0})),
            (
                "all-null",
                json!({
                    "input_tokens": null,
                    "output_tokens": null,
                    "cache_creation_input_tokens": null,
                    "cache_read_input_tokens": null
                }),
            ),
        ] {
            let (root, mut scan) = scanner(&format!("fw-tokens-{label}"));
            let path = root.join("proj-a").join("s1.jsonl");
            fs::write(
                &path,
                row("m1", "2026-12-04T22:00:01Z", "claude-opus-5-5", payload),
            )
            .unwrap();
            let err = scan.load(T0).unwrap_err();
            assert!(
                err.contains("Invalid transcript token usage"),
                "{label}: expected unavailable-calibration error, got {err}"
            );
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn explicit_zero_and_partial_counted_usage_rows_preserve_weighted_observations() {
        let (root, mut scan) = scanner("fw-tokens-zero-and-partial");
        let path = root.join("proj-a").join("s1.jsonl");
        let content = [
            row(
                "m-zero",
                "2026-12-04T22:00:01Z",
                "claude-opus-5-5",
                json!({"input_tokens": 0, "service_tier": "standard"}),
            ),
            row(
                "m-partial",
                "2026-12-04T22:00:02Z",
                "claude-opus-5-5",
                json!({"output_tokens": 10, "input_tokens": null, "service_tier": "standard"}),
            ),
            row(
                "m-ordinary",
                "2026-12-04T22:00:03Z",
                "claude-opus-5-5",
                usage(10, 20, 40, 100),
            ),
        ]
        .concat();
        fs::write(&path, content).unwrap();
        let events = scan.load(T0).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0], (T0 + 1.0, 0.0));
        assert_eq!(events[1], (T0 + 2.0, 50.0));
        assert_eq!(events[2], (T0 + 3.0, 10.0 + 100.0 + 50.0 + 10.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn record_layout_is_compact_and_append_dedup_works_without_retained_set() {
        assert_eq!(std::mem::size_of::<Record>(), 32);
        let (root, mut scan) = scanner("fw-tokens-compact-dedup");
        let path = root.join("proj-a").join("s1.jsonl");
        fs::write(
            &path,
            row("m1", "2026-12-04T22:00:01Z", "claude-opus-5-5", usage(10, 0, 0, 0)),
        )
        .unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), vec![(T0 + 1.0, 10.0)]);
        // Append a duplicate of m1 and a new m2; dedup must still reject m1 even though no HashSet is retained.
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(
            row("m1", "2026-12-04T22:00:02Z", "claude-opus-5-5", usage(99, 0, 0, 0)).as_bytes(),
        )
        .unwrap();
        f.write_all(
            row("m2", "2026-12-04T22:00:03Z", "claude-opus-5-5", usage(20, 0, 0, 0)).as_bytes(),
        )
        .unwrap();
        assert_eq!(
            scan.load(T0).unwrap().as_ref(),
            vec![(T0 + 1.0, 10.0), (T0 + 3.0, 20.0)]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tail_sample_never_retains_large_line_capacity_and_resumes_append() {
        let (root, mut scan) = scanner("fw-tokens-tail-cap");
        let path = root.join("proj-a").join("big.jsonl");
        let big_user = json!({
            "type": "user",
            "timestamp": "2026-12-04T22:00:00Z",
            "content": "x".repeat(256 * 1024),
        })
        .to_string()
            + "\n";
        let first = row("m1", "2026-12-04T22:00:01Z", "claude-opus-5-5", usage(10, 0, 0, 0));
        fs::write(&path, format!("{big_user}{first}")).unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), vec![(T0 + 1.0, 10.0)]);
        let state = scan.files.get(&path).expect("scanned file state");
        assert_eq!(state.tail.len(), SAMPLE_BYTES);
        assert!(
            state.tail.capacity() <= SAMPLE_BYTES * 2,
            "tail capacity leaked: {}",
            state.tail.capacity()
        );
        let first_offset = state.offset;

        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(
            row("m2", "2026-12-04T22:00:02Z", "claude-opus-5-5", usage(20, 0, 0, 0)).as_bytes(),
        )
        .unwrap();
        assert_eq!(
            scan.load(T0).unwrap().as_ref(),
            vec![(T0 + 1.0, 10.0), (T0 + 2.0, 20.0)]
        );
        let state = scan.files.get(&path).expect("resumed file state");
        assert_eq!(state.last_start_offset, first_offset);
        assert_eq!(state.last_lines_parsed, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn compacted_ids_deduplicate_and_overflow_forces_rescan() {
        let (root, mut scan) = scanner("fw-tokens-id-limit");
        let path = root.join("proj-a").join("bounded.jsonl");
        let old = row("old", "2026-12-04T22:00:01Z", "claude-opus-5-5", usage(1, 0, 0, 0));
        fs::write(&path, old.repeat(3)).unwrap();
        let mut state = scan_file(&path, None).unwrap().0;
        state.records.push(state.records[0]);
        state.prune_before(T0 + 2.0);
        assert_eq!(state.pruned_ids.len(), 1);
        let mut state = scan_file(&path, None).unwrap().0;
        state.pruned_ids.extend((1..=MAX_PRUNED_IDS as u128).filter_map(NonZeroU128::new));
        state.prune_before(T0 + 2.0);
        assert!(state.identity.is_none() && state.pruned_ids.is_empty());
        scan.files.insert(path.clone(), state);
        scan.load(T0 + 2.0).unwrap();
        assert_eq!(scan.files[&path].pruned_ids.len(), 1);
        let beyond_file = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() + 60.0;
        scan.load(beyond_file).unwrap();
        assert!(!scan.files.contains_key(&path));
    }

    #[test]
    fn prunes_records_before_cutoff_without_changing_accounting() {
        let (root, mut scan) = scanner("fw-tokens-prune");
        let s1 = root.join("proj-a").join("s1.jsonl");
        let s2 = root.join("proj-b").join("s2.jsonl");
        let anon_old = json!({
            "type": "assistant",
            "timestamp": "2026-12-04T22:00:03Z",
            "message": {"model": "claude-opus-5-5", "usage": usage(300, 0, 0, 0)}
        })
        .to_string()
            + "\n";
        fs::write(
            &s1,
            [
                row("old-1", "2026-12-04T22:00:01Z", "claude-opus-5-5", usage(100, 0, 0, 0)),
                row("old-2", "2026-12-04T22:00:02Z", "claude-opus-5-5", usage(200, 0, 0, 0)),
                anon_old,
                row("cur-1", "2026-12-04T22:01:40Z", "claude-opus-5-5", usage(40, 0, 0, 0)),
            ]
            .concat(),
        )
        .unwrap();
        fs::write(
            &s2,
            [
                // Duplicate of old-1 after cutoff must still be deduplicated.
                row("old-1", "2026-12-04T22:01:50Z", "claude-opus-5-5", usage(999, 0, 0, 0)),
                row("cur-2", "2026-12-04T22:02:00Z", "claude-opus-5-5", usage(50, 0, 0, 0)),
            ]
            .concat(),
        )
        .unwrap();

        let cutoff = T0 + 100.0;
        let first = scan.load(cutoff).unwrap();
        assert_eq!(first, Scanner::new(root.clone()).load(cutoff).unwrap());
        let state = scan.files.get(&s1).expect("s1 state");
        assert_eq!(state.records.len(), 1);
        assert_eq!(state.pruned_ids.len(), 2);
        assert!(state.pruned_none_id);

        // Appending a duplicate of an evicted ID and a new active row keeps exact accounting.
        let mut f = fs::OpenOptions::new().append(true).open(&s1).unwrap();
        f.write_all(
            [
                row("old-2", "2026-12-04T22:02:10Z", "claude-opus-5-5", usage(777, 0, 0, 0)),
                row("cur-3", "2026-12-04T22:02:20Z", "claude-opus-5-5", usage(60, 0, 0, 0)),
            ]
            .concat()
            .as_bytes(),
        )
        .unwrap();
        let second = scan.load(cutoff).unwrap();
        assert_eq!(second, Scanner::new(root.clone()).load(cutoff).unwrap());
        assert_eq!(
            second.as_ref(),
            vec![(T0 + 100.0, 40.0), (T0 + 120.0, 50.0), (T0 + 140.0, 60.0)]
        );
        assert_eq!(scan.files.get(&s1).unwrap().records.len(), 2);

        // Requesting an earlier cutoff falls back to re-scanning and still matches cold load.
        assert_eq!(scan.load(T0).unwrap(), Scanner::new(root.clone()).load(T0).unwrap());
        let _ = fs::remove_dir_all(&root);
    }
}
