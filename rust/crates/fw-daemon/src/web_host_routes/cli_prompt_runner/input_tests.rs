use super::*;

#[test]
fn interactive_gemini_has_no_default_silence_or_activity_deadline() {
    let started = Instant::now();
    let runner = StdCliPromptRunner {
        agy_timeout: resolve_cli_prompt_timeout(Duration::ZERO, None),
        ..StdCliPromptRunner::new()
    };
    let default = runner.output_timeout("gemini");
    assert_eq!(runner.output_timeout("agy"), default);
    assert!(!runner.output_timeout("codex").is_zero());
    assert_eq!(activity_deadline(started, default), None);
    let explicit = StdCliPromptRunner::new().with_timeout(Duration::from_secs(180));
    assert_eq!(explicit.output_timeout("agy"), Duration::from_secs(180));
    assert!(activity_deadline(started, explicit.output_timeout("agy")).is_some());
    assert!(activity_deadline(started, StdCliPromptRunner::for_scheduled().agy_timeout).is_some());
}

fn timeout(code: &'static str) -> PromptError {
    PromptError::Timeout(code.into())
}

#[test]
fn missing_stdin_does_not_take_ownership() {
    let result = write_input(None::<io::Sink>, "prompt".into(), &mut || panic!("no writer"));
    assert!(matches!(result, Err(PromptError::Backend(code)) if code == "cli_stdin_unavailable"));
}

#[test]
fn partial_write_then_broken_pipe_cannot_report_success() {
    struct ShortPipe(bool);
    impl Write for ShortPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Ok(1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let wait = || Some(("cli_timeout", Duration::from_secs(2)));
    let mut handed_off = false;
    let input = write_input(Some(ShortPipe(false)), "complete prompt".into(), &mut || {
        handed_off = true;
    }).unwrap();
    assert!(handed_off);
    assert!(matches!(confirm_input(input, wait, timeout),
        Err(PromptError::Backend(code)) if code == "cli_stdin_write_failed"));
    let input = write_input(Some(io::sink()), "complete prompt".into(), &mut || {}).unwrap();
    assert!(confirm_input(input, wait, timeout).is_ok());
}

#[test]
fn zero_exit_and_nonempty_output_do_not_hide_closed_stdin() {
    // The test harness prints help and exits without reading stdin. No provider runs.
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .arg("--help")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(!output.stdout.is_empty());
    let input = write_input(Some(stdin), "unread".into(), &mut || {}).unwrap();
    let wait = || Some(("cli_timeout", Duration::from_secs(2)));
    assert!(matches!(confirm_input(input, wait, timeout),
        Err(PromptError::Backend(code)) if code == "cli_stdin_write_failed"));
}

#[test]
fn input_confirmation_obeys_deadline_and_interrupt() {
    let (_tx, rx) = mpsc::sync_channel(1);
    assert!(matches!(confirm_input(rx, || None, timeout),
        Err(PromptError::Timeout(code)) if code == "cli_idle_timeout"));
    let cfg = WebHostConfig::new();
    let _active = cfg.begin_thread_prompt("interrupt").unwrap();
    assert_eq!(cfg.interrupt_thread_prompt("interrupt", None).status, 202);
    let (_tx, rx) = mpsc::sync_channel(1);
    assert!(matches!(confirm_input(rx, || None, timeout),
        Err(PromptError::InvalidInput(code)) if code == "prompt_interrupted"));
}
