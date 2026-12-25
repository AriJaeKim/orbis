//! `status.json` "meters": the live provider meters in the shapes the Python daemon
//! writes (`usage_meters.claude_meter`, `codex_meter` and `usage_daemon.Meters.view`).
use crate::{
    clock::Zone,
    gemini,
    storage::{read, verify_dir_no_reparse},
};
use chrono::{DateTime, NaiveDateTime};
use fw_meters::MeterError;
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub(crate) const METER_FILE: &str = "claude_meter.json";
/// A reading stamped further ahead than this is not trusted: its age cannot be known.
pub(crate) const FUTURE_SKEW_S: f64 = 300.0;
pub(crate) const MIN_POLL_S: f64 = 60.0;
const CODEX_TIMEOUT: Duration = Duration::from_secs(15);
const CODEX_SOURCE: &str = "app-server";
/// Writers of claude_meter.json that are named in the view (`usage_meters.WRITERS`).
const WRITERS: [&str; 2] = ["statusline", "get_usage"];

/// A finite number from a JSON number or numeric string; never from a bool.
fn num(v: &Value) -> Option<f64> {
    let found: Option<f64> = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    found.filter(|x| x.is_finite())
}

/// Unix seconds from a number (seconds or milliseconds), a numeric string or an
/// ISO string (no zone means UTC); `None` when unusable (`usage_meters._epoch`).
pub(crate) fn epoch(v: &Value) -> Option<f64> {
    if let Some(x) = num(v) {
        return Some(if x.abs() > 1e11 { x / 1000.0 } else { x });
    }
    let text = v.as_str()?.trim();
    let millis = DateTime::parse_from_rfc3339(text)
        .map(|t| t.timestamp_millis())
        .or_else(|_| {
            ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
                .iter()
                .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
                .map(|t| t.and_utc().timestamp_millis())
                .ok_or(())
        })
        .ok()?;
    Some(millis as f64 / 1000.0)
}

/// Python `round(x, places)`, with a signed zero normalized.
fn round_to(x: f64, places: usize) -> f64 {
    let rounded: f64 = format!("{x:.places$}").parse().unwrap_or(x);
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// One window as `{pct, resets_at, resets_at_epoch, reset_passed?}`; `None` when
/// the percent is not a number in 0..=100 (`usage_meters._window`).
fn window(
    pct: Option<f64>,
    reset: Option<f64>,
    zone: &Zone,
    now: f64,
) -> Option<Map<String, Value>> {
    let pct = pct.filter(|p| (0.0..=100.0).contains(p))?;
    let mut out = Map::new();
    out.insert("pct".into(), json!(round_to(pct, 2)));
    if let Some((reset, at)) = reset.and_then(|r| zone.iso(r).map(|at| (r, at))) {
        out.insert("resets_at".into(), json!(at));
        out.insert("resets_at_epoch".into(), json!(reset.trunc() as i64));
        if reset <= now {
            // The window reset after this value was seen: it is no longer current.
            out.insert("reset_passed".into(), json!(true));
        }
    }
    Some(out)
}

/// The saved Claude statusline meter as a `meters.claude` entry. Never fails:
/// a problem is `ok: false` with an `error`.
pub(crate) fn claude_meter(dir: &Path, zone: &Zone, max_age_min: f64, now: f64) -> Value {
    let mut res = Map::new();
    res.insert("ok".into(), json!(false));
    res.insert("source".into(), json!("statusline"));
    let fail = |mut res: Map<String, Value>, error: String| {
        res.insert("error".into(), json!(error));
        Value::Object(res)
    };
    if zone.iso(now).is_none() || max_age_min.is_nan() || max_age_min < 0.0 {
        return fail(res, "invalid clock or maximum meter age".to_owned());
    }
    let bytes = match verify_dir_no_reparse(dir)
        .and_then(|()| read(&dir.join(METER_FILE), 64 * 1024))
    {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return fail(
                res,
                format!(
                    "no {METER_FILE} yet: it is written by the Claude Code status line after the \
                     first response of a claude.ai session"
                ),
            );
        }
        Err(e) => return fail(res, format!("unreadable {METER_FILE}: {e}")),
    };
    let doc: Value = match serde_json::from_slice(&bytes) {
        Ok(doc) => doc,
        Err(e) => return fail(res, format!("unreadable {METER_FILE}: {e}")),
    };
    if !doc.is_object() {
        return fail(res, format!("{METER_FILE} is not a JSON object"));
    }
    // Parsing an epoch is not enough: the configured calendar must show it too.
    let stamp = |v: &Value| epoch(v).and_then(|t| zone.iso(t).map(|at| (t, at)));
    // Preserve the established meter decision below. The diagnostic is deliberately
    // separate: only transcript mtime is evidence of sample observation age.
    let written = stamp(&doc["written_at"]);
    let observed = stamp(&doc["observed_at"]);
    let seen = observed
        .clone()
        .filter(|(t, _)| *t != 0.0)
        .or_else(|| written.clone());
    res.insert(
        "shadow_diagnostic".into(),
        claude_shadow_diagnostic(&doc, observed, written, max_age_min, now),
    );
    let mut any = false;
    for key in ["five_hour", "seven_day"] {
        let w = &doc["rate_limits"][key];
        if !w.is_object() {
            continue;
        }
        let pct = num(&w["used_percentage"]).or_else(|| num(&w["pct"]));
        let reset = &w["resets_at"];
        if let Some(view) = window(pct, epoch(reset), zone, now) {
            if !reset.is_null() && !view.contains_key("resets_at_epoch") {
                // Keep the displayed percent, but mark its reset time as unusable.
                res.insert("reset_invalid".into(), json!(true));
            }
            res.insert(key.into(), Value::Object(view));
            any = true;
        }
    }
    if let Some((t, at)) = &seen {
        res.insert("as_of".into(), json!(at));
        res.insert("age_min".into(), json!(round_to((now - t) / 60.0, 1)));
    }
    if let Some(version) = doc["cc_version"].as_str().filter(|s| !s.is_empty()) {
        res.insert("cc_version".into(), json!(version));
    }
    if let Some(writer) = doc["source"].as_str().filter(|s| WRITERS.contains(s)) {
        res.insert("written_by".into(), json!(writer));
    }
    match seen {
        _ if !any => fail(res, format!("no rate_limits in {METER_FILE}")),
        None => fail(res, format!("no timestamp in {METER_FILE}")),
        Some((t, _)) if t - now > FUTURE_SKEW_S => {
            // Clock moved back, or a bad stamp: the age is unknown, not negative.
            res.remove("age_min");
            fail(res, format!("timestamp in the future in {METER_FILE}"))
        }
        Some((t, _)) if (now - t) / 60.0 > max_age_min => fail(res, "stale".to_owned()),
        Some(_) => {
            res.insert("ok".into(), json!(true));
            Value::Object(res)
        }
    }
}

/// Compare transcript-backed sample age with the cache write age without feeding
/// either result into meter, pacing, or dispatch decisions.
fn claude_shadow_diagnostic(
    doc: &Value,
    observed: Option<(f64, String)>,
    written: Option<(f64, String)>,
    max_age_min: f64,
    now: f64,
) -> Value {
    let provenance = match doc["observation_provenance"].as_str() {
        Some("TranscriptMtimeProxy") => "TranscriptMtimeProxy",
        Some("HookReceiptTime") => "HookReceiptTime",
        Some("LegacyWriteFallback") => "LegacyWriteFallback",
        Some("Unknown") => "Unknown",
        Some(_) => "Unknown",
        None if written.is_some() => "LegacyWriteFallback",
        None => "Unknown",
    };
    // Judge freshness on the raw age. Rounding is for display only, so an age just past
    // the bound is stale even when it prints as the bound itself.
    let raw_age_min = if provenance == "TranscriptMtimeProxy" {
        observed
            .filter(|(t, _)| *t != 0.0 && *t - now <= FUTURE_SKEW_S)
            .map(|(t, _)| (now - t).max(0.0) / 60.0)
    } else {
        None
    };
    let would_reject = raw_age_min.map(|age| age > max_age_min);
    let cache_write_age_min = written
        .filter(|(t, _)| *t - now <= FUTURE_SKEW_S)
        .map(|(t, _)| round_to(((now - t).max(0.0)) / 60.0, 1));
    let shadow_freshness = match would_reject {
        Some(true) => "stale",
        Some(false) => "within_bound",
        None => "unknown",
    };
    json!({
        "shadow_only": true,
        "observation_age_provenance": provenance,
        "observation_age_min": raw_age_min.map(|age| round_to(age, 1)),
        "cache_write_age_min": cache_write_age_min,
        "freshness_bound_min": max_age_min,
        "freshness": shadow_freshness,
        "would_reject": would_reject,
    })
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn on_path(name: &Path, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    env::split_paths(path?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_absolute() && is_executable(candidate))
}

/// The newest codex binary bundled with the OpenAI editor extension
/// (`openai.chatgpt-*/bin/<platform>/codex`) under one home folder.
fn bundled_codex(home: &Path, exe: &str) -> Option<PathBuf> {
    let oses: &[&str] = if cfg!(windows) {
        &["windows", "win32"]
    } else if cfg!(target_os = "macos") {
        &["macos", "darwin", "mac"]
    } else {
        &["linux"]
    };
    let arches: &[&str] = match env::consts::ARCH {
        "x86_64" => &["x86_64", "x64", "amd64"],
        "aarch64" => &["aarch64", "arm64"],
        other => &[other],
    };
    let mut found: Option<(SystemTime, PathBuf)> = None;
    for editor in [".vscode", ".vscode-insiders", ".cursor", ".windsurf"] {
        let Ok(extensions) = fs::read_dir(home.join(editor).join("extensions")) else {
            continue;
        };
        for extension in extensions.flatten() {
            if !extension
                .file_name()
                .to_string_lossy()
                .starts_with("openai.chatgpt-")
            {
                continue;
            }
            let Ok(platforms) = fs::read_dir(extension.path().join("bin")) else {
                continue;
            };
            // The extension also ships other platforms' binaries (e.g. linux for WSL).
            for platform in platforms.flatten() {
                let tag = platform.file_name().to_string_lossy().to_lowercase();
                if !oses.iter().any(|os| tag.starts_with(os))
                    || !arches.iter().any(|arch| tag.ends_with(arch))
                {
                    continue;
                }
                let candidate = platform.path().join(exe);
                if !is_executable(&candidate) {
                    continue;
                }
                let Ok(modified) = fs::metadata(&candidate).and_then(|m| m.modified()) else {
                    continue;
                };
                if found
                    .as_ref()
                    .is_none_or(|(best, path)| (modified, &candidate) > (*best, path))
                {
                    found = Some((modified, candidate));
                }
            }
        }
    }
    found.map(|(_, path)| path)
}

/// The codex binary: `$CODEX_BIN`, then PATH, then the newest one bundled with the
/// OpenAI editor extension (`usage_meters.find_codex`). Only a native executable
/// is returned; a shell or batch wrapper cannot be run without a shell.
pub(crate) fn find_codex() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
    let path = env::var_os("PATH");
    if let Some(explicit) = env::var_os("CODEX_BIN").filter(|v| !v.is_empty()) {
        let explicit = PathBuf::from(explicit);
        return if explicit.is_absolute() && explicit.is_file() {
            Some(explicit)
        } else {
            on_path(&explicit, path.as_deref())
        };
    }
    on_path(Path::new(exe), path.as_deref()).or_else(|| {
        let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
        bundled_codex(Path::new(&home), exe)
    })
}

pub(crate) fn read_codex(quota: Option<&crate::t3_quota::T3QuotaConfig>) -> Result<Value, MeterError> {
    let executable = find_codex().ok_or(MeterError::Unavailable)?;
    let home = crate::t3_provider::codex_home(quota)
        .map_err(|_| MeterError::Unavailable)?;
    fw_meters::read_codex_rate_limits_with_home(&executable, CODEX_TIMEOUT, home.as_ref().map(|h| h.path()))
}

/// Returns `true` when `plan` is a Codex subscription tier confirmed to support
/// weekly-only rate limits without a 5-hour window.
pub(crate) fn is_weekly_only_codex_plan(plan: &str) -> bool {
    plan.trim().eq_ignore_ascii_case("pro")
}

/// Retain the original slots, including unrecognized durations or unusable
/// percentages. Consumers can distinguish a weekly-only plan from missing data.
pub(crate) fn codex_meter(read: &Result<Value, MeterError>, zone: &Zone, now: f64) -> Value {
    let fail = |error: &str| json!({"ok": false, "source": CODEX_SOURCE, "error": error});
    let reply = match read {
        Ok(reply) => reply,
        Err(error) => return fail(&error.to_string()),
    };
    let Some(as_of) = zone.iso(now) else {
        return fail("invalid meter observation clock");
    };
    let mut res = json!({"ok": false, "source": CODEX_SOURCE, "as_of": as_of});
    let snapshot = reply["rateLimitsByLimitId"]["codex"]
        .as_object()
        .or_else(|| reply["rateLimits"].as_object());
    let Some(snapshot) = snapshot else {
        res["error"] = json!("account/rateLimits/read has no rateLimits");
        return res;
    };
    let mut advertised = Vec::new();
    for slot in ["primary", "secondary"] {
        let Some(limit) = snapshot.get(slot).filter(|v| !v.is_null()) else {
            continue;
        };
        let minutes = num(&limit["windowDurationMins"])
            .filter(|n| *n > 0.0 && n.fract() == 0.0 && *n <= u32::MAX as f64)
            .map(|n| n as u32);
        advertised.push(minutes);
        if let Some(mut fields) = window(
            num(&limit["usedPercent"]),
            epoch(&limit["resetsAt"]),
            zone,
            now,
        ) {
            if let Some(minutes) = minutes {
                fields.insert("window_min".into(), json!(minutes));
            }
            let fields = Value::Object(fields);
            if let Some(alias) = match minutes {
                Some(300) => Some("five_hour"),
                Some(10080) => Some("weekly"),
                _ => None,
            } {
                res[alias] = fields.clone();
            }
            res[slot] = fields;
            res["ok"] = json!(true);
        }
    }
    if !advertised.is_empty() {
        res["advertised_min"] = json!(advertised);
    }
    for (key, field) in [
        ("limitId", "limit_id"),
        ("planType", "plan_type"),
        ("rateLimitReachedType", "limit_reached"),
    ] {
        if let Some(value) = snapshot
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| s.len() <= 128)
        {
            res[field] = json!(value);
        }
    }
    if advertised.contains(&Some(300)) {
        res["five_hour_applicable"] = json!(true);
    } else if res["ok"] == json!(true)
        && res.get("weekly").is_some()
        && advertised.as_slice() == [Some(10_080)]
        && snapshot.contains_key("primary")
        && snapshot.contains_key("secondary")
        && res
            .get("plan_type")
            .and_then(Value::as_str)
            .is_some_and(is_weekly_only_codex_plan)
    {
        res["five_hour_applicable"] = json!(false);
    }
    if res["ok"] == false {
        res["error"] = json!("no rate-limit windows in the answer");
    }
    res
}

/// The last read of each meter source, and the last one that worked.
#[derive(Debug, Default)]
pub(crate) struct View {
    got: BTreeMap<String, (f64, Value)>,
    ok: BTreeMap<String, (f64, Value)>,
    /// Failed reads in a row.
    misses: BTreeMap<String, u32>,
}

/// Failed polls a good reading outlives.
const GRACE_POLLS: u32 = 1;

/// A CLI that was slow or fell over once, not one that answered with a refusal
/// such as an unverified account or a missing window.
fn transient(meter: &Value) -> bool {
    meter["error"].as_str().is_some_and(|error| {
        matches!(error, "cli_timeout" | "cli_failed")
            || [MeterError::Timeout, MeterError::Unavailable]
                .iter()
                .any(|known| known.to_string() == error)
    })
}

/// Older than three read periods, or read "after" now because the clock moved back.
fn aged(agent: &str, at: f64, meter: &Value, now: f64, interval: f64) -> bool {
    let every = if agent == "gemini" {
        gemini::cadence(meter["source"] == "language_server", interval)
    } else {
        interval.max(MIN_POLL_S)
    };
    now - at > 3.0 * every || at - now > FUTURE_SKEW_S
}

impl View {
    /// Remember what `agent` returned at Unix time `at`.
    pub(crate) fn record(&mut self, agent: &str, at: f64, meter: Value) {
        if meter["ok"] == Value::Bool(true) {
            self.ok.insert(agent.to_owned(), (at, meter.clone()));
            self.misses.remove(agent);
        } else {
            let misses = self.misses.entry(agent.to_owned()).or_default();
            *misses = misses.saturating_add(1);
        }
        self.got.insert(agent.to_owned(), (at, meter));
    }

    /// The good reading still shown after one transient failed poll of a CLI meter.
    /// It keeps its own clock, so the normal age limit still ends it.
    fn graced(&self, agent: &str, now: f64, interval: f64) -> Option<&(f64, Value)> {
        let (_, failed) = self.got.get(agent)?;
        let misses = self.misses.get(agent).copied().unwrap_or_default();
        self.ok.get(agent).filter(|(at, last)| {
            matches!(agent, "codex" | "gemini")
                && (1..=GRACE_POLLS).contains(&misses)
                && transient(failed)
                && !aged(agent, *at, last, now, interval)
        })
    }

    /// The failure behind a good reading that [`Self::render`] still shows.
    pub(crate) fn graced_error(
        &self,
        agent: &str,
        zone: &Zone,
        now: f64,
        interval: f64,
    ) -> Option<Value> {
        self.graced(agent, now, interval)?;
        let (at, failed) = self.got.get(agent)?;
        let mut out = json!({"error": failed["error"], "checked_at": zone.iso(*at)});
        if failed["diagnostics"].is_object() {
            out["diagnostics"] = failed["diagnostics"].clone();
        }
        Some(out)
    }

    /// `status.json` "meters": each read as is, plus `checked_at`, `stale`, and
    /// `last_ok` after a failure (`usage_daemon.Meters.view`). One transient failed
    /// poll keeps the good reading and names the failure in `last_error`.
    pub(crate) fn render(
        &self,
        agents: &[&str],
        zone: &Zone,
        now: f64,
        interval: f64,
    ) -> Map<String, Value> {
        let stamped = |at: f64, meter: &Value| {
            let mut entry = meter.as_object().cloned().unwrap_or_default();
            entry.insert("checked_at".into(), json!(zone.iso(at)));
            entry
        };
        let mut out = Map::new();
        for &agent in agents {
            let graced = self.graced(agent, now, interval);
            let Some((at, meter)) = graced.or_else(|| self.got.get(agent)) else {
                out.insert(
                    agent.to_owned(),
                    json!({"ok": false, "error": "not read yet", "stale": true, "checked_at": null}),
                );
                continue;
            };
            let ok = meter["ok"] == Value::Bool(true);
            let mut entry = stamped(*at, meter);
            let stale = !ok || aged(agent, *at, meter, now, interval);
            entry.insert("stale".into(), json!(stale));
            if let Some(error) = self.graced_error(agent, zone, now, interval) {
                entry.insert("last_error".into(), error);
            }
            if !ok && let Some((ok_at, last)) = self.ok.get(agent) {
                entry.insert("last_ok".into(), Value::Object(stamped(*ok_at, last)));
            }
            out.insert(agent.to_owned(), Value::Object(entry));
        }
        out
    }
}

#[cfg(test)]
mod grace_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;

    // 2026-12-04T22:00:00Z: Friday 14:00 in Los Angeles.
    const NOW: f64 = 1_796_421_600.0;

    fn la() -> Zone {
        Zone::get("America/Los_Angeles").unwrap()
    }

    fn saved(dir: &Path, meter: &Value) {
        fs::write(dir.join(METER_FILE), meter.to_string()).unwrap();
    }

    #[test]
    fn epochs_accept_seconds_milliseconds_and_iso_text() {
        assert_eq!(epoch(&json!(NOW)), Some(NOW));
        assert_eq!(epoch(&json!(NOW * 1000.0)), Some(NOW));
        assert_eq!(epoch(&json!("1796421600")), Some(NOW));
        assert_eq!(epoch(&json!("2026-12-04T22:00:00Z")), Some(NOW));
        assert_eq!(
            epoch(&json!("2026-12-04T14:00:00.500-08:00")),
            Some(NOW + 0.5)
        );
        // No zone means UTC.
        assert_eq!(epoch(&json!("2026-12-04T22:00:00")), Some(NOW));
        assert_eq!(epoch(&json!("2026-12-04 22:00:00")), Some(NOW));
        for bad in [
            json!(null),
            json!(true),
            json!("soon"),
            json!(""),
            json!([1]),
            json!({}),
        ] {
            assert_eq!(epoch(&bad), None, "{bad}");
        }
    }

    #[test]
    fn claude_meter_reports_both_windows_in_ledger_time() {
        let dir = temp_root("fw-meters-claude");
        saved(
            &dir,
            &json!({"observed_at": NOW - 90.0, "written_at": NOW - 80.0,
                    "observation_provenance": "TranscriptMtimeProxy", "source": "statusline",
                    "cc_version": "9.9.9",
                    "rate_limits": {"five_hour": {"used_percentage": 67.126, "resets_at": NOW + 3600.0},
                                    "seven_day": {"used_percentage": 62, "resets_at": "2026-12-11T22:00:00Z"}}}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(
            m,
            json!({"ok": true, "source": "statusline", "as_of": "2026-12-04T13:58:30-08:00",
                   "age_min": 1.5, "cc_version": "9.9.9", "written_by": "statusline",
                   "shadow_diagnostic": {"shadow_only": true,
                       "observation_age_provenance": "TranscriptMtimeProxy",
                       "observation_age_min": 1.5, "cache_write_age_min": 1.3,
                       "freshness_bound_min": 30.0, "freshness": "within_bound",
                       "would_reject": false},
                   "five_hour": {"pct": 67.13, "resets_at": "2026-12-04T15:00:00-08:00",
                                 "resets_at_epoch": 1_796_425_200_i64},
                   "seven_day": {"pct": 62.0, "resets_at": "2026-12-11T14:00:00-08:00",
                                 "resets_at_epoch": 1_797_026_400_i64}})
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transcript_shadow_age_flags_stale_sample_without_using_cache_age() {
        let dir = temp_root("fw-meters-claude-shadow-stale");
        saved(
            &dir,
            &json!({"observed_at": NOW - 45.0 * 60.0, "written_at": NOW - 5.0,
                    "observation_provenance": "TranscriptMtimeProxy",
                    "rate_limits": {"five_hour": {"used_percentage": 42}}}),
        );
        let meter = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(meter["shadow_diagnostic"]["shadow_only"], true);
        assert_eq!(
            meter["shadow_diagnostic"]["observation_age_provenance"],
            "TranscriptMtimeProxy"
        );
        assert_eq!(meter["shadow_diagnostic"]["observation_age_min"], 45.0);
        assert_eq!(meter["shadow_diagnostic"]["cache_write_age_min"], 0.1);
        assert_eq!(meter["shadow_diagnostic"]["freshness"], "stale");
        assert_eq!(meter["shadow_diagnostic"]["would_reject"], true);
        assert_eq!(meter["error"], "stale");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shadow_staleness_uses_raw_age_not_the_rounded_display() {
        let dir = temp_root("fw-meters-claude-shadow-boundary");
        // (bound, age, displayed age, stale?), all in minutes.
        for (max, age, shown, stale) in [
            (30.0, 30.04, 30.0, true),
            (30.0, 30.0, 30.0, false),
            (30.0, 29.96, 30.0, false),
            // Rounding up must not make a fresh sample stale either.
            (29.97, 29.96, 30.0, false),
        ] {
            saved(
                &dir,
                &json!({"observed_at": NOW - age * 60.0, "written_at": NOW,
                        "observation_provenance": "TranscriptMtimeProxy",
                        "rate_limits": {"five_hour": {"used_percentage": 42}}}),
            );
            let meter = claude_meter(&dir, &la(), max, NOW);
            let shadow = &meter["shadow_diagnostic"];
            assert_eq!(shadow["observation_age_min"], shown, "{age}");
            assert_eq!(shadow["would_reject"], stale, "{age}");
            let freshness = if stale { "stale" } else { "within_bound" };
            assert_eq!(shadow["freshness"], freshness, "{age}");
            // The diagnostic agrees with the live meter decision at the boundary.
            assert_eq!(meter["ok"], !stale, "{age}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_receipt_timestamp_keeps_observation_age_unknown() {
        let dir = temp_root("fw-meters-claude-shadow-receipt");
        saved(
            &dir,
            &json!({"observed_at": NOW, "hook_receipt_at": NOW, "written_at": NOW,
                    "observation_provenance": "HookReceiptTime",
                    "rate_limits": {"five_hour": {"used_percentage": 42}}}),
        );
        let meter = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(meter["ok"], true);
        assert_eq!(
            meter["shadow_diagnostic"]["observation_age_provenance"],
            "HookReceiptTime"
        );
        assert!(meter["shadow_diagnostic"]["observation_age_min"].is_null());
        assert_eq!(meter["shadow_diagnostic"]["cache_write_age_min"], 0.0);
        assert_eq!(meter["shadow_diagnostic"]["freshness"], "unknown");
        assert!(meter["shadow_diagnostic"]["would_reject"].is_null());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_cache_uses_explicit_write_fallback_without_panicking() {
        let dir = temp_root("fw-meters-claude-shadow-legacy");
        saved(
            &dir,
            &json!({"written_at": NOW, "rate_limits": {"five_hour": {"used_percentage": 42}}}),
        );
        let result = std::panic::catch_unwind(|| claude_meter(&dir, &la(), 30.0, NOW));
        let meter = result.expect("legacy meter is handled without a panic");
        assert_eq!(meter["ok"], true);
        assert_eq!(
            meter["shadow_diagnostic"]["observation_age_provenance"],
            "LegacyWriteFallback"
        );
        assert!(meter["shadow_diagnostic"]["observation_age_min"].is_null());
        assert_eq!(meter["shadow_diagnostic"]["cache_write_age_min"], 0.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shadow_evaluation_leaves_existing_meter_decision_unchanged() {
        let dir = temp_root("fw-meters-claude-shadow-noop");
        let doc = json!({"observed_at": NOW, "written_at": NOW,
                         "observation_provenance": "HookReceiptTime",
                         "rate_limits": {"five_hour": {"used_percentage": 42}}});
        let before = doc.clone();
        let diagnostic = claude_shadow_diagnostic(
            &doc,
            Some((NOW, String::new())),
            Some((NOW, String::new())),
            0.0,
            NOW,
        );
        assert_eq!(doc, before, "shadow evaluation only reads the saved sample");
        assert_eq!(diagnostic["shadow_only"], true);
        saved(&dir, &doc);
        let meter = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(meter["ok"], true);
        assert_eq!(meter["five_hour"]["pct"], 42.0);
        assert_eq!(meter["shadow_diagnostic"]["freshness"], "unknown");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_meter_problems_are_errors_never_zero_percent() {
        let dir = temp_root("fw-meters-claude-bad");
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["ok"], false);
        assert!(
            m["error"]
                .as_str()
                .unwrap()
                .starts_with("no claude_meter.json yet")
        );
        assert!(m.get("five_hour").is_none() && m.get("seven_day").is_none());

        fs::write(dir.join(METER_FILE), b"{not json").unwrap();
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert!(
            m["error"]
                .as_str()
                .unwrap()
                .starts_with("unreadable claude_meter.json")
        );

        saved(&dir, &json!([1, 2]));
        assert_eq!(
            claude_meter(&dir, &la(), 30.0, NOW)["error"],
            "claude_meter.json is not a JSON object"
        );

        // Percents out of range, missing, or not numbers are no reading at all.
        saved(
            &dir,
            &json!({"observed_at": NOW, "rate_limits": {"five_hour": {"used_percentage": 101},
                    "seven_day": {"used_percentage": true, "resets_at": NOW + 60.0}}}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["ok"], false);
        assert_eq!(m["error"], "no rate_limits in claude_meter.json");
        assert!(m.get("five_hour").is_none() && m.get("seven_day").is_none());

        let limits = json!({"five_hour": {"used_percentage": 0, "resets_at": NOW - 1.0},
                            "seven_day": {"used_percentage": 5, "resets_at": "garbage"}});
        saved(&dir, &json!({"rate_limits": limits}));
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["error"], "no timestamp in claude_meter.json");
        assert!(m.get("as_of").is_none() && m.get("age_min").is_none());
        // A zero percent is a real reading; its passed reset is flagged.
        assert_eq!(m["five_hour"]["pct"], 0.0);
        assert_eq!(m["five_hour"]["reset_passed"], true);
        // An unusable reset keeps the percent but is marked.
        assert_eq!(m["seven_day"], json!({"pct": 5.0}));
        assert_eq!(m["reset_invalid"], true);

        saved(
            &dir,
            &json!({"observed_at": NOW - 1860.0, "rate_limits": limits}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!((&m["ok"], &m["error"]), (&json!(false), &json!("stale")));
        assert_eq!(m["age_min"], 31.0);
        // The same reading is fresh under a longer limit.
        assert_eq!(claude_meter(&dir, &la(), 60.0, NOW)["ok"], true);

        saved(
            &dir,
            &json!({"observed_at": NOW + 301.0, "rate_limits": limits}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["error"], "timestamp in the future in claude_meter.json");
        assert!(m.get("age_min").is_none());
        // Within the skew allowance it still counts.
        saved(
            &dir,
            &json!({"observed_at": NOW + 299.0, "rate_limits": limits}),
        );
        assert_eq!(claude_meter(&dir, &la(), 30.0, NOW)["ok"], true);

        // Falls back to written_at when observed_at is missing.
        saved(
            &dir,
            &json!({"written_at": "2026-12-04T21:59:00Z", "rate_limits": limits}),
        );
        let m = claude_meter(&dir, &la(), 30.0, NOW);
        assert_eq!(m["as_of"], "2026-12-04T13:59:00-08:00");
        assert_eq!(m["age_min"], 1.0);

        assert_eq!(
            claude_meter(&dir, &la(), f64::NAN, NOW)["error"],
            "invalid clock or maximum meter age"
        );
        assert_eq!(
            claude_meter(&dir, &la(), 30.0, f64::NAN)["error"],
            "invalid clock or maximum meter age"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn limit(minutes: u32, pct: f64, reset: f64) -> Value {
        json!({"windowDurationMins": minutes, "usedPercent": pct, "resetsAt": reset})
    }

    #[test]
    fn codex_keeps_provider_slots_and_names_windows_by_their_length() {
        let five = limit(300, 12.346, NOW + 3600.5);
        let week = limit(10080, 80.0, NOW + 86_400.0);
        let m = codex_meter(
            &Ok(json!({
                "rateLimits": {"primary": five},
                "rateLimitsByLimitId": {"codex": {"primary": week, "secondary": five,
                                                "planType": "pro", "limitId": "codex"}}
            })),
            &la(),
            NOW,
        );
        let five_out = json!({"pct": 12.35, "resets_at": "2026-12-04T15:00:00-08:00",
                              "resets_at_epoch": 1_796_425_200_i64, "window_min": 300});
        let week_out = json!({"pct": 80.0, "resets_at": "2026-12-05T14:00:00-08:00",
                              "resets_at_epoch": 1_796_508_000_i64, "window_min": 10_080});
        assert_eq!(
            m,
            json!({"ok": true, "source": "app-server", "as_of": "2026-12-04T14:00:00-08:00",
                   "primary": week_out, "weekly": week_out, "secondary": five_out,
                   "five_hour": five_out, "advertised_min": [10_080, 300],
                   "plan_type": "pro", "limit_id": "codex", "five_hour_applicable": true})
        );
        let m = codex_meter(&Ok(json!({"rateLimits": {"primary": week}})), &la(), NOW);
        assert_eq!(m["ok"], true);
        assert!(m["five_hour"].is_null());
        assert!(m["five_hour_applicable"].is_null());
        assert_eq!(m["primary"]["window_min"], 10_080);
        assert_eq!(m["advertised_min"], json!([10_080]));
    }

    #[test]
    fn codex_marks_five_hour_inapplicable_only_for_confirmed_weekly_only_pro_snapshot() {
        let week = limit(10080, 24.0, NOW + 86_400.0);
        let confirmed = codex_meter(
            &Ok(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "primary": week,
                        "secondary": null,
                        "planType": "pro",
                        "limitId": "codex"
                    }
                }
            })),
            &la(),
            NOW,
        );
        assert_eq!(confirmed["ok"], true);
        assert_eq!(confirmed["five_hour_applicable"], false);
        assert_eq!(confirmed["plan_type"], "pro");
        assert_eq!(confirmed["advertised_min"], json!([10_080]));
        assert!(confirmed["five_hour"].is_null());

        // Partial snapshot (missing `secondary` key) must leave applicability unknown.
        let partial = codex_meter(
            &Ok(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "primary": week,
                        "planType": "pro",
                        "limitId": "codex"
                    }
                }
            })),
            &la(),
            NOW,
        );
        assert_eq!(partial["ok"], true);
        assert!(partial.get("five_hour_applicable").is_none());

        // Non-weekly-only / unrecognized plan must leave applicability unknown.
        for plan in ["plus", "free", "enterprise_custom"] {
            let other_plan = codex_meter(
                &Ok(json!({
                    "rateLimitsByLimitId": {
                        "codex": {
                            "primary": week,
                            "secondary": null,
                            "planType": plan,
                            "limitId": "codex"
                        }
                    }
                })),
                &la(),
                NOW,
            );
            assert!(
                other_plan.get("five_hour_applicable").is_none(),
                "plan {plan} must not set five_hour_applicable=false"
            );
        }
    }

    #[test]
    fn codex_preserves_unknown_expired_and_nonstandard_windows() {
        let m = codex_meter(&Err(MeterError::Timeout), &la(), NOW);
        assert_eq!(
            m,
            json!({"ok": false, "source": "app-server", "error": "meter poll timed out"})
        );

        let m = codex_meter(
            &Ok(json!({"rateLimits": {
                "primary": limit(300, 140.0, NOW + 60.0),
                "secondary": limit(2880, 0.0, NOW - 60.0)
            }})),
            &la(),
            NOW,
        );
        assert_eq!(m["ok"], true);
        assert!(m.get("primary").is_none());
        assert!(m.get("weekly").is_none());
        assert_eq!(m["secondary"]["pct"], 0.0);
        assert_eq!(m["secondary"]["reset_passed"], true);
        assert_eq!(m["advertised_min"], json!([300, 2880]));

        let m = codex_meter(
            &Ok(json!({"rateLimits": {"primary": {"usedPercent": null}}})),
            &la(),
            NOW,
        );
        assert_eq!(m["ok"], false);
        assert_eq!(m["advertised_min"], json!([null]));
        assert!(m["primary"].is_null());
    }

    #[test]
    fn view_adds_checked_at_stale_and_last_ok() {
        let agents = ["claude", "codex", "gemini"];
        let mut view = View::default();
        let m = view.render(&agents, &la(), NOW, 30.0);
        let unread =
            json!({"ok": false, "error": "not read yet", "stale": true, "checked_at": null});
        assert_eq!(m["claude"], unread);
        assert_eq!(m["codex"], unread);
        assert_eq!(m["gemini"], unread);

        view.record(
            "claude",
            NOW,
            json!({"ok": true, "as_of": "x", "five_hour": {"pct": 1.0}}),
        );
        view.record(
            "codex",
            NOW - 100.0,
            json!({"ok": true, "primary": {"pct": 2.0}}),
        );
        let m = view.render(&agents, &la(), NOW, 30.0);
        assert_eq!(
            m["claude"],
            json!({"ok": true, "as_of": "x", "five_hour": {"pct": 1.0}, "stale": false,
                   "checked_at": "2026-12-04T14:00:00-08:00"})
        );
        assert_eq!(m["codex"]["stale"], false);
        assert_eq!(m["codex"]["checked_at"], "2026-12-04T13:58:20-08:00");
        assert!(m["codex"].get("last_ok").is_none());

        // A good read ages into stale after three read periods.
        let m = view.render(&agents, &la(), NOW + 81.0, 30.0);
        assert_eq!(m["codex"]["stale"], true);
        assert_eq!(m["codex"]["ok"], true);
        // A longer poll interval stretches the allowance.
        assert_eq!(
            view.render(&agents, &la(), NOW + 81.0, 120.0)["codex"]["stale"],
            false
        );
        // Read "after" now: the clock moved back.
        assert_eq!(
            view.render(&agents, &la(), NOW - 500.0, 30.0)["claude"]["stale"],
            true
        );

        // A second failure in a row is stale at once and carries the last good read.
        for at in [NOW, NOW + 60.0] {
            view.record(
                "codex",
                at,
                json!({"ok": false, "error": "meter poll timed out"}),
            );
        }
        let m = view.render(&agents, &la(), NOW + 60.0, 30.0);
        assert_eq!(m["codex"]["ok"], false);
        assert_eq!(m["codex"]["stale"], true);
        assert_eq!(m["codex"]["error"], "meter poll timed out");
        assert_eq!(m["codex"]["checked_at"], "2026-12-04T14:01:00-08:00");
        assert_eq!(
            m["codex"]["last_ok"],
            json!({"ok": true, "primary": {"pct": 2.0}, "checked_at": "2026-12-04T13:58:20-08:00"})
        );
        // Only the listed sources are shown.
        let only = view.render(&["claude"], &la(), NOW, 30.0);
        assert_eq!(only.len(), 1);
    }

    #[test]
    fn bundled_codex_picks_this_platform_and_the_newest_build() {
        let home = temp_root("fw-meters-codex");
        let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
        let os = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        let arch = env::consts::ARCH;
        let other_os = if cfg!(windows) { "linux" } else { "windows" };
        let place = |editor: &str, version: &str, platform: &str| {
            let dir = home
                .join(editor)
                .join("extensions")
                .join(format!("openai.chatgpt-{version}"))
                .join("bin")
                .join(platform);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(exe);
            fs::write(&path, b"").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        };
        assert_eq!(bundled_codex(&home, exe), None);
        place(".vscode", "1.0.0", &format!("{other_os}-{arch}"));
        assert_eq!(bundled_codex(&home, exe), None);
        let old = place(".vscode", "1.0.0", &format!("{os}-{arch}"));
        assert_eq!(bundled_codex(&home, exe), Some(old.clone()));
        let new = place(".cursor", "2.0.0", &format!("{os}-{arch}"));
        let later = SystemTime::now() + Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&new)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(bundled_codex(&home, exe), Some(new));
        // PATH search wants a real file in an absolute folder.
        let bin = old.parent().unwrap();
        assert_eq!(
            on_path(Path::new(exe), Some(bin.as_os_str())),
            Some(old.clone())
        );
        assert_eq!(
            on_path(Path::new("absent-tool"), Some(bin.as_os_str())),
            None
        );
        assert_eq!(on_path(Path::new(exe), None), None);
        let _ = fs::remove_dir_all(&home);
    }
}
