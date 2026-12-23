//! Shared word-level helpers for redirects and PowerShell assignments.
//! `quoted[i]` is true when any part of `words[i]` was quoted in the source.
#![forbid(unsafe_code)]

use std::{borrow::Cow, ops::Range};

use super::{
    heredoc::{has_unescaped_at, scan_here_string_end},
    shell,
};

fn is_quoted(quoted: &[bool], i: usize) -> bool {
    quoted.get(i).copied().unwrap_or(false)
}

/// Most programs one search may name before the caller has to fail closed.
const MAX_SEARCH_PROGRAMS: usize = 16;

/// Descriptor and operator of a redirect word: `2>&` is `("2", ">&")` and
/// `{fd}>` is `("{fd}", ">")`.
/// The lexer joins them only when nothing separates them in the source.
pub(super) fn split_descriptor(word: &str) -> (&str, &str) {
    word.split_at(match word.as_bytes().first() {
        Some(b'*') => 1,
        Some(b'{') => word.find('}').map_or(0, |end| end + 1),
        _ => word.bytes().take_while(u8::is_ascii_digit).count(),
    })
}

/// Operators that open their target for writing.
pub fn is_output_redirect(word: &str) -> bool {
    matches!(
        split_descriptor(word).1,
        ">" | ">>" | ">|" | "&>" | "&>>" | ">&" | "<>"
    )
}

pub fn is_redirect(word: &str) -> bool {
    is_output_redirect(word)
        || matches!(split_descriptor(word).1, "<" | "<<" | "<<-" | "<<<" | "<&")
}

/// Words used by the redirect at `i`: its operator and target.
pub fn redirect_span(words: &[String], quoted: &[bool], i: usize) -> Option<usize> {
    let word = words.get(i)?;
    (!is_quoted(quoted, i) && is_redirect(word)).then(|| 2.min(words.len() - i))
}

/// File read as standard input by the redirect at `i`.
pub fn redirect_input_target<'a>(
    words: &'a [String],
    quoted: &[bool],
    i: usize,
) -> Option<&'a str> {
    redirect_span(words, quoted, i)?;
    if !matches!(split_descriptor(&words[i]).1, "<" | "<>") {
        return None;
    }
    words.get(i + 1).map(String::as_str)
}

/// The command's words without its redirects, with their quoted flags.
pub fn strip_redirects(words: &[String], quoted: &[bool]) -> (Vec<String>, Vec<bool>) {
    let (mut kept, mut flags) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < words.len() {
        if let Some(span) = redirect_span(words, quoted, i) {
            i += span;
            continue;
        }
        kept.push(words[i].clone());
        flags.push(is_quoted(quoted, i));
        i += 1;
    }
    (kept, flags)
}

/// Words to check in text whose shell is unknown: without redirects, then as
/// written when that differs. `<host> bash` is a placeholder and a program, but
/// it parses as two redirects.
pub(super) fn word_views(words: &[String], quoted: &[bool]) -> Vec<Vec<String>> {
    let plain = plain_words(words, quoted);
    if plain.len() == words.len() {
        return vec![plain];
    }
    vec![plain, words.to_vec()]
}

/// [`strip_redirects`] for text whose shell is unknown. PowerShell's `*>` is read
/// there as the word `*` and a redirect, so that `*` is dropped too.
pub(super) fn plain_words(words: &[String], quoted: &[bool]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let all_streams = !is_quoted(quoted, i)
            && words[i] == "*"
            && redirect_span(words, quoted, i + 1).is_some()
            && is_output_redirect(&words[i + 1]);
        if let Some(span) = redirect_span(words, quoted, i) {
            i += span;
            continue;
        }
        if !all_streams {
            kept.push(words[i].clone());
        }
        i += 1;
    }
    kept
}

/// `$name`, `$env:name`, `$a.b`, `[type]$name` and similar assignment targets.
pub fn is_powershell_lhs(word: &str) -> bool {
    word.starts_with(['$', '['])
}

pub fn is_assign_op(word: &str) -> bool {
    matches!(word, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "??=")
}

/// Words used by a PowerShell assignment target and operator at `i`.
/// What follows is the command whose result is assigned.
pub fn powershell_assignment_span(words: &[String], quoted: &[bool], i: usize) -> Option<usize> {
    let op_at = |at: usize| !is_quoted(quoted, at) && is_assign_op(&words[at]);
    if i >= words.len() {
        return None;
    }
    if op_at(i) {
        return Some(1);
    }
    if !is_powershell_lhs(&words[i]) {
        return None;
    }
    (i + 1..words.len())
        .find(|&at| op_at(at))
        .map(|at| at - i + 1)
}

/// Quoted ranges of POSIX shell text, including the quotes. `None` when a quote
/// stays open or double quotes hold a substitution, so callers can fail closed.
pub(super) fn quote_spans(text: &str) -> Option<Vec<Range<usize>>> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'#' if i == 0 || b" \t\r\n;&|(".contains(&bytes[i - 1]) => {
                while bytes.get(i).is_some_and(|&b| b != b'\n') {
                    i += 1;
                }
            }
            quote @ (b'\'' | b'"') => {
                let start = i;
                i += 1;
                loop {
                    let b = *bytes.get(i)?;
                    i += 1;
                    match b {
                        _ if b == quote => break,
                        b'\\' if quote == b'"' => i += 1,
                        b'\x60' if quote == b'"' => return None,
                        b'$' if quote == b'"' && bytes.get(i) == Some(&b'(') => return None,
                        _ => {}
                    }
                }
                spans.push(start..i);
            }
            _ => i += 1,
        }
    }
    Some(spans)
}

/// A search that runs another program: `rg --pre` or `git grep -O`.
pub fn search_runs_program(exe: &str, args: &[String]) -> bool {
    match exe {
        "rg" => args.iter().any(|arg| {
            let name = arg.split('=').next().unwrap_or(arg);
            matches!(name, "--pre" | "--hostname-bin")
        }),
        // Git accepts any unambiguous prefix of `--open-files-in-pager`.
        "git" => {
            args.iter().any(|arg| arg == "grep")
                && args.iter().any(|arg| {
                    let short = arg.starts_with('-') && !arg.starts_with("--");
                    arg.starts_with("--op") || (short && arg.contains('O'))
                })
        }
        _ => false,
    }
}

/// Command lines that a search starts, with the search's operands appended: `rg`
/// passes the searched file to `--pre`, and `git grep -O` passes the matches.
/// `args` holds no redirects. `None` means too many programs to check.
///
/// Any word can be the value of an option not listed here, as `--pre` is in
/// `rg -e --pre`. So `--` does not end the options, and a program given as a
/// separate word is also read as an option or operand. Git only accepts an
/// attached pager, but a separate word is checked as one too.
pub fn search_programs(exe: &str, args: &[String]) -> Option<Vec<String>> {
    let args = match exe {
        "rg" => args,
        "git" => match args.iter().position(|arg| arg == "grep") {
            Some(at) => &args[at + 1..],
            None => return Some(Vec::new()),
        },
        _ => return Some(Vec::new()),
    };
    // Each program, and whether it receives the operands.
    let mut programs: Vec<(&str, bool)> = Vec::new();
    let mut operands = String::new();
    for (i, arg) in args.iter().enumerate() {
        if !arg.starts_with('-') {
            operands.push_str(" '");
            operands.push_str(&arg.replace('\'', "'\"'\"'"));
            operands.push('\'');
            continue;
        }
        let Some(attached) = search_program_option(exe, arg) else {
            continue;
        };
        let program = attached.or_else(|| args.get(i + 1).map(String::as_str));
        if let Some(program) = program.filter(|program| !program.trim().is_empty()) {
            if programs.len() == MAX_SEARCH_PROGRAMS {
                return None;
            }
            programs.push((program, !arg.starts_with("--hostname-bin")));
        }
    }
    let with_operands = |(program, takes): (&str, bool)| {
        format!("{program}{}", if takes { operands.as_str() } else { "" })
    };
    Some(programs.into_iter().map(with_operands).collect())
}

/// `Some` when `arg` names a program to run, holding the program if attached.
fn search_program_option<'a>(exe: &str, arg: &'a str) -> Option<Option<&'a str>> {
    if arg.starts_with("--") {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        let runs = match exe {
            "rg" => matches!(name, "--pre" | "--hostname-bin"),
            _ => name.starts_with("--op"),
        };
        return runs.then_some(value);
    }
    if exe != "git" {
        return None;
    }
    // In a cluster such as `-nO`, the options before `O` must not take a value.
    let at = arg.find(['O', 'e', 'f', 'A', 'B', 'C', 'm'])?;
    let program = arg[at..].strip_prefix('O')?;
    Some((!program.is_empty()).then_some(program))
}

/// Extract expression values (and non-trivial keys) from a PowerShell `@{...}`
/// hashtable body so commands embedded inside hashtable entries are inspected.
pub(super) fn push_hashtable_expressions(body: &str, out: &mut Vec<String>) {
    let bytes = body.as_bytes();
    let mut entries: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'`' && i + 1 < bytes.len() {
                i += 1 + body[i + 1..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            if b == q {
                quote = None;
            }
            i += body[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        if b == b'<' && bytes.get(i + 1) == Some(&b'#') {
            i = match body[i + 2..].find("#>") {
                Some(rel) => i + 2 + rel + 2,
                None => bytes.len(),
            };
            continue;
        }
        if b == b'#' && (i == 0 || b" \t\n\r;{(".contains(&bytes[i - 1])) {
            while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                i += 1;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"')
            && has_unescaped_at(&body[..i])
            && let Some(end) = scan_here_string_end(body, i)
        {
            i = end;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'`' if i + 1 < bytes.len() => {
                i += 1 + body[i + 1..].chars().next().map_or(1, char::len_utf8);
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b';' | b'\n' | b'\r' if brace_depth == 0 && paren_depth == 0 => {
                entries.push(&body[start..i]);
                i += 1;
                start = i;
            }
            _ => i += body[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    entries.push(&body[start..]);

    for raw_entry in entries {
        let entry = raw_entry.trim();
        if entry.is_empty() {
            continue;
        }
        let ebytes = entry.as_bytes();
        let mut eq_pos = None;
        let mut q: Option<u8> = None;
        let mut bdepth = 0usize;
        let mut pdepth = 0usize;
        let mut j = 0usize;
        while j < ebytes.len() {
            let b = ebytes[j];
            if let Some(open) = q {
                if open == b'"' && b == b'`' && j + 1 < ebytes.len() {
                    j += 1 + entry[j + 1..].chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                if b == open {
                    q = None;
                }
                j += entry[j..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            if b == b'<' && ebytes.get(j + 1) == Some(&b'#') {
                j = match entry[j + 2..].find("#>") {
                    Some(rel) => j + 2 + rel + 2,
                    None => ebytes.len(),
                };
                continue;
            }
            if b == b'#' && (j == 0 || b" \t\n\r;{(".contains(&ebytes[j - 1])) {
                while j < ebytes.len() && !matches!(ebytes[j], b'\n' | b'\r') {
                    j += 1;
                }
                continue;
            }
            if matches!(b, b'\'' | b'"')
                && has_unescaped_at(&entry[..j])
                && let Some(end) = scan_here_string_end(entry, j)
            {
                j = end;
                continue;
            }
            match b {
                b'\'' | b'"' => {
                    q = Some(b);
                    j += 1;
                }
                b'`' if j + 1 < ebytes.len() => {
                    j += 1 + entry[j + 1..].chars().next().map_or(1, char::len_utf8);
                }
                b'{' => {
                    bdepth += 1;
                    j += 1;
                }
                b'}' => {
                    bdepth = bdepth.saturating_sub(1);
                    j += 1;
                }
                b'(' => {
                    pdepth += 1;
                    j += 1;
                }
                b')' => {
                    pdepth = pdepth.saturating_sub(1);
                    j += 1;
                }
                b'=' if bdepth == 0 && pdepth == 0 => {
                    eq_pos = Some(j);
                    break;
                }
                _ => j += entry[j..].chars().next().map_or(1, char::len_utf8),
            }
        }
        if let Some(eq) = eq_pos {
            let lhs = entry[..eq].trim();
            let rhs = entry[eq + 1..].trim();
            if !rhs.is_empty() {
                out.push(rhs.to_owned());
            }
            if !lhs.is_empty() && lhs.contains(['(', '$', '`', '{', ' ', '\t']) {
                out.push(lhs.to_owned());
            }
        } else {
            out.push(entry.to_owned());
        }
    }
}

/// Shell control keywords whose following `(` starts a condition or subshell
/// rather than an argument word.
pub(super) fn is_paren_control_keyword(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "if" | "elif"
            | "elseif"
            | "while"
            | "until"
            | "for"
            | "foreach"
            | "switch"
            | "then"
            | "else"
            | "do"
            | "!"
    )
}

/// True when an unquoted `(` at this point belongs to an argument word (such as
/// PowerShell `cat (echo a) file`, `@(...)`, or `foo(bar)`) rather than a
/// subshell, control-flow condition, `case ... in (pat)`, or POSIX `f()`.
pub(super) fn paren_starts_argument(
    words: &[String],
    started: bool,
    word: &str,
    empty_paren: bool,
    powershell: bool,
) -> bool {
    if !started {
        if words.is_empty() || words.iter().all(|w| is_paren_control_keyword(w)) {
            return false;
        }
        if !powershell && ends_before_group(words) {
            return false;
        }
        if words
            .first()
            .is_some_and(|w| w.eq_ignore_ascii_case("case"))
            && words.last().is_some_and(|w| w.eq_ignore_ascii_case("in"))
        {
            return false;
        }
        if !powershell
            && empty_paren
            && ((words.len() == 1 && !words[0].starts_with('-'))
                || (words.len() == 2 && words[0] == "function"))
        {
            return false;
        }
        return true;
    }
    if words.is_empty() && is_paren_control_keyword(word) {
        return false;
    }
    if !powershell
        && empty_paren
        && !word.ends_with(['$', '<', '>', '@', '!', '?', '*', '+'])
        && (words.is_empty() || (words.len() == 1 && words[0] == "function"))
    {
        return false;
    }
    true
}

/// The last of `words` is a keyword that a POSIX shell reads before a subshell or a
/// `case` pattern, as in `if [[ a ]] then if (b)` and `then case x in (y)`. No command
/// takes a bare parenthesis as an argument there.
fn ends_before_group(words: &[String]) -> bool {
    let negations = words.iter().rev().take_while(|w| *w == "!").count();
    match &words[..words.len() - negations] {
        [.., case, _, last] if case == "case" && last == "in" => true,
        [.., last] => is_paren_control_keyword(last),
        [] => true,
    }
}

/// Byte offset after the opening `(` if `line[i..]` starts an argument-position
/// parenthesised expression (`$(...)`, `<(...)`, `>(...)`, `@(...)`, or bare `(...)`).
pub(super) fn paren_arg_body_start(line: &str, start: usize, i: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if matches!(bytes[i], b'$' | b'<' | b'>' | b'@') && bytes.get(i + 1) == Some(&b'(') {
        return Some(i + 2);
    }
    if bytes[i] != b'(' {
        return None;
    }
    // `bytes[i] == b'('` is ASCII, so `i` is guaranteed to be a UTF-8 boundary.
    let prefix = &line[start..i];
    let backslashes = prefix.bytes().rev().take_while(|&b| b == b'\\').count();
    if backslashes % 2 == 1 {
        return None;
    }
    // The command may be long, so only its first and last words are read.
    let mut words = prefix.split_ascii_whitespace();
    if words.clone().all(is_paren_control_keyword) {
        return None;
    }
    let (first, second, third) = (words.next().unwrap_or(""), words.next(), words.next());
    if first.eq_ignore_ascii_case("case") && ends_with_word_in(prefix) {
        return None;
    }
    let mut after_open = i + 1;
    while bytes
        .get(after_open)
        .is_some_and(|&b| matches!(b, b' ' | b'\t'))
    {
        after_open += 1;
    }
    if bytes.get(after_open) == Some(&b')')
        && ((second.is_none() && !first.starts_with('-'))
            || (third.is_none() && first == "function"))
    {
        return None;
    }
    Some(i + 1)
}

/// The last word of `text` is `in`, as in `case x in (a)`.
fn ends_with_word_in(text: &str) -> bool {
    text.split_ascii_whitespace()
        .next_back()
        .is_some_and(|word| word.eq_ignore_ascii_case("in"))
}

/// Scans across balanced parentheses starting at `body_start` (byte right after `(`).
/// Returns `(next_index, body_end)` on UTF-8 boundaries.
pub(super) fn scan_paren_body(line: &str, body_start: usize) -> (usize, usize) {
    let (next_i, body_end, _) = super::sub_scan::scan_paren_body_str(line, body_start);
    (next_i, body_end)
}

fn is_inert_text_command(command: &shell::CommandSegment) -> bool {
    if command.words.is_empty() || !command.double_quoted_subs.is_empty() {
        return false;
    }
    let mut args = command.words[1..].iter();
    let mut subcommand = args.next();
    while subcommand.is_some_and(|word| word == "-C") {
        args.next();
        subcommand = args.next();
    }
    let subcommand = subcommand.map_or("", String::as_str);
    let exe = super::cred_read::exe_name(&command.words[0]);
    if search_runs_program(&exe, &command.words[1..]) {
        return false;
    }
    match exe.as_str() {
        "echo" | "printf" | "write-host" | "write-output" | "grep" | "rg" | "findstr"
        | "select-string" => true,
        "git" => matches!(
            subcommand,
            "commit" | "tag" | "notes" | "merge" | "log" | "grep"
        ),
        "gh" => matches!(subcommand, "pr" | "issue" | "release" | "api" | "search"),
        _ => false,
    }
}

/// Programs that treat their quoted arguments as text and never run them.
fn quotes_are_text(segment: &str) -> bool {
    let mut issue = None;
    let mut budget = shell::Budget::default();
    let Ok(commands) = shell::lex(segment, &mut budget, &mut issue, true, false) else {
        return false;
    };
    let [command] = commands.as_slice() else {
        return false;
    };
    if issue.is_some() || !is_inert_text_command(command) {
        return false;
    }
    if segment.contains('\\') {
        let mut ps_issue = None;
        let mut ps_budget = shell::Budget::default();
        let Ok(ps_commands) = shell::lex(segment, &mut ps_budget, &mut ps_issue, true, true) else {
            return false;
        };
        let [ps_command] = ps_commands.as_slice() else {
            return false;
        };
        if ps_issue.is_some() || !is_inert_text_command(ps_command) {
            return false;
        }
    }
    true
}

/// Quoted ranges of `line` that are only text, such as a comment body.
/// Text piped on to another kind of program is left out, because it may run.
pub(super) fn quoted_text(line: &str, segments: &[Cow<'_, str>]) -> Vec<Range<usize>> {
    let base = line.as_ptr() as usize;
    let end_addr = base + line.len();
    let mut top_level: Vec<Range<usize>> = Vec::new();
    for segment in segments {
        let Cow::Borrowed(slice) = segment else {
            continue;
        };
        let ptr = slice.as_ptr() as usize;
        if ptr < base || ptr + slice.len() > end_addr {
            continue;
        }
        let start = ptr - base;
        if top_level.last().is_none_or(|last| last.end <= start) {
            top_level.push(start..start + slice.len());
        }
    }
    let mut spans = Vec::new();
    let mut next_is_text = false;
    for range in top_level.into_iter().rev() {
        let rest = &line[range.end..];
        let piped = rest.starts_with('|') && !rest.starts_with("||");
        let segment = &line[range.clone()];
        next_is_text = quotes_are_text(segment) && (!piped || next_is_text);
        if next_is_text {
            spans.extend(
                quote_spans(segment)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|span| range.start + span.start..range.start + span.end),
            );
        }
    }
    spans
}

/// Programs that read or transform input when a redirect follows them.
pub(super) fn is_shell_filter_verb(word: &str) -> bool {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let exe = base.strip_suffix(".exe").unwrap_or(base);
    matches!(
        exe,
        "cat"
            | "tr"
            | "sed"
            | "awk"
            | "tee"
            | "sh"
            | "bash"
            | "zsh"
            | "dash"
            | "fish"
            | "head"
            | "tail"
            | "sort"
            | "grep"
            | "rg"
            | "base64"
            | "dd"
            | "python"
            | "python3"
            | "perl"
            | "ruby"
            | "node"
            | "jq"
            | "cut"
            | "paste"
            | "uniq"
            | "wc"
            | "rev"
            | "tac"
            | "nl"
            | "fmt"
            | "fold"
            | "iconv"
            | "xxd"
            | "od"
            | "gzip"
            | "gunzip"
            | "zcat"
            | "openssl"
            | "gpg"
            | "envsubst"
            | "m4"
            | "patch"
            | "diff"
            | "curl"
            | "wget"
            | "echo"
            | "printf"
            | "pwsh"
            | "powershell"
            | "type"
            | "more"
            | "less"
    )
}

/// Prints one command on one line, with every special character quoted.
pub fn print_command(seg: &shell::CommandSegment) -> String {
    let mut out = String::new();
    for (idx, word) in seg.words.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let is_quoted = seg.quoted.get(idx).copied().unwrap_or(false);
        // A line break in a hashtable separates entries, as `;` does.
        if !is_quoted && word.starts_with("@{") && word.ends_with('}') {
            out.push_str(&word.replace(['\r', '\n'], ";"));
            continue;
        }
        if !is_quoted && is_redirect(word) {
            out.push_str(word);
            continue;
        }
        // One command stays on one line, and every special character stays quoted.
        let word = word.replace(['\r', '\n'], " ");
        let special = |c: char| c.is_whitespace() || "'\"\\;|&#`(){}<>".contains(c);
        if !word.is_empty() && !word.contains(special) {
            out.push_str(&word);
        } else if word.contains(['"', '\\', '`']) || word.contains("$(") {
            out.push('\'');
            out.push_str(&word.replace('\'', "'\"'\"'"));
            out.push('\'');
        } else {
            out.push('"');
            out.push_str(&word);
            out.push('"');
        }
    }
    // What the brace holds is printed as the next command.
    if seg.separator_after == Some(shell::OPEN_BRACE) {
        out.push_str(" {");
    }
    out
}
