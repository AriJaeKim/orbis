#[cfg(windows)]
use fw_core::windows_host::system_tool;
use crate::{
    live_status,
    storage::{
        atomic, ensure_dir_no_reparse, invalid, lock, regular_exists_no_follow, remove_if_present,
        verify_dir_no_reparse, verify_file_no_reparse,
    },
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::Path,
    process::{Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    AlreadyRunning,
    Ready,
    PendingHeartbeat,
    Failed,
}
#[derive(Debug, Serialize)]
pub struct Start {
    pub ok: bool,
    pub action: &'static str,
    pub outcome: Outcome,
    pub daemon: Value,
    pub error: Option<String>,
}
impl Start {
    fn new(outcome: Outcome, status: Option<Value>, error: Option<String>) -> Self {
        let running = matches!(outcome, Outcome::Ready | Outcome::AlreadyRunning);
        let s = status.unwrap_or(Value::Null);
        Self {
            ok: outcome != Outcome::Failed,
            action: "start",
            outcome,
            daemon: json!({"running":running,"fresh":running,"status_updated_at":s["updated_at"],"pid":s["pid"],"pace_line":s["pace_line"]}),
            error,
        }
    }
    pub fn failed(e: impl ToString) -> Self {
        Self::new(Outcome::Failed, None, Some(e.to_string()))
    }
}
fn control(dir: &Path) -> io::Result<crate::storage::FileLock> {
    ensure_dir_no_reparse(dir)?;
    lock(&dir.join("service-control.lock"))?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "another service operation is in progress",
        )
    })
}

fn command(exe: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = fw_core::child_env::command(exe, fw_core::child_env::Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    c
}

#[cfg(any(windows, target_os = "linux"))]
fn checked(cmd: &mut Command) -> io::Result<()> {
    let output = cmd.output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "service manager returned {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn name(dir: &Path) -> io::Result<String> {
    verify_dir_no_reparse(dir)?;
    let path = fs::canonicalize(dir)?;
    let hash = Sha256::digest(path.as_os_str().as_encoded_bytes());
    Ok(format!("fleet-watch-{}", hex::encode(&hash[..12])))
}

#[cfg(any(target_os = "linux", test))]
fn unit_arg(path: &Path) -> io::Result<String> {
    let s = path
        .to_str()
        .ok_or_else(|| invalid("unit path must be UTF-8"))?;
    if s.chars().any(char::is_control) {
        return Err(invalid("control character in unit path"));
    }
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    ))
}

#[cfg(any(target_os = "linux", test))]
fn unit_text(exe: &Path, dir: &Path, staging: bool) -> io::Result<String> {
    // The daemon, a child of the supervisor, sends the notifications: `NotifyAccess=all`.
    Ok(format!(
        "[Unit]\nDescription=Fleet Watch headless daemon\n\
         [Service]\nType=notify\nNotifyAccess=all\nTimeoutStartSec=120\nWatchdogSec={}s\nExecStart={} --supervise --state-dir {}{}\nRestart=on-failure\nRestartSec=5\nRestartPreventExitStatus={}\n\
         [Install]\nWantedBy=default.target\n",
        notify::WATCHDOG_SEC,
        unit_arg(exe)?,
        unit_arg(dir)?,
        mode_arg(staging),
        crate::runtime::EXIT_ALREADY_RUNNING,
    ))
}

/// Appended to the registered command line, which always uses `--state-dir` before it.
#[cfg(any(windows, target_os = "linux", test))]
fn mode_arg(staging: bool) -> &'static str {
    if staging { " --staging" } else { "" }
}

#[cfg(any(windows, test))]
fn valid_user_sid(user_sid: &str) -> bool {
    user_sid.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('-')
                .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
    })
}

#[cfg(any(windows, test))]
fn task_xml(exe: &Path, dir: &Path, user_sid: &str, staging: bool) -> io::Result<String> {
    if !valid_user_sid(user_sid) {
        return Err(invalid("invalid task owner SID"));
    }
    fn normalize(p: &Path) -> io::Result<String> {
        let s = p
            .to_str()
            .ok_or_else(|| invalid("task path must be Unicode"))?;
        if s.chars().any(|c| c.is_control() || c == '"') {
            return Err(invalid("invalid task path"));
        }
        Ok(if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else {
            s.strip_prefix(r"\\?\").unwrap_or(s).to_owned()
        })
    }
    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    let exe_cmd = xml_escape(&normalize(exe)?);
    let mut dir_arg = normalize(dir)?;
    let trailing_bs = dir_arg.bytes().rev().take_while(|&b| b == b'\\').count();
    dir_arg.extend(std::iter::repeat_n('\\', trailing_bs));
    let dir_arg = xml_escape(&dir_arg);
    let mode = mode_arg(staging);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user_sid}</UserId></LogonTrigger></Triggers>
<Principals><Principal id="Owner"><UserId>{user_sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><StartWhenAvailable>true</StartWhenAvailable><Hidden>true</Hidden><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><RestartOnFailure><Interval>PT1M</Interval><Count>999</Count></RestartOnFailure></Settings>
<Actions Context="Owner"><Exec><Command>{exe_cmd}</Command><Arguments>--supervise --state-dir "{dir_arg}"{mode}</Arguments></Exec></Actions></Task>"#
    ))
}

#[cfg(any(windows, test))]
fn create_task_args(id: &str, definition: &Path) -> Vec<std::ffi::OsString> {
    vec![
        "/Create".into(),
        "/F".into(),
        "/TN".into(),
        id.into(),
        "/XML".into(),
        definition.as_os_str().into(),
    ]
}

#[cfg(windows)]
fn scheduler() -> io::Result<Command> {
    Ok(command(system_tool("schtasks.exe")?))
}

#[cfg(any(target_os = "macos", test))]
mod launchd;

/// Explicit per-user registration. Registration does not start the service.
pub fn install(dir: &Path, runner: &Path, staging: bool) -> io::Result<()> {
    let _control = control(dir)?;
    verify_dir_no_reparse(dir)?;
    verify_file_no_reparse(runner)?;
    let dir = dir.canonicalize()?;
    let runner = runner.canonicalize()?;
    let id = name(&dir)?;
    #[cfg(windows)]
    {
        let output = command(system_tool("whoami.exe")?)
            .args(["/user", "/fo", "csv", "/nh"])
            .output()?;
        let row = String::from_utf8_lossy(&output.stdout);
        let sid = row
            .trim()
            .rsplit(',')
            .next()
            .unwrap_or("")
            .trim_matches('"');
        if !output.status.success() {
            return Err(io::Error::other("cannot identify task owner"));
        }
        let xml = task_xml(&runner, &dir, sid, staging)?;
        let bytes: Vec<_> = std::iter::once(0xfeff)
            .chain(xml.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let definition = dir.join("task.xml");
        atomic(&definition, &bytes, None)?;
        checked(scheduler()?.args(create_task_args(&id, &definition)))?;
    }
    #[cfg(target_os = "linux")]
    {
        let unit = unit_text(&runner, &dir, staging)?;
        let definition = dir.join(format!("{id}.service"));
        atomic(&definition, unit.as_bytes(), None)?;
        checked(
            command("systemctl")
                .args(["--user", "enable"])
                .arg(definition),
        )?;
        checked(command("systemctl").args(["--user", "daemon-reload"]))?;
    }
    #[cfg(target_os = "macos")]
    launchd::install(&id, &runner, &dir, staging)?;
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (&runner, &id, staging);
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "service registration is unavailable on this platform",
        ));
    }
    #[allow(unreachable_code)]
    atomic(
        &dir.join("service.json"),
        &serde_json::to_vec(&json!({"name":id}))?,
        None,
    )
}

#[cfg(windows)]
mod windows_child;
type ExitReceiver = std::sync::mpsc::Receiver<io::Result<ExitStatus>>;

pub(crate) fn run_child_args(dir: &Path, staging: bool) -> Vec<std::ffi::OsString> {
    let mut args = vec![
        std::ffi::OsString::from(if cfg!(windows) {
            "--background-run"
        } else {
            "--run"
        }),
        std::ffi::OsString::from("--state-dir"),
        dir.as_os_str().to_os_string(),
    ];
    if staging {
        args.push(std::ffi::OsString::from("--staging"));
    }
    args
}

fn launch(
    dir: &Path,
    runner: &Path,
    detached: bool,
    staging: bool,
) -> io::Result<Option<ExitReceiver>> {
    verify_dir_no_reparse(dir)?;
    #[allow(unused_variables)]
    if !detached && let Some(id) = registration(dir)? {
        #[cfg(windows)]
        {
            checked(scheduler()?.args(["/Change", "/TN", &id, "/Enable"]))?;
            checked(scheduler()?.args(["/Run", "/TN", &id]))?;
        }
        #[cfg(target_os = "linux")]
        {
            verify_dir_no_reparse(dir)?;
            checked(
                command("systemctl")
                    .args(["--user", "enable"])
                    .arg(dir.canonicalize()?.join(format!("{id}.service"))),
            )?;
            checked(command("systemctl").args(["--user", "start", &format!("{id}.service")]))?;
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        return Err(io::ErrorKind::Unsupported.into());
        #[cfg(target_os = "macos")]
        launchd::start(&id)?;
        #[allow(unreachable_code)]
        return Ok(None);
    }
    #[cfg(windows)]
    let mut child = windows_child::spawn(runner, dir, staging)?;
    #[cfg(unix)]
    let mut child = {
        use std::{os::unix::process::CommandExt, process::Stdio};
        verify_file_no_reparse(runner)?;
        // The daemon itself: it keeps the full environment, as on Windows.
        Command::new(runner)
            .process_group(0)
            .args(run_child_args(dir, staging))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?
    };
    let (send, recv) = std::sync::mpsc::sync_channel(1);
    // A long-lived GUI must reap its detached children.
    thread::spawn(move || {
        let _ = send.send(child.wait());
    });
    Ok(Some(recv))
}

pub mod boot_readiness;
pub(crate) mod notify;
pub mod relaunch;
pub mod restart_request;
pub mod slots;
pub mod supervisor;
pub(crate) mod tuf_trust;

/// Opt-in, read-only probe of boot/logout survival for the registered unit (Linux only; unknown
/// elsewhere). `Ok(None)` means no registration. Independent of current runtime health.
pub fn linux_boot_readiness(dir: &Path) -> io::Result<Option<boot_readiness::LinuxBootReadiness>> {
    Ok(registration(dir)?.map(|id| boot_readiness::probe_live(&format!("{id}.service"))))
}

fn registration(dir: &Path) -> io::Result<Option<String>> {
    verify_dir_no_reparse(dir)?;
    let path = dir.join("service.json");
    if !regular_exists_no_follow(&path)? {
        return Ok(None);
    }
    let id = name(dir)?;
    let receipt: Value = serde_json::from_slice(&crate::storage::read(&path, 1024)?)?;
    if receipt["name"].as_str() != Some(&id) {
        return Err(invalid(
            "registration belongs to a different state directory",
        ));
    }
    Ok(Some(id))
}

/// Shared by the JSON CLI and desktop service controls. A lock alone is pending.
pub fn start(dir: &Path, runner: &Path, detached: bool, staging: bool, wait: Duration) -> Start {
    match start_inner(dir, runner, detached, staging, wait) {
        Ok(result) => result,
        Err(e) => Start::failed(e),
    }
}
fn start_inner(
    dir: &Path,
    runner: &Path,
    detached: bool,
    staging: bool,
    wait: Duration,
) -> io::Result<Start> {
    let _control = control(dir)?;
    remove_if_present(&dir.join(STOP_MARKER_FILE))?;
    let held = lock(&dir.join("daemon.lock"))?.is_none();
    let child = if held {
        None
    } else {
        launch(dir, runner, detached, staging)?
    };
    let until = Instant::now() + wait;
    loop {
        if let Ok(status) = live_status(dir) {
            return Ok(Start::new(
                if held {
                    Outcome::AlreadyRunning
                } else {
                    Outcome::Ready
                },
                Some(status),
                None,
            ));
        }
        if let Some(rx) = &child
            && let Ok(result) = rx.try_recv()
        {
            let exit = result?;
            if !exit.success() || lock(&dir.join("daemon.lock"))?.is_some() {
                return Err(io::Error::other(format!(
                    "runner exited {exit} before heartbeat"
                )));
            }
        }
        if Instant::now() >= until {
            if lock(&dir.join("daemon.lock"))?.is_some() {
                return Err(io::Error::other("daemon did not take its lock"));
            }
            return Ok(Start::new(Outcome::PendingHeartbeat, None, None));
        }
        thread::sleep(Duration::from_millis(40));
    }
}

/// Marker file `stop` writes into the state directory.
pub(crate) const STOP_MARKER_FILE: &str = "stopped.json";

/// What a foreground `--run` found about the `--stop` marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunGate {
    /// No marker: run normally.
    Clear,
    /// A person at a terminal asked to run, so the old `--stop` marker was removed.
    Resumed,
    /// A supervisor or background run must keep honoring `--stop`; do not start.
    BlockedByStopMarker,
}

/// Decides whether `--run` may start after `--stop`.
///
/// `interactive` means a person launched the run from a terminal, which is as explicit as
/// `--start`, so the marker is cleared. Task Scheduler, systemd, launchd and the desktop
/// app are not terminals and keep honoring the marker. A marker whose daemon still holds
/// its lock is left alone: that daemon is still shutting down.
pub fn gate_run_after_stop(dir: &Path, interactive: bool) -> io::Result<RunGate> {
    let marker = dir.join(STOP_MARKER_FILE);
    if !regular_exists_no_follow(&marker)? {
        return Ok(RunGate::Clear);
    }
    if !interactive {
        return Ok(RunGate::BlockedByStopMarker);
    }
    let _control = control(dir)?;
    if lock(&dir.join("daemon.lock"))?.is_none() {
        return Ok(RunGate::BlockedByStopMarker);
    }
    remove_if_present(&marker)?;
    Ok(RunGate::Resumed)
}

/// The marker survives logon, reboot and duplicate starts. Only an explicit start, or a
/// `--run` from a terminal, clears it.
pub fn stop(dir: &Path, wait: Duration) -> io::Result<()> {
    let _control = control(dir)?;
    atomic(
        &dir.join(STOP_MARKER_FILE),
        &serde_json::to_vec(&json!({"by":"fw-daemon --stop","written":chrono::Utc::now()}))?,
        None,
    )?;
    let until = Instant::now() + wait;
    // A `--start` right after this must not meet a supervisor that is still ending.
    while lock(&dir.join("daemon.lock"))?.is_none() || supervisor::running(dir)? {
        if Instant::now() >= until {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "stop requested; the daemon or its supervisor still holds its lock",
            ));
        }
        thread::sleep(Duration::from_millis(30));
    }
    #[allow(unused_variables)]
    if let Some(id) = registration(dir)? {
        #[cfg(windows)]
        checked(scheduler()?.args(["/Change", "/TN", &id, "/Disable"]))?;
        #[cfg(target_os = "macos")]
        launchd::stop(&id)?;
        #[cfg(target_os = "linux")]
        checked(command("systemctl").args([
            "--user",
            "disable",
            "--now",
            &format!("{id}.service"),
        ]))?;
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
            assert!(unit.contains(&format!("ExecStart={exec}{mode}\n")), "{unit}");
            let task = task_xml(exe, dir, "S-1-5-18", staging).unwrap();
            assert!(task.contains(&format!("{arguments}{mode}</Arguments>")), "{task}");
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
        assert!(marker.is_file(), "a supervised run must not clear the marker");

        assert_eq!(gate_run_after_stop(&dir, true).unwrap(), RunGate::Resumed);
        assert!(!marker.exists(), "a terminal run resumes after --stop");
        assert_eq!(gate_run_after_stop(&dir, true).unwrap(), RunGate::Clear);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn foreground_run_keeps_the_marker_while_the_stopped_daemon_still_holds_its_lock() {
        let dir = temp_root("fw-run-after-stop-held");
        atomic(&dir.join(STOP_MARKER_FILE), b"{}", None).unwrap();
        let held = lock(&dir.join("daemon.lock")).unwrap().expect("daemon lock");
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
        let _ = start(&dir, &dir.join("missing-runner"), true, false, Duration::from_millis(50));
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
}
