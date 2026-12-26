//! Local-only owner administration. Passwords never enter argv or environment.
#![forbid(unsafe_code)]
use crate::{CliOutput, invalid_args, ok_out};
use fw_auth::auth_store;
use std::{
    io::{self, BufRead, IsTerminal},
    path::PathBuf,
};
const USAGE: &str = "Usage: fleet-watch auth status | init [--username NAME] | reset-password | disable [--state-dir DIR]\n\
    Pipe one UTF-8 password line to init or reset-password.";
const DEFAULT_USERNAME: &str = "owner";
const LINE_END_BYTES: usize = 2;
fn terminal_help(command: &str) -> String {
    let browser = if command == "init" {
        "Easiest: on the computer running Orbis, open http://127.0.0.1:39180/#login\n\
         In Settings > General > Login & Remote Access, choose Enable Login.\n"
    } else {
        ""
    };
    format!(
        r#"{browser}For the terminal, use one command below on the host. Type the new password
only at the hidden prompt. Never put it in a command or chat.
These examples use the defaults. Keep any --username or --state-dir options
after 'auth {command}' if you used them. Save the recovery codes privately.

PowerShell (from Command Prompt, enter powershell.exe first)
& {{ $OutputEncoding = [Text.UTF8Encoding]::new($false); [Net.NetworkCredential]::new('', (Read-Host 'New Orbis password' -AsSecureString)).Password | fleet-watch auth {command} }}

macOS / Linux (Terminal)
bash -c 'unset pw; IFS= read -r -s -p "New Orbis password > " pw && printf "\n" >&2 && printf "%s\n" "$pw" | fleet-watch auth {command}'"#
    )
}

fn read_password(input: impl BufRead, terminal: bool, command: &str) -> io::Result<String> {
    if terminal {
        return Err(io::Error::other(terminal_help(command)));
    }
    let mut line = String::new();
    input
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
fn password(command: &str) -> io::Result<String> {
    let stdin = io::stdin();
    read_password(stdin.lock(), stdin.is_terminal(), command)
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
            .into());
        }
        [cmd] if cmd == "disable" => {
            auth_store::disable(&root)?;
            return Ok("disabled".into());
        }
        [cmd] if cmd == "init" => auth_store::init(&root, DEFAULT_USERNAME, &password(cmd)?)?,
        [cmd, flag, name] if cmd == "init" && flag == "--username" => {
            auth_store::init(&root, name, &password(cmd)?)?
        }
        [cmd] if cmd == "reset-password" => auth_store::reset_password(&root, &password(cmd)?)?,
        _ => return Err(io::Error::other(USAGE)),
    };
    Ok(format!(
        "Save these single-use recovery codes now:\n{}",
        codes.join("\n")
    ))
}
pub(crate) fn run(args: &[String]) -> CliOutput {
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        return ok_out(format!("{USAGE}\n\n{}", terminal_help("init")));
    }
    match execute(args) {
        Ok(text) => ok_out(text),
        Err(e) => invalid_args(&e.to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_help_has_runnable_private_prompts_even_after_redaction() {
        let help = run(&["--help".into()]).stdout;
        let err = read_password(io::empty(), true, "init").unwrap_err();
        let output = invalid_args(&err.to_string(), false);
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.contains("<redacted>"));
        for message in [&help, &output.stderr] {
            assert!(message.contains("http://127.0.0.1:39180"));
            assert!(message.contains("PowerShell") && message.contains("Command Prompt"));
            assert!(message.contains("Read-Host") && message.contains("-AsSecureString"));
            assert!(message.contains("macOS / Linux"));
            assert!(message.contains(r#"bash -c 'unset pw; IFS= read -r -s -p "New Orbis password > " pw && printf "\n" >&2 && printf "%s\n" "$pw" | fleet-watch auth init'"#));
            assert!(message.contains("| fleet-watch auth init"));
            assert!(!message.contains("run fleet-watch"));
        }
        let reset = read_password(io::empty(), true, "reset-password").unwrap_err();
        assert!(
            reset
                .to_string()
                .contains("| fleet-watch auth reset-password")
        );
        assert!(!reset.to_string().contains("auth init"));
    }

    #[test]
    fn redirected_input_is_one_utf8_line_and_preserves_spaces() {
        for eol in ["\n", "\r\n", ""] {
            let line = format!(" tést {eol}");
            assert_eq!(
                read_password(line.as_bytes(), false, "init").unwrap(),
                " tést "
            );
        }
        assert_eq!(
            read_password(&b"one\ntwo"[..], false, "init").unwrap(),
            "one"
        );
    }
}
