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
    SensitiveTransfer,
    SensitiveRead,
    Startup,
    Hardline(hardline::HardlineKind),
    Syntax,
}

impl Finding {
    pub(super) fn is_deny(self) -> bool {
        matches!(
            self,
            Self::SensitiveTransfer | Self::SelfRepo | Self::Hardline(_)
        )
    }

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::ParserBudgetExceeded => "ParserBudgetExceeded",
            Self::Invisible => "invisible-control",
            Self::Escape => "shell-escape",
            Self::Windows => "windows-evasion",
            Self::SelfRepo => "self_repo_guard",
            Self::SensitiveTransfer => "credential-transfer",
            Self::SensitiveRead => "credential-read",
            Self::Startup => "startup-write",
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
            Self::SensitiveTransfer => "Command may transmit credentials.",
            Self::SensitiveRead => "Credential access requires review.",
            Self::Startup => "Startup or agent instruction changes require review.",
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
    let mut chars = text.char_indices().peekable();
    let mut comment = false;
    let mut here = false;
    let mut line_start = true;
    let mut escaped = false;
    let mut substitutions = 0usize;
    while let Some((index, c)) = chars.next() {
        budget.steps = budget.steps.checked_sub(1).ok_or(Exhausted)?;
        let next = chars.peek().map(|&(_, ch)| ch);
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
        if quote.is_none()
            && !started
            && c == '#'
            && super::ansi_c::is_shell_comment_start(text, index)
        {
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
        if c == '\''
            && quote.is_none()
            && powershell
            && word == "@"
            && matches!(next, Some('\r' | '\n'))
        {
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
                    && chars
                        .clone()
                        .nth(1)
                        .is_some_and(|(_, v)| v.is_ascii_hexdigit())
                    && words.first().is_some_and(|v: &String| {
                        match v.rsplit(['/', '\\']).next() {
                            Some("printf") => true,
                            Some("echo") => words.get(1).is_some_and(|v| {
                                v.strip_prefix('-').is_some_and(|f| {
                                    f.contains('e')
                                        && f.bytes().all(|b| matches!(b, b'e' | b'n' | b'E'))
                                })
                            }),
                            _ => false,
                        }
                    }) =>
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
        if quote.is_none() && c == '{' && (started || next.is_some_and(|v| !v.is_whitespace())) {
            if let Some(close) = text[index + 1..].find(['}', '{', ' ', '\n', '\t', ';', '|', '&'])
            {
                let end = index + 1 + close;
                if text.as_bytes()[end] == b'}' {
                    let count = text[index + 1..=end].chars().count();
                    budget.steps = budget.steps.checked_sub(count).ok_or(Exhausted)?;
                    word.push_str(&text[index..=end]);
                    started = true;
                    for _ in 0..count {
                        chars.next();
                    }
                    continue;
                }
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
        } else if c.is_ascii_whitespace() || ";|&(){}".contains(c) || c == '\x60' || c == '>' {
            if c == '>' && word.bytes().all(|b| b.is_ascii_digit()) {
                word.clear();
                started = false;
            }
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
            if c == '>' {
                if matches!(next, Some('|' | '>' | '&')) {
                    chars.next();
                }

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
    split_dialect(text, false)
}
pub(super) fn split_dialect(text: &str, ps: bool) -> Checked<Vec<Vec<String>>> {
    lex(text, &mut Budget::default(), &mut None, false, ps).map_err(|reason| match reason {
        Finding::ParserBudgetExceeded => Failure::ParserBudgetExceeded,
        _ => Failure::Invalid,
    })
}

pub(super) fn split_lenient(text: &str, powershell: bool) -> Checked<Vec<Vec<String>>> {
    lex(text, &mut Budget::default(), &mut None, true, powershell).map_err(|reason| match reason {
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
    let unwrapped = match super::windows_hardline::ps_param_value(path) {
        Some((_, val)) => val,
        None => path,
    };
    let path = unwrapped.replace('\\', "/");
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
        ".fleet-watch" | ".orbis" | "c-watchdog" | ".claude" | "grants_approved.sha256"
    ) || matches!(parent, Location::Controls)
        || (relative && matches!(local, Location::Controls))
        || (matches!(parent, Location::Claude)
            && (matches!(name, "settings.json" | "settings.local.json") || glob))
        || (matches!(parent, Location::Grants) && (name == "grants.md" || glob))
        || (glob && name.starts_with("grant"))
}

/// Files a download command writes. Arguments are already lowercase.
fn download_outputs<'a>(exe: &str, args: &'a [String]) -> Vec<&'a str> {
    if matches!(exe, "certutil" | "bitsadmin" | "start-bitstransfer") {
        return args.iter().map(String::as_str).collect();
    }
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let Some(flag) = arg.strip_prefix(PARAM_PREFIX) else {
            continue;
        };
        if let Some(long) = flag.strip_prefix('-') {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            if matches!(
                name,
                "output"
                    | "output-document"
                    | "output-dir"
                    | "output-file"
                    | "directory-prefix"
                    | "out"
                    | "dir"
            ) {
                out.extend(value.or_else(|| it.next().map(String::as_str)));
            }
            continue;
        }
        let (name, value) = flag
            .split_once(':')
            .map_or((flag, None), |(n, v)| (n, Some(v)));
        if name.len() >= 4 && "outfile".starts_with(name) {
            out.extend(value.or_else(|| it.next().map(String::as_str)));
            continue;
        }
        // `-o` may follow bundled switches and carry its value (`-fsslofile`).
        let takes_path: &[char] = if exe == "wget" {
            &['o', 'p', 'a']
        } else {
            &['o']
        };
        let switches = "fsslkgijnvaq0123456#rpbchx";
        if let Some(at) = flag.find(takes_path) {
            if flag[..at].chars().all(|c| switches.contains(c)) {
                match &flag[at + 1..] {
                    "" => out.extend(it.next().map(String::as_str)),
                    attached => out.push(attached),
                }
            }
        }
    }
    out
}

fn self_repo_guard(exe: &str, args: &[String], local: Location) -> bool {
    if exe == "pkill" {
        return args
            .iter()
            .any(|a| super::command_policy::process_pattern(a));
    }
    if matches!(exe, "stop-process" | "taskkill" | "killall") {
        return args.iter().any(|a| super::command_policy::process_name(a));
    }
    if super::fetch_exec::is_fetch_command(exe) {
        return download_outputs(exe, args)
            .iter()
            .any(|p| protected(p, local));
    }
    if matches!(exe, "python" | "python3" | "py" | "[io.file]::writealltext") {
        return args.iter().any(|a| {
            a.contains("open(")
                && a.split(['\'', '"']).any(|p| protected(p, local))
                && a.split(['\'', '"'])
                    .any(|p| matches!(p, "a" | "w" | "wb" | "x"))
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
    ) || (exe == "find" && args.iter().any(|a| a == "-delete"))
        || (matches!(exe, "sed" | "perl")
            && args.iter().any(|a| {
                a.starts_with("--in-place")
                    || a.strip_prefix('-')
                        .is_some_and(|flags| !flags.starts_with('-') && flags.contains('i'))
            }));
    write
        && args.iter().any(|p| {
            protected(p, local)
                || (p.contains(',')
                    && super::windows_hardline::ps_array_items(p)
                        .any(|item| protected(item, local)))
        })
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
    let mut original_review = unicode::has_invisible_or_bidi(text).then_some(Finding::Invisible);
    let lex_root = match heredoc::mask_inert_heredoc_bodies(text) {
        Ok(masked) => masked,
        Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
        Err(_) => text.to_owned(),
    };
    let mut policy = super::command_policy::Policy::default();
    let mut pending = Vec::new();
    if let Ok(variants) = super::deobfuscate::deobfuscated_variants(&lex_root) {
        pending.extend(
            variants
                .into_iter()
                .map(|v| (v, 0, local, powershell, true)),
        );
    }
    pending.push((lex_root, 0, local, powershell, false));
    while let Some((body, depth, mut local, powershell, detection_only)) = pending.pop() {
        // Rewritten text can lose escape characters. Only the original source
        // determines syntax review, but any variant can trigger a control deny.
        let mut review = original_review;
        if depth > 4 {
            return Some(budget_or_hardline(text));
        }
        if !detection_only {
            let (literal, reason) = super::command_policy::stdin_commands(&body);
            if let Some(reason) = reason {
                if reason.is_deny() {
                    return Some(reason);
                }
                review = Some(reason);
            }
            pending.extend(
                literal
                    .into_iter()
                    .map(|v| (v, depth + 1, local, powershell, false)),
            );
            if body.contains("& (") || body.contains("&(") {
                review.get_or_insert(Finding::Windows);
            }
        }
        let mut sub_budget = super::deobfuscate::ScanBudget::default();
        match super::deobfuscate::extract_double_quoted_substitutions(
            &body,
            powershell,
            &mut sub_budget,
        ) {
            Ok(subs) => {
                pending.extend(
                    subs.into_iter()
                        .map(|v| (v, depth + 1, local, powershell, detection_only)),
                );
            }
            Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
            Err(_) => {}
        }
        if !powershell {
            match heredoc::hidden_commands(&body, &mut sub_budget) {
                Ok(hidden) => pending.extend(
                    hidden
                        .into_iter()
                        .map(|v| (v, depth + 1, local, powershell, true)),
                ),
                Err(_) => return Some(budget_or_hardline(text)),
            }
        }
        let commands = match lex(&body, &mut budget, &mut review, true, powershell) {
            Ok(commands) => commands,
            Err(Finding::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
            Err(reason) => return Some(reason),
        };
        let creates_script = body.to_ascii_lowercase().contains("[scriptblock]::create");
        let mut file_write = false;
        for mut words in commands {
            if words.iter().any(|w| w.contains('{')) {
                words = match super::command_context::expand(&words) {
                    Ok(v) => v,
                    Err(_) => return Some(budget_or_hardline(text)),
                };
            }
            for word in &mut words {
                word.make_ascii_lowercase();
            }
            if words
                .windows(2)
                .any(|pair| pair[0] == ">" && protected(&pair[1], local))
            {
                return Some(Finding::SelfRepo);
            }
            if file_write
                && words
                    .iter()
                    .any(|a| protected(a.split(',').next().unwrap_or(a), local))
            {
                return Some(Finding::SelfRepo);
            }
            file_write = words
                .first()
                .is_some_and(|a| a == "[io.file]::writealltext");
            let mut parts = words.as_slice();
            while let Some((program, args)) = parts.split_first() {
                let base = program.rsplit(['/', '\\']).next().unwrap_or("");
                let exe = base.strip_suffix(".exe").unwrap_or(base);
                if exe.contains('^') && exe.replace('^', "") == "cmd" {
                    review = Some(Finding::Windows);
                }
                if exe == ">" {
                    parts = args.get(1..).unwrap_or_default();
                    continue;
                }
                if !detection_only {
                    if let Some(reason) = policy.inspect(exe, args, powershell) {
                        if reason.is_deny() {
                            return Some(reason);
                        }
                        review.get_or_insert(reason);
                    }
                    if !matches!(
                        exe,
                        "cat"
                            | "get-content"
                            | "gc"
                            | "echo"
                            | "printf"
                            | "rg"
                            | "grep"
                            | "ls"
                            | "git"
                    ) && args.iter().any(|a| protected(a, local))
                    {
                        review.get_or_insert(Finding::Syntax);
                    }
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
                    e if super::protected_branches::is_command_carrier(e, args) => {
                        match shell_command(e, args) {
                            Ok(inner) if !inner.is_empty() => {
                                pending.push((inner, depth + 1, local, false, detection_only));
                            }
                            Ok(_) => {}
                            Err(_) => {
                                review.get_or_insert(Finding::Syntax);
                            }
                        }
                    }
                    "pwsh" | "powershell" | "sh" | "trap" | "watch" | "tmux" | "script"
                    | "fish" | "ash" | "csh" | "tcsh" | "bash" | "dash" | "zsh" | "eval" | "su"
                    | "start-process" | "saps" | "send-keys" => {
                        if matches!(exe, "pwsh" | "powershell")
                            && super::windows_hardline::find_encoded_ps_arg(args).is_some()
                        {
                            review = Some(Finding::Windows);
                        }
                        match shell_command(exe, args) {
                            Ok(inner) if !inner.is_empty() => {
                                pending.push((
                                    inner,
                                    depth + 1,
                                    local,
                                    matches!(exe, "pwsh" | "powershell"),
                                    detection_only,
                                ));
                            }
                            Ok(_) => {}
                            Err(_) => {
                                review.get_or_insert(Finding::Syntax);
                            }
                        }
                    }
                    e if hardline::is_wrapper(e) => {
                        let args = match (exe, args.split_first()) {
                            ("time", Some((flag, rest))) if flag == "-p" => rest,
                            _ => args,
                        };
                        match super::protected_branches::wrapper_args(exe, args) {
                            Ok(rest) => parts = rest,
                            Err(_) => {
                                review.get_or_insert(Finding::Syntax);
                                parts = super::protected_branches::fallback_wrapper_tail(exe, args);
                            }
                        }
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
        if !detection_only {
            original_review = review;
        }
    }
    match hardline::inspect_hardline(text, powershell, cwd) {
        Ok(Some(kind)) => return Some(Finding::Hardline(kind)),
        Ok(None) => {}
        Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
        Err(_) => {}
    }
    original_review
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
