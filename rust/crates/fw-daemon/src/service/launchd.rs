//! Per-state LaunchAgents. Installation registers for the next login. Only an
//! explicit start loads the job in the current graphical session.
use super::*;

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
    <string>--run</string>
    <string>--state-dir</string>
    <string>{dir}</string>{mode}
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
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
fn domain() -> String {
    // SAFETY: getuid takes no arguments and cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

fn bootout_ok(code: Option<i32>) -> bool {
    // ESRCH and launchd's "service not found" mean the job is already unloaded.
    matches!(code, Some(0 | 3 | 113))
}

#[cfg(target_os = "macos")]
pub(super) fn bootout(id: &str) -> io::Result<()> {
    let output = command("/bin/launchctl")
        .args(["bootout", &format!("{}/com.orbis.{id}", domain())])
        .output()?;
    if bootout_ok(output.status.code()) {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "launchctl bootout {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

#[cfg(target_os = "macos")]
pub(super) fn start(id: &str) -> io::Result<()> {
    let path = definition(id)?;
    verify_file_no_reparse(&path)?;
    bootout(id)?;
    checked(
        command("/bin/launchctl")
            .arg("bootstrap")
            .arg(domain())
            .arg(path),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
                "--run",
                "--state-dir",
                "/state/&lt;local&gt;",
                "--staging"
            ]
        );
        assert!(
            !plist("fleet-watch-abc", exe, dir, false)
                .unwrap()
                .contains("--staging")
        );
        assert!(plist("fleet-watch-abc", exe, Path::new("/bad\npath"), false).is_err());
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
