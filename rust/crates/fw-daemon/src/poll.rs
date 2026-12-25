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
                move || poller.tick(),
            )
        });
        let codex_every = interval.max(Duration::from_secs_f64(MIN_POLL_S));
        let quota = skill.map(crate::t3_quota::T3QuotaConfig::load).transpose().ok().flatten();
        let codex = has("codex").then(|| {
            let quota = quota.clone();
            Worker::spawn("meter-codex", codex_every, move || meters::read_codex(quota.as_ref()))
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
            fields.insert("error".into(), json!("no current Claude usage reading"));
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
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use std::fs;

    #[test]
    fn limits_only_skips_worker_but_keeps_live_claude_limits() {
        let skill = temp_root("fw-poll-limits");
        let dir = skill.join("daemon");
        fs::create_dir(&dir).unwrap();
        let config_path = skill.join("config.json");
        let now = epoch_now().floor();
        fs::write(
            dir.join("claude_meter.json"),
            json!({
                "observed_at": now, "written_at": now,
                "rate_limits": {
                    "five_hour": {"used_percentage": 15, "resets_at": now + 60.0},
                    "seven_day": {"used_percentage": 55, "resets_at": now + 900.0}
                }
            })
            .to_string(),
        )
        .unwrap();
        // No external meter probes in this fixture.
        fs::write(&config_path, r#"{"meters":[],"limits_only":true}"#).unwrap();
        let interval = Duration::from_secs(30);
        let mut poll = Poll::new(&dir, interval);
        assert!(poll.scan.is_none());
        let snapshot = poll.snapshot();
        assert_eq!(snapshot["session_pct"], 15.0);
        assert_eq!(snapshot["weekly_pct"], 55.0);
        assert!(snapshot["weekly_left_m"].is_null());
        assert!(snapshot["snapshot_at"].is_string());
        fs::remove_dir_all(skill).unwrap();
    }

    #[test]
    fn gemini_only_snapshot_uses_observation_time_without_claude_error() {
        let skill = temp_root("fw-poll-gemini");
        let dir = skill.join("daemon");
        fs::create_dir(&dir).unwrap();
        fs::write(
            skill.join("config.json"),
            r#"{"meters":[],"limits_only":true}"#,
        )
        .unwrap();
        let mut poll = Poll::new(&dir, Duration::from_secs(30));
        poll.config.meters = vec!["gemini".into()];
        let at = epoch_now().floor() - 5.0;
        poll.meter_view.record(
            "gemini",
            at,
            gemini::meter_entry(
                &json!({
                    "ok": true, "as_of": at,
                    "primary": {"window_min": 300, "pct": 12, "resets_at_epoch": at + 900.0}
                }),
                &poll.config.zone,
            ),
        );
        let snapshot = poll.snapshot();
        assert_eq!(meters::epoch(&snapshot["snapshot_at"]), Some(at));
        assert!(snapshot.get("error").is_none());
        poll.meter_view
            .record("gemini", at + 1.0, json!({"ok": false}));
        assert!(poll.snapshot()["snapshot_at"].is_null());
        fs::remove_dir_all(skill).unwrap();
    }

    #[test]
    fn ledger_load_ignores_a_supplied_scanner_only_in_limits_mode() {
        let skill = temp_root("fw-poll-ledger-limits");
        let project = skill.join("projects/p1");
        fs::create_dir_all(&project).unwrap();
        let config = Config::default();
        let mut scanner = Scanner::new(skill.join("projects"));
        let at = config.zone.iso(epoch_now() - 10.0);
        fs::write(
            project.join("session.jsonl"),
            format!(
                "{}\n",
                json!({"type": "assistant", "timestamp": at, "requestId": "req",
                    "message": {"id": "msg", "model": "claude-opus-5-5",
                                "usage": {"input_tokens": 100}}})
            ),
        )
        .unwrap();
        let dir = skill.join("daemon");
        fs::create_dir(&dir).unwrap();
        let mut recent = Vec::new();
        let mut cache = HistoryCache::new(skill.clone(), config.zone.clone());
        let normal =
            LedgerScan::load(&mut cache, &dir, &config, Some(&mut scanner), &mut recent).unwrap();
        assert_eq!(normal.events.unwrap().len(), 1);

        let limits = Config::from_value(&json!({"limits_only": true}));
        let fast =
            LedgerScan::load(&mut cache, &dir, &limits, Some(&mut scanner), &mut recent).unwrap();
        assert!(fast.events.is_none());
        fs::remove_dir_all(skill).unwrap();
    }

    #[test]
    fn retains_calibration_through_stale_meter_and_prunes_expired_observations() {
        let end = 1_796_421_600.0;
        let cfg = Config::default();
        let reading = Reading {
            seen: end - 60.0,
            five_hour: Window {
                pct: Some(40.0),
                reset: Some(end),
            },
            seven_day: Window {
                pct: Some(60.0),
                reset: Some(end),
            },
        };
        let mut readings = Vec::new();
        let cutoff = end - pace::WEEK_S;
        retain_observation(
            &mut readings,
            Some(&reading),
            &cfg,
            cutoff,
            end - 1.0,
            cutoff,
        );
        retain_observation(
            &mut readings,
            Some(&reading),
            &cfg,
            cutoff,
            end - 1.0,
            cutoff,
        );
        assert_eq!(readings.len(), 1);
        retain_observation(&mut readings, None, &cfg, cutoff, end + 1800.0, cutoff);
        assert_eq!(readings[0].weekly, Some(60.0));
        retain_observation(&mut readings, None, &cfg, end, end + pace::WEEK_S, end);
        assert!(readings.is_empty());
    }

    #[test]
    fn snapshot_publishes_three_legacy_shaped_meters_without_inventing_values() {
        let dir = temp_root("fw-poll-meters");
        let now = epoch_now().floor();
        fs::write(
            dir.join("claude_meter.json"),
            json!({
                "observed_at": now - 5.0, "written_at": now - 4.0,
                "rate_limits": {"five_hour": {"used_percentage": 0, "resets_at": now + 60.0}}
            })
            .to_string(),
        )
        .unwrap();
        let codex = Worker::spawn("fw-fixture-codex", Duration::from_secs(60), move || {
            Ok(
                json!({"rateLimits": {"primary": {"windowDurationMins": 10080,
                "usedPercent": 75.0, "resetsAt": now + 900.0}}}),
            )
        });
        let gemini = Worker::spawn("fw-fixture-gemini", Duration::from_secs(600), move || {
            json!({"ok": true, "reason": "ok", "source":"agy_cli", "as_of": now - 3.0,
                "primary": {"window_min": 300, "pct": 12.0, "resets_at_epoch": now + 900.0}})
        });
        codex.wait_first(Duration::from_secs(2)).unwrap();
        gemini.wait_first(Duration::from_secs(2)).unwrap();
        let mut poll = Poll {
            dir: dir.clone(),
            config: Config::from_value(&json!({"limits_only": true})),
            interval: 30.0,
            _claude: None,
            codex: Some(codex),
            gemini: Some(gemini),
            scan: None,
            meter_view: View::default(),
            held_resets: HeldResets::default(),
            codex_at: None,
            gemini_at: None,
            gemini_ok: None,
        };
        let s = poll.snapshot();
        assert!(s["weekly_pct"].is_null());
        assert!(s["weekly_left_m"].is_null());
        assert!(s["level"].is_null());
        assert_eq!(s["session_pct"], 0.0);
        assert!(s["session_left_m"].is_null());
        assert!(s["pace_line"].as_str().unwrap().contains("weekly unknown"));
        let rows = &s["meters"];
        assert_eq!(rows.as_object().unwrap().len(), 3);
        assert_eq!(rows["claude"]["five_hour"]["pct"], 0.0);
        assert!(rows["claude"]["seven_day"].is_null());
        assert_eq!(rows["codex"]["primary"]["pct"], 75.0);
        assert_eq!(rows["codex"]["weekly"]["pct"], 75.0);
        assert!(rows["codex"]["secondary"].is_null());
        assert_eq!(s["snapshot_at"], rows["codex"]["as_of"]);
        assert_eq!(rows["gemini"]["primary"]["pct"], 12.0);
        assert!(rows["gemini"]["secondary"].is_null());
        assert_eq!(s["gemini_meter"]["primary"]["pct"], 12.0);
        for (_, row) in rows.as_object().unwrap() {
            assert_eq!(row["stale"], false);
            assert!(row["checked_at"].is_string());
        }

        fs::write(dir.join("claude_meter.json"), "{}").unwrap();
        let next = poll.snapshot();
        assert!(next["session_pct"].is_null());
        assert_eq!(next["session_window"], s["session_window"]);
        assert_eq!(next["meters"]["claude"]["stale"], true);
        assert_eq!(next["meters"]["claude"]["last_ok"]["five_hour"]["pct"], 0.0);
        assert_eq!(next["meters"]["codex"], rows["codex"]);
        assert_eq!(next["meters"]["gemini"], rows["gemini"]);

        // One failed poll keeps both Gemini views; the next one shows the error in both.
        let mut fail_once = || {
            let failing = Worker::spawn("fw-fixture-gemini", Duration::from_secs(600), || {
                json!({"reason": "cli_timeout"})
            });
            failing.wait_first(Duration::from_secs(2)).unwrap();
            poll.gemini = Some(failing);
            poll.snapshot()
        };
        let kept = fail_once();
        for view in [&kept["meters"]["gemini"], &kept["gemini_meter"]] {
            assert_eq!(view["ok"], true);
            assert_eq!(view["primary"]["pct"], 12.0);
            assert_eq!(view["last_error"]["error"], "cli_timeout");
        }
        let gone = fail_once();
        assert_eq!(gone["meters"]["gemini"]["error"], "cli_timeout");
        assert_eq!(gone["gemini_meter"], json!({"reason": "cli_timeout"}));
        fs::remove_dir_all(dir).unwrap();
    }
}
