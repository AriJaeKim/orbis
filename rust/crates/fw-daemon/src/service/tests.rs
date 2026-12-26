use super::*;
use crate::storage::tests::{RedirectGuard, temp_root};
use std::ffi::OsString;

#[test]
fn run_child_args_includes_staging_only_when_enabled() {
    let dir = Path::new("/tmp/usage-ledger/daemon/staging");
    let expected_run = if cfg!(windows) {
        "--background-run"
    } else {
        "--run"
    };

    let prod_args = run_child_args(dir, false);
    assert_eq!(
        prod_args,
        vec![
            OsString::from(expected_run),
            OsString::from("--state-dir"),
            dir.as_os_str().to_os_string(),
        ]
    );

    let staging_args = run_child_args(dir, true);
    assert_eq!(
        staging_args,
        vec![
            OsString::from(expected_run),
            OsString::from("--state-dir"),
            dir.as_os_str().to_os_string(),
            OsString::from("--staging"),
        ]
    );
}

#[test]
fn scheduled_task_is_user_scoped_headless_and_has_no_runtime_limit() {
    let xml = task_xml(
        Path::new(r"C:\Fleet & Watch\fw-daemon.exe"),
        Path::new(r"C:\Fleet & Watch\data"),
        "S-1-5-21-1",
        false,
    )
    .unwrap();
    assert!(xml.contains(r"<Command>C:\Fleet &amp; Watch\fw-daemon.exe</Command>"));
    assert!(xml.contains(r#"--state-dir "C:\Fleet &amp; Watch\data""#));
    assert_eq!(xml.matches("<UserId>S-1-5-21-1</UserId>").count(), 2);
    assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
    assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
}

#[test]
fn scheduled_task_doubles_trailing_backslashes_validates_sid_and_uses_force() {
    let root_xml = task_xml(
        Path::new(r"\\?\C:\Fleet Watch\fw-daemon.exe"),
        Path::new(r"\\?\C:\"),
        "S-1-5-18",
        false,
    )
    .unwrap();
    assert!(root_xml.contains(r"<Command>C:\Fleet Watch\fw-daemon.exe</Command>"));
    assert!(root_xml.contains(r#"--supervise --state-dir "C:\\""#));

    let double_bs_xml = task_xml(
        Path::new(r"C:\bin\fw-daemon.exe"),
        Path::new(r"C:\Fleet & Watch\data\\"),
        "S-1-5-21-3623811015-1001",
        false,
    )
    .unwrap();
    assert!(double_bs_xml.contains(r#"--state-dir "C:\Fleet &amp; Watch\data\\\\""#));

    let unc_xml = task_xml(
        Path::new(r"\\?\UNC\srv\share\fw-daemon.exe"),
        Path::new(r"\\?\UNC\srv\share\"),
        "S-1-5-21-1",
        false,
    )
    .unwrap();
    assert!(unc_xml.contains(r"<Command>\\srv\share\fw-daemon.exe</Command>"));
    assert!(unc_xml.contains(r#"--state-dir "\\srv\share\\""#));

    for bad_sid in [
        "",
        "S-1-",
        "S-1----",
        "S-1-5-",
        "S-1--5",
        "S-1-5--21",
        "S-1-5-abc",
        "S-2-5-21-1",
    ] {
        assert!(
            task_xml(
                Path::new(r"C:\fw-daemon.exe"),
                Path::new(r"C:\state"),
                bad_sid,
                false,
            )
            .is_err(),
            "expected invalid SID to fail: {bad_sid:?}"
        );
    }

    let args = create_task_args("fleet-watch-1234", Path::new(r"C:\state\task.xml"));
    let strings: Vec<_> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        strings,
        vec![
            "/Create",
            "/F",
            "/TN",
            "fleet-watch-1234",
            "/XML",
            r"C:\state\task.xml",
        ]
    );
}

#[test]
fn systemd_unit_uses_plain_exec_start_and_escapes_dollar_and_percent() {
    let unit = unit_text(
        Path::new(r#"/opt/fw $HOME/${USER}/bin/%u/a"b\c/fw-daemon"#),
        Path::new("/home/example-user/state with %n and $VAR and ${X}"),
        false,
    )
    .unwrap();
    let exec_line = unit
        .lines()
        .find(|l| l.starts_with("ExecStart="))
        .expect("missing ExecStart line");
    assert!(
        exec_line.starts_with("ExecStart=\"/"),
        "ExecStart must start with quoted absolute path without leading ':' inside quotes: {exec_line}"
    );
    assert!(!exec_line.contains("ExecStart=\":"));
    assert_eq!(
        exec_line,
        r#"ExecStart="/opt/fw $$HOME/$${USER}/bin/%%u/a\"b\\c/fw-daemon" --supervise --state-dir "/home/example-user/state with %%n and $$VAR and $${X}""#
    );
    assert!(unit_arg(Path::new("/bad\npath")).is_err());
}

#[test]
fn every_registration_keeps_the_staging_flag() {
    let (exe, dir) = (Path::new("/opt/fw-daemon"), Path::new("/state"));
    let exec = r#""/opt/fw-daemon" --supervise --state-dir "/state""#;
    let arguments = r#"<Arguments>--supervise --state-dir "/state""#;
    for (staging, mode) in [(true, " --staging"), (false, "")] {
        let unit = unit_text(exe, dir, staging).unwrap();
        assert!(
            unit.contains(&format!("ExecStart={exec}{mode}\n")),
            "{unit}"
        );
        let task = task_xml(exe, dir, "S-1-5-18", staging).unwrap();
        assert!(
            task.contains(&format!("{arguments}{mode}</Arguments>")),
            "{task}"
        );
    }
}

#[test]
fn systemd_unit_waits_for_readiness_and_never_restarts_a_duplicate() {
    let unit = unit_text(Path::new("/fw-daemon"), Path::new("/state"), false).unwrap();
    for line in [
        "Type=notify",
        "NotifyAccess=all",
        "TimeoutStartSec=120",
        "WatchdogSec=30s",
        "Restart=on-failure",
        "RestartPreventExitStatus=75",
    ] {
        assert!(unit.lines().any(|l| l == line), "missing {line}: {unit}");
    }
}

#[test]
fn foreground_run_after_stop_clears_the_marker_but_supervised_runs_keep_it() {
    let dir = temp_root("fw-run-after-stop");
    let marker = dir.join(STOP_MARKER_FILE);
    assert_eq!(gate_run_after_stop(&dir, true).unwrap(), RunGate::Clear);

    stop(&dir, Duration::from_secs(1)).unwrap();
    assert!(marker.is_file(), "--stop must leave its marker");
    // Task Scheduler, systemd, launchd and the desktop app are not terminals.
    assert_eq!(
        gate_run_after_stop(&dir, false).unwrap(),
        RunGate::BlockedByStopMarker
    );
    assert!(
        marker.is_file(),
        "a supervised run must not clear the marker"
    );

    assert_eq!(gate_run_after_stop(&dir, true).unwrap(), RunGate::Resumed);
    assert!(!marker.exists(), "a terminal run resumes after --stop");
    assert_eq!(gate_run_after_stop(&dir, true).unwrap(), RunGate::Clear);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn foreground_run_keeps_the_marker_while_the_stopped_daemon_still_holds_its_lock() {
    let dir = temp_root("fw-run-after-stop-held");
    atomic(&dir.join(STOP_MARKER_FILE), b"{}", None).unwrap();
    let held = lock(&dir.join("daemon.lock"))
        .unwrap()
        .expect("daemon lock");
    assert_eq!(
        gate_run_after_stop(&dir, true).unwrap(),
        RunGate::BlockedByStopMarker
    );
    assert!(dir.join(STOP_MARKER_FILE).is_file());
    drop(held);
    assert_eq!(gate_run_after_stop(&dir, true).unwrap(), RunGate::Resumed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn start_still_clears_the_stop_marker() {
    let dir = temp_root("fw-start-clears-marker");
    let marker = dir.join(STOP_MARKER_FILE);
    atomic(&marker, b"{}", None).unwrap();
    // Not detached, no registration, bogus runner: start removes the marker before launching.
    let _ = start(
        &dir,
        &dir.join("missing-runner"),
        true,
        false,
        Duration::from_millis(50),
    );
    assert!(!marker.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn registration_fails_closed_on_redirect_dangling_link_or_dir() {
    let root = temp_root("fw-service-reg");
    assert_eq!(registration(&root).unwrap(), None);

    let receipt = root.join("service.json");
    fs::create_dir(&receipt).unwrap();
    assert!(registration(&root).is_err());
    fs::remove_dir(&receipt).unwrap();

    let target = root.join("target-dir");
    fs::create_dir(&target).unwrap();
    let _guard = RedirectGuard::new(receipt.clone(), &target);
    assert!(registration(&root).is_err());
    fs::remove_dir(&target).unwrap();
    assert!(registration(&root).is_err());
    drop(_guard);

    let _ = fs::remove_dir_all(&root);
}
