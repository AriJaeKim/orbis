//! Per-state LaunchAgents. Installation registers for the next login. Only an
//! explicit start loads the job in the current graphical session.
use super::*;

/// Shortest time between two starts of the job.
const THROTTLE_INTERVAL_SEC: u32 = 10;
/// Time between `SIGTERM` and `SIGKILL`. The supervisor gives the daemon 20 s of it.
const EXIT_TIMEOUT_SEC: u32 = 30;

fn plist(id: &str, runner: &Path, dir: &Path, staging: bool) -> io::Result<String> {
    fn escape(path: &Path) -> io::Result<String> {
        let s = path
            .to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or_else(|| invalid("invalid LaunchAgent path"))?;
        Ok(s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"))
    }
    let runner = escape(runner)?;
    let dir = escape(dir)?;
    let mode = if staging {
        "<string>--staging</string>"
    } else {
        ""
    };
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Label</key><string>com.orbis.{id}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{runner}</string>
    <string>--supervise</string>
    <string>--state-dir</string>
    <string>{dir}</string>{mode}
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>{THROTTLE_INTERVAL_SEC}</integer>
  <key>ExitTimeOut</key><integer>{EXIT_TIMEOUT_SEC}</integer>
</dict>
</plist>
"#
    ))
}

#[cfg(target_os = "macos")]
fn definition(id: &str) -> io::Result<std::path::PathBuf> {
    let home = std::env::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| invalid("missing absolute home directory"))?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("com.orbis.{id}.plist")))
}

#[cfg(target_os = "macos")]
pub(super) fn install(id: &str, runner: &Path, dir: &Path, staging: bool) -> io::Result<()> {
    let path = definition(id)?;
    let text = plist(id, runner, dir, staging)?;
    ensure_dir_no_reparse(path.parent().expect("LaunchAgents directory"))?;
    atomic(&path, text.as_bytes(), None)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code, reason = "reads the user ID through libc")]
fn domain() -> String {
    // SAFETY: getuid takes no arguments and cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

fn bootout_ok(code: Option<i32>) -> bool {
    // ESRCH and launchd's "service not found" mean the job is already unloaded.
    matches!(code, Some(0 | 3 | 113))
}

const LAUNCHCTL_BOOTSTRAP_MAX_ATTEMPTS: usize = 5;
const LAUNCHCTL_BOOTSTRAP_RETRY_DELAY: Duration = Duration::from_millis(200);

enum Action<'a> {
    Start(&'a Path),
    Stop,
}

#[cfg(target_os = "macos")]
fn run(cmd: &mut Command) -> io::Result<(Option<i32>, String)> {
    let output = cmd.output()?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

fn change_state(
    domain: &str,
    id: &str,
    action: Action<'_>,
    mut run: impl FnMut(&mut Command) -> io::Result<(Option<i32>, String)>,
    mut sleep: impl FnMut(Duration),
) -> io::Result<()> {
    let target = format!("{domain}/com.orbis.{id}");
    let mut control = |verb: &str| {
        let (code, stderr) = run(command("/bin/launchctl").args([verb, &target]))?;
        let ok = match verb {
            "bootout" => bootout_ok(code),
            "enable" => code.is_some() && stderr.to_ascii_lowercase().ends_with("already enabled"),
            "disable" => {
                code.is_some() && stderr.to_ascii_lowercase().ends_with("already disabled")
            }
            _ => false,
        };
        if code == Some(0) || ok {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "launchctl {verb} {code:?}: {stderr}"
            )))
        }
    };
    let Action::Start(path) = action else {
        // Persist the override before unloading the current RunAtLoad job.
        control("disable")?;
        return control("bootout");
    };
    control("bootout")?;
    control("enable")?;
    let mut bootstrap = command("/bin/launchctl");
    bootstrap.args(["bootstrap", domain]).arg(path);
    let (mut code, mut stderr) = run(&mut bootstrap)?;
    // launchd can still be tearing down the previous job after bootout.
    for _ in 1..LAUNCHCTL_BOOTSTRAP_MAX_ATTEMPTS {
        if code != Some(5) {
            break;
        }
        sleep(LAUNCHCTL_BOOTSTRAP_RETRY_DELAY);
        (code, stderr) = run(&mut bootstrap)?;
    }
    if code == Some(0) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "launchctl bootstrap {code:?}: {stderr}"
        )))
    }
}

#[cfg(target_os = "macos")]
pub(super) fn stop(id: &str) -> io::Result<()> {
    change_state(&domain(), id, Action::Stop, run, thread::sleep)
}

#[cfg(target_os = "macos")]
pub(super) fn start(id: &str) -> io::Result<()> {
    let path = definition(id)?;
    verify_file_no_reparse(&path)?;
    change_state(&domain(), id, Action::Start(&path), run, thread::sleep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(cmd: &Command) -> Vec<String> {
        assert_eq!(cmd.get_program(), "/bin/launchctl");
        cmd.get_args()
            .map(|a| a.to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn launch_agent_preserves_arguments_and_mode() {
        let exe = Path::new("/Applications/Orbis & Tools/fw-daemon");
        let dir = Path::new("/state/<local>");
        let text = plist("fleet-watch-abc", exe, dir, true).unwrap();
        let args: Vec<_> = text
            .split("<array>")
            .nth(1)
            .unwrap()
            .split("</array>")
            .next()
            .unwrap()
            .split("<string>")
            .skip(1)
            .map(|s| s.split("</string>").next().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "/Applications/Orbis &amp; Tools/fw-daemon",
                "--supervise",
                "--state-dir",
                "/state/&lt;local&gt;",
                "--staging"
            ]
        );
        assert!(text.contains("<key>ThrottleInterval</key><integer>10</integer>"));
        assert!(text.contains("<key>ExitTimeOut</key><integer>30</integer>"));
        assert!(
            !plist("fleet-watch-abc", exe, dir, false)
                .unwrap()
                .contains("--staging")
        );
        assert!(plist("fleet-watch-abc", exe, Path::new("/bad\npath"), false).is_err());
    }

    #[test]
    fn stop_disables_then_unloads_even_when_already_disabled() {
        let mut calls = Vec::new();
        change_state(
            "gui/501",
            "test",
            Action::Stop,
            |cmd| {
                calls.push(args(cmd));
                Ok(if calls.len() == 1 {
                    (Some(1), "Service already disabled".into())
                } else {
                    (Some(113), String::new())
                })
            },
            |_| panic!("stop must not retry"),
        )
        .unwrap();
        assert_eq!(
            calls,
            [
                ["disable", "gui/501/com.orbis.test"],
                ["bootout", "gui/501/com.orbis.test"],
            ]
        );
    }

    #[test]
    fn start_enables_before_bootstrap_and_retries_only_bootstrap() {
        let mut calls = Vec::new();
        let mut delays = Vec::new();
        let path = Path::new("/Launch Agents/test.plist");
        change_state(
            "gui/501",
            "test",
            Action::Start(path),
            |cmd| {
                calls.push(args(cmd));
                Ok(match calls.len() {
                    1 => (Some(3), String::new()),
                    2 => (Some(1), "Service already enabled".into()),
                    3 => (Some(5), "Input/output error".into()),
                    _ => (Some(0), String::new()),
                })
            },
            |delay| delays.push(delay),
        )
        .unwrap();
        assert_eq!(calls[0], ["bootout", "gui/501/com.orbis.test"]);
        assert_eq!(calls[1], ["enable", "gui/501/com.orbis.test"]);
        assert_eq!(
            calls[2],
            ["bootstrap", "gui/501", "/Launch Agents/test.plist"]
        );
        assert_eq!(calls[3], calls[2]);
        assert_eq!(calls.len(), 4);
        assert_eq!(delays, [LAUNCHCTL_BOOTSTRAP_RETRY_DELAY]);
    }

    #[test]
    fn launchctl_failures_are_bounded_and_propagated() {
        for (verb, code, attempts) in [
            ("disable", 5, 1),
            ("bootout", 5, 1),
            ("enable", 5, 1),
            ("bootstrap", 13, 1),
            ("bootstrap", 5, LAUNCHCTL_BOOTSTRAP_MAX_ATTEMPTS),
        ] {
            let mut failed = 0;
            let mut delays = 0;
            let action = if verb == "disable" {
                Action::Stop
            } else {
                Action::Start(Path::new("test.plist"))
            };
            let err = change_state(
                "gui/501",
                "test",
                action,
                |cmd| {
                    if cmd.get_args().next().unwrap() == verb {
                        failed += 1;
                        Ok((Some(code), "failure".into()))
                    } else {
                        assert_eq!(failed, 0);
                        Ok((Some(0), String::new()))
                    }
                },
                |_| delays += 1,
            )
            .unwrap_err();
            assert!(err.to_string().contains(verb));
            assert_eq!(failed, attempts);
            assert_eq!(delays, attempts - 1);
        }
    }

    #[test]
    fn bootout_only_tolerates_absent_jobs() {
        for code in [0, 3, 113] {
            assert!(bootout_ok(Some(code)));
        }
        for code in [None, Some(1), Some(5), Some(13)] {
            assert!(!bootout_ok(code));
        }
    }
}
