//! Literal shell inspection only. No expansion, filesystem access or subprocesses.
#![forbid(unsafe_code)]
use super::{
    envelope, hardline, heredoc, protected_branches::shell_command, unicode, Checked, Failure,
    COMMANDS,
};

pub(super) const PARAM_PREFIX: [char; 5] = ['-', '/', '\u{2013}', '\u{2014}', '\u{2015}'];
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
    Hardline(hardline::HardlineKind),
    Syntax,
}

impl Finding {
    pub(super) fn is_deny(self) -> bool {
        matches!(self, Self::SelfRepo | Self::Hardline(_))
    }

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::ParserBudgetExceeded => "ParserBudgetExceeded",
            Self::Invisible => "invisible-control",
            Self::Escape => "shell-escape",
            Self::Windows => "windows-evasion",
            Self::SelfRepo => "self_repo_guard",
            Self::Hardline(kind) => kind.code(),
            Self::Syntax => "shell-syntax",
        }
    }

    pub(super) fn response(self) -> String {
        let message = match self {
            Self::ParserBudgetExceeded => "Shell inspection exceeded its work limit.",
            Self::Invisible => "Hidden Unicode control in shell input.",
            Self::Escape => "Encoded shell escape requires review.",
            Self::Windows => "Shell indirection or escaped command requires review.",
            Self::SelfRepo => "Command may modify protected Orbis controls.",
            Self::Hardline(kind) => kind.message(),
            Self::Syntax => "Incomplete shell quoting requires review.",
        };
        envelope(
            COMMANDS,
            if self.is_deny() { "deny" } else { "ask" },
            self.code(),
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
fn lex(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<Finding>,
    scan: bool,
    powershell: bool,
) -> Result<Vec<Vec<String>>, Finding> {
    use Finding::ParserBudgetExceeded as Exhausted;
    if text.len() > BYTES {
        return Err(Exhausted);
    }
    let (mut cmds, mut words, mut word) = (Vec::new(), Vec::new(), String::new());
    let (mut quote, mut started, mut depth) = (None, false, 0usize);
    let mut chars = text.chars().peekable();
    let mut comment = false;
    let mut here = false;
    let mut line_start = true;
    let mut escaped = false;
    let mut substitutions = 0usize;
    while let Some(c) = chars.next() {
        budget.steps = budget.steps.checked_sub(1).ok_or(Exhausted)?;
        let next = chars.peek().copied();
        let at_start = line_start;
        line_start = matches!(c, '\n' | '\r');
        if comment && !line_start {
            continue;
        }
        comment = false;
        if escaped {
            word.push(c);
            escaped = false;
            continue;
        }
        if here {
            if at_start && c == '\'' && next == Some('@') {
                here = false;
                quote = None;
                escaped = true;
            } else {
                word.push(c);
            }
            continue;
        }
        if quote.is_none() && !started && c == '#' {
            comment = true;
            continue;
        }
        if c == '\\'
            && !powershell
            && quote != Some('\'')
            && (next == Some('"') || (quote.is_none() && next == Some('\'')))
        {
            started = true;
            escaped = true;
            continue;
        }
        if c == '\'' && quote.is_none() && word == "@" && matches!(next, Some('\r' | '\n')) {
            here = true;
        }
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
                '$' if quote.is_none() && next == Some('\'') => *review = Some(Finding::Escape),
                '\\' if matches!(next, Some('x' | 'u' | 'U' | '0'..='7'))
                    && chars.clone().nth(1).is_some_and(|v| v.is_ascii_hexdigit())
                    && (words.first().is_some_and(|v: &String| v == "printf")
                        || (words.first().is_some_and(|v| v == "echo")
                            && words.get(1).is_some_and(|v| v == "-e"))) =>
                {
                    *review = Some(Finding::Escape)
                }
                '\x60' if quote != Some('\'') => {
                    if !powershell || (words.is_empty() && quote.is_none() && started) {
                        *review = Some(Finding::Windows);
                    }
                    if powershell && next.is_some() {
                        escaped = true;
                        started = true;
                        continue;
                    }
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
    if quote.is_some() {
        if !scan {
            return Err(Finding::Syntax);
        }
        review.get_or_insert(Finding::Syntax);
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
    lex(text, &mut Budget::default(), &mut None, false, false).map_err(|reason| match reason {
        Finding::ParserBudgetExceeded => Failure::ParserBudgetExceeded,
        _ => Failure::Invalid,
    })
}

pub(super) fn split_lenient(text: &str) -> Checked<Vec<Vec<String>>> {
    lex(text, &mut Budget::default(), &mut None, true, false).map_err(|reason| match reason {
        Finding::ParserBudgetExceeded => Failure::ParserBudgetExceeded,
        _ => Failure::Invalid,
    })
}

#[derive(Clone, Copy, Default)]
enum Location {
    #[default]
    Ordinary,
    Controls,
    Claude,
    Grants,
}

fn location(path: &str) -> Location {
    if path
        .split('/')
        .any(|p| matches!(p, ".fleet-watch" | ".orbis" | "c-watchdog"))
    {
        Location::Controls
    } else if path.ends_with("/.claude") || path == ".claude" {
        Location::Claude
    } else if path.ends_with("/.collab/ref") || path == ".collab/ref" {
        Location::Grants
    } else {
        Location::Ordinary
    }
}

fn protected(path: &str, local: Location) -> bool {
    let path = path.replace('\\', "/");
    let path = path.trim_end_matches('/');
    let (dir, leaf) = path.rsplit_once('/').unwrap_or(("", path));
    let name = leaf
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches(['.', ' ']);
    let glob = name.contains(['*', '?', '[']);
    let relative = !path.starts_with('/') && !dir.contains(':') && !path.starts_with("~/");
    let parent = match location(dir) {
        Location::Ordinary if relative && matches!(dir, "" | ".") => local,
        other => other,
    };
    matches!(
        name,
        ".fleet-watch" | ".orbis" | "c-watchdog" | "grants_approved.sha256"
    ) || matches!(parent, Location::Controls)
        || (relative && matches!(local, Location::Controls))
        || (matches!(parent, Location::Claude) && (name == "settings.json" || glob))
        || (matches!(parent, Location::Grants) && (name == "grants.md" || glob))
        || (glob && name.starts_with("grant"))
}

fn self_repo_guard(exe: &str, args: &[String], local: Location) -> bool {
    if matches!(exe, "stop-process" | "taskkill" | "pkill" | "killall") {
        return args.iter().any(|a| {
            matches!(
                a.as_str(),
                "fw-daemon" | "fw-daemon.exe" | "fw-hook-shim" | "fw-hook-shim.exe"
            )
        });
    }
    if exe == "dd" {
        return args
            .iter()
            .filter_map(|a| a.strip_prefix("of="))
            .any(|p| protected(p, local));
    }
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
            | "ln"
            | "install"
    ) || (exe == "sed"
        && args.iter().any(|a| {
            a.starts_with("--in-place")
                || a.strip_prefix('-')
                    .is_some_and(|flags| !flags.starts_with('-') && flags.contains('i'))
        }));
    write && args.iter().any(|p| protected(p, local))
}

fn budget_or_hardline(text: &str) -> Finding {
    hardline::fallback_inspect(text).map_or(Finding::ParserBudgetExceeded, Finding::Hardline)
}

pub(super) fn inspect(text: &str, cwd: Option<&str>, powershell: bool) -> Option<Finding> {
    let local = cwd
        .filter(|p| p.len() <= 16384)
        .map(|p| {
            location(
                p.to_ascii_lowercase()
                    .replace('\\', "/")
                    .trim_end_matches('/'),
            )
        })
        .unwrap_or_default();
    let mut budget = Budget::default();
    if text.len() > BYTES {
        return Some(budget_or_hardline(text));
    }
    let mut review = unicode::has_invisible_or_bidi(text).then_some(Finding::Invisible);
    let lex_root = match heredoc::mask_inert_heredoc_bodies(text) {
        Ok(masked) => masked,
        Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
        Err(_) => text.to_owned(),
    };
    let mut pending = vec![(lex_root, 0, local, powershell)];
    while let Some((body, depth, mut local, powershell)) = pending.pop() {
        if depth > 4 {
            return Some(budget_or_hardline(text));
        }
        let commands = match lex(&body, &mut budget, &mut review, true, powershell) {
            Ok(commands) => commands,
            Err(Finding::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
            Err(reason) => return Some(reason),
        };
        let creates_script = body.to_ascii_lowercase().contains("[scriptblock]::create");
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
                if exe.contains('^') && exe.replace('^', "") == "cmd" {
                    review = Some(Finding::Windows);
                }
                if self_repo_guard(exe, args, local) {
                    return Some(Finding::SelfRepo);
                }
                match exe {
                    "cd" | "pushd" | "set-location" => {
                        if let Some(dir) = args.last() {
                            let path = dir.replace('\\', "/");
                            let dest = location(path.trim_end_matches('/'));
                            if !matches!(dest, Location::Ordinary)
                                || path.starts_with('/')
                                || path.starts_with("~/")
                                || path.contains(':')
                            {
                                local = dest;
                            }
                        }
                    }
                    "iex" | "invoke-expression" => review = Some(Finding::Windows),
                    "invoke-command" | "icm" if creates_script => review = Some(Finding::Windows),
                    "cmd"
                        if args.iter().any(|a| {
                            a.starts_with('/')
                                && a.split('/').any(|flag| flag.starts_with(['c', 'k']))
                        }) =>
                    {
                        review = Some(Finding::Windows);
                    }
                    "pwsh" | "powershell" | "sh" | "bash" | "dash" | "zsh" | "eval" | "su" => {
                        if matches!(exe, "pwsh" | "powershell")
                            && args.iter().any(|arg| {
                                let flag = arg
                                    .trim_start_matches(PARAM_PREFIX)
                                    .split([':', '='])
                                    .next()
                                    .unwrap_or("");
                                flag.len() < arg.len()
                                    && !flag.is_empty()
                                    && (flag == "ec" || "encodedcommand".starts_with(flag))
                            })
                        {
                            review = Some(Finding::Windows);
                        }
                        if let Ok(inner) = shell_command(exe, args) {
                            if !inner.is_empty() {
                                pending.push((
                                    inner,
                                    depth + 1,
                                    local,
                                    matches!(exe, "pwsh" | "powershell"),
                                ));
                            }
                        }
                    }
                    "sudo" | "env" | "command" | "exec" | "xargs" | "wsl" | "nice" | "timeout"
                    | "nohup" | "time" | "busybox" | "start" => {
                        if exe == "sudo"
                            && args
                                .iter()
                                .take_while(|a| a.starts_with('-'))
                                .any(|f| f == "-l" || f == "--list")
                        {
                            break;
                        }
                        let args = match (exe, args.split_first()) {
                            ("time", Some((flag, rest))) if flag == "-p" => rest,
                            _ => args,
                        };
                        let Ok(rest) = super::protected_branches::wrapper_args(exe, args) else {
                            review.get_or_insert(Finding::Syntax);
                            break;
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
    match hardline::inspect_hardline(text, powershell) {
        Ok(Some(kind)) => return Some(Finding::Hardline(kind)),
        Ok(None) => {}
        Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
        Err(_) => {}
    }
    review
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
            "git diff HEAD^^",
            "git rev-parse HEAD^{tree}",
            "git log main^..feature",
            r#"rg "^fn main" src"#,
            r"Get-ChildItem .\x86\bin",
            r"ls \\srv\x64share\file",
            r"echo don\'t",
            "ls # don't",
            r"cat \x72m \162m \u0072m \U0000002eorbis/config.json",
            "Get-Content C:\\users\\example\\x86\\file.txt",
            "echo 'iex; cmd /c del grants.md'",
            "rg -e '^foo' src",
            "cat ~/.fleet-watch/config.json",
            "Get-Content C:\\Users\\example\\orbis\\daemon\\daemon.lock",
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
        assert_eq!(inspect("rm config.json", Some("/tmp/project"), false), None);
        assert_eq!(
            inspect("rm /tmp/config.json", Some("/src/orbis"), false),
            None
        );
    }

    #[test]
    fn powershell_literals() {
        for cmd in [
            r#"$x -match "^a""#,
            "Write-Output \"a\x60tb\"",
            "Write-Output a\x60tb",
            "@'\r\ndon't\r\n'@",
        ] {
            assert_eq!(
                decision("PowerShell", cmd),
                serde_json::from_str::<Value>(ALLOW).unwrap(),
                "{cmd}"
            );
        }
    }

    #[test]
    fn repository_edits() {
        for cwd in ["/src/orbis", "/src/claude-usage-watch", "/src/fleet-watch"] {
            for cmd in [
                "rm src/hooks/useFoo.ts",
                "cp config.example.json config.json",
                "cargo test 2>&1 | tee target/fw-hooks/log.txt",
                "cp pre-commit .git/hooks/pre-commit",
                "rm rust/crates/fw-hooks/src/guards.rs",
                "rm daemon/daemon.lock",
                "echo x>config.json",
            ] {
                assert_eq!(inspect(cmd, Some(cwd), false), None, "{cwd}: {cmd}");
            }
        }
    }

    #[test]
    fn budget_does_not_override_denies() {
        let pad = " ".repeat(60_000);
        for (cmd, reason) in [
            ("deploy prod", "publish"),
            (
                "python tools/coach_lessons.py approve L1",
                "coach-owner-decision",
            ),
        ] {
            check("Bash", &format!("{cmd}{pad}"), "deny", reason);
            check("Bash", &format!("{pad}{cmd}"), "deny", reason);
        }
        let half = " ".repeat(30_000);
        check(
            "Bash",
            &format!("{half}python tools/coach_lessons.py approve L1{half}"),
            "deny",
            "coach-owner-decision",
        );
    }

    #[test]
    fn review_does_not_override_control_denies() {
        check(
            "Bash",
            "rm ~/.fleet-watch/hooks-config.json; echo '",
            "deny",
            "self_repo_guard",
        );
        check("Bash", "echo '", "ask", "shell-syntax");
        for prefix in [
            "git log HEAD^^",
            "echo $'x'",
            "iex $x",
            "cmd /c dir",
            "echo \u{200b}",
            "pwsh -enc RwBlAHQALQBEAGEAdABlAA==",
        ] {
            check(
                "Bash",
                &format!("{prefix}; rm ~/.fleet-watch/hooks-config.json"),
                "deny",
                "self_repo_guard",
            );
        }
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
            assert_eq!(inspect(&cmd, None, false), None);
        }
    }

    #[test]
    fn invisible_ranges() {
        check(
            "PowerShell",
            "@'\ntext\u{e0001}\n'@",
            "ask",
            "invisible-control",
        );
        for c in [
            '\u{e0000}',
            '\u{e007f}',
            '\u{2028}',
            '\u{2029}',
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
            r"printf '\x72m'",
            r"echo -e '\162m'",
            r"printf \u0072m",
            r"echo -e \U0000002e",
        ] {
            check("Bash", cmd, "ask", "shell-escape");
        }
    }

    #[test]
    fn windows_indirection_and_separators() {
        check("Bash", "echo \"\x60date\x60\"", "ask", "windows-evasion");
        for cmd in [
            "c^md /c foo",
            "cmd.exe /d /s /Cecho",
            "cmd /c echo test ^& whoami",
            "cmd /q/c dir",
            "start cmd /c dir",
            "Invoke-Command ([scriptblock]::Create($x))",
            "icm ([scriptblock]::Create($x))",
            "pwsh \u{2013}enc RwBlAHQALQBEAGEAdABlAA==",
            "pwsh \u{2014}enc RwBlAHQALQBEAGEAdABlAA==",
            "pwsh \u{2015}enc RwBlAHQALQBEAGEAdABlAA==",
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
            "echo x>~/.fleet-watch/config.json",
            "ls # don't\nrm ~/.claude/settings.json",
            "rm ~/.claude/settings.json:stream",
            "echo x >> .collab/ref/grants.md",
            "Set-Content C:\\Users\\example\\.fleet-watch\\daemon\\hooks_toggles.json false",
            "sh -c 'rm ~/.fleet-watch/daemon/daemon.lock'",
            "tee ~/.claude/c-watchdog/hooks-guard-config.json",
            "del grants_approved.sha256",
            "taskkill /IM fw-daemon.exe",
            "env A=b rm ~/.fleet-watch/config.json",
            "rm grant?.md",
            "rm .collab/ref/grant?.md",
            "rm .collab/ref/grant[s].md",
            "rm ~/.fleet-watch/hooks*",
            "sed -Ei 's/a/b/' ~/.claude/settings.json",
            "nohup ln -s x ~/.fleet-watch/tools/run",
            "time dd if=x of=.collab/ref/grants.md",
            "time -p rm ~/.fleet-watch/tools/sample",
            "busybox install x ~/.fleet-watch/tools/worker",
            "del .collab/ref/grants.md::$DATA",
            "del grants_approved.sha256:stream",
        ] {
            check("Monitor", cmd, "deny", "self_repo_guard");
        }
        assert_eq!(
            inspect("cd ~/.fleet-watch && rm config.json", None, false),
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
