//! Literal shell inspection only. No expansion, filesystem access or subprocesses.
use super::{envelope, protected_branches::shell_command, threats, Checked, Failure, COMMANDS};
use fw_core::threat_patterns::{self, braces, rules as threat_rules, words};
use std::collections::BTreeSet;

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;

use threat_patterns::shell::{lex, Budget, LexIssue, BYTES, NEXT_READING};
pub(super) use threat_patterns::shell::{CommandSegment, PARAM_PREFIX};
#[cfg(test)]
use threat_patterns::shell::{NESTING, STEPS, TOKENS};
use threat_patterns::shell_args::{
    is_posix_shell, is_powershell, powershell_args, shell_args, sourced_file, su_args,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::guards) enum Finding {
    ParserBudgetExceeded,
    Invisible,
    Escape,
    Windows,
    SelfRepo,
    TokenTransfer,
    ThreatDeny(&'static str, &'static str),
    Syntax,
}

impl Finding {
    pub(in crate::guards) fn details(self) -> (&'static str, &'static str) {
        match self {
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
            Self::TokenTransfer => (
                threat_rules::TOKEN_TRANSFER.id,
                threat_rules::TOKEN_TRANSFER.message,
            ),
            Self::ThreatDeny(code, message) => (code, message),
            Self::Syntax => ("shell-syntax", "Incomplete shell quoting requires review."),
        }
    }

    pub(in crate::guards) fn is_deny(self) -> bool {
        matches!(self, Self::SelfRepo | Self::ThreatDeny(_, _))
    }

    pub(in crate::guards) fn response(self) -> String {
        let (code, message) = self.details();
        envelope(
            COMMANDS,
            if self.is_deny() {
                "deny"
            } else {
                "ask"
            },
            code,
            message,
        )
    }
}

impl From<LexIssue> for Finding {
    fn from(issue: LexIssue) -> Self {
        match issue {
            LexIssue::ParserBudgetExceeded => Self::ParserBudgetExceeded,
            LexIssue::Invisible => Self::Invisible,
            LexIssue::Escape => Self::Escape,
            LexIssue::Windows => Self::Windows,
            LexIssue::Syntax => Self::Syntax,
        }
    }
}

pub(super) fn split(text: &str) -> Checked<Vec<Vec<String>>> {
    lex(text, &mut Budget::default(), &mut None, false, false)
        .map(|segments| segments.into_iter().map(|s| s.words).collect())
        .map_err(|reason| match reason {
            LexIssue::ParserBudgetExceeded => Failure::ParserBudgetExceeded,
            _ => Failure::Invalid,
        })
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Location {
    #[default]
    Ordinary,
    Controls,
    Claude,
    Codex,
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
    } else if path.ends_with("/.codex") || path == ".codex" {
        Location::Codex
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
        || (matches!(parent, Location::Claude)
            && (matches!(name, "settings.json" | "settings.local.json") || glob))
        || (matches!(parent, Location::Codex)
            && (name == "config" || name.starts_with("config.") || glob))
        || (matches!(parent, Location::Grants) && (name == "grants.md" || glob))
        || (glob && name.starts_with("grant"))
}

fn self_repo_guard(exe: &str, args: &[String], raw_args: &[String], local: Location) -> bool {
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
            | "clc"
            | "out-file"
            | "move-item"
            | "mi"
            | "copy-item"
            | "cpi"
            | "rename-item"
            | "rni"
            | "new-item"
            | "ni"
            | "set-item"
            | "si"
            | "icacls"
            | "ln"
            | "install"
    ) || (exe == "sed" && threats::has_in_place_flag(exe, raw_args));
    write && args.iter().any(|p| protected(p, local))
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
        return Some(Finding::ParserBudgetExceeded);
    }
    let mut review = None;
    let mut threat_deny: Option<Finding> = None;
    let mut pending = vec![(text.to_owned(), 0, local, powershell, false)];
    // Commands with a brace are read a second time, after all others.
    let mut with_braces = Vec::new();
    // Both readings of a command pass on the same nested commands.
    let mut seen = BTreeSet::new();
    while let Some((item, second)) = pending
        .pop()
        .map(|item| (item, false))
        .or_else(|| with_braces.pop().map(|item| (item, true)))
    {
        let (body, depth, start, powershell, proxy_set) = item;
        let mut local = start;
        if depth > 4 {
            return threat_deny.or(Some(Finding::ParserBudgetExceeded));
        }
        let segments = if second {
            match braces::lex(&body, &mut Budget::default(), &mut None, powershell) {
                Ok(Some(segments)) => segments,
                Ok(None) => continue,
                Err(reason) => return threat_deny.or(Some(reason.into())),
            }
        } else {
            if !seen.insert((body.clone(), local, powershell, proxy_set)) {
                continue;
            }
            if body.contains(['{', '}']) {
                with_braces.push((body.clone(), depth, local, powershell, proxy_set));
            }
            let mut issue = None;
            let segments = match lex(&body, &mut budget, &mut issue, true, powershell) {
                Ok(segments) => segments,
                Err(reason) => return threat_deny.or(Some(reason.into())),
            };
            if let Some(issue) = issue {
                if !matches!(issue, LexIssue::Invisible) || crate::guards::unicode::has_invisible_or_bidi(&body) {
                    review = Some(issue.into());
                }
            }
            segments
        };
        let proxy_set = proxy_set || threat_patterns::sets_proxy_env(&body);
        let creates_script = body.to_ascii_lowercase().contains("[scriptblock]::create");
        let lower_commands: Vec<Vec<String>> = segments
            .iter()
            .map(|seg| {
                seg.words
                    .iter()
                    .map(|w| w.to_ascii_lowercase())
                    .collect::<Vec<_>>()
            })
            .collect();
        for (seg, words) in segments.iter().zip(lower_commands.iter()) {
            for sub in &seg.double_quoted_subs {
                pending.push((sub.clone(), depth + 1, local, powershell, proxy_set));
            }
            for (i, pair) in words.windows(2).enumerate() {
                if seg.quoted[i] || !words::is_output_redirect(&pair[0]) {
                    continue;
                }
                if protected(&pair[1], local) {
                    return Some(Finding::SelfRepo);
                }
                if threat_patterns::is_agent_persistence_target(&pair[1]) {
                    threat_deny.get_or_insert(Finding::ThreatDeny(
                        threat_rules::AGENT_CONFIG_SHELL_RULE.id,
                        threat_rules::AGENT_CONFIG_SHELL_RULE.message,
                    ));
                }
            }
            let mut offset = 0usize;
            while offset < words.len() {
                let program = &words[offset];
                let is_q = seg.quoted.get(offset).copied().unwrap_or(false);
                if !is_q
                    && matches!(
                        program.as_str(),
                        "if" | "then" | "else" | "elif" | "do" | "!" | "while" | "until"
                    )
                {
                    offset += 1;
                    continue;
                }
                if let Some(span) = words::redirect_span(words, &seg.quoted, offset) {
                    offset += span;
                    continue;
                }
                if powershell {
                    if let Some(span) =
                        words::powershell_assignment_span(words, &seg.quoted, offset)
                    {
                        offset += span;
                        continue;
                    }
                }
                // Redirects are not arguments. Their targets were checked above.
                let (plain_args, _) =
                    words::strip_redirects(&seg.words[offset + 1..], &seg.quoted[offset + 1..]);
                let args: Vec<String> = plain_args.iter().map(|a| a.to_ascii_lowercase()).collect();
                let base = program.rsplit(['/', '\\']).next().unwrap_or("");
                let exe = base.strip_suffix(".exe").unwrap_or(base);
                if exe.contains('^') && exe.replace('^', "") == "cmd" {
                    review = Some(Finding::Windows);
                }
                if self_repo_guard(exe, &args, &plain_args, local) {
                    return Some(Finding::SelfRepo);
                }
                if threats::writes_agent_persistence(exe, &plain_args) {
                    threat_deny.get_or_insert(Finding::ThreatDeny(
                        threat_rules::AGENT_CONFIG_SHELL_RULE.id,
                        threat_rules::AGENT_CONFIG_SHELL_RULE.message,
                    ));
                }
                match exe {
                    "cd" | "pushd" | "set-location" => {
                        if let Some(dir) = plain_args.last() {
                            let path = dir.to_ascii_lowercase().replace('\\', "/");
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
                    "." | "source" if !sourced_file(&plain_args).1 => {
                        review.get_or_insert(Finding::Syntax);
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
                    _ if is_posix_shell(exe)
                        || is_powershell(exe)
                        || matches!(exe, "eval" | "su") =>
                    {
                        if is_powershell(exe) && threat_patterns::pwsh_has_encoded_arg(&args) {
                            review = Some(Finding::Windows);
                        }
                        let inner = shell_command(exe, &plain_args).unwrap_or_else(|_| {
                            review.get_or_insert(Finding::Syntax);
                            text_after_unknown_option(exe, &plain_args)
                        });
                        if !inner.is_empty() {
                            let powershell = is_powershell(exe);
                            pending.push((inner, depth + 1, local, powershell, proxy_set));
                        }
                    }
                    "rg" | "git" => {
                        let Some(programs) = words::search_programs(exe, &plain_args) else {
                            return threat_deny.or(Some(Finding::ParserBudgetExceeded));
                        };
                        // These run through a POSIX shell, whichever shell starts them.
                        for program in programs {
                            pending.push((program, depth + 1, local, false, proxy_set));
                        }
                    }
                    "sudo" | "doas" | "env" | "command" | "exec" | "xargs" | "wsl" | "nice"
                    | "timeout" | "nohup" | "time" | "busybox" | "start" | "stdbuf" | "setsid"
                    | "ionice" | "builtin" | "coproc" => {
                        let skip_time_p =
                            exe == "time" && plain_args.first().is_some_and(|flag| flag == "-p");
                        let wrapper_slice = if skip_time_p {
                            &plain_args[1..]
                        } else {
                            &plain_args[..]
                        };
                        let Ok(rest) = super::protected_branches::wrapper_args(exe, wrapper_slice)
                        else {
                            // Lookup-only options such as sudo --list never run the operand.
                            if !matches!(crate::guards::wrappers::wrapper_args(exe, wrapper_slice), Ok([])) {
                                review.get_or_insert(Finding::Syntax);
                            }
                            break;
                        };
                        // Count the wrapper's own arguments, stepping over redirects.
                        let mut own_args = plain_args.len() - rest.len();
                        offset += 1;
                        while own_args > 0 {
                            let span = words::redirect_span(words, &seg.quoted, offset);
                            own_args -= usize::from(span.is_none());
                            offset += span.unwrap_or(1);
                        }
                        continue;
                    }
                    _ if program.contains('=') && !program.starts_with('-') => {
                        offset += 1;
                        continue;
                    }
                    _ => {}
                }
                break;
            }
            if seg.separator_after == Some(NEXT_READING) {
                local = start;
            }
        }
        if let Some(finding) = threats::inspect_executable_commands(&segments, proxy_set) {
            if finding.severity == threat_patterns::ThreatSeverity::High
                && finding.rule_id == threat_rules::TOKEN_TRANSFER.id
            {
                review.get_or_insert(Finding::TokenTransfer);
            } else {
                threat_deny.get_or_insert_with(|| threat_finding_to_deny(&finding));
            }
        }
    }
    threat_deny.or(review)
}

/// What a shell may run although its arguments are not fully known here.
fn text_after_unknown_option(exe: &str, args: &[String]) -> String {
    let text = match exe {
        "su" => su_args(args).shell.text(),
        "fish" => shell_args(exe, args).text(),
        _ if is_powershell(exe) => powershell_args(exe, args).text(),
        _ => None,
    };
    text.unwrap_or_default()
}

fn threat_finding_to_deny(finding: &threat_patterns::ThreatFinding) -> Finding {
    let (code, message) = match finding.rule_id.as_str() {
        id if id == threat_rules::AGENT_CONFIG_SHELL_RULE.id => (
            threat_rules::AGENT_CONFIG_SHELL_RULE.id,
            threat_rules::AGENT_CONFIG_SHELL_RULE.message,
        ),
        id if id == threat_rules::CREDENTIAL_READ_RULE.id => (
            threat_rules::CREDENTIAL_READ_RULE.id,
            threat_rules::CREDENTIAL_READ_RULE.message,
        ),
        id if id == threat_rules::SECRET_TRANSFER.id => (
            threat_rules::SECRET_TRANSFER.id,
            threat_rules::SECRET_TRANSFER.message,
        ),
        id if id == threat_rules::EMBEDDED_CREDENTIAL_RULE.id => (
            threat_rules::EMBEDDED_CREDENTIAL_RULE.id,
            threat_rules::EMBEDDED_CREDENTIAL_RULE.message,
        ),
        id if id == threat_rules::FILE_BYTES.id => (
            threat_rules::FILE_BYTES.id,
            threat_rules::FILE_BYTES.message,
        ),
        _ => (
            "threat-pattern-blocked",
            "Command matched a shared Orbis threat pattern.",
        ),
    };
    Finding::ThreatDeny(code, message)
}
