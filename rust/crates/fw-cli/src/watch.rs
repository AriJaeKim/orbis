//! `fw watch`: live terminal / NDJSON view over the same snapshots `status` and `pace` read.
//!
//! Each frame re-runs [`status::run_status`] and [`pace::run_pace`] against the skill dir, so the
//! watcher can never disagree with `fleet-watch status` / `fleet-watch pace`. Nothing is cached
//! between frames: a snapshot that goes missing or stale is reflected on the very next frame, and
//! unknown values keep the `?` / `unknown(...)` rendering of the underlying commands, never `0`.
//!
//! Exit codes: 0 after the last frame (a viewer exits 0 even when the snapshot is missing or
//! stale; the frame itself says so), 2 for invalid arguments.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use serde_json::{json, Value};

use crate::{
    compact, default_skill_dir, has_json_flag, invalid_args, ok_out, pace, resolve_now, status, take_value,
    CliOutput, BINARY_NAME, CLI_SCHEMA_VERSION, EXIT_OK,
};

/// Default seconds between frames.
pub const DEFAULT_INTERVAL_S: f64 = 2.0;
/// Upper bound on `--interval` (one day); keeps `Duration::from_secs_f64` far from overflow.
pub const MAX_INTERVAL_S: f64 = 86_400.0;

const CLEAR_SCREEN: &str = "\x1b[H\x1b[2J";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

/// Parsed `watch` options.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchOptions {
    pub once: bool,
    pub iterations: Option<u64>,
    pub interval_s: f64,
    pub json: bool,
    pub plain: bool,
    pub no_color: bool,
    pub skill_dir: Option<PathBuf>,
    pub now_raw: Option<String>,
}

enum Parsed {
    Help,
    Run(WatchOptions),
}

/// Validate a `--interval` value: finite, > 0 and at most [`MAX_INTERVAL_S`].
pub fn parse_interval(raw: &str) -> Result<f64, String> {
    let v: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("--interval must be a number of seconds, got '{raw}'"))?;
    if !v.is_finite() || v <= 0.0 {
        return Err(format!("--interval must be finite and > 0, got '{raw}'"));
    }
    if v > MAX_INTERVAL_S {
        return Err(format!("--interval must be at most {MAX_INTERVAL_S:.0} seconds, got '{raw}'"));
    }
    Ok(v)
}

fn parse_iterations(raw: &str) -> Result<u64, String> {
    match raw.trim().parse::<u64>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(format!("--iterations must be a positive integer, got '{raw}'")),
    }
}

fn parse_args(args: &[String]) -> Result<Parsed, String> {
    let mut opts = WatchOptions {
        once: false,
        iterations: None,
        interval_s: DEFAULT_INTERVAL_S,
        json: false,
        plain: false,
        no_color: false,
        skill_dir: None,
        now_raw: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--once" => opts.once = true,
            "--json" => opts.json = true,
            "--plain" => opts.plain = true,
            "--no-color" => opts.no_color = true,
            "--iterations" => opts.iterations = Some(parse_iterations(take_value(args, &mut i, "--iterations")?)?),
            "--interval" => opts.interval_s = parse_interval(take_value(args, &mut i, "--interval")?)?,
            "--skill-dir" => opts.skill_dir = Some(PathBuf::from(take_value(args, &mut i, "--skill-dir")?)),
            "--now" => opts.now_raw = Some(take_value(args, &mut i, "--now")?.to_owned()),
            "-h" | "--help" => return Ok(Parsed::Help),
            other => return Err(format!("unknown option for watch: {other}")),
        }
        i += 1;
    }
    if opts.once && opts.iterations.is_some() {
        return Err("--once and --iterations cannot be combined".to_owned());
    }
    Ok(Parsed::Run(opts))
}

fn help_text() -> String {
    format!(
        "Usage: {BINARY_NAME} watch [--once | --iterations N] [--interval SECS] [--json] [--no-color | --plain] [--skill-dir DIR] [--now ISO]\n\n\
         Live view of the saved watcher snapshot (status) and advisory provider pacing (pace).\n\
         --once          render one frame and exit 0\n\
         --iterations N  render N frames, then exit 0\n\
         --interval S    seconds between frames (default {DEFAULT_INTERVAL_S}; finite, > 0, at most {MAX_INTERVAL_S:.0})\n\
         --json          NDJSON: one minified JSON snapshot per line (never colored)\n\
         --no-color      no ANSI colors (the screen is still cleared on a terminal)\n\
         --plain         no ANSI at all and no screen clearing; frames are separated by a rule\n\
         --now ISO       fixed clock for deterministic frames (ISO 8601 with UTC offset)\n\
         Without --once/--iterations it runs until interrupted. Unknown values show as '?', never 0.\n\
         Exit codes: 0 done (even if the snapshot is missing or stale), 2 invalid arguments."
    )
}

/// Build one frame: `(ndjson document, text body)`.
pub fn build_frame(dir: &std::path::Path, now: DateTime<FixedOffset>, frame: u64) -> (Value, String) {
    let st = status::run_status(dir, now, false);
    let pc = pace::run_pace(dir, now);
    let stale = st.json_output.get("watcher").and_then(Value::as_str) != Some("running");
    let now_text = now.format("%Y-%m-%dT%H:%M:%S%:z").to_string();

    let mut text = format!("Fleet Watch live | frame {frame} | {now_text}\n");
    if stale {
        text.push_str("! Snapshot is missing, stale or unknown: figures may be out of date (? = unknown, never 0)\n");
    }
    text.push_str(st.text_output.trim_end_matches('\n'));
    text.push('\n');
    text.push_str("Pace:\n");
    if pc.exit_code == EXIT_OK {
        for line in pc.text_output.trim_end_matches('\n').lines() {
            text.push_str("  ");
            text.push_str(line);
            text.push('\n');
        }
    } else {
        let reason = pc.json_output.get("error").and_then(Value::as_str).unwrap_or("unknown");
        text.push_str(&format!("  Pace unavailable ({reason})\n"));
    }

    // Same verdict as `fleet-watch status` / `pace` exiting 0 (status omits "ok" when healthy).
    let ok = st.exit_code == EXIT_OK && pc.exit_code == EXIT_OK;
    let doc = json!({
        "schema_version": CLI_SCHEMA_VERSION,
        "type": "watch_frame",
        "frame": frame,
        "now": now_text,
        "ok": ok,
        "stale": stale,
        "status": st.json_output,
        "pace": pc.json_output,
    });
    (doc, text)
}

fn color_enabled(opts: &WatchOptions, tty: bool) -> bool {
    tty && !opts.json
        && !opts.plain
        && !opts.no_color
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// Run the watch loop, writing frames to `out`. `sleeper` is called between frames (never after
/// the last one). Returns a [`CliOutput`] holding only help / argument errors; frames go to `out`.
/// With `bounded_only`, a run without `--once`/`--iterations` is rejected (buffered callers).
pub fn run_watch(
    args: &[String],
    out: &mut dyn Write,
    tty: bool,
    bounded_only: bool,
    sleeper: &mut dyn FnMut(Duration),
) -> CliOutput {
    let json_hint = has_json_flag(args);
    let opts = match parse_args(args) {
        Ok(Parsed::Help) => return ok_out(help_text()),
        Ok(Parsed::Run(o)) => o,
        Err(e) => return invalid_args(&e, json_hint),
    };
    let now_fixed = match opts.now_raw.as_deref() {
        Some(raw) => match resolve_now(Some(raw)) {
            Ok(dt) => Some(dt),
            Err(e) => return invalid_args(&e, opts.json),
        },
        None => None,
    };
    let limit = if opts.once { Some(1) } else { opts.iterations };
    if limit.is_none() && bounded_only {
        return invalid_args("watch without --once or --iterations needs the streaming entry point", opts.json);
    }
    let dir = opts.skill_dir.clone().unwrap_or_else(default_skill_dir);
    let color = color_enabled(&opts, tty);
    let clear = tty && !opts.json && !opts.plain && !opts.once;

    let mut frame = 1u64;
    loop {
        let now = match now_fixed {
            Some(dt) => dt,
            None => resolve_now(None).unwrap_or_default(),
        };
        let (doc, text) = build_frame(&dir, now, frame);
        let mut chunk = String::new();
        if opts.json {
            chunk.push_str(&compact::json_line(&crate::output::envelope("watch", EXIT_OK, doc, "")));
            chunk.push('\n');
        } else {
            if clear {
                chunk.push_str(CLEAR_SCREEN);
            } else if frame > 1 {
                chunk.push_str("----\n");
            }
            if color {
                if let Some((head, rest)) = text.split_once('\n') {
                    chunk.push_str(&format!("{BOLD}{head}{RESET}\n{rest}"));
                } else {
                    chunk.push_str(&text);
                }
            } else {
                chunk.push_str(&text);
            }
        }
        if out.write_all(chunk.as_bytes()).and_then(|()| out.flush()).is_err() {
            // Closed pipe (e.g. `| head`): stop quietly.
            break;
        }
        if limit.is_some_and(|n| frame >= n) {
            break;
        }
        sleeper(Duration::from_secs_f64(opts.interval_s));
        frame += 1;
    }
    CliOutput { exit_code: EXIT_OK, stdout: String::new(), stderr: String::new() }
}

/// Real entry point: streams to `out`, sleeping for real between frames.
pub fn run_streaming(args: &[String], out: &mut dyn Write) -> CliOutput {
    let tty = std::io::stdout().is_terminal();
    run_watch(args, out, tty, false, &mut std::thread::sleep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    fn opts(v: &[&str]) -> Result<WatchOptions, String> {
        match parse_args(&s(v))? {
            Parsed::Run(o) => Ok(o),
            Parsed::Help => Err("help".to_owned()),
        }
    }

    #[test]
    fn defaults() {
        let o = opts(&[]).unwrap();
        assert_eq!(o.interval_s, 2.0);
        assert!(!o.once && !o.json && !o.plain && !o.no_color);
        assert_eq!(o.iterations, None);
    }

    #[test]
    fn interval_validation() {
        for bad in ["0", "-1", "nan", "inf", "-inf", "abc", "", "86401", "1e400"] {
            assert!(parse_interval(bad).is_err(), "{bad} should be rejected");
        }
        assert_eq!(parse_interval("0.5").unwrap(), 0.5);
        assert_eq!(parse_interval(" 86400 ").unwrap(), 86_400.0);
    }

    #[test]
    fn iterations_validation() {
        for bad in ["0", "-2", "1.5", "x", ""] {
            assert!(opts(&["--iterations", bad]).is_err(), "{bad}");
        }
        assert_eq!(opts(&["--iterations", "3"]).unwrap().iterations, Some(3));
        assert!(opts(&["--iterations"]).is_err());
        assert!(opts(&["--once", "--iterations", "2"]).is_err());
        assert!(opts(&["--bogus"]).is_err());
    }

    #[test]
    fn bounded_only_rejects_unbounded() {
        let mut out = Vec::new();
        let r = run_watch(&s(&["--plain"]), &mut out, false, true, &mut |_| {});
        assert_eq!(r.exit_code, 2);
        assert!(out.is_empty());
    }

    #[test]
    fn sleeps_between_frames_only() {
        let dir = std::env::temp_dir().join("fw-watch-unit-nonexistent-dir");
        let mut slept = Vec::new();
        let mut out = Vec::new();
        let args = s(&["--iterations", "3", "--interval", "0.25", "--plain", "--skill-dir", dir.to_str().unwrap(),
            "--now", "2026-12-04T17:00:00Z"]);
        let r = run_watch(&args, &mut out, false, false, &mut |d| slept.push(d));
        assert_eq!(r.exit_code, 0);
        assert_eq!(slept, vec![Duration::from_millis(250); 2]);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches("----\n").count(), 2);
        assert!(text.contains("frame 3"));
    }
}
