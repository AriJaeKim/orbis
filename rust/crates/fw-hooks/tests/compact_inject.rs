//! Compact context injection: formatting and byte savings, session dedup, UTF-8 byte cap,
//! config fallbacks and fail-open behavior. Fixtures are synthetic (no real paths or secrets).

use fw_hooks::inject::{
    self, cap_utf8, compact_line, compact_lines, dedup, line_hash, InjectConfig,
    COMPACT_DEFAULT_MAX_BYTES, DEFAULT_DEDUP_TTL_S, LEGACY_MAX_BYTES, MIN_MAX_BYTES,
    TRUNCATION_MARK,
};
use fw_hooks::usage_hook as uh;
use serde_json::{json, Value};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const NOW: f64 = 1_800_000_000.0;
const LOCK_WAIT: Duration = Duration::from_secs(1);
static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

const VERBOSE_PACE: &str = "USAGE PACE Sat 11:21 | weekly ~39.5% (even-pace ceiling 13.3%) left 87.1M = 1.5 full windows, reset Fri 13:00 (from the meter) | session (5h) 10:20-15:20 (end from the meter) ~11% of 58.4M (reading 11:00; window 20% elapsed) left 51.9M | OK: session has room; weekly OVER even pace by 26.1 pts: slow down, 100% before the reset is a failure";
const COMPACT_PACE: &str = "PACE Sat 11:21|wk ~39.5% (even 13.3%) left 87.1M = 1.5 win, reset Fri 13:00|5h 10:20-15:20 ~11% of 58.4M (reading 11:00; 20% elapsed) left 51.9M|OK: room; wk OVER by 26.1 pts: slow down";
const VERBOSE_DOWN: &str = "usage daemon is not running (last update 08:00); start it: fw-daemon --start; if it stays down, run: fleet-watch doctor --json";
const NOMINAL: &str = "PACE 5h 11.0% wk 39.5% even 13.3%";
const COMPACT_DOWN: &str = "usage daemon down (last update 08:00); start: fw-daemon --start; check: fleet-watch doctor --json";
const VERBOSE_UPDATE: &str = "USAGE UPDATE | v2.0 ready (tell the user; apply only after they say yes, with: install the verified platform release)";
const COMPACT_UPDATE: &str =
    "USAGE UPDATE|v2.0 ready (ask user; on yes: install the verified platform release)";

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..100 {
            let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let p = base.join(format!("fw-inject-{prefix}-{pid}-{nanos:08x}-{seq}"));
            if fs::create_dir(&p).is_ok() {
                return Self { path: p };
            }
        }
        panic!("could not create temp dir");
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Skill dir with a fresh status.json carrying `pace_line` and an update notice.
fn skill_with_status(prefix: &str) -> TempDir {
    let dir = TempDir::new(prefix);
    let daemon = dir.path().join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    fs::write(
        daemon.join("status.json"),
        serde_json::to_string(&json!({
            "updated_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "pace_line": VERBOSE_PACE,
            "update": {"available": true, "message": "v2.0 ready"}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(daemon.join("events.jsonl"), b"").unwrap();
    dir
}

/// Real clock: the fixture's `updated_at` is written from it, so the status is always fresh
/// for both `compute` (explicit clock) and `run_io_cfg` (real clock).
fn status_now() -> f64 {
    chrono::Utc::now().timestamp() as f64 + 1.0
}

fn append_event(skill: &Path, line: &str) {
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(skill.join("daemon").join("events.jsonl"))
        .unwrap();
    let row = json!({"kind": "callout", "line": line}).to_string();
    f.write_all(row.as_bytes()).unwrap();
    f.write_all(b"\n").unwrap();
}

fn compute(skill: &Path, sid: &str, now: f64, cfg: &InjectConfig) -> String {
    let mut out = Vec::new();
    uh::run_io_with_clock(
        skill,
        json!({"session_id":sid}).to_string().as_bytes(),
        &mut out,
        cfg,
        || now,
        LOCK_WAIT,
    );
    if out.is_empty() {
        String::new()
    } else {
        context_of(&out)
    }
}

fn hook_stdout(skill: &Path, sid: &str, cfg: &InjectConfig) -> Vec<u8> {
    let input = format!(r#"{{"session_id":"{sid}","hook_event_name":"UserPromptSubmit"}}"#);
    let mut out = Vec::new();
    uh::run_io_cfg(skill, Cursor::new(input.into_bytes()), &mut out, cfg);
    out
}

fn context_of(stdout: &[u8]) -> String {
    let doc: Value = serde_json::from_slice(stdout).unwrap();
    doc["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn shim_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fw-hook-shim"))
}

fn run_shim(args: &[&str], stdin_bytes: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
    let mut child = Command::new(shim_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fw-hook-shim");
    {
        let mut s = child.stdin.take().unwrap();
        let _ = s.write_all(stdin_bytes);
    }
    let out = child.wait_with_output().expect("wait fw-hook-shim");
    (out.status.code().unwrap_or(-1), out.stdout, out.stderr)
}

// ---------------------------------------------------------------------------
// 1. Compact formatting and exact byte reduction
// ---------------------------------------------------------------------------

#[test]
fn compact_pace_line_exact_text_and_byte_reduction() {
    assert_eq!(compact_line(VERBOSE_PACE), COMPACT_PACE);
    assert_eq!(VERBOSE_PACE.len(), 340);
    assert_eq!(COMPACT_PACE.len(), 185);
    assert_eq!(VERBOSE_PACE.len() - COMPACT_PACE.len(), 155);
    // Every number and time in the verbose line survives compaction.
    for datum in [
        "Sat 11:21",
        "39.5%",
        "13.3%",
        "87.1M",
        "1.5",
        "Fri 13:00",
        "10:20-15:20",
        "11%",
        "58.4M",
        "11:00",
        "20%",
        "51.9M",
        "26.1",
    ] {
        assert!(COMPACT_PACE.contains(datum), "lost {datum}");
    }
}

#[test]
fn compact_usage_hook_messages_exact_text_and_byte_reduction() {
    assert_eq!(compact_line(VERBOSE_DOWN), COMPACT_DOWN);
    assert_eq!((VERBOSE_DOWN.len(), COMPACT_DOWN.len()), (126, 97));
    assert_eq!(compact_line(VERBOSE_UPDATE), COMPACT_UPDATE);
    assert_eq!((VERBOSE_UPDATE.len(), COMPACT_UPDATE.len()), (117, 81));
    assert_eq!(
        compact_line("(3 more usage events not shown; see daemon/events.jsonl)"),
        "(3 more usage events hidden: daemon/events.jsonl)"
    );
    assert_eq!(
        compact_line("usage daemon error: rate limited"),
        "daemon error: rate limited"
    );
}

#[test]
fn compact_keeps_safety_instructions_verbatim_and_is_idempotent() {
    let stop = "STOP: session at 95%+: TaskStop running workflows now (resume them from cache after 15:20); launch nothing; agents die at 100%";
    let hold =
        "HOLD: session at 85%+: launch no new workflow before 15:20; let running ones finish";
    assert_eq!(compact_line(stop), stop);
    assert_eq!(compact_line(hold), hold);
    for line in [VERBOSE_PACE, VERBOSE_DOWN, VERBOSE_UPDATE] {
        let once = compact_line(line);
        assert_eq!(compact_line(&once), once);
    }
}

#[test]
fn compact_lines_drops_padding_blank_lines_and_repeats() {
    let raw = ["  alert   one  ", "", "   ", "alert one", "alert two"];
    assert_eq!(compact_lines(&raw), vec!["alert one", "alert two"]);
}

#[test]
fn end_to_end_first_look_compact_saves_bytes_vs_legacy() {
    let legacy_dir = skill_with_status("legacy");
    let compact_dir = skill_with_status("compact");
    let now = status_now();

    let legacy = compute(legacy_dir.path(), "s", now, &InjectConfig::default());
    let compact = compute(
        compact_dir.path(),
        "s",
        now,
        &InjectConfig::compact_defaults(),
    );
    let legacy_expected = format!(
        "{NOMINAL}\nUSAGE UPDATE | v2.0 ready (tell the user; apply only after they say yes, with: {})",
        "install the verified platform release"
    );
    assert_eq!(legacy, legacy_expected);
    assert_eq!(compact, format!("{NOMINAL}\n{COMPACT_UPDATE}"));
    assert!(legacy.lines().next().unwrap().len() <= 64);

    // Whole hook stdout (envelope + newline), fresh sessions on both sides.
    let legacy_out = hook_stdout(legacy_dir.path(), "s2", &InjectConfig::default());
    let compact_out = hook_stdout(compact_dir.path(), "s2", &InjectConfig::compact_defaults());
    assert_eq!(context_of(&legacy_out), legacy_expected);
    assert!(compact_out.len() < legacy_out.len());
    assert_eq!(context_of(&compact_out), compact);
    assert!(compact_out.ends_with(b"}\n"));
    assert!(compact_out.starts_with(br#"{"hookSpecificOutput":{"hookEventName":"#));
}

#[test]
fn preview_matches_delivery_without_advancing_state() {
    let dir = skill_with_status("parity");
    let now = status_now();
    let via_clock = uh::compute_with_clock(dir.path(), "a", || now, LOCK_WAIT);
    assert!(!dir.path().join("daemon/hook_seen.json").exists());
    let via_cfg = compute(dir.path(), "a", now, &InjectConfig::default());
    assert_eq!(via_clock, via_cfg);
    assert!(via_cfg.contains(NOMINAL));
    // Legacy mode writes no dedup state.
    let seen = fs::read_to_string(dir.path().join("daemon").join("hook_seen.json")).unwrap();
    assert!(
        !seen.contains(&format!("\"{}\"", inject::STATE_KEY)),
        "{seen}"
    );
}

// ---------------------------------------------------------------------------
// 2. Session dedup
// ---------------------------------------------------------------------------

fn lines(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn dedup_identical_state_is_a_no_op() {
    let state = lines(&["a", "b"]);
    let (first, saved) = dedup(&state, None, NOW, DEFAULT_DEDUP_TTL_S);
    assert_eq!(first, state);
    let saved = saved.expect("first injection saves state");
    assert_eq!(saved["h"], json!([line_hash("a"), line_hash("b")]));
    assert_eq!(saved["at"], json!(NOW));

    let (again, none) = dedup(&state, Some(&saved), NOW + 60.0, DEFAULT_DEDUP_TTL_S);
    assert!(again.is_empty());
    assert!(none.is_none(), "nothing injected -> state untouched");
}

#[test]
fn dedup_changed_state_emits_only_the_delta() {
    let (_, saved) = dedup(&lines(&["a", "b"]), None, NOW, DEFAULT_DEDUP_TTL_S);
    let saved = saved.unwrap();
    let (delta, next) = dedup(
        &lines(&["a", "c"]),
        Some(&saved),
        NOW + 1.0,
        DEFAULT_DEDUP_TTL_S,
    );
    assert_eq!(delta, lines(&["c"]));
    let next = next.unwrap();
    assert_eq!(next["h"], json!([line_hash("a"), line_hash("c")]));
}

#[test]
fn dedup_reinjects_after_ttl_on_bad_state_and_with_zero_ttl() {
    let state = lines(&["a"]);
    let (_, saved) = dedup(&state, None, NOW, DEFAULT_DEDUP_TTL_S);
    let saved = saved.unwrap();
    let (expired, _) = dedup(
        &state,
        Some(&saved),
        NOW + DEFAULT_DEDUP_TTL_S,
        DEFAULT_DEDUP_TTL_S,
    );
    assert_eq!(expired, state);
    let (future, _) = dedup(&state, Some(&saved), NOW - 1.0, DEFAULT_DEDUP_TTL_S);
    assert_eq!(future, state, "a saved time in the future is not trusted");
    let (zero, _) = dedup(&state, Some(&saved), NOW + 1.0, 0.0);
    assert_eq!(zero, state);
    for bad in [
        json!("x"),
        json!({"h": "a"}),
        json!({"h": [], "at": "now"}),
        json!(null),
    ] {
        let (out, _) = dedup(&state, Some(&bad), NOW, DEFAULT_DEDUP_TTL_S);
        assert_eq!(out, state, "malformed state {bad} fails open");
    }
}

#[test]
fn dedup_state_is_bounded() {
    let many: Vec<String> = (0..inject::MAX_STATE_HASHES + 10)
        .map(|i| format!("l{i}"))
        .collect();
    let (_, saved) = dedup(&many, None, NOW, DEFAULT_DEDUP_TTL_S);
    assert_eq!(
        saved.unwrap()["h"].as_array().unwrap().len(),
        inject::MAX_STATE_HASHES
    );
}

#[test]
fn compact_session_start_replays_context_without_rewinding_events() {
    let dir = skill_with_status("refresh");
    let skill = dir.path();
    let cfg = InjectConfig::compact_defaults();
    let first = context_of(&hook_stdout(skill, "s", &cfg));
    assert!(!first.is_empty());
    assert_eq!(context_of(&hook_stdout(skill, "other", &cfg)), first);
    append_event(skill, "weekly crossed 50%");
    assert_eq!(
        context_of(&hook_stdout(skill, "s", &cfg)),
        "weekly crossed 50%"
    );
    let mut out = Vec::new();
    uh::run_io_cfg(
        skill,
        &br#"{"session_id":"s","hook_event_name":"SessionStart","source":"compact"}"#[..],
        &mut out,
        &cfg,
    );
    assert_eq!(context_of(&out), first);
    assert!(hook_stdout(skill, "s", &cfg).is_empty());
}

#[test]
fn zero_dedup_ttl_does_not_reemit_pace_on_prompt_submit() {
    let dir = skill_with_status("zero-ttl-no-reemit");
    let skill = dir.path();
    let mut cfg = InjectConfig::compact_defaults();
    cfg.dedup_ttl_s = 0.0;
    let first = context_of(&hook_stdout(skill, "s", &cfg));
    assert!(!first.is_empty());
    assert!(
        hook_stdout(skill, "s", &cfg).is_empty(),
        "dedup_ttl_s=0 must not force pace re-emission on ordinary UserPromptSubmit"
    );
}

#[test]
fn end_to_end_dedup_suppresses_repeated_event_and_emits_new_one() {
    let dir = skill_with_status("dedup");
    let skill = dir.path();
    let now = status_now();
    let cfg = InjectConfig::compact_defaults();
    let legacy = InjectConfig::default();

    // First look: pace + update, then nothing new.
    assert!(!compute(skill, "c", now, &cfg).is_empty());
    assert!(!compute(skill, "l", now, &legacy).is_empty());
    assert_eq!(compute(skill, "c", now + 1.0, &cfg), "");

    // A threshold alert is injected once ...
    append_event(skill, "weekly crossed 50%");
    assert_eq!(compute(skill, "c", now + 2.0, &cfg), "weekly crossed 50%");
    assert_eq!(
        compute(skill, "l", now + 2.0, &legacy),
        "weekly crossed 50%"
    );

    // ... the identical alert re-logged is dropped in compact mode (legacy repeats it) ...
    append_event(skill, "weekly   crossed 50%");
    assert_eq!(compute(skill, "c", now + 3.0, &cfg), "");
    assert_eq!(
        compute(skill, "l", now + 3.0, &legacy),
        "weekly   crossed 50%"
    );

    // ... a changed alert is emitted alone.
    append_event(skill, "weekly   crossed 50%");
    append_event(skill, "weekly crossed 60%");
    assert_eq!(compute(skill, "c", now + 4.0, &cfg), "weekly crossed 60%");

    // Dedup state is stored in this session's hook_seen.json entry.
    let seen: Value =
        serde_json::from_slice(&fs::read(skill.join("daemon").join("hook_seen.json")).unwrap())
            .unwrap();
    let sessions = seen["sessions"].as_object().unwrap();
    assert_eq!(sessions.len(), 2);
    let st = sessions
        .values()
        .find_map(|s| s.get(inject::STATE_KEY))
        .unwrap();
    assert_eq!(
        st["h"],
        json!([
            line_hash("weekly crossed 50%"),
            line_hash("weekly crossed 60%")
        ])
    );
    assert!(sessions
        .values()
        .any(|s| s.get(inject::STATE_KEY).is_none()));

    // With dedup off, compaction still runs and repeats are kept.
    let no_dedup = InjectConfig {
        dedup: false,
        ..cfg
    };
    append_event(skill, "weekly crossed 60%");
    assert_eq!(
        compute(skill, "c", now + 5.0, &no_dedup),
        "weekly crossed 60%"
    );
}

// ---------------------------------------------------------------------------
// 3. UTF-8-safe byte cap
// ---------------------------------------------------------------------------

#[test]
fn cap_utf8_never_splits_characters_and_never_exceeds_the_cap() {
    let text = "ascii é € 😀 mixed 中文 text 😀😀 end";
    for max in 0..=text.len() + 4 {
        let out = cap_utf8(text, max);
        assert!(
            out.len() <= max || out == text,
            "max {max}: {} bytes",
            out.len()
        );
        if text.len() <= max {
            assert_eq!(out, text);
            continue;
        }
        // Valid UTF-8 by construction (String); the body must be a char-aligned prefix.
        let body = out.strip_suffix(TRUNCATION_MARK).unwrap_or(&out);
        assert!(text.starts_with(body), "max {max}: {out:?}");
        if max >= TRUNCATION_MARK.len() {
            assert!(out.ends_with(TRUNCATION_MARK), "max {max}: {out:?}");
        }
    }
    assert_eq!(cap_utf8("😀", 2), "");
    assert_eq!(cap_utf8("😀", 3), "…");
    assert_eq!(cap_utf8("😀😀", 6), "…");
    assert_eq!(cap_utf8("😀😀", 7), "😀…");
}

#[test]
fn hook_output_is_capped_in_legacy_and_compact_modes() {
    let dir = skill_with_status("cap");
    let skill = dir.path();
    // Seed and read with the same real clock. A future cursor is untrusted.
    hook_stdout(skill, "big", &InjectConfig::default());
    hook_stdout(skill, "big-c", &InjectConfig::compact_defaults());
    // Five 3000-byte multi-byte alerts: 15 kB of context without a cap.
    for i in 0..5 {
        append_event(skill, &format!("{i}{}", "€".repeat(1000)));
    }
    for (sid, cfg, cap) in [
        ("big", InjectConfig::default(), LEGACY_MAX_BYTES),
        (
            "big-c",
            InjectConfig::compact_defaults(),
            COMPACT_DEFAULT_MAX_BYTES,
        ),
        (
            "big-c2",
            InjectConfig {
                max_bytes: MIN_MAX_BYTES,
                ..InjectConfig::compact_defaults()
            },
            MIN_MAX_BYTES,
        ),
    ] {
        if sid == "big-c2" {
            // A fresh session sees only the first-look summary; still capped.
            let ctx = context_of(&hook_stdout(skill, sid, &cfg));
            assert!(
                ctx.len() <= cap && ctx.ends_with(TRUNCATION_MARK),
                "{sid}: {ctx}"
            );
            continue;
        }
        let wire = hook_stdout(skill, sid, &cfg);
        assert!(wire.len() <= inject::TURN_ONE_HOOK_BUDGET_BYTES);
        let ctx = context_of(&wire);
        assert!(ctx.len() <= cap, "{sid}: {} > {cap}", ctx.len());
        assert!(wire.len() > 1000 && ctx.starts_with('0'), "{sid}");
        assert!(ctx.ends_with(TRUNCATION_MARK), "{sid}");
    }
}

// ---------------------------------------------------------------------------
// 4. Config: defaults, validation, fail-open fallbacks
// ---------------------------------------------------------------------------

#[test]
fn config_defaults_validation_and_force_flag() {
    assert_eq!(
        InjectConfig::from_value(None, false),
        InjectConfig::default()
    );
    assert_eq!(
        InjectConfig::from_value(None, true),
        InjectConfig::compact_defaults()
    );
    assert_eq!(
        InjectConfig::from_value(Some(&json!({"enabled": true})), false),
        InjectConfig::compact_defaults()
    );
    let custom = InjectConfig::from_value(
        Some(&json!({"enabled": true, "dedup": false, "dedup_ttl_s": 120, "max_bytes": 512})),
        false,
    );
    assert_eq!(
        custom,
        InjectConfig {
            compact: true,
            dedup: false,
            dedup_ttl_s: 120.0,
            max_bytes: 512
        }
    );
    // Mistyped / out-of-range values fall back to defaults.
    let bad = InjectConfig::from_value(
        Some(&json!({"enabled": "yes", "dedup": 1, "dedup_ttl_s": -1, "max_bytes": 1})),
        false,
    );
    assert_eq!(bad, InjectConfig::default());
    let too_big = InjectConfig::from_value(
        Some(&json!({"enabled": true, "max_bytes": LEGACY_MAX_BYTES + 1, "dedup_ttl_s": 1e12})),
        false,
    );
    assert_eq!(too_big, InjectConfig::compact_defaults());
    // dedup cannot turn on without compaction.
    assert!(!InjectConfig::from_value(Some(&json!({"dedup": true})), false).dedup);
    assert_eq!(
        InjectConfig::from_value(Some(&json!("on")), false),
        InjectConfig::default()
    );
}

#[test]
fn config_file_load_and_malformed_fallback() {
    let dir = TempDir::new("cfg");
    let cfg_path = dir.path().join("config.json");
    assert_eq!(
        InjectConfig::load(dir.path(), false),
        InjectConfig::default()
    );
    fs::write(
        &cfg_path,
        r#"{"hook_compact":{"enabled":true,"max_bytes":256}}"#,
    )
    .unwrap();
    assert_eq!(
        InjectConfig::load(dir.path(), false),
        InjectConfig {
            max_bytes: 256,
            ..InjectConfig::compact_defaults()
        }
    );
    for broken in [
        &b"{not json"[..],
        b"[]",
        b"{\"hook_compact\":{},\"hook_compact\":{}}",
        b"\xff\xfe",
    ] {
        fs::write(&cfg_path, broken).unwrap();
        assert_eq!(
            InjectConfig::load(dir.path(), false),
            InjectConfig::default()
        );
        assert_eq!(
            InjectConfig::load(dir.path(), true),
            InjectConfig::compact_defaults()
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Binary: CLI flag, fail-open, other modules reject --compact
// ---------------------------------------------------------------------------

#[test]
fn binary_compact_flag_config_and_fail_open() {
    let dir = skill_with_status("bin");
    let skill = dir.path().to_str().unwrap();
    let input = br#"{"session_id":"bin-1","hook_event_name":"UserPromptSubmit"}"#;

    let (code, out, err) = run_shim(
        &["--module", "usage_hook", "--skill-dir", skill, "--compact"],
        input,
    );
    assert_eq!(code, 0);
    assert!(err.is_empty());
    let ctx = context_of(&out);
    assert!(ctx.starts_with("PACE "), "{ctx}");
    assert!(!ctx.contains("(from the meter)"));

    // Same session, unchanged state: nothing injected, nothing printed.
    let (code, out, err) = run_shim(
        &["--module", "usage_hook", "--skill-dir", skill, "--compact"],
        input,
    );
    assert_eq!((code, out.len(), err.len()), (0, 0, 0));

    // Config turns compaction on without the flag.
    fs::write(
        dir.path().join("config.json"),
        r#"{"hook_compact":{"enabled":true}}"#,
    )
    .unwrap();
    let (code, out, _) = run_shim(
        &["--module", "usage_hook", "--skill-dir", skill],
        br#"{"session_id":"bin-2","hook_event_name":"SessionStart"}"#,
    );
    assert_eq!(code, 0);
    assert!(!context_of(&out).contains("USAGE PACE"));

    // Malformed config and stdin cannot establish a trusted delivery.
    fs::write(dir.path().join("config.json"), b"{broken").unwrap();
    let (code, out, err) = run_shim(
        &["--module", "usage_hook", "--skill-dir", skill],
        b"\xff{garbage",
    );
    assert_eq!(code, 0);
    assert!(err.is_empty());
    assert!(out.is_empty());

    // Non-context events print nothing.
    let (code, out, _) = run_shim(
        &["--module", "usage_hook", "--skill-dir", skill, "--compact"],
        br#"{"session_id":"bin-3","hook_event_name":"Stop"}"#,
    );
    assert_eq!((code, out.len()), (0, 0));
}

#[test]
fn binary_rejects_compact_for_other_modules() {
    let dir = TempDir::new("bin-rej");
    let skill = dir.path().to_str().unwrap();
    // usage_statusline accepts --compact (see tests/compact_statusline.rs).
    let (code, out, _) = run_shim(
        &[
            "--module",
            "dispatch_gate_hook",
            "--skill-dir",
            skill,
            "--compact",
        ],
        b"{}",
    );
    assert_eq!((code, out.len()), (2, 0));
}
