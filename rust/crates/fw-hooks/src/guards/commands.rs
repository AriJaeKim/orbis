//! Command text rules are bounded and never start a shell.
use super::{ask, envelope, guarded, Checked, Config, Failure::Invalid, ALLOW, COMMANDS};
use fw_core::threat_patterns::shell_args::{is_posix_shell, is_powershell};
use regex::Regex;
use serde_json::Value;

const WINDOW: usize = 16_384;
const SCAN_BUDGET: usize = 65_536;

pub(super) fn compile(opts: &Value) -> Checked<Vec<Regex>> {
    opts["rules"]
        .as_array()
        .ok_or(Invalid)?
        .iter()
        .map(|rule| {
            let pattern = rule["pattern"].as_str().ok_or(Invalid)?;
            if pattern.is_empty() || pattern.chars().count() > 256 {
                return Err(Invalid);
            }
            Regex::new(pattern).map_err(|_| Invalid)
        })
        .collect()
}

fn windows(text: &str) -> Vec<(&str, usize)> {
    if let Some((end, _)) = text.char_indices().nth(WINDOW) {
        let (start, _) = text.char_indices().rev().nth(WINDOW - 1).unwrap();
        vec![(&text[..end], WINDOW), (&text[start..], WINDOW)]
    } else {
        vec![(text, text.chars().count())]
    }
}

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

fn coach_owner_request(command: &str, depth: usize) -> bool {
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

pub(super) fn evaluate(
    cfg: &Config,
    tool: &str,
    input: &Value,
    cwd: Option<&str>,
) -> Checked<String> {
    let shell = matches!(tool, "Bash" | "PowerShell" | "Monitor");
    let rules = cfg.opts["rules"].as_array().ok_or(Invalid)?;
    let applicable = |rule: &Value| {
        guarded(rule, tool)
            || (tool == "Monitor" && (guarded(rule, "Bash") || guarded(rule, "PowerShell")))
    };
    if !shell && !rules.iter().any(applicable) {
        return Ok(ALLOW.into());
    }
    let cmd = input["command"].as_str().ok_or(Invalid)?;
    let finding = if tool == "Monitor" {
        pick_stricter(
            super::shell::inspect(cmd, cwd, false),
            super::shell::inspect(cmd, cwd, true),
        )
    } else if shell {
        super::shell::inspect(cmd, cwd, tool == "PowerShell")
    } else {
        None
    };
    if let Some(
        reason @ (super::shell::Finding::SelfRepo | super::shell::Finding::ThreatDeny(_, _)),
    ) = finding
    {
        return Ok(reason.response());
    }
    // Bound both normalization and Coach parsing after lexer exhaustion.
    let inputs = if finding == Some(super::shell::Finding::ParserBudgetExceeded) {
        windows(cmd).into_iter().map(|(text, _)| text).collect()
    } else {
        vec![cmd]
    };
    let malformed = inputs.iter().any(|s| s.contains('\0'));
    let variants: Vec<_> = inputs
        .iter()
        .filter(|s| s.contains('\0'))
        .flat_map(|s| [s.replace('\0', ""), s.replace('\0', " ")])
        .collect();
    let texts = inputs
        .iter()
        .copied()
        .chain(variants.iter().map(String::as_str));
    let coach = shell
        && (coach_owner_request(cmd, 0) || texts.clone().any(|text| coach_owner_request(text, 0)));
    let owner = || {
        envelope(
            COMMANDS,
            cfg.opts["coach_decision"].as_str().unwrap(),
            "coach-owner-decision",
            "Coach lesson approval and rejection require the owner.",
        )
    };
    if coach && cfg.opts["coach_decision"] == "deny" {
        return Ok(owner());
    }
    let truncated = cmd.chars().nth(WINDOW).is_some();
    let windows: Vec<_> = texts.flat_map(windows).collect();
    let mut budget = SCAN_BUDGET;
    for action in ["deny", "ask"] {
        if action == "ask" {
            if let Some(reason) = finding {
                return Ok(reason.response());
            }
            if rules.iter().any(applicable) && truncated {
                return Ok(ask(COMMANDS));
            }
            if malformed {
                return Err(Invalid);
            }
            if coach {
                return Ok(owner());
            }
        }
        for (rule, pattern) in rules.iter().zip(&cfg.patterns) {
            if rule["action"] != action || !applicable(rule) {
                continue;
            }
            for &(window, len) in &windows {
                let Some(remaining) = budget.checked_sub(len) else {
                    return Ok(ask(COMMANDS));
                };
                budget = remaining;
                if pattern.is_match(window) {
                    return Ok(envelope(
                        COMMANDS,
                        action,
                        rule["id"].as_str().unwrap(),
                        rule["message"].as_str().unwrap(),
                    ));
                }
            }
        }
    }
    Ok(ALLOW.into())
}
