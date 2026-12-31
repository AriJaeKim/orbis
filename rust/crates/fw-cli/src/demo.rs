//! `fleet-watch demo [--json] [--now ISO]`
//!
//! Zero-key, zero-disk-write synthetic Demo mode preview for OSS onboarding.
//! Every output is unmistakably badged as `DEMO MODE — Synthetic Data`.

use chrono::{DateTime, Duration, FixedOffset};
use serde_json::{Value, json};

use crate::{CLI_SCHEMA_VERSION, CliOutput, BINARY_NAME, has_json_flag, invalid_args, json_strict, ok_out, resolve_now, take_value};

pub const DEMO_SCHEMA: &str = "fleet-watch.demo/1";
pub const DEMO_BANNER: &str = "DEMO MODE — Synthetic Data";
pub const DEMO_NOTICE: &str =
    "Synthetic sample telemetry only — zero API keys required and nothing written to disk.";

const DEMO_INTERVAL_S: u64 = 30;
const DEMO_WEEKLY_PCT: f64 = 38.0;
const DEMO_SESSION_PCT: f64 = 24.0;
const DEMO_CLAUDE_PCT: u64 = 38;
const DEMO_CODEX_PCT: u64 = 21;
const DEMO_GEMINI_PCT: u64 = 14;
const DEMO_LOCAL_PCT: u64 = 0;
const DEMO_WINDOW_MIN: u64 = 300;
const DEMO_WEEKLY_RESET_HOURS: i64 = 96;
const DEMO_SESSION_RESET_HOURS: i64 = 3;

fn help() -> String {
    format!(
        "Usage: {BINARY_NAME} demo [--json] [--now ISO]\n\n\
         Preview Orbis with deterministic synthetic telemetry (zero API keys, zero disk writes).\n\
         Start the live demo daemon with: fw-daemon --run --demo"
    )
}

pub fn build_demo_payload(now: DateTime<FixedOffset>) -> Value {
    let now_iso = now.to_rfc3339();
    let weekly_reset = (now + Duration::hours(DEMO_WEEKLY_RESET_HOURS)).to_rfc3339();
    let session_reset = (now + Duration::hours(DEMO_SESSION_RESET_HOURS)).to_rfc3339();
    json!({
        "schema": DEMO_SCHEMA,
        "schema_version": CLI_SCHEMA_VERSION,
        "ok": true,
        "demo": true,
        "demo_mode": true,
        "synthetic": true,
        "mutates": false,
        "demo_banner": DEMO_BANNER,
        "demo_notice": DEMO_NOTICE,
        "snapshot_at": now_iso,
        "updated_at": now_iso,
        "interval_s": DEMO_INTERVAL_S,
        "level": "OK",
        "weekly_pct": DEMO_WEEKLY_PCT,
        "session_pct": DEMO_SESSION_PCT,
        "reset": weekly_reset,
        "meters": [
            {"id": "claude", "name": "Claude", "pct": DEMO_CLAUDE_PCT, "window_min": DEMO_WINDOW_MIN, "resets_at": session_reset, "demo": true, "synthetic": true, "api_key_required": false},
            {"id": "codex", "name": "Codex", "pct": DEMO_CODEX_PCT, "window_min": DEMO_WINDOW_MIN, "resets_at": session_reset, "demo": true, "synthetic": true, "api_key_required": false},
            {"id": "gemini", "name": "Gemini", "pct": DEMO_GEMINI_PCT, "window_min": DEMO_WINDOW_MIN, "resets_at": session_reset, "demo": true, "synthetic": true, "api_key_required": false},
            {"id": "local_llm", "name": "Local LLM", "pct": DEMO_LOCAL_PCT, "window_min": Value::Null, "resets_at": Value::Null, "demo": true, "synthetic": true, "api_key_required": false},
        ],
        "next_steps": [
            "Start demo daemon: fw-daemon --run --demo",
            "Preview local files without writing: fleet-watch doctor --dry-run",
            "Run preflight check: fleet-watch doctor",
        ],
    })
}

fn format_demo_text(payload: &Value) -> String {
    let mut lines = vec![
        format!("=== {DEMO_BANNER} ==="),
        DEMO_NOTICE.to_owned(),
        format!(
            "Pace: OK | weekly ~{:.1}% | session ~{:.1}%",
            DEMO_WEEKLY_PCT, DEMO_SESSION_PCT
        ),
        "Synthetic provider meters (no API keys used):".to_owned(),
    ];
    for meter in payload["meters"].as_array().into_iter().flatten() {
        let name = meter["name"].as_str().unwrap_or("unknown");
        let pct = meter["pct"].as_u64().unwrap_or(0);
        lines.push(format!("  [DEMO] {name:<10} {pct:>3}% used (synthetic)"));
    }
    lines.push("Next steps:".to_owned());
    lines.push("  - Start the demo daemon: fw-daemon --run --demo".to_owned());
    lines.push("  - Preview setup without touching disk: fleet-watch doctor --dry-run".to_owned());
    lines.push("  - Run preflight diagnostics: fleet-watch doctor".to_owned());
    lines.join("\n")
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut now_raw: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--now" => match take_value(args, &mut i, "--now") {
                Ok(v) => now_raw = Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "-h" | "--help" => return ok_out(help()),
            other => return invalid_args(&format!("unknown option for demo: {other}"), json_hint),
        }
        i += 1;
    }
    let now_dt = match resolve_now(now_raw.as_deref()) {
        Ok(dt) => dt,
        Err(e) => return invalid_args(&e, as_json),
    };
    let payload = build_demo_payload(now_dt);
    if as_json {
        let text = json_strict::to_pretty_sorted_ascii_json(&payload).unwrap_or_default();
        ok_out(text)
    } else {
        ok_out(format_demo_text(&payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EXIT_INVALID_ARGS, EXIT_OK};

    #[test]
    fn demo_json_is_deterministic_and_explicitly_labeled() {
        let args = vec!["--json".into(), "--now".into(), "2026-12-15T12:00:00Z".into()];
        let out = run(&args);
        assert_eq!(out.exit_code, EXIT_OK);
        let doc: Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(doc["demo_mode"], true);
        assert_eq!(doc["synthetic"], true);
        assert_eq!(doc["mutates"], false);
        assert_eq!(doc["demo_banner"], DEMO_BANNER);
        assert_eq!(doc["meters"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn demo_text_shows_unmistakable_banner() {
        let args = vec!["--now".into(), "2026-12-15T12:00:00Z".into()];
        let out = run(&args);
        assert_eq!(out.exit_code, EXIT_OK);
        assert!(out.stdout.contains(DEMO_BANNER));
        assert!(out.stdout.contains("[DEMO]"));
        assert!(out.stdout.contains("zero API keys"));
    }

    #[test]
    fn demo_rejects_unknown_flag() {
        let out = run(&["--bogus".into()]);
        assert_eq!(out.exit_code, EXIT_INVALID_ARGS);
    }
}
