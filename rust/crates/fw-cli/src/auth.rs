//! Local-only owner administration. Passwords never enter argv or environment.
#![forbid(unsafe_code)]
use crate::{CliOutput, invalid_args, ok_out};
use fw_auth::auth_store::{
    self, RuntimeEnvironment,
    owner::{self, ConfirmError, ConfirmRequest, OwnerOperation, OwnerVerifier},
};
use std::{
    io::{self, BufRead, IsTerminal},
    path::PathBuf,
};
const USAGE: &str = "Usage: fleet-watch auth status | init [--username NAME] | reset-password | disable [--state-dir DIR]\n       fleet-watch auth confirm-init\n\
    Pipe one UTF-8 password line to init or reset-password.";
/// Shown after `init` and `reset-password`. A piped password does not show who typed it.
const UNCONFIRMED: &str = "Login works. This owner is not confirmed by the operating system, so T3 requests stay read-only in Orbis. Answer them in T3.";
const CONFIRM_USAGE: &str = "confirm-init takes no options. Usage: fleet-watch auth confirm-init";
const CONFIRM_UNAVAILABLE: &str = "Owner confirmation is unavailable in this build, so nothing was changed. \
    To turn on Login now, use fleet-watch auth init. T3 requests stay read-only in Orbis.";
const CONFIRM_DENIED: &str = "Owner confirmation was cancelled or refused. Nothing was changed.";
const DASHBOARD_ORIGIN: &str = "http://127.0.0.1:39180";
const DEFAULT_USERNAME: &str = "owner";
const LINE_END_BYTES: usize = 2;
fn terminal_help(command: &str) -> String {
    let browser = if command == "init" {
        "Run this on the computer running Orbis, then sign in at http://127.0.0.1:39180/#login\n\
         This build cannot turn on Login from the browser. Use the terminal.\n"
    } else {
        ""
    };
    format!(
        r#"{browser}Use one command below on the host. Type the new password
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
/// Ask the operating system to confirm the owner. The daemon has no private channel for this
/// helper yet, so even a confirmed request changes nothing and never prints a code.
fn confirm_init(verifier: &dyn OwnerVerifier) -> io::Result<String> {
    let request = ConfirmRequest {
        operation: OwnerOperation::Init,
        root: &default_root(),
        environment: RuntimeEnvironment::Production,
        origin: DASHBOARD_ORIGIN,
        challenge: auth_store::random()?,
    };
    Err(io::Error::new(io::ErrorKind::PermissionDenied, match verifier.confirm(&request) {
        Err(ConfirmError::Denied) => CONFIRM_DENIED,
        Err(ConfirmError::Unavailable) | Ok(_) => CONFIRM_UNAVAILABLE,
    }))
}
fn sets_password(args: &[String]) -> bool {
    matches!(args, [cmd, ..] if cmd == "init" || cmd == "reset-password")
}
fn default_root() -> PathBuf {
    crate::default_skill_dir().join(fw_core::skill_dir::DAEMON_STATE_SUBDIR)
}
fn execute(args: &[String]) -> io::Result<String> {
    // Before options are read: this command accepts no path, code or password.
    match args {
        [cmd] if cmd == "confirm-init" => return confirm_init(owner::platform_verifier()),
        [cmd, ..] if cmd == "confirm-init" => return Err(io::Error::other(CONFIRM_USAGE)),
        _ => {}
    }
    let (args, root) = match args {
        [rest @ .., flag, path] if flag == "--state-dir" && !path.is_empty() => {
            (rest, PathBuf::from(path))
        }
        _ => (args, default_root()),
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
        // Standard output keeps the codes alone for scripts that read them.
        Ok(text) if sets_password(args) => CliOutput {
            stderr: format!("{UNCONFIRMED}\n"),
            ..ok_out(text)
        },
        Ok(text) => ok_out(text),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => CliOutput {
            exit_code: crate::EXIT_REFUSED, ..invalid_args(&e.to_string(), false)
        },
        Err(e) => invalid_args(&e.to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_init_fails_closed_and_accepts_no_input() {
        struct Denies;
        impl OwnerVerifier for Denies {
            fn confirm(
                &self,
                request: &ConfirmRequest<'_>,
            ) -> Result<owner::VerifiedOwner, ConfirmError> {
                assert_ne!(request.challenge, [0; auth_store::DIGEST_BYTES]);
                Err(ConfirmError::Denied)
            }
        }
        let refused = |args: &[&str]| {
            let output = run(&args.iter().map(|a| (*a).to_string()).collect::<Vec<_>>());
            assert_ne!(output.exit_code, 0);
            assert!(output.stdout.is_empty());
            output.stderr
        };
        assert!(refused(&["confirm-init"]).contains("unavailable in this build"));
        for extra in [
            &["confirm-init", "--state-dir", "elsewhere"][..],
            &["confirm-init", "--username", "owner"],
            &["confirm-init", "--force"],
            &["confirm-init", "123456"],
        ] {
            assert!(refused(extra).contains("takes no options"), "{extra:?}");
        }
        assert_eq!(confirm_init(&Denies).unwrap_err().to_string(), CONFIRM_DENIED);
    }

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
        assert!(help.contains("cannot turn on Login from the browser"));
        assert!(!terminal_help("init").contains("confirm-init"));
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
