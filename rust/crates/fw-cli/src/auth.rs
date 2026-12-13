//! Local-only owner administration. Passwords never enter argv or environment.
#![forbid(unsafe_code)]
use crate::{invalid_args, ok_out, CliOutput};
use fw_daemon::auth_store;
use std::{
    io::{self, BufRead, IsTerminal, Read},
    path::PathBuf,
};
const USAGE:&str="Usage: fleet-watch auth status | init [--username NAME] | reset-password | disable [--state-dir DIR]\nPipe one UTF-8 password line to init or reset-password. Save the returned recovery codes privately.";
const DEFAULT_USERNAME: &str = "owner";
const LINE_END_BYTES: usize = 2;
fn password() -> io::Result<String> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(io::Error::other(
            "Use redirected stdin to avoid echoing the password",
        ));
    }
    let mut line = String::new();
    stdin
        .lock()
        .take((auth_store::MAX_PASSWORD_BYTES + LINE_END_BYTES) as u64)
        .read_line(&mut line)?;
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(line)
}
fn execute(args: &[String]) -> io::Result<String> {
    let (args, root) = match args {
        [rest @ .., flag, path] if flag == "--state-dir" && !path.is_empty() => {
            (rest, PathBuf::from(path))
        }
        _ => (
            args,
            crate::default_skill_dir().join(fw_core::skill_dir::DAEMON_STATE_SUBDIR),
        ),
    };
    let codes = match args {
        [cmd] if cmd == "status" => {
            return Ok(if auth_store::enabled(&root)? {
                "enabled"
            } else {
                "disabled"
            }
            .into())
        }
        [cmd] if cmd == "disable" => {
            auth_store::disable(&root)?;
            return Ok("disabled".into());
        }
        [cmd] if cmd == "init" => auth_store::init(&root, DEFAULT_USERNAME, &password()?)?,
        [cmd, flag, name] if cmd == "init" && flag == "--username" => {
            auth_store::init(&root, name, &password()?)?
        }
        [cmd] if cmd == "reset-password" => auth_store::reset_password(&root, &password()?)?,
        _ => return Err(io::Error::other(USAGE)),
    };
    Ok(format!(
        "Save these single-use recovery codes now:\n{}",
        codes.join("\n")
    ))
}
pub(crate) fn run(args: &[String]) -> CliOutput {
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        return ok_out(USAGE.into());
    }
    match execute(args) {
        Ok(text) => ok_out(text),
        Err(e) => invalid_args(&e.to_string(), false),
    }
}
