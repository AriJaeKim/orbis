//! `status.json` "meters": the live provider meters in the shapes the Python daemon
//! writes (`usage_meters.claude_meter`, `codex_meter` and `usage_daemon.Meters.view`).
use crate::{
    clock::Zone,
    ports::cadence,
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
pub(crate) use crate::ports::cadence::MIN_POLL_S;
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
    use std::ffi::OsString;
    use std::sync::{Mutex, OnceLock};
    type CacheKey = (Option<OsString>, Option<OsString>, Option<OsString>);
    static CACHE: OnceLock<Mutex<Option<(CacheKey, PathBuf)>>> = OnceLock::new();

    let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
    let codex_bin = env::var_os("CODEX_BIN").filter(|v| !v.is_empty());
    let path = env::var_os("PATH");
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let key = (codex_bin.clone(), path.clone(), home.clone());
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((cached_key, cached_path)) = guard.as_ref()
        && *cached_key == key
        && is_executable(cached_path)
    {
        return Some(cached_path.clone());
    }
    let resolved = if let Some(explicit) = codex_bin {
        let explicit = PathBuf::from(explicit);
        if explicit.is_absolute() && explicit.is_file() {
            Some(explicit)
        } else {
            on_path(&explicit, path.as_deref())
        }
    } else {
        on_path(Path::new(exe), path.as_deref())
            .or_else(|| bundled_codex(Path::new(home.as_deref()?), exe))
    };
    if let Some(found) = &resolved
        && let Ok(mut guard) = cache.lock()
    {
        *guard = Some((key, found.clone()));
    }
    resolved
}

pub(crate) fn read_codex<H: AsRef<Path>>(
    load_home: impl FnOnce() -> std::io::Result<Option<H>>,
) -> Result<Value, MeterError> {
    let executable = find_codex().ok_or(MeterError::Unavailable)?;
    let home = load_home().map_err(|_| MeterError::Unavailable)?;
    fw_meters::read_codex_rate_limits_with_home(
        &executable,
        CODEX_TIMEOUT,
        home.as_ref().map(AsRef::as_ref),
    )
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
        cadence::cadence(meter["source"] == "language_server", interval)
    } else {
        interval.max(MIN_POLL_S)
    };
    now - at > 3.0 * every || at - now > FUTURE_SKEW_S
}

#[cfg(test)]
mod grace_tests;
#[cfg(test)]
mod tests;

include!("meters/grace.rs");
