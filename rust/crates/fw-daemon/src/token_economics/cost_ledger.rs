//! Rollups beside the summary projection: histogram rows, Colab CU and cost
//! per merged PR. The last comes from an append-only, BLAKE3 hash-chained record
//! of daily spend and merged pull requests that outlives the summary window.
#![forbid(unsafe_code)]

use super::{Bucket, FileGeneration, probe_generation, valid_day, valid_timestamp};
use crate::{
    live_routes::{LocalPrSnapshotBackend, MergedPrItem, PrSnapshotBackend},
    storage,
};
use chrono::{DateTime, Days, Utc};
use fw_core::usage_pricing::NanoUsd;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

const LEDGER_FILE: &str = "token-cost-ledger.jsonl";
const LOCK_FILE: &str = "token-cost-ledger.lock";
/// Bounds the file and, with the parsed maps, keeps a rollup well under 8 MiB.
const MAX_LEDGER_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    /// First day on which the merged PR list is known to be complete.
    Coverage,
    /// Priced spend for a closed day. The latest wins; an empty value retracts.
    Cost,
    /// One merged pull request.
    Merged,
}

#[derive(Deserialize, Serialize)]
struct Entry {
    kind: Kind,
    day: String,
    value: String,
    prev: String,
    hash: String,
}

fn chain_hash(prev: &str, kind: Kind, day: &str, value: &str) -> String {
    let kind = kind as u8;
    blake3::hash(format!("{prev}\n{kind}\n{day}\n{value}").as_bytes())
        .to_hex()
        .to_string()
}

#[derive(Default)]
struct Book {
    head: String,
    coverage: Option<String>,
    costs: BTreeMap<String, NanoUsd>,
    merged: BTreeMap<String, String>,
    bytes: Vec<u8>,
}

impl Book {
    fn apply(&mut self, kind: Kind, day: &str, value: &str) -> Option<()> {
        match kind {
            Kind::Coverage => self.coverage = Some(day.to_owned()),
            Kind::Cost if value.is_empty() => {
                self.costs.remove(day);
            }
            Kind::Cost => {
                self.costs
                    .insert(day.to_owned(), NanoUsd(value.parse().ok()?));
            }
            Kind::Merged => {
                self.merged.insert(value.to_owned(), day.to_owned());
            }
        }
        Some(())
    }

    /// Fails closed on any line that does not extend the chain.
    fn parse(bytes: Vec<u8>) -> Option<Self> {
        let mut book = Self::default();
        let text = std::str::from_utf8(&bytes).ok()?;
        if !text.is_empty() && !text.ends_with('\n') {
            return None;
        }
        for line in text.lines() {
            let entry: Entry = serde_json::from_str(line).ok()?;
            if entry.prev != book.head
                || entry.hash != chain_hash(&entry.prev, entry.kind, &entry.day, &entry.value)
            {
                return None;
            }
            book.apply(entry.kind, &entry.day, &entry.value)?;
            book.head = entry.hash;
        }
        book.bytes = bytes;
        Some(book)
    }

    fn append(&mut self, kind: Kind, day: &str, value: &str) -> Option<()> {
        let entry = Entry {
            kind,
            day: day.to_owned(),
            value: value.to_owned(),
            prev: self.head.clone(),
            hash: chain_hash(&self.head, kind, day, value),
        };
        serde_json::to_writer(&mut self.bytes, &entry).ok()?;
        self.bytes.push(b'\n');
        self.head = entry.hash;
        self.apply(kind, day, value)
    }

    /// The first and last days of a summary window may be partial, so only the
    /// days strictly between them are recorded.
    fn record_costs(&mut self, daily: &[Value]) -> Option<()> {
        let closed = daily.len().saturating_sub(2);
        for row in daily.iter().skip(1).take(closed) {
            let day = row["day"].as_str()?;
            let cost = row["total_cost_usd"].as_f64().and_then(NanoUsd::from_usd);
            if self.costs.get(day).copied() != cost {
                let value = cost.map_or_else(String::new, |cost| cost.0.to_string());
                self.append(Kind::Cost, day, &value)?;
            }
        }
        Some(())
    }

    fn record_merged(&mut self, items: &[MergedPrItem]) -> Option<()> {
        let merged: Vec<(chrono::NaiveDate, String)> = items
            .iter()
            .filter_map(|item| {
                let at = DateTime::parse_from_rfc3339(item.merged_at.as_deref()?).ok()?;
                let key = if item.url.is_empty() {
                    item.number.to_string()
                } else {
                    item.url.clone()
                };
                Some((at.with_timezone(&Utc).date_naive(), key))
            })
            .collect();
        if self.coverage.is_none()
            && let Some(oldest) = merged.iter().map(|(day, _)| *day).min()
        {
            // The list is length-limited, so its oldest day may be partial.
            let first_whole = oldest.checked_add_days(Days::new(1))?;
            self.append(Kind::Coverage, &first_whole.to_string(), "")?;
        }
        for (day, key) in merged {
            if !self.merged.contains_key(&key) {
                self.append(Kind::Merged, &day.to_string(), &key)?;
            }
        }
        Some(())
    }

    fn rollup(&self) -> Value {
        let Some(coverage) = &self.coverage else {
            return report("no_data", None);
        };
        let days: BTreeSet<&String> = self.costs.keys().filter(|day| *day >= coverage).collect();
        let prs = self
            .merged
            .values()
            .filter(|day| days.contains(day))
            .count();
        let cost = days.iter().try_fold(NanoUsd::default(), |sum, day| {
            sum.checked_add(self.costs[*day])
        });
        match (cost, days.first(), days.last()) {
            (Some(cost), Some(since), Some(until)) if prs > 0 => report(
                "ok",
                Some((cost.to_usd(), prs, since.as_str(), until.as_str())),
            ),
            _ => report("no_data", None),
        }
    }
}

fn report(status: &str, rollup: Option<(f64, usize, &str, &str)>) -> Value {
    json!({
        "status": status,
        "cost_per_merged_pr_usd": rollup.map(|(cost, prs, ..)| cost / prs as f64),
        "cost_usd": rollup.map(|(cost, ..)| cost),
        "merged_prs": rollup.map(|(_, prs, ..)| prs),
        "since_day": rollup.map(|(.., since, _)| since),
        "until_day": rollup.map(|(.., until)| until),
    })
}

fn update(dir: &Path, daily: &[Value], merged: &[MergedPrItem]) -> io::Result<Value> {
    let Some(_lock) = storage::lock(&dir.join(LOCK_FILE))? else {
        return Ok(report("busy", None));
    };
    let path = dir.join(LEDGER_FILE);
    let bytes = match storage::read(&path, MAX_LEDGER_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let stored = bytes.len();
    let Some(mut book) = Book::parse(bytes) else {
        return Ok(report("corrupt", None));
    };
    if book.record_costs(daily).is_none() || book.record_merged(merged).is_none() {
        return Ok(report("unavailable", None));
    }
    if book.bytes.len() > MAX_LEDGER_BYTES {
        return Ok(report("full", None));
    }
    if book.bytes.len() != stored {
        storage::atomic(&path, &book.bytes, None)?;
    }
    Ok(book.rollup())
}

/// Record the projected daily spend and the cached merged PR list, then report
/// cost per merged PR. Unknown inputs stay unknown.
fn rollup(dir: &Path, daily: &[Value]) -> Value {
    let snapshot = LocalPrSnapshotBackend::cache_only().pr_snapshot(Some(dir), Utc::now(), false);
    update(dir, daily, &snapshot.merged_prs.items).unwrap_or_else(|_| report("unavailable", None))
}

/// Token histogram rows for one range, one per start time and provider.
/// `uncached_input_tokens` includes cache writes so rows add up to processed.
pub(super) fn histogram(buckets: &[&Bucket], hourly: bool) -> Option<Vec<Value>> {
    let mut rows = BTreeMap::<(&str, &str), [u64; 3]>::new();
    for bucket in buckets {
        let day = bucket.day.as_deref().filter(|d| valid_day(d).is_some());
        let hour = bucket
            .hour_start
            .as_deref()
            .filter(|_| hourly)
            .and_then(valid_timestamp);
        let Some(start_at) = hour.or(day) else {
            continue;
        };
        let row = rows.entry((start_at, bucket.provider.label())).or_default();
        let totals = &bucket.totals;
        let uncached = totals
            .uncached_input_tokens
            .checked_add(totals.cache_write_tokens)?;
        let amounts = [totals.cached_input_tokens, uncached, totals.output_tokens];
        for (total, amount) in row.iter_mut().zip(amounts) {
            *total = total.checked_add(amount)?;
        }
    }
    Some(
        rows.into_iter()
            .map(|((start_at, provider), [cached, uncached, output])| {
                json!({
                    "start_at": start_at,
                    "provider": provider,
                    "cached_input_tokens": cached,
                    "uncached_input_tokens": uncached,
                    "output_tokens": output,
                })
            })
            .collect(),
    )
}

/// Side inputs outside the T3 summary, and their generations.
#[derive(PartialEq)]
pub(super) struct Attribution {
    dir: PathBuf,
    budgets: Vec<PathBuf>,
    generations: Vec<FileGeneration>,
}

impl Attribution {
    pub(super) fn probe(dir: &Path) -> Self {
        let budgets = crate::colab_pacing::default_budget_paths();
        let generations = ["open_prs_cache.json", "merged_prs_cache.json"]
            .iter()
            .map(|name| probe_generation(&dir.join(name)))
            .chain(budgets.iter().map(|path| probe_generation(path)))
            .collect();
        Self {
            dir: dir.to_path_buf(),
            budgets,
            generations,
        }
    }

    pub(super) fn attach(&self, value: &mut Value) {
        if value["available"] != true {
            return;
        }
        let daily = value["daily"].as_array().map_or(&[][..], Vec::as_slice);
        value["cost_per_merged_pr"] = rollup(&self.dir, daily);
        value["colab"] = crate::colab_pacing::cu_attribution(&self.budgets, Utc::now());
    }
}

#[cfg(test)]
mod tests {
    use super::super::{TokenEconomicsCache, tests::summary_fixture};
    use super::*;
    use std::fs;

    fn day(day: u32, cost: Option<f64>) -> Value {
        json!({ "day": format!("2026-12-{day:02}"), "total_cost_usd": cost })
    }

    fn pr(number: u64, day: u32) -> MergedPrItem {
        MergedPrItem {
            number,
            title: String::new(),
            merged_at: Some(format!("2026-12-{day:02}T12:00:00Z")),
            head_ref_name: None,
            head_ref_oid: None,
            head_short: None,
            url: String::new(),
        }
    }

    #[test]
    fn rolls_up_closed_days_after_the_first_whole_pr_day() {
        let dir = storage::tests::temp_root("fw-cost-ledger");
        let daily = [
            day(1, Some(100.0)),
            day(2, Some(3.0)),
            day(3, Some(5.0)),
            day(4, Some(100.0)),
        ];
        let merged = [pr(1, 1), pr(2, 2), pr(3, 3), pr(4, 3)];
        let first = update(&dir, &daily, &merged).unwrap();
        assert_eq!(first["status"], "ok");
        assert_eq!(first["cost_usd"], 8.0);
        assert_eq!(first["merged_prs"], 3);
        assert_eq!(first["since_day"], "2026-12-02");

        let stored = std::fs::read(dir.join(LEDGER_FILE)).unwrap();
        assert_eq!(update(&dir, &daily, &merged).unwrap(), first);
        assert_eq!(std::fs::read(dir.join(LEDGER_FILE)).unwrap(), stored);

        // The window moved on: history survives and a changed day is appended.
        let later = [day(3, Some(1.0)), day(4, Some(7.0)), day(5, None)];
        let next = update(&dir, &later, &[]).unwrap();
        assert_eq!(next["cost_usd"], 15.0);
        assert_eq!(next["cost_per_merged_pr_usd"], 5.0);
        let grown = std::fs::read(dir.join(LEDGER_FILE)).unwrap();
        assert!(grown.starts_with(&stored) && grown.len() > stored.len());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_stays_unknown_and_tampering_stops_writes() {
        let dir = storage::tests::temp_root("fw-cost-ledger-bad");
        let daily = [day(1, Some(1.0)), day(2, Some(2.0)), day(3, Some(1.0))];
        let empty = update(&dir, &daily, &[]).unwrap();
        assert_eq!(empty["status"], "no_data");
        assert!(empty["cost_per_merged_pr_usd"].is_null());

        let path = dir.join(LEDGER_FILE);
        let edited = std::fs::read_to_string(&path)
            .unwrap()
            .replace("2000000000", "1");
        std::fs::write(&path, &edited).unwrap();
        assert_eq!(update(&dir, &daily, &[]).unwrap()["status"], "corrupt");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn state_directory_attaches_merged_pr_cost() {
        let dir = storage::tests::temp_root("fw-token-econ-state");
        let path = dir.join("summary.json");
        fs::write(&path, serde_json::to_vec(&summary_fixture()).unwrap()).unwrap();
        let cache = TokenEconomicsCache::spawn(Some(path), None);
        cache.wait_for_idle();
        assert!(cache.snapshot().get("cost_per_merged_pr").is_none());
        cache.set_pr_dir(&dir);
        cache.wait_for_idle();
        assert_eq!(cache.snapshot()["cost_per_merged_pr"]["status"], "no_data");
        drop(cache);
        fs::remove_dir_all(dir).unwrap();
    }
}
