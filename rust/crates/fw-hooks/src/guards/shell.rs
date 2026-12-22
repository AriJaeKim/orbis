//! Literal shell inspection only. No expansion, filesystem access or subprocesses.
#![forbid(unsafe_code)]
use super::{
    envelope, hardline, heredoc, protected_branches::shell_command,
    self_repo::{is_dotnet_file_op, location, protected, self_repo_guard, Location},
    unicode, Checked, Failure, COMMANDS,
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

fn is_windows_backslash(word: &str, next: Option<char>, after_next: Option<char>) -> bool {
    let b = word.as_bytes();
    if (b.len() >= 2 && b[b.len() - 1] == b':' && b[b.len() - 2].is_ascii_alphabetic())
        || word.contains(":\\")
        || word.starts_with("\\\\")
        || word.starts_with(".\\")
        || word.starts_with("..\\")
        || ((word == "." || word == "..") && next != Some('/'))
        || (word.is_empty()
            && next == Some('\\')
            && after_next.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '?' | '.')))
    {
        return true;
    }
    let head = word.split('\\').next().unwrap_or("");
    matches!(
        head.to_ascii_uppercase().as_str(),
        "HKCU"
            | "HKLM"
            | "HKCR"
            | "HKU"
            | "HKCC"
            | "HKEY_CURRENT_USER"
            | "HKEY_LOCAL_MACHINE"
            | "HKEY_CLASSES_ROOT"
            | "HKEY_USERS"
            | "HKEY_CURRENT_CONFIG"
    )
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
    let mut here: Option<char> = None;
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
        if let Some(hq) = here {
            if at_start && c == hq && next == Some('@') {
                here = None;
                chars.next();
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
        if scan
            && c == '\\'
            && matches!(next, Some('x' | 'u' | 'U' | '0'..='7'))
            && chars
                .clone()
                .nth(1)
                .is_some_and(|(_, v)| v.is_ascii_hexdigit())
            && words.first().is_some_and(|v: &String| {
                match v.rsplit(['/', '\\']).next() {
                    Some("printf") => true,
                    Some("echo") => words.get(1).is_some_and(|v| {
                        v.strip_prefix('-').is_some_and(|f| {
                            f.contains('e') && f.bytes().all(|b| matches!(b, b'e' | b'n' | b'E'))
                        })
                    }),
                    _ => false,
                }
            })
        {
            *review = Some(Finding::Escape);
        }
        if c == '\\' && !powershell && quote != Some('\'') {
            if quote == Some('"') {
                if matches!(next, Some('"' | '\\')) {
                    started = true;
                    escaped = true;
                    continue;
                }
            } else if next == Some('\n') {
                chars.next();
                continue;
            } else if next.is_some()
                && !is_windows_backslash(&word, next, chars.clone().nth(1).map(|(_, ch)| ch))
            {
                started = true;
                escaped = true;
                continue;
            }
        }
        if matches!(c, '\'' | '"')
            && quote.is_none()
            && powershell
            && word.ends_with('@')
            && matches!(next, Some('\r' | '\n'))
        {
            here = Some(c);
            started = true;
            continue;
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
            let mut bdepth = 1usize;
            let mut bquote: Option<char> = None;
            let mut bescaped = false;
            let mut close = None;
            let mut count = 0usize;
            for (rel, ch) in text[index + 1..].char_indices() {
                budget.steps = budget.steps.checked_sub(1).ok_or(Exhausted)?;
                count += 1;
                if bescaped {
                    bescaped = false;
                    continue;
                }
                if let Some(bq) = bquote {
                    if bq == '"' && ch == '\\' && !powershell {
                        bescaped = true;
                    } else if ch == bq {
                        bquote = None;
                    }
                    continue;
                }
                match ch {
                    '\\' if !powershell => bescaped = true,
                    '\'' | '"' => bquote = Some(ch),
                    '{' => {
                        bdepth += 1;
                        if bdepth > NESTING {
                            return Err(Exhausted);
                        }
                    }
                    '}' => {
                        bdepth -= 1;
                        if bdepth == 0 {
                            close = Some(index + 1 + rel);
                            break;
                        }
                    }
                    ' ' | '\n' | '\r' | '\t' | ';' | '|' | '&' => break,
                    _ => {}
                }
            }
            if let Some(end) = close {
                word.push_str(&text[index..=end]);
                started = true;
                for _ in 0..count {
                    chars.next();
                }
                continue;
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
            if c == '&' && next == Some('>') {
                chars.next();
                if chars.peek().map(|&(_, ch)| ch) == Some('>') {
                    chars.next();
                }
                words.push(">".into());
            } else if c == '>' {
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
    if quote.is_some() || here.is_some() {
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
    let mut det_policy = super::command_policy::Policy::default();
    let mut pending = Vec::new();
    if let Ok(variants) = super::deobfuscate::deobfuscated_variants(&lex_root) {
        pending.extend(
            variants
                .into_iter()
                .map(|v| (v, 0, local, powershell, true)),
        );
    }
    pending.push((lex_root, 0, local, powershell, false));
    while let Some((raw_body, depth, mut local, powershell, detection_only)) = pending.pop() {
        // Rewritten text can lose escape characters. Only the original source
        // determines syntax review, but any variant can trigger a control deny.
        let mut review = original_review;
        if depth > 4 {
            return Some(budget_or_hardline(text));
        }
        let body = if depth > 0 && !powershell && raw_body.contains("<<") {
            match heredoc::mask_inert_heredoc_bodies(&raw_body) {
                Ok(masked) => masked,
                Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
                Err(_) => raw_body,
            }
        } else {
            raw_body
        };
        if !detection_only {
            let (literal, reason) = super::command_policy::stdin_commands(&body, powershell);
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
        for mut raw_words in commands {
            if raw_words.iter().any(|w| w.contains('{')) {
                raw_words = match super::command_context::expand(&raw_words) {
                    Ok(v) => v,
                    Err(_) => return Some(budget_or_hardline(text)),
                };
            }
            let lower_words: Vec<String> = raw_words
                .iter()
                .map(|w| w.to_ascii_lowercase())
                .collect();
            if lower_words
                .windows(2)
                .any(|pair| pair[0] == ">" && protected(&pair[1], local))
            {
                return Some(Finding::SelfRepo);
            }
            if file_write
                && lower_words
                    .iter()
                    .any(|a| a.split(',').any(|item| protected(item.trim(), local)))
            {
                return Some(Finding::SelfRepo);
            }
            file_write = lower_words.first().is_some_and(|a| is_dotnet_file_op(a));
            let mut offset = 0usize;
            while offset < lower_words.len() {
                let program = &lower_words[offset];
                let args = &lower_words[offset + 1..];
                let raw_args = &raw_words[offset + 1..];
                if program == ">" {
                    offset = (offset + 2).min(lower_words.len());
                    continue;
                }
                if hardline::is_shell_keyword(program)
                    || (program.contains('=') && !program.starts_with('-'))
                {
                    offset += 1;
                    continue;
                }
                let base = program.rsplit(['/', '\\']).next().unwrap_or("");
                let exe = base.strip_suffix(".exe").unwrap_or(base);
                if exe.contains('^') && exe.replace('^', "") == "cmd" {
                    review = Some(Finding::Windows);
                }
                if !detection_only {
                    if let Some(reason) = policy.inspect(program, exe, args, powershell) {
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
                } else if let Some(reason) = det_policy.inspect(program, exe, args, powershell) {
                    if reason.is_deny() {
                        return Some(reason);
                    }
                    if matches!(reason, Finding::SensitiveRead | Finding::Startup) {
                        original_review.get_or_insert(reason);
                    }
                }
                if self_repo_guard(exe, args, local) {
                    return Some(Finding::SelfRepo);
                }
                if let Ok(inners) = super::command_context::embedded(exe, raw_args) {
                    for inner in inners {
                        if inner != body {
                            pending.push((inner, depth + 1, local, false, detection_only));
                        }
                    }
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
                    "iex" | "invoke-expression" => {
                        review = Some(Finding::Windows);
                        if let Ok(inner) = shell_command(exe, raw_args) {
                            if !inner.is_empty() && inner != body {
                                pending.push((inner, depth + 1, local, true, detection_only));
                            }
                        }
                    }
                    "invoke-command" | "icm" if creates_script => review = Some(Finding::Windows),
                    "cmd"
                        if args.iter().any(|a| {
                            a.starts_with('/')
                                && a.split('/').any(|flag| flag.starts_with(['c', 'k', 'r']))
                        }) =>
                    {
                        review = Some(Finding::Windows);
                        if let Ok(inner) = shell_command(exe, raw_args) {
                            if !inner.is_empty() && inner != body {
                                pending.push((inner, depth + 1, local, false, detection_only));
                            }
                        }
                    }
                    e if super::protected_branches::is_command_carrier(e, raw_args) => {
                        match shell_command(e, raw_args) {
                            Ok(inner) if !inner.is_empty() && inner != body => {
                                pending.push((inner, depth + 1, local, false, detection_only));
                            }
                            Ok(_) => {}
                            Err(_) => {
                                review.get_or_insert(Finding::Syntax);
                            }
                        }
                    }
                    "pwsh" | "powershell" | "sh" | "trap" | "watch" | "tmux" | "script"
                    | "fish" | "ash" | "csh" | "tcsh" | "bash" | "dash" | "zsh" | "ksh"
                    | "eval" | "su" | "start-process" | "saps" | "forfiles" => {
                        if matches!(exe, "pwsh" | "powershell")
                            && super::windows_hardline::find_encoded_ps_arg(raw_args).is_some()
                        {
                            review = Some(Finding::Windows);
                        }
                        match shell_command(exe, raw_args) {
                            Ok(inner) if !inner.is_empty() && inner != body => {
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
                    e if super::tmux::is_send_keys(e) => {
                        if let Ok(inner) = shell_command(e, raw_args) {
                            if !inner.is_empty() && inner != body {
                                pending.push((inner, depth + 1, local, false, detection_only));
                            }
                        }
                    }
                    e if hardline::is_wrapper(e) => {
                        let w_args = match (exe, raw_args.split_first()) {
                            ("time", Some((flag, rest))) if flag == "-p" => rest,
                            _ => raw_args,
                        };
                        let rest = match super::protected_branches::wrapper_args(exe, w_args) {
                            Ok(rest) => rest,
                            Err(_) => {
                                review.get_or_insert(Finding::Syntax);
                                super::protected_branches::fallback_wrapper_tail(exe, w_args)
                            }
                        };
                        offset = raw_words.len() - rest.len();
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
