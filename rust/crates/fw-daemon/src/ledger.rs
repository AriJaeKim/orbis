//! Read-only projection of the existing Python ledger's readings and window ends.
use crate::{
    clock::Zone,
    pace::WINDOW_S,
    storage::{regular, verify_dir_no_reparse},
    tokens::{FileIdentity, file_identity},
};
use std::{
    fs::OpenOptions,
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

const MAX_LEDGER_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reading {
    pub at: f64,
    pub weekly: Option<f64>,
    pub session: Option<f64>,
    pub text: String,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct History {
    pub readings: Vec<Reading>,
    pub resets: Vec<f64>,
    ends: Vec<(f64, Option<f64>)>,
}

fn rows(text: &str) -> impl Iterator<Item = &str> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

fn pct(field: Option<&str>) -> Option<f64> {
    field?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|p| (0.0..=100.0).contains(p))
}

#[derive(Clone, Copy, PartialEq)]
struct Fingerprint {
    identity: Option<FileIdentity>,
    modified: Option<SystemTime>,
    changed: Option<i128>,
    offset: u64,
    digest: blake3::Hash,
    complete: bool,
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "reads the change time through Win32")]
fn change_time(file: &std::fs::File, _: &std::fs::Metadata) -> Option<i128> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: file owns the handle and info is a writable FILE_BASIC_INFO of the specified size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            std::ptr::from_mut(&mut info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    (ok != 0 && info.ChangeTime > 0).then_some(i128::from(info.ChangeTime))
}

#[cfg(unix)]
fn change_time(_: &std::fs::File, meta: &std::fs::Metadata) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    Some(i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()))
}

#[cfg(not(any(windows, unix)))]
fn change_time(_: &std::fs::File, _: &std::fs::Metadata) -> Option<i128> {
    None
}

/// Read just the suffix into the parser buffer. Validate the consumed prefix
/// on growth so truncate-and-regrow cannot splice unrelated projections.
fn optional_file(
    path: &Path,
    prior: Option<Fingerprint>,
    bytes: &mut Vec<u8>,
) -> io::Result<(Option<Fingerprint>, u64)> {
    read_stable(prior, bytes, || {
        regular(path, OpenOptions::new().read(true))
    })
}

fn read_stable(
    prior: Option<Fingerprint>,
    bytes: &mut Vec<u8>,
    mut open: impl FnMut() -> io::Result<(std::fs::File, std::fs::Metadata)>,
) -> io::Result<(Option<Fingerprint>, u64)> {
    let mut retry = true;
    loop {
        bytes.clear();
        let (mut file, meta) = match open() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((None, 0)),
            other => other?,
        };
        let size = meta.len();
        if size > MAX_LEDGER_BYTES as u64 {
            return Err(crate::storage::invalid("ledger exceeds size limit"));
        }
        let identity = file_identity(&file, &meta);
        let modified = meta.modified().ok();
        let changed = change_time(&file, &meta);
        let mut start = 0;
        let mut hasher = blake3::Hasher::new();
        if let Some(old) = prior.filter(|old| identity.is_some() && identity == old.identity) {
            if size == old.offset
                && modified == old.modified
                && changed.is_some()
                && changed == old.changed
            {
                return Ok((prior, size));
            }
            if size > old.offset && old.complete {
                if io::copy(&mut (&mut file).take(old.offset), &mut hasher)? == old.offset
                    && hasher.finalize() == old.digest
                {
                    start = old.offset;
                } else {
                    file.rewind()?;
                    hasher.reset();
                }
            }
        }
        (&mut file).take(size - start + 1).read_to_end(bytes)?;
        if bytes.len() as u64 != size - start || change_time(&file, &file.metadata()?) != changed {
            if retry {
                // Never promote the raced bytes to a prefix. Reopen and verify
                // the last committed offset again, including rewrite detection.
                retry = false;
                continue;
            }
            return Err(io::Error::other("ledger changed during read"));
        }
        let fingerprint = Fingerprint {
            identity,
            modified,
            changed,
            offset: size,
            digest: hasher.update(bytes).finalize(),
            complete: size == 0 || bytes.ends_with(b"\n"),
        };
        return Ok((Some(fingerprint), start));
    }
}

/// One worker owns a fixed pair of ledger paths and a fixed parsing zone.
pub(crate) struct HistoryCache {
    dir: PathBuf,
    zone: Zone,
    buffers: [Vec<u8>; 2],
    #[cfg(test)]
    resumed: [u64; 2],
    fingerprints: [Option<Fingerprint>; 2],
    parsed: Arc<History>,
    snapshot: Option<Arc<History>>,
    recent: Vec<Reading>,
}

impl HistoryCache {
    pub(crate) fn new(dir: PathBuf, zone: Zone) -> Self {
        Self {
            dir,
            zone,
            buffers: Default::default(),
            #[cfg(test)]
            resumed: [0; 2],
            fingerprints: [None, None],
            parsed: Arc::default(),
            snapshot: None,
            recent: Vec::new(),
        }
    }

    pub(crate) fn refresh(&mut self) -> io::Result<&History> {
        verify_dir_no_reparse(&self.dir)?;
        let [readings, ends] = &mut self.buffers;
        let [old_rows, old_ends] = self.fingerprints;
        let (rows_key, start) = optional_file(&self.dir.join("readings.csv"), old_rows, readings)?;
        let (ends_key, end_start) =
            optional_file(&self.dir.join("window_ends.csv"), old_ends, ends).unwrap_or_else(|_| {
                ends.clear();
                (None, 0)
            });
        #[cfg(test)]
        {
            self.resumed = [start, end_start];
        }
        let fingerprints = [rows_key, ends_key];
        if self.fingerprints != fingerprints {
            let mut delta = History::parse(
                std::str::from_utf8(readings).map_err(io::Error::other)?,
                &String::from_utf8_lossy(ends),
                &self.zone,
                f64::INFINITY,
            );
            self.snapshot = None;
            let history = Arc::make_mut(&mut self.parsed);
            if rows_key != old_rows {
                if start == 0 {
                    history.readings = delta.readings;
                    history.resets = delta.resets;
                } else {
                    history.readings.append(&mut delta.readings);
                    history.resets.append(&mut delta.resets);
                    history.readings.sort_by(|a, b| a.at.total_cmp(&b.at));
                    history.resets.sort_by(f64::total_cmp);
                }
            }
            if ends_key != old_ends {
                if end_start == 0 {
                    history.ends = delta.ends;
                } else {
                    history.ends.append(&mut delta.ends);
                }
            }
            self.fingerprints = fingerprints;
        }
        for buf in &mut self.buffers {
            buf.clear();
            if buf.capacity() > 64 * 1024 {
                buf.shrink_to(8192);
            }
        }
        Ok(&self.parsed)
    }

    /// Time can move in either direction without changing the files. Window
    /// ends, unlike readings and RESET rows, are allowed to be in the future.
    pub(crate) fn snapshot(&mut self, now: f64, recent: &[Reading]) -> Arc<History> {
        let n = self.parsed.readings.partition_point(|r| r.at <= now);
        let resets = self.parsed.resets.partition_point(|&at| at <= now);
        if recent.is_empty()
            && n == self.parsed.readings.len()
            && resets == self.parsed.resets.len()
        {
            return Arc::clone(&self.parsed);
        }
        if let Some(history) = &self.snapshot
            && history.readings.len() == n + recent.len()
            && history.resets.len() == resets
            && self.recent == recent
        {
            return Arc::clone(history);
        }
        let mut readings = self.parsed.readings[..n].to_vec();
        if !recent.is_empty() {
            readings.extend_from_slice(recent);
            readings.sort_by(|a, b| a.at.total_cmp(&b.at));
        }
        let history = Arc::new(History {
            readings,
            resets: self.parsed.resets[..resets].to_vec(),
            ends: self.parsed.ends.clone(),
        });
        recent.clone_into(&mut self.recent);
        self.snapshot = Some(Arc::clone(&history));
        history
    }
}

impl History {
    pub(crate) fn parse(readings: &str, ends: &str, zone: &Zone, now: f64) -> Self {
        let mut out = Self::default();
        for line in rows(readings) {
            let mut parts = line.split(',');
            let Some(at) = parts.next().and_then(|text| zone.parse(text.trim())) else {
                continue;
            };
            if at > now {
                continue;
            }
            let weekly = parts.next();
            if weekly.is_some_and(|value| value.trim().eq_ignore_ascii_case("RESET")) {
                out.resets.push(at);
            } else if let Some(weekly) = pct(weekly).filter(|p| *p > 0.0) {
                out.readings.push(Reading {
                    at,
                    weekly: Some(weekly),
                    session: pct(parts.next()),
                    text: line.to_owned(),
                });
            }
        }
        out.readings.sort_by(|a, b| a.at.total_cmp(&b.at));
        out.resets.sort_by(f64::total_cmp);
        for row in rows(ends) {
            let mut parts = row.split(',');
            if let Some(end) = parts.next().and_then(|text| zone.parse(text.trim())) {
                out.ends
                    .push((end, parts.next().and_then(|text| zone.parse(text.trim()))));
            }
        }
        out
    }

    pub(crate) fn ends(&self, since: f64, meter: Option<(f64, f64)>) -> Vec<End> {
        let mut ends = Vec::new();
        let mut add = |end: f64, at: Option<f64>, source| {
            let known = at.unwrap_or(end - WINDOW_S).max(end - WINDOW_S);
            if end >= since && !self.resets.iter().any(|r| known < *r && *r < end) {
                ends.push(End { at: end, source });
            }
        };
        for &(end, at) in &self.ends {
            add(end, at, "recorded");
        }
        if let Some((end, at)) = meter {
            add(end, Some(at), "meter");
        }
        // A meter end overrides the recorded end at the same time.
        ends.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.source.cmp(b.source)));
        ends.dedup_by(|a, b| a.at == b.at);
        ends
    }

    pub(crate) fn count_start(&self, start: f64, at: f64) -> f64 {
        self.resets
            .iter()
            .rev()
            .copied()
            .find(|r| start < *r && *r <= at)
            .unwrap_or(start)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct End {
    pub at: f64,
    pub source: &'static str,
}

/// Apply explicit ends, intervening limit resets, and otherwise start a window
/// at the first message after the previous window closed.
pub(crate) fn window_start(
    times: impl Iterator<Item = f64>,
    resets: &[f64],
    ends: &[End],
    now: f64,
) -> Option<f64> {
    let mut start = None;
    for time in times {
        let i = ends.partition_point(|end| end.at <= time);
        if let Some(end) = ends.get(i).filter(|end| end.at - WINDOW_S <= time) {
            start = Some(end.at - WINDOW_S);
            continue;
        }
        let j = resets.partition_point(|r| *r <= time);
        if j > 0 && start.is_some_and(|win| win < resets[j - 1]) {
            start = Some(resets[j - 1]);
        }
        if start.is_none_or(|win| time >= win + WINDOW_S || (i > 0 && win < ends[i - 1].at)) {
            start = Some(time);
        }
    }
    let i = ends.partition_point(|end| end.at <= now);
    if let Some(end) = ends.get(i).filter(|end| end.at - WINDOW_S <= now) {
        let known = end.at - WINDOW_S;
        if start.is_none_or(|win| win < known) {
            start = Some(known);
        }
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pace::{Config, ResetTimes, project_status},
        storage::tests::TempDir,
    };
    use std::{fs, io::Write};

    const FIRST: &str = "2026-12-09T09:00,40,20\n";
    const SECOND: &str = "2026-12-09T10:00,50,30\n";

    fn poll(cache: &mut HistoryCache, now: f64) -> Arc<History> {
        cache.refresh().unwrap();
        cache.snapshot(now, &[])
    }

    #[test]
    fn unchanged_csv_reuses_projection_and_follows_clock_and_meter() {
        let dir = TempDir::new("fw-ledger-clock");
        let cfg = Config::default();
        let now = cfg.zone.parse("2026-12-09T09:30").unwrap();
        let rows = format!("{FIRST}2026-12-09T09:45,RESET,\n{SECOND}");
        let ends = "2026-12-09T12:00,2026-12-09T08:00\n";
        fs::write(dir.path().join("readings.csv"), &rows).unwrap();
        fs::write(dir.path().join("window_ends.csv"), ends).unwrap();
        let mut cache = HistoryCache::new(dir.path().to_owned(), cfg.zone.clone());
        let initial = poll(&mut cache, now);
        let allocations = cache.buffers.each_ref().map(|buf| buf.as_ptr());
        let hit = poll(&mut cache, now + 1.0);
        assert_eq!(
            cache.buffers.each_ref().map(|buf| buf.as_ptr()),
            allocations
        );
        assert!(Arc::ptr_eq(&initial, &hit));
        assert_eq!(hit.readings.len(), 1);
        assert!(hit.resets.is_empty());
        assert_eq!(hit.ends.len(), 1);
        let spend = [(now - 2000.0, 100e6), (now - 10.0, 5e6)];
        let project = |history: &History| {
            let fields = project_status(
                &cfg,
                None,
                ResetTimes::default(),
                now,
                Some((0.0, &spend)),
                history,
            );
            assert!(!fields["weekly_pct"].is_null());
            serde_json::to_vec(&fields).unwrap()
        };
        assert_eq!(
            project(&hit),
            project(&History::parse(&rows, ends, &cfg.zone, now))
        );
        let later = poll(&mut cache, now + 1800.0);
        assert_eq!(later.readings.len(), 2);
        assert_eq!(later.resets, [now + 900.0]);
        let back = poll(&mut cache, now);
        assert_eq!(project(&back), project(&initial));
        let with_live = cache.snapshot(now, &later.readings[..1]);
        assert_eq!(with_live.readings.len(), 2);
        assert_eq!(poll(&mut cache, now).readings.len(), 1);
    }

    #[test]
    fn csv_changes_are_visible_on_the_very_next_poll() {
        let dir = TempDir::new("fw-ledger-refresh");
        let path = dir.path().join("readings.csv");
        let ends = dir.path().join("window_ends.csv");
        let mut cache = HistoryCache::new(dir.path().to_owned(), Zone::utc());
        let now = Zone::utc().parse("2026-12-09T11:00").unwrap();
        assert!(poll(&mut cache, now).readings.is_empty());
        fs::write(&path, FIRST).unwrap();
        assert_eq!(poll(&mut cache, now).readings[0].weekly, Some(40.0));
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(SECOND.as_bytes())
            .unwrap();
        assert_eq!(poll(&mut cache, now).readings.len(), 2);

        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, format!("{}{SECOND}", FIRST.replace("40", "42"))).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(poll(&mut cache, now).readings[0].weekly, Some(42.0));
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(FIRST.len() as u64)
            .unwrap();
        assert_eq!(poll(&mut cache, now).readings.len(), 1);
        let rotated = dir.path().join("replacement");
        fs::write(&rotated, SECOND).unwrap();
        fs::rename(rotated, &path).unwrap();
        assert_eq!(poll(&mut cache, now).readings[0].weekly, Some(50.0));
        fs::write(&ends, "2026-12-09T12:00\n").unwrap();
        assert_eq!(poll(&mut cache, now).ends.len(), 1);
        fs::write(&ends, "2026-12-09T13:00\n").unwrap();
        assert_eq!(poll(&mut cache, now).ends[0].0, now + 7200.0);
        fs::remove_file(ends).unwrap();
        assert!(poll(&mut cache, now).ends.is_empty());
        fs::write(&path, [0xff]).unwrap();
        assert!(cache.refresh().is_err());
        fs::remove_file(path).unwrap();
        assert!(poll(&mut cache, now).readings.is_empty());
    }

    #[test]
    fn raced_append_retries_once_from_the_last_verified_prefix() {
        let dir = TempDir::new("ledger-append");
        let path = dir.path().join("readings.csv");
        fs::write(&path, FIRST).unwrap();
        let mut bytes = Vec::new();
        let (prior, _) = optional_file(&path, None, &mut bytes).unwrap();
        let append = || {
            OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(SECOND.as_bytes())
                .unwrap()
        };
        append();
        for always_race in [false, true] {
            let mut attempts = 0;
            let result = read_stable(prior, &mut bytes, || {
                let snapshot = regular(&path, OpenOptions::new().read(true))?;
                attempts += 1;
                if always_race || attempts == 1 {
                    append();
                }
                Ok(snapshot)
            });
            assert_eq!(attempts, 2);
            if always_race {
                assert!(result.is_err());
            } else {
                let (key, start) = result.unwrap();
                assert_eq!(start, FIRST.len() as u64);
                assert_eq!(bytes, SECOND.repeat(2).as_bytes());
                assert_eq!(key.unwrap().offset, start + bytes.len() as u64);
            }
        }
    }

    #[test]
    fn resumes_both_csv_offsets_and_rebuilds_on_regrowth_and_partial_lines() {
        let dir = TempDir::new("ledger-offsets");
        let path = dir.path().join("readings.csv");
        let ends = dir.path().join("window_ends.csv");
        let mut cache = HistoryCache::new(dir.path().to_owned(), Zone::utc());
        let append = |path: &Path, s: &str| {
            fs::OpenOptions::new()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(s.as_bytes())
                .unwrap();
        };
        fs::write(&path, FIRST).unwrap();
        fs::write(&ends, FIRST).unwrap();
        cache.refresh().unwrap();
        append(&path, SECOND);
        append(&ends, SECOND);
        assert_eq!(cache.refresh().unwrap().ends.len(), 2);
        assert_eq!(cache.resumed, [FIRST.len() as u64; 2]);
        fs::write(
            &path,
            format!("{}{SECOND}{FIRST}", FIRST.replace("40", "12")),
        )
        .unwrap();
        assert_eq!(cache.refresh().unwrap().readings[0].weekly, Some(12.));
        assert_eq!(cache.resumed[0], 0);
        fs::write(&path, FIRST.trim_end()).unwrap();
        assert_eq!(cache.refresh().unwrap().readings.len(), 1);
        assert_eq!(cache.resumed[0], 0);
        append(&path, &format!("\n{SECOND}"));
        assert_eq!(cache.refresh().unwrap().readings.len(), 2);
        assert_eq!(cache.resumed[0], 0);
    }
}
