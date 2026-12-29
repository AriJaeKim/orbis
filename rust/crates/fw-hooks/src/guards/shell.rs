//! Literal shell inspection only. No expansion, filesystem access or subprocesses.
#![forbid(unsafe_code)]
use super::{
    command_context::readings,
    directories::{self, Tracker},
    hardline, heredoc,
    lex_words::{self, is_windows_backslash, take_descriptor},
    ps_parens, ps_text,
    redirects::{self, Redirect},
    self_repo::{
        holds_grants, is_dotnet_file_op, is_dotnet_folder_op, names_controls, protected,
        self_repo_guard,
    },
    start_process, text_readings, unicode,
    wrappers::{shell_command, wrapper_dir},
    Checked, Failure,
};

pub(super) use super::finding::Finding;

pub(super) const PARAM_PREFIX: [char; 5] = ['-', '/', '\u{2013}', '\u{2014}', '\u{2015}'];
const BYTES: usize = 64 * 1024;
const STEPS: usize = 48 * 1024;
const TOKENS: usize = 4096;
pub(super) const NESTING: usize = 32;

struct Budget {
    steps: usize,
    tokens: usize,
    /// Substitutions inside `${...}` that are being read.
    nested: usize,
    /// Report where a subshell starts and ends, for [`Tracker::command`].
    scopes: bool,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            steps: STEPS,
            tokens: TOKENS,
            nested: 0,
            scopes: false,
        }
    }
}

/// Text to read, with its depth, directory, whether PowerShell reads it, and whether it was
/// rewritten and so only shows denied commands.
type Pending = (String, usize, directories::Dir, bool, bool);

/// Read the command text that a command of `body` carries.
fn nest(pending: &mut Vec<Pending>, body: &str, inner: Pending) {
    if !inner.0.is_empty() && inner.0 != body {
        pending.push(inner);
    }
}

fn push_raw(word: &mut String, raw: &str) {
    word.extend(raw.chars().filter(|&ch| ch != redirects::MARK));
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
    // The current PowerShell word is one string so far.
    let mut sole = false;
    while let Some((index, c)) = chars.next() {
        budget.steps = budget.steps.checked_sub(1).ok_or(Exhausted)?;
        if c == redirects::MARK {
            continue;
        }
        let c = if powershell {
            ps_text::quote_kind(c).unwrap_or(c)
        } else {
            c
        };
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
        if sole && quote.is_none() && matches!(c, '#' | '<' | '-') {
            // A PowerShell argument that starts with a string ends with it.
            budget.tokens = budget.tokens.checked_sub(1).ok_or(Exhausted)?;
            words.push(std::mem::take(&mut word));
            started = false;
        }
        sole &= started && quote.is_some();
        if quote.is_none()
            && !started
            && c == '#'
            && (powershell || super::ansi_c::is_shell_comment_start(text, index))
        {
            comment = true;
            continue;
        }
        if powershell && quote.is_none() && c == '<' && next == Some('#') {
            if started {
                word.push(c);
                continue;
            }
            chars.next();
            let mut last = ' ';
            let closed = loop {
                let Some((_, ch)) = chars.next() else {
                    break false;
                };
                budget.steps = budget.steps.checked_sub(1).ok_or(Exhausted)?;
                if last == '#' && ch == '>' {
                    break true;
                }
                last = ch;
            };
            if !closed {
                if !scan {
                    return Err(Finding::Syntax);
                }
                review.get_or_insert(Finding::Syntax);
            }
            continue;
        }
        if scan
            && c == '\\'
            && matches!(next, Some('x' | 'u' | 'U' | '0'..='7'))
            && chars
                .clone()
                .nth(1)
                .is_some_and(|(_, v)| v.is_ascii_hexdigit())
            && words
                .first()
                .is_some_and(|v: &String| match v.rsplit(['/', '\\']).next() {
                    Some("printf") => true,
                    Some("echo") => words.get(1).is_some_and(|v| {
                        v.strip_prefix('-').is_some_and(|f| {
                            f.contains('e') && f.bytes().all(|b| matches!(b, b'e' | b'n' | b'E'))
                        })
                    }),
                    _ => false,
                })
        {
            *review = Some(Finding::Escape);
        }
        if c == '\\' && !powershell && quote != Some('\'') {
            if quote == Some('"') {
                if matches!(next, Some('"' | '\\' | '$' | '\x60')) {
                    if scan && next == Some('\x60') {
                        *review = Some(Finding::Windows);
                    }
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
            } else if next == Some('\\') {
                // A pair is one separator, so the second one never escapes what follows.
                word.push_str(r"\\");
                chars.next();
                started = true;
                continue;
            }
        }
        if c == '$' && next == Some('$') && !powershell && quote != Some('\'') {
            // The process ID. The second `$` never starts an expansion.
            word.push_str("$$");
            chars.next();
            started = true;
            continue;
        }
        if c == '$' && next == Some('{') && quote != Some('\'') {
            let quoted = quote.is_some();
            let param = lex_words::param(text, index + 1, quoted, powershell, &mut budget.steps)
                .map_err(|_| Exhausted)?;
            // Without inner quotes, a quoted expansion reads the same one character at a time.
            if let Some(param) =
                param.filter(|p| !quoted || (!powershell && text[index..p.end].contains('"')))
            {
                let raw = &text[index..=param.end];
                if scan && !powershell && raw.contains('\x60') {
                    review.get_or_insert(Finding::Windows);
                } else if scan && !powershell && raw.contains("$'") {
                    review.get_or_insert(Finding::Escape);
                }
                push_raw(&mut word, raw);
                started = true;
                while chars.next_if(|&(at, _)| at <= param.end).is_some() {}
                budget.nested += 1;
                if budget.nested > NESTING {
                    return Err(Exhausted);
                }
                let scoped = budget.scopes && !powershell;
                for body in param.bodies {
                    cmds.extend(directories::boundary("(", 0).filter(|_| scoped));
                    cmds.extend(lex(&text[body], budget, review, scan, powershell)?);
                    cmds.extend(directories::boundary(")", 0).filter(|_| scoped));
                }
                budget.nested -= 1;
                continue;
            }
        }
        if matches!(c, '\'' | '"')
            && quote.is_none()
            && powershell
            && word.ends_with('@')
            && ps_text::opens_here_string(chars.peek().map_or("", |&(at, _)| &text[at..]))
        {
            here = Some(c);
            started = true;
            continue;
        }
        if scan && quote == Some('"') {
            if c == '$' && next == Some('(') {
                substitutions += 1;
                if substitutions + depth > NESTING {
                    return Err(Exhausted);
                }
            } else if c == ')' {
                substitutions = substitutions.saturating_sub(1);
            }
        }
        if scan && c == '$' && quote.is_none() && next == Some('\'') {
            *review = Some(Finding::Escape);
        }
        if c == '\x60' && quote != Some('\'') {
            if scan && (!powershell || (words.is_empty() && quote.is_none() && started)) {
                *review = Some(Finding::Windows);
            }
            if powershell && quote.is_none() && matches!(next, Some('\r' | '\n')) {
                // A line continuation.
                if matches!(chars.next(), Some((_, '\r'))) {
                    chars.next_if(|&(_, ch)| ch == '\n');
                }
                continue;
            }
            if powershell && next.is_some() {
                escaped = true;
                started = true;
                continue;
            }
        }
        if quote.is_none() && c == '{' && (started || next.is_some_and(|v| !v.is_whitespace())) {
            if let Some(end) = lex_words::brace_word(text, index, powershell, &mut budget.steps)? {
                push_raw(&mut word, &text[index..=end]);
                started = true;
                while chars.next_if(|&(at, _)| at <= end).is_some() {}
                continue;
            }
        }
        if let Some(q) = quote {
            if c == q && powershell && next.and_then(ps_text::quote_kind) == Some(q) {
                // A doubled quote is a literal quote character.
                chars.next();
                word.push(c);
            } else if c == q {
                quote = None;
            } else {
                word.push(c);
            }
        } else if matches!(c, '"' | '\'') {
            sole = powershell && !started;
            started = true;
            quote = Some(c);
        } else if c == '<' && next == Some('(') {
            started = true;
            word.push_str(redirects::PROCESS);
        } else if c.is_ascii_whitespace() || ";|&(){}<>\x60".contains(c) {
            let mut fd = None;
            if matches!(c, '<' | '>') {
                fd = take_descriptor(&mut word, powershell);
                started &= fd.is_none();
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
            let fd = fd.unwrap_or_default();
            if c == '&' && next == Some('>') {
                chars.next();
                let appends = chars.next_if(|&(_, ch)| ch == '>').is_some();
                words.push(Redirect::output(appends).word(&fd));
            } else if c == '>' {
                let mark = chars.next_if(|&(_, ch)| matches!(ch, '|' | '>' | '&'));
                words.push(Redirect::output(mark.is_some_and(|(_, ch)| ch == '>')).word(&fd));
            } else if c == '<' {
                let kind = match next {
                    Some('>') => Redirect::ReadWrite,
                    Some('&') => Redirect::Duplicate,
                    Some('<') => Redirect::HereDoc,
                    _ => Redirect::Input,
                };
                if kind != Redirect::Input {
                    chars.next();
                }
                let here_string =
                    kind == Redirect::HereDoc && chars.next_if(|&(_, ch)| ch == '<').is_some();
                if kind == Redirect::HereDoc && !here_string {
                    chars.next_if(|&(_, ch)| ch == '-');
                }
                words.push(
                    if here_string {
                        Redirect::HereString
                    } else {
                        kind
                    }
                    .word(&fd),
                );
            } else if !matches!(c, ' ' | '\t') {
                if !words.is_empty() {
                    cmds.push(redirects::order(std::mem::take(&mut words)));
                }
                if budget.scopes && !powershell {
                    cmds.extend(directories::boundary(text, index));
                }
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
        cmds.push(redirects::order(words));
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

/// [`split_lenient`] with the subshell boundaries that [`Tracker::command`] reads.
pub(super) fn split_scoped(text: &str, powershell: bool) -> Checked<Vec<Vec<String>>> {
    let mut budget = Budget {
        scopes: true,
        ..Budget::default()
    };
    lex(text, &mut budget, &mut None, true, powershell).map_err(|reason| match reason {
        Finding::ParserBudgetExceeded => Failure::ParserBudgetExceeded,
        _ => Failure::Invalid,
    })
}

fn budget_or_hardline(text: &str) -> Finding {
    hardline::fallback_inspect(text).map_or(Finding::ParserBudgetExceeded, Finding::Hardline)
}

/// The strictest finding for the text and its other readings.
pub(super) fn inspect(text: &str, cwd: Option<&str>, powershell: bool) -> Option<Finding> {
    let inspect = |reading: &str| inspect_text(reading, cwd, powershell);
    text_readings::strictest(text, powershell, inspect, || budget_or_hardline(text))
}

fn inspect_text(text: &str, cwd: Option<&str>, powershell: bool) -> Option<Finding> {
    let cwd_dir: directories::Dir = cwd
        .filter(|p| p.len() <= 16384)
        .map(|p| p.to_ascii_lowercase().replace('\\', "/").into());
    let mut budget = Budget {
        scopes: true,
        ..Budget::default()
    };
    if text.len() > BYTES {
        return Some(budget_or_hardline(text));
    }
    let mut original_review = unicode::has_invisible_or_bidi(text).then_some(Finding::Invisible);
    let lex_root = match heredoc::mask_inert_heredoc_bodies(text) {
        Ok(masked) => masked,
        Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
        Err(_) => text.to_owned(),
    };
    let Ok(shadowed) = heredoc::redefines_commands(text) else {
        return Some(budget_or_hardline(text));
    };
    let mut policy = super::command_policy::Policy::default();
    let mut det_policy = super::command_policy::Policy::default();
    let mut pending = Vec::new();
    if let Ok(variants) = super::deobfuscate::deobfuscated_variants(&lex_root, powershell) {
        pending.extend(
            variants
                .into_iter()
                .map(|v| (v, 0, cwd_dir.clone(), powershell, true)),
        );
    }
    pending.push((lex_root, 0, cwd_dir, powershell, false));
    // Text over a limit is reported only when nothing else decides the command.
    let mut budget_hit = false;
    let mut wrapped_words = Some(super::wrappers::WRAPPED_WORDS);
    while let Some((raw_body, depth, local, powershell, detection_only)) = pending.pop() {
        let mut dirs = Tracker::new(local.clone());
        // Rewritten text can lose escape characters. Only the original source
        // determines syntax review, but any variant can trigger a control deny.
        let mut review = original_review;
        if depth > 4 {
            return Some(budget_or_hardline(text));
        }
        let (nested, truncated) = text_readings::nested(&raw_body, depth, powershell);
        budget_hit |= truncated;
        for (reading, depth) in nested {
            pending.push((reading, depth, local.clone(), powershell, detection_only));
        }
        let body = if depth > 0 && !powershell && raw_body.contains("<<") {
            match heredoc::mask_nested_heredoc_bodies(&raw_body, shadowed) {
                Ok(masked) => masked.into_owned(),
                Err(Failure::ParserBudgetExceeded) => return Some(budget_or_hardline(text)),
                Err(_) => raw_body,
            }
        } else {
            raw_body
        };
        let body = if powershell {
            ps_text::strip_block_comments(&body).into_owned()
        } else {
            body
        };
        match lex_words::expose_param_hashes(&body, powershell) {
            Ok(Some(exposed)) => {
                pending.push((exposed, depth, local.clone(), powershell, detection_only));
            }
            Ok(None) => {}
            Err(_) => budget_hit = true,
        }
        if let Some(stripped) = powershell.then(|| ps_text::second_reading(&body)).flatten() {
            pending.push((stripped, depth, local.clone(), powershell, true));
        }
        // Detection-only text has lost the quotes that tell a value from a command.
        if powershell && !detection_only {
            if let Some(flat) = ps_parens::flatten(&body) {
                pending.push((flat, depth, local.clone(), powershell, true));
            }
        }
        let piped = body.replace("||", "").contains('|');
        policy.piped |= piped;
        det_policy.piped |= piped;
        let Ok(dotnet) = ps_text::dotnet_calls(&body) else {
            return Some(budget_or_hardline(text));
        };
        let writes_controls = |dir: Option<&str>| {
            dotnet
                .iter()
                .filter(|call| is_dotnet_file_op(&call.name))
                .any(|call| {
                    call.literals().any(|item| {
                        protected(&item, dir)
                            || (is_dotnet_folder_op(&call.name) && holds_grants(&item, dir))
                    })
                })
        };
        if writes_controls(dirs.dir()) {
            return Some(Finding::SelfRepo);
        }
        if !detection_only {
            let (literal, reason) = super::pipelines::stdin_commands(&body, powershell, &local);
            if let Some(reason) = reason {
                if reason.is_deny() {
                    return Some(reason);
                }
                review = Some(reason);
            }
            if powershell {
                // `sh` may read it instead of PowerShell.
                pending.extend(
                    literal
                        .iter()
                        .map(|v| (v.clone(), depth + 1, local.clone(), false, true)),
                );
            }
            pending.extend(
                literal
                    .into_iter()
                    .map(|v| (v, depth + 1, local.clone(), powershell, false)),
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
                        .map(|v| (v, depth + 1, local.clone(), powershell, detection_only)),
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
                        .map(|v| (v, depth + 1, local.clone(), powershell, true)),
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
        let whatif_ok = body.to_ascii_lowercase().contains("whatif")
            && super::whatif::whatif_preview_is_real(&body, powershell);
        for (nth, raw_words) in commands
            .into_iter()
            .flat_map(|words| readings(words, &mut budget_hit).into_iter().enumerate())
        {
            if dirs.command(nth, &raw_words) {
                continue;
            }
            let lower_words: Vec<String> =
                raw_words.iter().map(|w| w.to_ascii_lowercase()).collect();
            for target in redirects::outputs(&lower_words) {
                if protected(target, dirs.dir()) {
                    return Some(Finding::SelfRepo);
                }
                if super::command_policy::is_startup_path(target, dirs.dir()) {
                    if detection_only {
                        original_review.get_or_insert(Finding::Startup);
                    } else {
                        review.get_or_insert(Finding::Startup);
                    }
                }
            }
            let end = redirects::plain(&lower_words).len();
            let mut offset = 0usize;
            // The directory that the options of a wrapper such as `env -C` name.
            let mut wrapped: directories::Dir = None;
            while offset < end {
                let program = &lower_words[offset];
                let args = &lower_words[offset + 1..end];
                let all_args = &lower_words[offset + 1..];
                let raw_args = &raw_words[offset + 1..];
                let before = super::wrappers::keywords(&lower_words[offset..end]);
                if before > 0 || (program.contains('=') && !program.starts_with('-')) {
                    offset += before.max(1);
                    continue;
                }
                let base = program.rsplit(['/', '\\']).next().unwrap_or("");
                let exe = base.strip_suffix(".exe").unwrap_or(base);
                if exe.contains('^') && exe.replace('^', "") == "cmd" {
                    review = Some(Finding::Windows);
                }
                if !super::wrappers::within_limit(exe, raw_args, &mut wrapped_words) {
                    // The command that the wrappers run is still read.
                    offset = raw_words.len() - super::wrappers::wrapper_tail(exe, raw_args).len();
                    continue;
                }
                let here = wrapped.clone().or_else(|| dirs.shared());
                let local = here.as_deref();
                let rules = if detection_only {
                    &mut det_policy
                } else {
                    &mut policy
                };
                let reason = rules.inspect(
                    program, exe, all_args, raw_args, local, powershell, whatif_ok,
                );
                if !detection_only {
                    if let Some(reason) = reason {
                        if reason.is_deny() {
                            return Some(reason);
                        }
                        review.get_or_insert(reason);
                    }
                    if names_controls(exe, all_args, local) {
                        review.get_or_insert(Finding::Syntax);
                    }
                } else if let Some(reason) = reason {
                    if reason.is_deny() {
                        return Some(reason);
                    }
                    if matches!(
                        reason,
                        Finding::SensitiveRead | Finding::Startup | Finding::Windows
                    ) {
                        original_review.get_or_insert(reason);
                    }
                }
                if self_repo_guard(exe, args, redirects::plain(raw_args), local) {
                    return Some(Finding::SelfRepo);
                }
                if let Ok(inners) =
                    super::command_context::embedded(exe, redirects::plain(raw_args))
                {
                    for inner in inners {
                        nest(
                            &mut pending,
                            &body,
                            (inner, depth + 1, here.clone(), false, detection_only),
                        );
                    }
                }
                match exe {
                    e if dirs.follow(e, args) => {
                        if writes_controls(dirs.dir()) {
                            return Some(Finding::SelfRepo);
                        }
                    }
                    "iex" | "invoke-expression" => {
                        review = Some(Finding::Windows);
                        if let Ok(inner) = shell_command(exe, raw_args) {
                            nest(
                                &mut pending,
                                &body,
                                (inner, depth + 1, here, true, detection_only),
                            );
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
                            if let Some(paths) = super::windows_hardline::cmd_literal_paths(&inner)
                            {
                                pending.push((paths, depth + 1, here.clone(), false, true));
                            }
                            nest(
                                &mut pending,
                                &body,
                                (inner, depth + 1, here, false, detection_only),
                            );
                        }
                    }
                    e if super::wrappers::is_command_carrier(e, raw_args) => {
                        let here = lowercase(wrapper_dir(&raw_words[offset..], local))
                            .or_else(|| lowercase(start_process::dir(e, raw_args, local)))
                            .or(here);
                        match shell_command(e, raw_args) {
                            Ok(inner) => nest(
                                &mut pending,
                                &body,
                                (inner, depth + 1, here, false, detection_only),
                            ),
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
                        let here = lowercase(start_process::dir(exe, raw_args, local)).or(here);
                        match shell_command(exe, raw_args) {
                            Ok(inner) => {
                                let ps = matches!(exe, "pwsh" | "powershell");
                                nest(
                                    &mut pending,
                                    &body,
                                    (inner, depth + 1, here, ps, detection_only),
                                );
                            }
                            Err(_) => {
                                review.get_or_insert(Finding::Syntax);
                            }
                        }
                    }
                    e if super::tmux::is_send_keys(e) => {
                        if let Ok(inner) = shell_command(e, raw_args) {
                            nest(
                                &mut pending,
                                &body,
                                (inner, depth + 1, here, false, detection_only),
                            );
                        }
                    }
                    e if super::wrappers::is_wrapper(e) => {
                        let rest = match super::wrappers::wrapper_args(exe, raw_args) {
                            Ok(rest) => rest,
                            Err(_) => {
                                review.get_or_insert(Finding::Syntax);
                                super::wrappers::fallback_wrapper_tail(exe, raw_args)
                            }
                        };
                        let next = raw_words.len() - rest.len();
                        wrapped =
                            lowercase(wrapper_dir(&raw_words[offset..next], local)).or(wrapped);
                        offset = next;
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
    if budget_hit || wrapped_words.is_none() {
        return Some(budget_or_hardline(text));
    }
    original_review
}

/// File names are compared in lowercase.
fn lowercase(dir: directories::Dir) -> directories::Dir {
    dir.map(|dir| dir.to_ascii_lowercase().into())
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
