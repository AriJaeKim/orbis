//! Command text rules are bounded and never start a shell.
use fw_core::threat_patterns::shell_args::{is_posix_shell, is_powershell};
fn mentions_owner_decision(command: &str) -> bool {
    let text = command
        .replace(['\'', '"', '\\', '`', '^'], "")
        .to_ascii_lowercase();
    text.contains("coach_lessons")
        && text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .any(|word| matches!(word, "approve" | "reject"))
}

fn is_coach_program(arg: &str) -> bool {
    matches!(
        arg.rsplit(['/', '\\']).next(),
        Some("coach_lessons.py" | "tools.coach_lessons" | "coach_lessons")
    )
}

fn owner_verb(args: &[String]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--skill-dir" => {
                args.next();
            }
            "approve" | "reject" => return true,
            arg if !arg.starts_with('-') => return false,
            _ => {}
        }
    }
    false
}

// PowerShell encodes the command as Base64 UTF-16LE. An opaque body must require an owner decision.
fn encoded_body(arg: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut bits = 0;
    let mut buffer = 0u16;
    for c in arg.trim_end_matches('=').bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = buffer << 6 | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if bits == 6 || pairs.is_empty() || !remainder.is_empty() {
        return None;
    }
    let units = pairs.iter().copied().map(u16::from_le_bytes);
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

pub(in crate::guards) fn coach_owner_request(command: &str, depth: usize) -> bool {
    let literal = mentions_owner_decision(command);
    let lower = command.to_ascii_lowercase();
    let powershell = lower.contains("pwsh") || lower.contains("powershell");
    if !literal && !powershell {
        return false;
    }
    if depth > 4 {
        return true;
    }
    // Dynamic substitutions can execute even inside an otherwise inert argument.
    if literal && (command.contains("$(") || command.contains('`')) {
        return true;
    }
    let Ok(commands) = super::shell::split(command) else {
        return literal || powershell;
    };
    commands.iter().any(|words| {
        let Some((program, args)) = words.split_first() else {
            return false;
        };
        let exe = program
            .rsplit(['/', '\\'])
            .next()
            .unwrap()
            .to_ascii_lowercase();
        if matches!(
            exe.as_str(),
            "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe"
        ) {
            if let Some(i) = args.iter().position(|a| {
                let flag = a
                    .trim_start_matches(super::shell::PARAM_PREFIX)
                    .to_ascii_lowercase();
                flag.len() < a.len()
                    && !flag.is_empty()
                    && (flag == "ec" || "encodedcommand".starts_with(&flag))
            }) {
                // The option may be text instead, which is read below.
                if args
                    .get(i + 1)
                    .and_then(|s| encoded_body(s))
                    .is_none_or(|body| coach_owner_request(&body, depth + 1))
                {
                    return true;
                }
            }
        }
        let shell = exe.strip_suffix(".exe").unwrap_or(&exe);
        if is_posix_shell(shell) || is_powershell(shell) || matches!(shell, "cmd" | "eval") {
            return super::protected_branches::shell_command(&exe, args)
                .map_or(literal, |body| coach_owner_request(&body, depth + 1));
        }
        if is_coach_program(program) {
            return owner_verb(args);
        }
        if matches!(
            exe.as_str(),
            "echo" | "printf" | "grep" | "rg" | "cat" | "write-output" | "git" | "git.exe"
        ) {
            return false;
        }
        if exe.starts_with("python") || matches!(exe.as_str(), "py" | "py.exe") {
            let mut it = args.iter().enumerate();
            while let Some((i, arg)) = it.next() {
                if arg.starts_with('-') && (arg.contains('c') || arg == "-") {
                    break;
                }
                if arg == "-m" {
                    return args
                        .get(i + 1)
                        .is_some_and(|m| is_coach_program(m) && owner_verb(&args[i + 2..]));
                }
                if arg == "-X" || arg == "-W" {
                    it.next();
                }
                if !arg.starts_with('-') {
                    return is_coach_program(arg) && owner_verb(&args[i + 1..]);
                }
            }
        }
        mentions_owner_decision(&words.join(" "))
            || (powershell
                && args.iter().any(|arg| {
                    arg.to_ascii_lowercase().contains("pwsh")
                        || arg.to_ascii_lowercase().contains("powershell")
                })
                && coach_owner_request(&args.join(" "), depth + 1))
    })
}

fn finding_rank(finding: super::shell::Finding) -> u8 {
    use super::shell::Finding;
    match finding {
        Finding::SelfRepo => 3,
        Finding::ThreatDeny(_, _) => 2,
        Finding::ParserBudgetExceeded
        | Finding::Invisible
        | Finding::Escape
        | Finding::Windows
        | Finding::TokenTransfer
        | Finding::Syntax => 1,
    }
}

fn pick_stricter(
    posix: Option<super::shell::Finding>,
    powershell: Option<super::shell::Finding>,
) -> Option<super::shell::Finding> {
    match (posix, powershell) {
        (Some(a), Some(b)) => Some(if finding_rank(b) > finding_rank(a) {
            b
        } else {
            a
        }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(in crate::guards) fn inspect(
    cmd: &str,
    cwd: Option<&str>,
    monitor: bool,
    ps: bool,
) -> Option<super::shell::Finding> {
    if monitor {
        pick_stricter(
            super::shell::inspect(cmd, cwd, false),
            super::shell::inspect(cmd, cwd, true),
        )
    } else {
        super::shell::inspect(cmd, cwd, ps)
    }
}
