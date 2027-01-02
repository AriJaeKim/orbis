//! Command text rules are bounded and never start a shell.
#![forbid(unsafe_code)]
use super::{
    ask, deobfuscate, envelope, guarded_command, text_readings, Checked, Config,
    Failure::{Invalid, ParserBudgetExceeded},
    ALLOW, COMMANDS, PREVIEW_POWERSHELL_TOOL,
};
use regex::{Regex, RegexSet, SetMatches};
use serde_json::Value;

const WINDOW: usize = 16_384;
const SCAN_BUDGET: usize = 65_536;

/// Compiled rule patterns, indexed like `rules`. A set reads each window once
/// for all rules. Separate regexes are kept for rule lists whose combined
/// program is over the set size limit although each pattern fits on its own.
pub(super) enum Patterns {
    Set(RegexSet),
    Each(Vec<Regex>),
}

impl Default for Patterns {
    fn default() -> Self {
        Self::Each(Vec::new())
    }
}

impl Patterns {
    fn len(&self) -> usize {
        match self {
            Self::Set(set) => set.len(),
            Self::Each(each) => each.len(),
        }
    }

    // `hits` caches the set result for one window across rules.
    fn is_match(&self, index: usize, window: &str, hits: &mut Option<SetMatches>) -> bool {
        match self {
            Self::Set(set) => hits
                .get_or_insert_with(|| set.matches(window))
                .matched(index),
            Self::Each(each) => each[index].is_match(window),
        }
    }
}

pub(super) fn compile(opts: &Value) -> Checked<Patterns> {
    let sources = opts["rules"]
        .as_array()
        .ok_or(Invalid)?
        .iter()
        .map(|rule| {
            let pattern = rule["pattern"].as_str().ok_or(Invalid)?;
            if pattern.is_empty() || pattern.chars().count() > 256 {
                return Err(Invalid);
            }
            Ok(pattern)
        })
        .collect::<Checked<Vec<&str>>>()?;
    if let Ok(set) = RegexSet::new(&sources) {
        return Ok(Patterns::Set(set));
    }
    // Either one pattern is invalid or only the combined set is too large.
    sources
        .iter()
        .map(|pattern| Regex::new(pattern).map_err(|_| Invalid))
        .collect::<Checked<_>>()
        .map(Patterns::Each)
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
    let mut hits = vec![None; windows.len()];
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
        for (rule, index) in rules.iter().zip(0..cfg.patterns.len()) {
            if rule["action"] != action || !applicable(rule) {
                continue;
            }
            for (&(window, len), hits) in windows.iter().zip(&mut hits) {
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
                if cfg.patterns.is_match(index, window, hits) {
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

#[cfg(test)]
mod tests {
    use super::super::{config, evaluate as run};
    use super::*;
    use serde_json::json;

    fn rule(id: &str, pattern: &str, action: &str) -> Value {
        json!({"id":id,"pattern":pattern,"action":action,"message":"","tools":["Bash"]})
    }

    fn commands_config(rules: &[Value]) -> Config {
        let doc = json!({"enabled":true,"modules":{(COMMANDS):{"enabled":true,"rules":rules}}});
        config(&doc, COMMANDS).unwrap()
    }

    fn decide(cfg: &Config, command: &str) -> String {
        let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash",
            "tool_input":{"command":command}});
        run(COMMANDS, cfg, &event).unwrap()
    }

    #[test]
    fn set_and_separate_regexes_decide_alike() {
        let rules = [
            rule("ask-first", r"\bnpm\s+publish\b", "ask"),
            rule("deny-late", r"(?i)\bdrop\s+table\b", "deny"),
            rule("unicode", r"\bdéjà\b", "deny"),
            rule("anchored", r"^make\s+deploy$", "ask"),
        ];
        let set = commands_config(&rules);
        assert!(matches!(set.patterns, Patterns::Set(_)));
        let mut each = commands_config(&rules);
        each.patterns = Patterns::Each(
            rules
                .iter()
                .map(|rule| Regex::new(rule["pattern"].as_str().unwrap()).unwrap())
                .collect(),
        );
        // Long enough to run out of scan budget.
        let too_long = format!("{}npm publish", "echo hi; ".repeat(4_000));
        for (command, expected) in [
            ("ls", ""),
            ("npm publish", "ask-first"),
            // Deny rules are all read before any ask rule.
            ("npm publish; echo DROP TABLE x", "deny-late"),
            ("echo déjà vu", "unicode"),
            ("make deploy", "anchored"),
            ("make deploy now", ""),
            (too_long.as_str(), "ParserBudgetExceeded"),
        ] {
            let decision = decide(&set, command);
            assert_eq!(decision, decide(&each, command), "{command:.40}");
            if expected.is_empty() {
                assert_eq!(decision, ALLOW, "{command:.40}");
            } else {
                assert!(decision.contains(expected), "{command:.40}: {decision}");
            }
        }
    }

    #[test]
    fn a_match_in_the_second_window_is_found() {
        // Two rules over two windows use the whole scan budget and no more.
        let cfg = commands_config(&[
            rule("absent", "no-such-command", "deny"),
            rule("late", r"\bnpm\s+publish\b", "deny"),
        ]);
        assert!(matches!(cfg.patterns, Patterns::Set(_)));
        let command = format!("{}npm publish", "echo hi; ".repeat(2_000));
        assert!(decide(&cfg, &command).contains("late"));
    }

    #[test]
    fn oversized_set_falls_back_and_still_blocks() {
        let mut rules: Vec<_> = (0..8)
            .map(|i| rule(&format!("wide-{i}"), &format!(r"x{i}\w{{40}}"), "ask"))
            .collect();
        rules.push(rule("publish", r"\bnpm\s+publish\b", "deny"));
        let cfg = commands_config(&rules);
        assert!(matches!(cfg.patterns, Patterns::Each(_)));
        assert!(decide(&cfg, "npm publish").contains("publish"));
        assert_eq!(decide(&cfg, "ls"), ALLOW);
    }

    #[test]
    fn one_invalid_pattern_rejects_the_list() {
        let opts = json!({"rules":[rule("good", "ok", "ask"), rule("bad", "(", "deny")]});
        assert!(matches!(compile(&opts), Err(Invalid)));
    }
}
