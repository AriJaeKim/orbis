//! Command text rules are bounded and never start a shell.
#![forbid(unsafe_code)]
use super::{
    ask, deobfuscate, envelope, guarded_command, text_readings, Checked, Config,
    Failure::{Invalid, ParserBudgetExceeded},
    ALLOW, COMMANDS, PREVIEW_POWERSHELL_TOOL,
};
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
            if let Some(decoded) = super::windows_hardline::find_encoded_ps_arg(args) {
                return decoded.is_none_or(|body| coach_owner_request(&body, depth + 1));
            }
        }
        if matches!(
            exe.as_str(),
            "bash"
                | "sh"
                | "dash"
                | "zsh"
                | "cmd"
                | "cmd.exe"
                | "powershell"
                | "powershell.exe"
                | "pwsh"
                | "pwsh.exe"
                | "eval"
        ) {
            return super::wrappers::shell_command(&exe, args)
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

pub(super) fn evaluate(
    cfg: &Config,
    // The canonical shell name, and the name the client sent.
    (tool, sent): (crate::event::ToolName<'_>, crate::event::ToolName<'_>),
    input: &Value,
    cwd: Option<&str>,
) -> Checked<String> {
    let shell = matches!(
        crate::event::tool_alias(tool.name),
        "Bash" | "PowerShell" | "Monitor"
    );
    let powershell = matches!(tool.name, "PowerShell" | PREVIEW_POWERSHELL_TOOL);
    let rules = cfg.opts["rules"].as_array().ok_or(Invalid)?;
    let applicable = |rule: &Value| guarded_command(rule, tool) || guarded_command(rule, sent);
    if !shell && !rules.iter().any(applicable) {
        return Ok(ALLOW.into());
    }
    let cmd = input["command"].as_str().ok_or(Invalid)?;
    let finding = shell
        .then(|| super::shell::inspect(cmd, cwd, powershell))
        .flatten();
    if let Some(reason @ super::shell::Finding::SelfRepo) = finding {
        return Ok(reason.response());
    }
    if let Some(reason) = finding.filter(|f| f.is_deny()) {
        if !rules.iter().any(|r| r["action"] == "deny" && applicable(r)) {
            if shell && cfg.opts["coach_decision"] == "deny" && coach_owner_request(cmd, 0) {
                return Ok(envelope(
                    COMMANDS,
                    "deny",
                    "coach-owner-decision",
                    "Coach lesson approval and rejection require the owner.",
                ));
            }
            return Ok(reason.response());
        }
    }
    use super::literal::{commands as literal, shell::Finding};
    let extra = shell
        .then(|| literal::inspect(cmd, cwd, tool.name == "Monitor", powershell))
        .flatten();
    if let Some(reason @ Finding::SelfRepo) = extra {
        return Ok(reason.response());
    }
    let readings = text_readings::others(cmd, powershell).texts;
    let readings = || std::iter::once(cmd).chain(readings.iter().map(String::as_str));
    // Bound both normalization and Coach parsing after lexer exhaustion.
    let exhausted = finding == Some(super::shell::Finding::ParserBudgetExceeded);
    let inputs: Vec<&str> = if exhausted {
        windows(cmd).into_iter().map(|(text, _)| text).collect()
    } else {
        readings().collect()
    };
    let malformed = inputs.iter().any(|s| s.contains('\0'));
    let variants: Vec<_> = inputs
        .iter()
        .filter(|s| s.contains('\0'))
        .flat_map(|s| [s.replace('\0', ""), s.replace('\0', " ")])
        .collect();
    let mut deobf_budget_exceeded = false;
    let mut deobf_variants = Vec::new();
    if !exhausted {
        for text in readings() {
            match deobfuscate::deobfuscated_variants(text, powershell) {
                Ok(found) => deobf_variants.extend(found),
                Err(failure) => deobf_budget_exceeded |= matches!(failure, ParserBudgetExceeded),
            }
        }
    }
    let texts = inputs
        .iter()
        .copied()
        .chain(variants.iter().map(String::as_str))
        .chain(deobf_variants.iter().map(String::as_str));
    let coach = shell
        && std::iter::once(cmd)
            .chain(texts.clone())
            .any(|text| coach_owner_request(text, 0) || literal::coach_owner_request(text, 0));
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
            if let Some(reason) = finding.filter(|f| f.is_deny()) {
                return Ok(reason.response());
            }
            if let Some(reason) = extra.filter(|f| f.is_deny()) {
                return Ok(reason.response());
            }
            if let Some(reason) = finding {
                return Ok(reason.response());
            }
            if let Some(reason) = extra {
                return Ok(reason.response());
            }
            if deobf_budget_exceeded {
                return Err(ParserBudgetExceeded);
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
                    if let Some(reason) = finding.filter(|f| f.is_deny()) {
                        return Ok(reason.response());
                    }
                    if let Some(reason) = extra.filter(|f| f.is_deny()) {
                        return Ok(reason.response());
                    }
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
        if action == "deny" {
            if let Some(reason) = finding.filter(|f| f.is_deny()) {
                return Ok(reason.response());
            }
        }
    }
    Ok(ALLOW.into())
}
