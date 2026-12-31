//! Read-only projection of the existing Python ledger's readings and window ends.
use crate::{
    clock::Zone,
    pace::WINDOW_S,
    storage::{read_bounded_into, regular, verify_dir_no_reparse},
    tokens::{FileIdentity, file_identity},
};
use std::{
    fs::OpenOptions,
    io,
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

#[derive(Debug, Default)]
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

#[derive(PartialEq)]
struct Fingerprint {
    identity: Option<FileIdentity>,
    modified: Option<SystemTime>,
    size: u64,
    digest: blake3::Hash,
}

fn optional_file(dir: &Path, name: &str, bytes: &mut Vec<u8>) -> io::Result<Option<Fingerprint>> {
    bytes.clear();
    let (file, meta) = match regular(&dir.join(name), OpenOptions::new().read(true)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
        other => other?,
    };
    let identity = file_identity(&file, &meta);
    read_bounded_into(file, MAX_LEDGER_BYTES, bytes)?;
    // Hash the actual bounded read. Size and mtime alone miss in-place corrections.
    let fingerprint = Fingerprint {
        identity,
        modified: meta.modified().ok(),
        size: meta.len(),
        digest: blake3::hash(bytes),
    };
    Ok(Some(fingerprint))
}

/// One worker owns a fixed pair of ledger paths and a fixed parsing zone.
pub(crate) struct HistoryCache {
    dir: PathBuf,
    zone: Zone,
    buffers: [Vec<u8>; 2],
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
            fingerprints: [None, None],
            parsed: Arc::default(),
            snapshot: None,
            recent: Vec::new(),
        }
    }

    pub(crate) fn refresh(&mut self) -> io::Result<&History> {
        verify_dir_no_reparse(&self.dir)?;
        let [readings, ends] = &mut self.buffers;
        let rows_key = optional_file(&self.dir, "readings.csv", readings)?;
        let ends_key = optional_file(&self.dir, "window_ends.csv", ends).unwrap_or_else(|_| {
            ends.clear();
            None
        });
        let fingerprints = [rows_key, ends_key];
        if self.fingerprints != fingerprints {
            self.parsed = Arc::new(History::parse(
                std::str::from_utf8(readings).map_err(io::Error::other)?,
                &String::from_utf8_lossy(ends),
                &self.zone,
                f64::INFINITY,
            ));
            self.fingerprints = fingerprints;
            self.snapshot = None;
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
}
