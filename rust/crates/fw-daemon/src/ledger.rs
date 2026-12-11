//! Read-only projection of the existing Python ledger's readings and window ends.
use crate::{
    clock::Zone,
    pace::WINDOW_S,
    storage::{read, verify_dir_no_reparse},
};
use std::{io, path::Path};

const MAX_LEDGER_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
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

fn optional_file(dir: &Path, name: &str) -> io::Result<Vec<u8>> {
    match read(&dir.join(name), MAX_LEDGER_BYTES) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        other => other,
    }
}

impl History {
    pub(crate) fn load(dir: &Path, zone: &Zone, now: f64) -> io::Result<Self> {
        verify_dir_no_reparse(dir)?;
        let readings =
            String::from_utf8(optional_file(dir, "readings.csv")?).map_err(io::Error::other)?;
        let ends = optional_file(dir, "window_ends.csv").unwrap_or_default();
        Ok(Self::parse(
            &readings,
            &String::from_utf8_lossy(&ends),
            zone,
            now,
        ))
    }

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
