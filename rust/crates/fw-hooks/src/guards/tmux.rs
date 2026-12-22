//! Commands that tmux starts or types into a pane.
#![forbid(unsafe_code)]

use super::{command_context::short_value, Failure};

/// tmux accepts any unambiguous prefix of a command name.
pub(super) fn is_send_keys(command: &str) -> bool {
    command == "send" || (command.len() > 5 && "send-keys".starts_with(command))
}

/// The text that `tmux send-keys` types into a pane. Keys are sent without separators.
pub(super) fn typed_keys(args: &[String]) -> String {
    let mut typed = String::new();
    let mut options = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if options && a == "--" {
            options = false;
        } else if options && a.starts_with('-') && a.len() > 1 {
            if short_value(a, "Nct").is_some_and(|(_, attached)| attached.is_empty()) {
                it.next();
            }
        } else {
            options = false;
            match a.to_ascii_lowercase().as_str() {
                "enter" | "kpenter" | "c-m" | "c-j" | "^m" | "^j" => typed.push('\n'),
                "space" => typed.push(' '),
                "tab" => typed.push('\t'),
                _ => typed.push_str(a),
            }
        }
    }
    typed
}

pub(super) fn parse_tmux_command(args: &[String]) -> super::Checked<String> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let a = args[i].as_str();
        if matches!(a, "-c" | "-f" | "-L" | "-S" | "-T") {
            i += 2;
        } else if matches!(
            a,
            "-2" | "-8" | "-C" | "-D" | "-l" | "-N" | "-u" | "-v" | "-V"
        ) {
            i += 1;
        } else {
            return Err(Failure::Invalid);
        }
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return Ok(String::new());
    };
    if is_send_keys(sub) {
        return Ok(typed_keys(&args[i + 1..]));
    }
    if !matches!(
        sub,
        "new"
            | "new-session"
            | "neww"
            | "new-window"
            | "splitw"
            | "split-window"
            | "respawnp"
            | "respawn-pane"
            | "respawnw"
            | "respawn-window"
            | "run"
            | "run-shell"
    ) {
        return Ok(String::new());
    }
    i += 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') {
            break;
        }
        if matches!(
            a,
            "-c" | "-e" | "-f" | "-F" | "-l" | "-n" | "-p" | "-s" | "-t" | "-x" | "-y" | "-Z"
        ) {
            i += 2;
            if i > args.len() {
                return Err(Failure::Invalid);
            }
        } else if a.starts_with('-')
            && !a.starts_with("--")
            && a[1..].bytes().all(|b| b"AdDEPXabhvkIC".contains(&b))
        {
            i += 1;
        } else {
            return Err(Failure::Invalid);
        }
    }
    Ok(args[i..].join(" "))
}
