use super::*;
use crate::storage::tests::temp_root;

const NOW: f64 = 1_796_421_600.0;
const FAKE_TOKEN: &str = "ya29.A0AfixtureFixtureFixtureFixtureFixture0123456789";

#[test]
fn both_agy_runs_disable_self_update_and_help_allows_a_cold_start() {
    assert!(HELP_TIMEOUT >= Duration::from_secs(30));
    let command = agy_command(Path::new("agy"));
    let disabled = command
        .get_envs()
        .any(|(key, value)| key == "AGY_CLI_DISABLE_AUTO_UPDATE" && value == Some("true".as_ref()));
    assert!(disabled);
}

#[test]
fn failure_names_the_stage_and_never_shows_a_secret() {
    let dir = temp_root("fw-agy-diagnostics");
    let exe = dir.join("agy.exe");
    std::fs::write(&exe, b"binary").unwrap();
    let stderr = StderrTail::default();
    stderr.push(b"starting\n\n");
    stderr.push(format!("Authorization: Bearer {FAKE_TOKEN}\n").as_bytes());
    stderr.push(format!("{{\"refresh_token\":\"{FAKE_TOKEN}\"}}\n").as_bytes());
    stderr.push(b"account someone@example.com\nquota server unreachable\n");
    let record = diagnostics::failure(&exe, "help", "cli_timeout", Instant::now(), &stderr);
    assert_eq!(record["stage"], "help");
    assert_eq!(record["error"], "cli_timeout");
    assert!(record["elapsed_ms"].is_u64());
    assert!(record["binary_mtime_epoch"].as_u64().unwrap() > 0);
    let tail = record["stderr_tail"].as_str().unwrap();
    assert!(tail.contains("quota server unreachable"), "{tail}");
    assert!(!tail.contains("ya29"), "{tail}");
    assert!(!tail.contains("Fixture0123456789"), "{tail}");
    assert!(!tail.contains("someone@example.com"), "{tail}");

    let missing = diagnostics::failure(
        &dir.join("gone.exe"),
        "usage",
        "meter unavailable",
        Instant::now(),
        &StderrTail::default(),
    );
    assert!(missing["binary_mtime_epoch"].is_null());
    assert_eq!(missing["stderr_tail"], "");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_token_cut_by_the_tail_limit_is_dropped_with_its_line() {
    let stderr = StderrTail::default();
    // The kept bytes start in the middle of this long line, after its token prefix.
    stderr.push(format!("token={FAKE_TOKEN}{}\n", "Z".repeat(4000)).as_bytes());
    stderr.push(b"last line of the run, long enough to push the token prefix out of the tail\n");
    let tail = stderr.redacted();
    assert_eq!(
        tail,
        "last line of the run, long enough to push the token prefix out of the tail"
    );
    // One endless line has no whole line to show.
    let endless = StderrTail::default();
    endless.push(&[b'x'; 10_000]);
    assert_eq!(endless.redacted(), "");
}

#[test]
fn bare_or_truncated_google_tokens_are_redacted() {
    for token in [
        FAKE_TOKEN,
        "ya29.a0Af",
        "1//0gFixture-Refresh_Token",
        "1//0g",
        r"1\/\/0gFixture",
        "1%2F%2F0gFixture",
    ] {
        let stderr = StderrTail::default();
        stderr.push(format!("refresh failed for {token}\nquota server unreachable").as_bytes());
        assert_eq!(
            stderr.redacted(),
            "refresh failed for <redacted> | quota server unreachable",
            "{token}"
        );
    }
}

#[test]
fn redaction_that_grows_the_text_keeps_its_end() {
    let stderr = StderrTail::default();
    // Every short path grows into a longer marker, past the size of the raw text.
    stderr.push("/a/b\n".repeat(700).as_bytes());
    stderr.push(b"quota server unreachable\n");
    let tail = stderr.redacted();
    assert!(tail.contains(fw_core::feedback_scrub::REDACTED), "{tail}");
    assert!(tail.ends_with("quota server unreachable"), "{tail}");
}

#[test]
fn a_new_run_forgets_the_last_failure() {
    // Neither path is absolute, so both runs stop before they start a process.
    let exe = Path::new("agy.exe");
    let mut cli = SystemCli::new(None);
    cli.diagnostics = Some(json!({"stage": "usage"}));
    assert_eq!(cli.help(exe), Err("cli_unavailable"));
    assert_eq!(cli.take_diagnostics(), None);
    cli.diagnostics = Some(json!({"stage": "help"}));
    assert!(cli.usage(exe, NOW).is_err());
    assert_eq!(cli.take_diagnostics(), None);
}

#[cfg(any(unix, windows))]
#[test]
fn a_timed_out_run_still_yields_its_stderr() {
    #[cfg(unix)]
    let command = {
        let mut command = Command::new("sh");
        command.args(["-c", "echo updating >&2; sleep 30"]);
        command
    };
    #[cfg(windows)]
    let command = {
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/c", "echo updating>&2& ping -n 31 127.0.0.1 >nul"]);
        command
    };
    let stderr = StderrTail::default();
    let result = command_output(
        command,
        Duration::from_secs(4),
        true,
        HELP_MAX_BYTES,
        &stderr,
    );
    assert_eq!(result, Err("cli_timeout"));
    assert_eq!(stderr.redacted(), "updating");
}

struct Failing;

impl Cli for Failing {
    fn help(&mut self, _: &Path) -> Result<(bool, String), &'static str> {
        Err("cli_timeout")
    }
    fn usage(&mut self, _: &Path, _: f64) -> Result<UsageReport, MeterError> {
        unreachable!()
    }
    fn take_diagnostics(&mut self) -> Option<Value> {
        Some(json!({"stage": "help"}))
    }
}

#[test]
fn diagnostics_reach_the_meter_entry_and_last_through_the_backoff() {
    let dir = temp_root("fw-agy-diagnostics-probe");
    let exe = dir.join("agy.exe");
    std::fs::write(&exe, b"binary").unwrap();
    let mut prober = Prober::new(Failing, None);
    // The third call falls inside the backoff and runs nothing.
    for at in [NOW, NOW + CLI_CADENCE_S, NOW + 2.0 * CLI_CADENCE_S] {
        let result = prober.collect(Some(&exe), at, None);
        assert_eq!(
            result,
            json!({"reason": "cli_timeout", "diagnostics": {"stage": "help"}})
        );
        let entry = meter_entry(&result, &Zone::get("America/Los_Angeles").unwrap());
        assert_eq!(entry["error"], "cli_timeout");
        assert_eq!(entry["diagnostics"]["stage"], "help");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
