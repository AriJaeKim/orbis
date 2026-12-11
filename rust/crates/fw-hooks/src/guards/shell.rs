//! Literal shell inspection only. No expansion, filesystem access or subprocesses.
use super::{envelope, protected_branches::shell_command, Checked, Failure, COMMANDS};

const BYTES: usize = 64 * 1024;
const STEPS: usize = 48 * 1024;
const TOKENS: usize = 4096;
const NESTING: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Finding {
    ParserBudgetExceeded,
    Invisible,
    Escape,
    Windows,
    SelfRepo,
    Syntax,
}

impl Finding {
    pub(super) fn response(self) -> String {
        let (code, message) = match self {
            Self::ParserBudgetExceeded => (
                "ParserBudgetExceeded",
                "Shell inspection exceeded its work limit.",
            ),
            Self::Invisible => (
                "invisible-control",
                "Hidden Unicode control in shell input.",
            ),
            Self::Escape => ("shell-escape", "Encoded shell escape requires review."),
            Self::Windows => (
                "windows-evasion",
                "Shell indirection or escaped command requires review.",
            ),
            Self::SelfRepo => (
                "self_repo_guard",
                "Command may modify protected Orbis controls.",
            ),
            Self::Syntax => ("shell-syntax", "Incomplete shell quoting requires review."),
        };
        envelope(
            COMMANDS,
            if self == Self::SelfRepo {
                "deny"
            } else {
                "ask"
            },
            code,
            message,
        )
    }
}

struct Budget {
    steps: usize,
    tokens: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            steps: STEPS,
            tokens: TOKENS,
        }
    }
}

// Keep the original word and separator semantics for branch and Coach callers.
// Each input scalar costs one step and each word or operator costs one token.
fn lex(text: &str, budget: &mut Budget, scan: bool) -> Result<Vec<Vec<String>>, Finding> {
    use Finding::ParserBudgetExceeded as Exhausted;
    if text.len() > BYTES {
        return Err(Exhausted);
    }
    let (mut cmds, mut words, mut word) = (Vec::new(), Vec::new(), String::new());
    let (mut quote, mut started, mut depth) = (None, false, 0usize);
    let mut chars = text.chars().peekable();
    let mut finding = None;
    let mut substitutions = 0usize;
    while let Some(c) = chars.next() {
        budget.steps = budget.steps.checked_sub(1).ok_or(Exhausted)?;
        let next = chars.peek().copied();
        if scan {
            if quote == Some('"') {
                if c == '$' && next == Some('(') {
                    substitutions += 1;
                    if substitutions + depth > NESTING {
                        return Err(Exhausted);
                    }
                } else if c == ')' {
                    substitutions = substitutions.saturating_sub(1);
                }
            }
            match c {
                // A presentation selector after an emoji is ordinary display text.
                '\u{fe0e}' | '\u{fe0f}'
                    if matches!(
                        word.chars().next_back(),
                        Some('\u{2600}'..='\u{27bf}' | '\u{1f000}'..='\u{1faff}')
                    ) => {}
                '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{e0100}'..='\u{e01ef}' => finding = Some(Finding::Invisible),
                '$' if quote.is_none() && next == Some('\'') => finding = Some(Finding::Escape),
                '\\' if quote != Some('\'')
                    && matches!(next, Some('x' | 'u' | 'U' | '0'..='7'))
                    && word.as_bytes().get(1) != Some(&b':')
                    && chars.clone().nth(1).is_some_and(|v| v.is_ascii_hexdigit()) =>
                {
                    finding = Some(Finding::Escape)
                }
                '^' | '\x60'
                    if quote != Some('\'')
                        && next.is_some_and(|v| !v.is_whitespace())
                        && (started
                            || words.is_empty()
                            || matches!(next, Some('&' | '|' | ';' | '>'))) =>
                {
                    finding = Some(Finding::Windows)
                }
                _ => {}
            }
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                word.push(c);
            }
        } else if matches!(c, '"' | '\'') {
            started = true;
            quote = Some(c);
        } else if c.is_ascii_whitespace()
            || ";|&(){}".contains(c)
            || c == '\x60'
            || (scan && c == '>')
        {
            if started {
                budget.tokens = budget.tokens.checked_sub(1).ok_or(Exhausted)?;
                words.push(std::mem::take(&mut word));
                started = false;
            }
            if !c.is_ascii_whitespace() {
                budget.tokens = budget.tokens.checked_sub(1).ok_or(Exhausted)?;
                match c {
                    '(' | '{' => {
                        depth += 1;
                        if depth > NESTING {
                            return Err(Exhausted);
                        }
                    }
                    ')' | '}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            if scan && c == '>' {
                words.push(">".into());
            } else if !matches!(c, ' ' | '\t') && !words.is_empty() {
                cmds.push(std::mem::take(&mut words));
            }
        } else {
            started = true;
            word.push(c);
        }
    }
    if let Some(reason) = finding {
        return Err(reason);
    }
    if quote.is_some() {
        return Err(Finding::Syntax);
    }
    if started {
        budget.tokens = budget.tokens.checked_sub(1).ok_or(Exhausted)?;
        words.push(word);
    }
    if !words.is_empty() {
        cmds.push(words);
    }
    Ok(cmds)
}

pub(super) fn split(text: &str) -> Checked<Vec<Vec<String>>> {
    lex(text, &mut Budget::default(), false).map_err(|reason| match reason {
        Finding::ParserBudgetExceeded => Failure::ParserBudgetExceeded,
        _ => Failure::Invalid,
    })
}

fn own_root(path: &str) -> bool {
    path.split('/').any(|part| {
        matches!(
            part,
            ".fleet-watch" | ".orbis" | "orbis" | "fleet-watch" | "claude-usage-watch"
        )
    })
}

fn protected(path: &str, local: bool) -> bool {
    let path = path.replace('\\', "/");
    let path = path.trim_end_matches(['/', '.', ' ']);
    let name = path.rsplit('/').next().unwrap_or("");
    if matches!(
        name,
        "grants.md"
            | "grants_approved.sha256"
            | "hooks_toggles.json"
            | "hooks-config.json"
            | "hooks-guard-config.json"
            | "fw-hook-shim"
            | "fw-hook-shim.exe"
            | "fw-daemon"
            | "fw-daemon.exe"
            | ".fleet-watch"
            | ".orbis"
    ) {
        return true;
    }
    if path
        .split('/')
        .any(|p| matches!(p, ".fleet-watch" | ".orbis"))
        && matches!(name, "*" | "config" | "grants" | "tools" | "bin")
    {
        return true;
    }
    let relative = !path.starts_with('/') && !path.contains(':');
    (own_root(path) || (local && relative))
        && (matches!(
            name,
            "config.json"
                | "config.toml"
                | "daemon.lock"
                | "daemon.pid"
                | "hooks.json"
                | "settings.json"
        ) || path
            .split('/')
            .any(|p| matches!(p, "hooks" | "guards" | "fw-hooks" | "fw-daemon" | "daemon")))
}

fn self_repo_guard(exe: &str, args: &[String], local: bool) -> bool {
    let write = matches!(
        exe,
        "rm" | "rmdir"
            | "rd"
            | "del"
            | "erase"
            | "mv"
            | "cp"
            | "move"
            | "copy"
            | "ren"
            | "rename"
            | "chmod"
            | "chown"
            | "truncate"
            | "shred"
            | "tee"
            | "touch"
            | "remove-item"
            | "ri"
            | "set-content"
            | "sc"
            | "add-content"
            | "ac"
            | "clear-content"
            | "out-file"
            | "move-item"
            | "copy-item"
            | "rename-item"
            | "new-item"
            | "set-item"
            | "icacls"
            | "stop-process"
            | "taskkill"
            | "pkill"
            | "killall"
    ) || (exe == "sed"
        && args
            .iter()
            .any(|a| a.starts_with("-i") || a.starts_with("--in-place")));
    write && args.iter().any(|p| protected(p, local))
}

pub(super) fn inspect(text: &str, cwd: Option<&str>) -> Option<Finding> {
    let local = cwd
        .is_some_and(|p| p.len() <= 16384 && own_root(&p.to_ascii_lowercase().replace('\\', "/")));
    let mut budget = Budget::default();
    if text.len() > BYTES {
        return Some(Finding::ParserBudgetExceeded);
    }
    let mut pending = vec![(text.to_owned(), 0)];
    while let Some((body, depth)) = pending.pop() {
        if depth > 4 {
            return Some(Finding::ParserBudgetExceeded);
        }
        let commands = match lex(&body, &mut budget, true) {
            Ok(commands) => commands,
            Err(reason) => return Some(reason),
        };
        let mut local = local;
        for mut words in commands {
            for word in &mut words {
                word.make_ascii_lowercase();
            }
            if words
                .windows(2)
                .any(|pair| pair[0] == ">" && protected(&pair[1], local))
            {
                return Some(Finding::SelfRepo);
            }
            let mut parts = words.as_slice();
            while let Some((program, args)) = parts.split_first() {
                let base = program.rsplit(['/', '\\']).next().unwrap_or("");
                let exe = base.strip_suffix(".exe").unwrap_or(base);
                if self_repo_guard(exe, args, local) {
                    return Some(Finding::SelfRepo);
                }
                match exe {
                    "cd" | "pushd" | "set-location" => {
                        local |= args.iter().any(|p| own_root(&p.replace('\\', "/")));
                    }
                    "iex" | "invoke-expression" => return Some(Finding::Windows),
                    "cmd"
                        if args
                            .iter()
                            .any(|a| a.starts_with("/c") || a.starts_with("/k")) =>
                    {
                        return Some(Finding::Windows)
                    }
                    "pwsh" | "powershell" | "sh" | "bash" | "dash" | "zsh" | "eval" | "su" => {
                        if matches!(exe, "pwsh" | "powershell")
                            && args.iter().any(|arg| {
                                let flag = arg
                                    .trim_start_matches(['-', '/'])
                                    .split([':', '='])
                                    .next()
                                    .unwrap_or("");
                                flag.len() < arg.len()
                                    && !flag.is_empty()
                                    && (flag == "ec" || "encodedcommand".starts_with(flag))
                            })
                        {
                            return Some(Finding::Windows);
                        }
                        if let Ok(inner) = shell_command(exe, args) {
                            if !inner.is_empty() {
                                pending.push((inner, depth + 1));
                            }
                        }
                    }
                    "sudo" | "env" | "command" | "exec" | "xargs" | "wsl" | "nice" | "timeout" => {
                        let Ok(rest) = super::protected_branches::wrapper_args(exe, args) else {
                            return Some(Finding::Syntax);
                        };
                        parts = rest;
                        continue;
                    }
                    _ if program.contains('=') && !program.starts_with('-') => {
                        parts = args;
                        continue;
                    }
                    _ => {}
                }
                break;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guards::{config, evaluate, ALLOW};
    use serde_json::{json, Value};

    fn decision(tool: &str, cmd: &str) -> Value {
        let cfg = config(&json!({"enabled":true,"modules":{"guard_commands":{
            "enabled":true,"on_error":"allow","rules":[{"id":"publish","pattern":"deploy prod","action":"deny"}]
        }}}),COMMANDS).unwrap();
        let event = json!({"hook_event_name":"PreToolUse","tool_name":tool,"tool_input":{"command":cmd},"cwd":"/src/orbis"});
        serde_json::from_str(&evaluate(COMMANDS, &cfg, &event).unwrap()).unwrap()
    }

    fn check(tool: &str, cmd: &str, action: &str, code: &str) {
        let out = &decision(tool, cmd)["hookSpecificOutput"];
        assert_eq!(out["permissionDecision"], action, "{cmd:?}");
        assert!(
            out["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains(&format!("guard_commands:{code}]")),
            "{out}"
        );
    }

    #[test]
    fn ordinary_commands() {
        for cmd in [
            "git status && cargo test",
            "git show HEAD^",
            "echo '\u{2764}\u{fe0f}'",
            "Get-Content C:\\users\\abc\\x86\\file.txt",
            "echo 'iex; cmd /c del grants.md'",
            "rg -e '^foo' src",
            "cat ~/.fleet-watch/config.json",
            "Get-Content C:\\Users\\A\\orbis\\daemon\\daemon.lock",
            "pwsh -NoProfile -Command 'Get-Date'",
            "echo hello > out.txt",
            "bash -c 'echo ok'",
            "printf '%s' '你好'",
            "echo 'rm .fleet-watch/hooks-config.json'",
            "git commit -m 'fix hooks'",
        ] {
            assert_eq!(
                decision("Bash", cmd),
                serde_json::from_str::<Value>(ALLOW).unwrap(),
                "{cmd}"
            );
        }
        assert_eq!(inspect("rm config.json", Some("/tmp/project")), None);
        assert_eq!(inspect("rm /tmp/config.json", Some("/src/orbis")), None);
    }

    #[test]
    fn each_limit_and_shared_wrapper_work() {
        for cmd in [
            "🦀".repeat(BYTES / 4 + 1),
            "a".repeat(STEPS + 1),
            "a ".repeat(TOKENS + 1),
            ";".repeat(TOKENS + 1),
            "$(".repeat(NESTING + 1),
            format!("echo \"{}\"", "$(".repeat(NESTING + 1)),
            "eval ".repeat(6) + "date",
            format!("bash -c '{}'", "a".repeat(STEPS / 2)),
        ] {
            check("Monitor", &cmd, "ask", "ParserBudgetExceeded");
        }
        for cmd in [
            "🦀".repeat(BYTES / 4),
            "a".repeat(STEPS),
            "a ".repeat(TOKENS),
            "(".repeat(NESTING) + &")".repeat(NESTING),
        ] {
            assert_eq!(inspect(&cmd, None), None);
        }
    }

    #[test]
    fn invisible_ranges() {
        for c in [
            '\u{fe00}',
            '\u{fe0f}',
            '\u{e0100}',
            '\u{e01ef}',
            '\u{200b}',
            '\u{200d}',
            '\u{202e}',
            '\u{2066}',
            '\u{feff}',
        ] {
            check("Bash", &format!("r{c}m -rf x"), "ask", "invisible-control");
            check(
                "PowerShell",
                &format!("tool --fo{c}rce"),
                "ask",
                "invisible-control",
            );
        }
    }

    #[test]
    fn encoded_words_and_paths() {
        for cmd in [
            r"$'\x72m' file",
            r"r$'\155' file",
            r"rm $'\u002e'fleet-watch/config.json",
            r"\x72m file",
            r"\162m file",
            r"\u0072m file",
            r"rm \U0000002eorbis/config.json",
        ] {
            check("Bash", cmd, "ask", "shell-escape");
        }
    }

    #[test]
    fn windows_indirection_and_separators() {
        for cmd in [
            "c^md /c foo",
            "cmd.exe /d /s /Cecho",
            "echo test ^& whoami",
            "echo ok\r\nIeX $x",
            "Get-Content file | Invoke-Expression",
            "i\x60ex $x",
            "pwsh -Command 'iex $x'",
            "powershell.exe -NoProfile -EncodedCommand RwBlAHQALQBEAGEAdABlAA==",
            "pwsh -enc RwBlAHQALQBEAGEAdABlAA==",
            "pwsh -E RwBlAHQALQBEAGEAdABlAA==",
        ] {
            check("PowerShell", cmd, "ask", "windows-evasion");
        }
    }

    #[test]
    fn write_targets_and_wrappers() {
        for cmd in [
            "sudo rm -rf ~/.fleet-watch/hooks",
            "echo x>config.json",
            "echo x >> .collab/ref/grants.md",
            "Set-Content C:\\Users\\A\\.fleet-watch\\daemon\\hooks_toggles.json false",
            "sh -c 'rm daemon/daemon.lock'",
            "tee hooks-guard-config.json",
            "del grants_approved.sha256",
            "Remove-Item -Force rust/crates/fw-hooks/src/guards.rs",
            "taskkill /IM fw-daemon.exe",
            "env A=b rm config.json",
            "echo ok; rm hooks-config.json",
        ] {
            check("Monitor", cmd, "deny", "self_repo_guard");
        }
        assert_eq!(
            inspect("cd ~/.fleet-watch && rm config.json", None),
            Some(Finding::SelfRepo)
        );
    }

    #[test]
    fn existing_denies_win_over_review() {
        check("Bash", "deploy prod; iex $x", "deny", "publish");
        check(
            "PowerShell",
            "pwsh -enc invalid!",
            "deny",
            "coach-owner-decision",
        );
    }
}
