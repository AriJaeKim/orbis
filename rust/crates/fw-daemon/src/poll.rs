//! Status collection. Only bounded local meter reads run on the heartbeat thread.
use crate::{
    claude,
    clock::epoch_now,
    gemini,
    ledger::{History, HistoryCache, Reading as LedgerReading},
    meters::{self, MIN_POLL_S, View},
    pace::{self, Config, Reading, ResetTimes, Window},
    tokens::{self, Events, Scanner},
    worker::Worker,
};
use fw_core::pacing::NO_CLAUDE_USAGE;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const RESET_HOLD_S: f64 = 600.0;

impl Reading {
    fn from_meter(value: &Value, now: f64) -> Option<Self> {
        let seen = meters::epoch(&value["as_of"]).filter(|t| *t <= now)?;
        let okay = value["ok"] == true;
        let window = |key: &str| Window {
            pct: value[key]["pct"].as_f64().filter(|_| {
                okay && (value["reset_invalid"] != true || !value[key]["resets_at_epoch"].is_null())
            }),
            reset: meters::epoch(&value[key]["resets_at_epoch"]),
        };
        Some(Self {
            seen,
            five_hour: window("five_hour"),
            seven_day: window("seven_day"),
        })
    }
}

/// Reuse a recently accepted end through one bad statusline read.
#[derive(Default)]
struct HeldResets {
    five_hour: Option<((f64, f64), f64)>,
    seven_day: Option<((f64, f64), f64)>,
}

impl HeldResets {
    fn update(&mut self, resets: ResetTimes, now: f64) -> ResetTimes {
        fn hold(
            slot: &mut Option<((f64, f64), f64)>,
            current: Option<(f64, f64)>,
            now: f64,
        ) -> Option<(f64, f64)> {
            if let Some(end) = current {
                *slot = Some((end, now));
            }
            slot.filter(|(_, at)| (0.0..=RESET_HOLD_S).contains(&(now - at)))
                .map(|(end, _)| end)
        }
        ResetTimes {
            five_hour: hold(&mut self.five_hour, resets.five_hour, now),
            seven_day: hold(&mut self.seven_day, resets.seven_day, now)
                .filter(|(_, seen)| (0.0..=pace::WEEK_S).contains(&(now - seen))),
        }
    }
}

struct LedgerScan {
    cutoff: f64,
    history: Arc<History>,
    events: Option<Events>,
}

impl LedgerScan {
    fn load(
        cache: &mut HistoryCache,
        dir: &Path,
        config: &Config,
        scanner: Option<&mut Scanner>,
        recent: &mut Vec<LedgerReading>,
    ) -> io::Result<Self> {
        let now = epoch_now();
        let meter = meters::claude_meter(dir, &config.zone, config.meter_max_age_min, now);
        let reading = Reading::from_meter(&meter, now);
        let resets = ResetTimes::from_reading(reading.as_ref(), now);
        let (start, _, _) = pace::week(config, now, resets)
            .ok_or_else(|| io::Error::other("invalid ledger clock"))?;
        let cutoff = pace::previous_week(config, start, resets).unwrap_or(start);
        let history = cache.refresh()?;
        if config.meter_record && config.meters.iter().any(|name| name == "claude") {
            retain_observation(
                recent,
                reading.as_ref(),
                config,
                cutoff,
                now,
                history.count_start(start, now),
            );
        }
        let history = cache.snapshot(now, recent);
        let events = scanner.filter(|_| !config.limits_only).and_then(|scanner| {
            scanner
                .load(cutoff)
                .map(|events| (cutoff, events))
                .or_else(|_| scanner.load(start).map(|events| (start, events)))
                .ok()
        });
        let (cutoff, events) =
            events.map_or((cutoff, None), |(since, events)| (since, Some(events)));
        Ok(Self {
            cutoff,
            history,
            events,
        })
    }
}

/// Keep calibration evidence through a stale or temporarily missing live meter.
/// Existing readings.csv rows supply the persisted history.
fn retain_observation(
    recent: &mut Vec<LedgerReading>,
    reading: Option<&Reading>,
    config: &Config,
    cutoff: f64,
    now: f64,
    count_start: f64,
) {
    recent.retain(|r| (cutoff..=now).contains(&r.at));
    let Some(reading) = reading else {
        return;
    };
    let row = reading.as_ledger(&config.zone, now, count_start);
    if row.weekly.is_some_and(|p| p > 0.0)
        && row.session.is_some()
        && recent.last().is_none_or(|last| {
            row.at > last.at
                && (last.weekly != row.weekly
                    || last.session != row.session
                    || row.at - last.at >= 1800.0)
        })
    {
        recent.push(row);
    }
}

pub(crate) struct Poll {
    dir: PathBuf,
    config: Config,
    interval: f64,
    _claude: Option<Worker<io::Result<()>>>,
    codex: Option<Worker<Result<Value, fw_meters::MeterError>>>,
    gemini: Option<Worker<Value>>,
    scan: Option<Worker<io::Result<LedgerScan>>>,
    meter_view: View,
    held_resets: HeldResets,
    codex_at: Option<f64>,
    gemini_at: Option<f64>,
    /// The last good Gemini result, shown through one transient failure.
    gemini_ok: Option<Arc<Value>>,
}

impl Poll {
    pub(crate) fn new(dir: &Path, interval: Duration) -> Self {
        let skill = dir.parent().filter(|p| !p.as_os_str().is_empty());
        let config = Config::load(skill);
        let has = |source: &str| config.meters.iter().any(|name| name == source);
        let claude = config.meter_poll_every.map(|every| {
            let mut poller =
                claude::Poller::new(dir.to_path_buf(), every, config.claude_bin.clone());
            Worker::spawn(
                "meter-claude",
                interval.min(Duration::from_secs(10)),
                move || {
                    poller.tick(|command, quota| crate::t3_provider::configure(command, "claude", quota))
                },
            )
        });
        let codex_every = interval.max(Duration::from_secs_f64(MIN_POLL_S));
        let quota = skill
            .map(crate::t3_quota::T3QuotaConfig::load)
            .transpose()
            .ok()
            .flatten();
        let codex = has("codex").then(|| {
            let quota = quota.clone();
            Worker::spawn("meter-codex", codex_every, move || {
                meters::read_codex(|| crate::t3_provider::codex_home(quota.as_ref()))
            })
        });
        let gemini = (!config.meters.is_empty()).then(|| {
            let mut probe = gemini::Prober::system(quota);
            let expected_account = config.gemini_expected_account.clone();
            Worker::spawn(
                "meter-gemini",
                Duration::from_secs_f64(gemini::cadence(false, interval.as_secs_f64())),
                move || {
                    probe.collect(
                        gemini::cli_path().as_deref(),
                        epoch_now(),
                        expected_account.as_deref(),
                    )
                },
            )
        });
        let scan = skill.filter(|_| !config.limits_only).map(|skill| {
            let mut cache = HistoryCache::new(skill.to_path_buf(), config.zone.clone());
            let dir = dir.to_path_buf();
            let config = config.clone();
            let mut scanner = tokens::transcripts_root().map(Scanner::new);
            let mut recent = Vec::new();
            Worker::spawn("pace-ledger", interval, move || {
                LedgerScan::load(&mut cache, &dir, &config, scanner.as_mut(), &mut recent)
            })
        });
        if let Some(worker) = &scan {
            // Give a small ledger one chance to populate the first heartbeat.
            worker.wait_first(Duration::from_millis(100));
        }
        Self {
            dir: dir.to_path_buf(),
            config,
            interval: interval.as_secs_f64(),
            _claude: claude,
            codex,
            gemini,
            scan,
            meter_view: View::default(),
            held_resets: HeldResets::default(),
            codex_at: None,
            gemini_at: None,
            gemini_ok: None,
        }
    }

    pub(crate) fn snapshot(&mut self) -> Value {
        let now = epoch_now();
        let zone = &self.config.zone;
        let claude = meters::claude_meter(&self.dir, zone, self.config.meter_max_age_min, now);
        let reading = Reading::from_meter(&claude, now);
        let claude_at = reading
            .as_ref()
            .filter(|_| claude["ok"] == true)
            .map(|r| r.seen);
        let resets = self
            .held_resets
            .update(ResetTimes::from_reading(reading.as_ref(), now), now);
        let (mut fields, scan_at) = self.pace_fields(reading.as_ref(), resets, now);
        if self.config.meters.iter().any(|name| name == "claude")
            && fields["weekly_pct"].is_null()
            && fields["session_pct"].is_null()
        {
            fields.insert("error".into(), json!(NO_CLAUDE_USAGE));
        }
        self.meter_view.record("claude", now, claude);
        if let Some((at, reply)) = self.codex.as_ref().and_then(Worker::latest)
            && self.codex_at != Some(at)
        {
            self.meter_view
                .record("codex", at, meters::codex_meter(&reply, zone, at));
            self.codex_at = Some(at);
        }
        if let Some(worker) = &self.gemini {
            let latest = worker.latest();
            if let Some((at, result)) = &latest
                && self.gemini_at != Some(*at)
            {
                let entry = gemini::meter_entry(result, zone);
                if entry["ok"] == true {
                    self.gemini_ok = Some(result.clone());
                }
                self.meter_view.record("gemini", *at, entry);
                self.gemini_at = Some(*at);
            }
            let last_error = self
                .meter_view
                .graced_error("gemini", zone, now, self.interval);
            let shown = match &self.gemini_ok {
                Some(good) if last_error.is_some() => Some(good.as_ref()),
                _ => latest.as_ref().map(|(_, result)| result.as_ref()),
            };
            let mut legacy = gemini::status_value(shown, now, self.interval);
            if let Some(error) = last_error {
                legacy["last_error"] = error;
            }
            fields.insert("gemini_meter".into(), legacy);
        }

        let mut agents: Vec<_> = self.config.meters.iter().map(String::as_str).collect();
        if self.gemini.is_some() && !agents.contains(&"gemini") {
            agents.push("gemini");
        }
        let meters = if agents.is_empty() {
            Value::Null
        } else {
            Value::Object(self.meter_view.render(&agents, zone, now, self.interval))
        };
        // A failed probe also advances the worker clock. Only count observations.
        let observed = |name: &str| {
            let meter = &meters[name];
            (meter["ok"] == true && meter["stale"] == false)
                .then(|| meters::epoch(&meter["as_of"]))
                .flatten()
        };
        let gemini_at = observed("gemini");
        let codex_at = observed("codex");
        if let Some(at) = [scan_at, claude_at, gemini_at, codex_at]
            .into_iter()
            .flatten()
            .filter(|at| (0.0..=now).contains(at))
            .reduce(f64::max)
        {
            fields.insert("snapshot_at".into(), json!(zone.iso(at)));
        }
        fields.insert("meters".into(), meters);
        Value::Object(fields)
    }

    fn pace_fields(
        &self,
        reading: Option<&Reading>,
        resets: ResetTimes,
        now: f64,
    ) -> (serde_json::Map<String, Value>, Option<f64>) {
        let scan = self.scan.as_ref().and_then(Worker::latest);
        let usable = scan.as_ref().and_then(|(at, result)| {
            // An in-flight, slow or failed ledger scan cannot refresh old counts.
            ((0.0..=self.interval.max(60.0) * 3.0).contains(&(now - at)))
                .then_some((*at, result.as_ref().as_ref().ok()?))
        });
        let empty = History::default();
        let history = usable.map_or(&empty, |(_, s)| s.history.as_ref());
        let events = usable.and_then(|(_, s)| {
            let (start, _, _) = pace::week(&self.config, now, resets)?;
            (s.cutoff <= start)
                .then_some(s.events.as_deref()?)
                .map(|events| (s.cutoff, events))
        });
        let fields = pace::project_status(&self.config, reading, resets, now, events, history);
        let stamp = usable
            .filter(|_| events.is_some() && !fields["weekly_left_m"].is_null())
            .map(|(at, _)| at);
        (fields, stamp)
    }
}

pub(crate) fn saved_claude(dir: &Path) -> io::Result<Value> {
    let now = epoch_now();
    let config = Config::load(dir.parent());
    let meter = meters::claude_meter(dir, &config.zone, config.meter_max_age_min, now);
    let reading = Reading::from_meter(&meter, now)
        .filter(|_| meter["ok"] == true)
        .ok_or_else(|| io::Error::other("no current Claude meter observation"))?;
    let resets = ResetTimes::from_reading(Some(&reading), now);
    let mut fields = pace::project_status(
        &config,
        Some(&reading),
        resets,
        now,
        None,
        &History::default(),
    );
    if fields["weekly_pct"].is_null() && fields["session_pct"].is_null() {
        return Err(io::Error::other("no current meter windows"));
    }
    fields.insert("snapshot_at".into(), json!(config.zone.iso(reading.seen)));
    Ok(Value::Object(fields))
}

#[cfg(test)]
mod tests;
