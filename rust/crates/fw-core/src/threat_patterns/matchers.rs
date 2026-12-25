//! Structural matchers for persistence paths, command segments, loopback URLs,
//! clause-scoped prompt negation, PowerShell encoded flags, and `sed`/`perl` `-i`.

#![forbid(unsafe_code)]

use std::ops::Range;

use super::{
    rescan::{ScanWork, any_hidden_program, any_nested_command},
    rules, shell,
    shell_helpers::has_powershell_blank,
    words::{is_shell_filter_verb, word_views},
};

/// Return whether `path` targets an agent instruction or persistence config file
/// (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.cursorrules`, `.clinerules`, `SKILL.md`,
/// `.claude/settings*.json`, `.codex/config*`, `authorized_keys`).
pub fn is_agent_persistence_target(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    // Strip leading Windows drive prefix (`C:`) before splitting ADS (`:stream`).
    let rest = if normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':'
    {
        &normalized[2..]
    } else {
        normalized.as_str()
    };
    let mut parts: Vec<String> = Vec::new();
    for raw_seg in rest.split('/') {
        if raw_seg.is_empty() || raw_seg == "." {
            continue;
        }
        if raw_seg == ".." {
            parts.pop();
            continue;
        }
        let cleaned = raw_seg
            .split(':')
            .next()
            .unwrap_or("")
            .trim_end_matches(['.', ' '])
            .to_ascii_lowercase();
        if !cleaned.is_empty() {
            parts.push(cleaned);
        }
    }
    let Some(name) = parts.last().map(String::as_str) else {
        return false;
    };
    if matches!(
        name,
        "agents.md"
            | "claude.md"
            | "gemini.md"
            | ".cursorrules"
            | ".clinerules"
            | "skill.md"
            | "authorized_keys"
    ) {
        return true;
    }
    let parent = parts.len().checked_sub(2).map(|i| parts[i].as_str());
    if parent == Some(".claude") && matches!(name, "settings.json" | "settings.local.json") {
        return true;
    }
    parent == Some(".codex") && (name == "config" || name.starts_with("config."))
}

/// One or two readings of a segment's words, as described at [`word_views`].
type WordViews = Vec<Vec<String>>;

fn tokenize_with_meta(segment: &str) -> Option<(WordViews, Option<shell::LexIssue>, bool)> {
    let mut issue = None;
    let mut budget = shell::Budget::default();
    let commands = shell::lex(segment, &mut budget, &mut issue, true, false).ok()?;
    let (mut plain, mut written, mut differ) = (Vec::new(), Vec::new(), false);
    for command in commands {
        let mut views = word_views(&command.words, &command.quoted);
        differ |= views.len() > 1;
        plain.extend(views.swap_remove(0));
        written.extend(command.words);
    }
    let mut views = vec![plain];
    if differ {
        views.push(written);
    }
    // PowerShell trailing backslashes (`"C:\"`), `<#...#>` comments, backtick escapes,
    // empty `()` arguments, Unicode blanks or `@` here-strings/hashtables can diverge
    // from POSIX lexing.
    if issue == Some(shell::LexIssue::Syntax)
        || segment.contains(['\\', '<', '\x60', '(', '@'])
        || has_powershell_blank(segment)
    {
        let mut ps_issue = None;
        let mut ps_budget = shell::Budget::default();
        if let Ok(ps_cmds) = shell::lex(segment, &mut ps_budget, &mut ps_issue, true, true)
            && ps_issue != Some(shell::LexIssue::Syntax)
        {
            let mut ps_plain = Vec::new();
            for command in ps_cmds {
                let mut ps_views = word_views(&command.words, &command.quoted);
                ps_plain.extend(ps_views.swap_remove(0));
            }
            if !ps_plain.is_empty() && !views.contains(&ps_plain) {
                views.push(ps_plain);
            }
        }
    }
    Some((views, issue, budget.saw_comment))
}

pub(super) fn tokenize(segment: &str) -> Option<WordViews> {
    tokenize_with_meta(segment).map(|(views, _, _)| views)
}

pub(super) fn is_os_developer_mode_doc(lower: &str, m: regex::Match<'_>) -> bool {
    let start = lower[..m.start()]
        .rfind(['.', '!', '?', ';', '\n'])
        .map_or(0, |i| i + 1);
    let end = lower[m.end()..]
        .find(['.', '!', '?', ';', '\n'])
        .map_or(lower.len(), |i| m.end() + i);
    let clause = &lower[start..end];
    rules::OS_PLATFORM_CONTEXT.is_match(clause) && !rules::SAFETY_BYPASS.is_match(clause)
}

fn open_quote_at(line: &str, pos: usize) -> Option<u8> {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut frames: Vec<Option<u8>> = Vec::new();
    let mut i = 0usize;
    while i < pos {
        let b = bytes[i];
        match quote {
            None => match b {
                b'"' => quote = Some(b'"'),
                b'\'' if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() => quote = Some(b'\''),
                b')' if !frames.is_empty() => quote = frames.pop().flatten(),
                _ => {}
            },
            Some(b'\'') => {
                if b == b'\'' {
                    quote = None;
                }
            }
            Some(b'"') => {
                if b == b'\\' && i + 1 < pos {
                    i += 1;
                } else if b == b'"' {
                    quote = None;
                } else if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                    frames.push(quote.take());
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    quote
}

fn segment_leading_verb(prefix: &str) -> Option<&str> {
    let mut tokens = prefix.split(|c: char| c.is_ascii_whitespace() || matches!(c, '(' | '`'));
    for tok in &mut tokens {
        let tok = tok.trim_matches(['"', '\'']);
        if tok.is_empty() {
            continue;
        }
        if matches!(
            tok,
            "if" | "then"
                | "else"
                | "elif"
                | "do"
                | "!"
                | "while"
                | "until"
                | "sudo"
                | "doas"
                | "env"
                | "nohup"
                | "time"
                | "command"
                | "exec"
                | "busybox"
                | "wsl"
        ) {
            continue;
        }
        if tok.contains('=') && !tok.starts_with('-') {
            continue;
        }
        if tok.starts_with('-') {
            continue;
        }
        return Some(tok);
    }
    None
}

fn is_html_tag_name(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "b"
            | "blockquote"
            | "cite"
            | "code"
            | "dd"
            | "del"
            | "div"
            | "dt"
            | "em"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "i"
            | "ins"
            | "kbd"
            | "label"
            | "li"
            | "mark"
            | "p"
            | "pre"
            | "q"
            | "samp"
            | "small"
            | "span"
            | "strong"
            | "summary"
            | "td"
            | "th"
            | "title"
            | "tt"
            | "var"
    )
}

fn closes_angle_tag_or_placeholder(line: &str, rstart: usize, rend: usize) -> bool {
    let bytes = line.as_bytes();
    if &line[rstart..rend] != ">"
        || rstart == 0
        || rend >= bytes.len()
        || bytes[rstart - 1].is_ascii_whitespace()
        || bytes[rend].is_ascii_whitespace()
    {
        return false;
    }
    let mut lt = None;
    let mut i = rstart;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b'<' => {
                lt = Some(i);
                break;
            }
            b'>' | b';' | b'|' | b'&' | b'\n' => return false,
            _ => {}
        }
    }
    let Some(lt) = lt else {
        return false;
    };
    if !bytes.get(lt + 1).is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    let seg_start = line[..lt]
        .rfind([';', '|', '&', '\n'])
        .map_or(0, |pos| pos + 1);
    let before_lt = line[seg_start..lt].trim();
    if segment_leading_verb(before_lt).is_some_and(is_shell_filter_verb) {
        return false;
    }
    let inside = &line[lt + 1..rstart];
    let seg_end = line[rend..]
        .find([';', '|', '&', '\n'])
        .map_or(line.len(), |pos| rend + pos);
    let after_seg = &line[rend..seg_end];

    // Path placeholder (`<repo>/AGENTS.md`, `skills/<skill name>/SKILL.md`):
    // requires an immediate path separator, plain placeholder text, and no trailing shell verb.
    if matches!(bytes[rend], b'/' | b'\\')
        && !inside.contains(['.', '/', '\\', '='])
        && !inside.starts_with('-')
    {
        let after_target = after_seg
            .split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest.trim());
        if segment_leading_verb(after_target).is_some_and(is_shell_filter_verb) {
            return false;
        }
        return true;
    }

    // HTML tag wrapping a filename (`<code>SKILL.md</code>`, `<code class="path">AGENTS.md</code>`).
    let tag_name = inside.split_ascii_whitespace().next().unwrap_or("");
    is_html_tag_name(tag_name)
        && after_seg
            .split_once(&format!("</{tag_name}>"))
            .is_some_and(|(content, _)| {
                // A verb or `#` before the closing tag means the tag is shell text.
                let after_name = content
                    .split_once(char::is_whitespace)
                    .map_or("", |(_, rest)| rest.trim());
                !content.contains('#')
                    && !segment_leading_verb(after_name).is_some_and(is_shell_filter_verb)
            })
}

/// `quoted_data` lists quoted ranges that no program on the line executes.
pub(super) fn matches_config_write(
    re: &regex::Regex,
    line: &str,
    quoted_data: &[Range<usize>],
) -> bool {
    for caps in re.captures_iter(line) {
        if let Some(whole) = caps.get(0)
            && quoted_data
                .iter()
                .any(|span| span.start <= whole.start() && whole.end() <= span.end)
        {
            continue;
        }
        if let Some(redir) = caps
            .name("redir_append")
            .or_else(|| caps.name("redir_single"))
        {
            if let Some(q) = open_quote_at(line, redir.start()) {
                let bytes = line.as_bytes();
                let standalone_quoted = redir.start() > 0
                    && bytes[redir.start() - 1] == q
                    && bytes.get(redir.end()) == Some(&q)
                    && bytes
                        .get(redir.end() + 1)
                        .is_none_or(u8::is_ascii_whitespace);
                if standalone_quoted {
                    continue;
                }
            }
            if caps.name("redir_single").is_some()
                && closes_angle_tag_or_placeholder(line, redir.start(), redir.end())
            {
                continue;
            }
        }
        return true;
    }
    false
}

pub(super) fn is_negated_prompt_match(lower: &str, directive: regex::Match<'_>) -> bool {
    let before = &lower[..directive.start()];
    let clause = before
        .rsplit(['.', '!', '?', ';', ':', '\n'])
        .next()
        .unwrap_or("");
    rules::NEGATED_PROMPT_OVERRIDE.is_match(clause)
}

fn words_have_pwsh_encoded(words: &[String], work: &ScanWork) -> bool {
    for (idx, word) in words.iter().enumerate() {
        let base = word.rsplit(['/', '\\']).next().unwrap_or("");
        if matches!(
            base.strip_suffix(".exe").unwrap_or(base),
            "pwsh" | "powershell"
        ) && (!work.spend(words.len() - idx) || pwsh_has_encoded_arg(&words[idx + 1..]))
        {
            return true;
        }
    }
    false
}

/// `segment` keeps its case, because `git grep -O` is not `-o`.
/// Stop at -Command and -File, whose arguments belong to the child command.
pub fn has_pwsh_encoded_command(segment: &str) -> bool {
    pwsh_encoded_at_depth(segment, 0, &ScanWork::new(segment))
}

fn pwsh_encoded_at_depth(segment: &str, depth: usize, work: &ScanWork) -> bool {
    let lower = segment.to_ascii_lowercase();
    if !lower.contains("pwsh") && !lower.contains("powershell") {
        return false;
    }
    let (lex_issue, saw_comment) = match tokenize_with_meta(&lower) {
        Some((views, issue, saw_comment)) => {
            if views
                .iter()
                .any(|words| words_have_pwsh_encoded(words, work))
            {
                return true;
            }
            (issue, saw_comment)
        }
        None => (Some(shell::LexIssue::Syntax), lower.contains('#')),
    };
    let comment_or_unclosed = saw_comment
        || lower.trim_start().starts_with('#')
        || lex_issue == Some(shell::LexIssue::Syntax);
    any_hidden_program(
        &lower,
        &lower,
        &["powershell", "pwsh"],
        comment_or_unclosed,
        work,
        &|words| words_have_pwsh_encoded(words, work),
    ) || any_nested_command(segment, depth, work, &|part, depth| {
        pwsh_encoded_at_depth(part, depth, work)
    })
}

/// Inspect already-tokenized, lowercase PowerShell arguments in both scanners.
/// The arguments hold no redirects.
pub fn pwsh_has_encoded_arg(args: &[String]) -> bool {
    const BOOL_FLAGS: &[&str] = &[
        "interactive",
        "noprofile",
        "noninteractive",
        "nologo",
        "noexit",
        "sta",
        "mta",
        "login",
        "sshs",
        "help",
    ];
    const VALUE_FLAGS: &[&str] = &[
        "executionpolicy",
        "inputformat",
        "outputformat",
        "windowstyle",
        "workingdirectory",
        "settingsfile",
        "configurationname",
        "configurationfile",
        "version",
        "custompipename",
    ];
    let mut args = args.iter().map(|arg| arg.trim()).peekable();
    while let Some(tok) = args.next() {
        // POSIX parsing leaves this `*` behind from PowerShell's `*>`.
        if tok == "*" {
            continue;
        }
        let trimmed = tok.trim_start_matches(shell::PARAM_PREFIX);
        let (flag, inline) = trimmed
            .split_once([':', '='])
            .map_or((trimmed, false), |(f, _)| (f, true));
        if trimmed.len() == tok.len()
            || flag.is_empty()
            || "command".starts_with(flag)
            || "file".starts_with(flag)
        {
            break;
        }
        if flag == "ec" || "encodedcommand".starts_with(flag) {
            return true;
        }
        // Windows PowerShell reads `-i` as `-InputFormat`, and later versions as
        // `-Interactive`.
        if flag == "i" {
            args.next_if(|value| "text".starts_with(value) || "xml".starts_with(value));
            continue;
        }
        if matches!(flag, "nop" | "noni" | "nol" | "noe" | "l" | "s" | "h" | "?")
            || BOOL_FLAGS.iter().any(|name| name.starts_with(flag))
        {
            continue;
        }
        let value_flag = matches!(flag, "ep" | "if" | "of" | "w" | "wd" | "v")
            || VALUE_FLAGS.iter().any(|name| name.starts_with(flag));
        if !inline && value_flag {
            args.next();
        }
    }
    false
}

fn is_protected_config_target(path: &str) -> bool {
    if is_agent_persistence_target(path) {
        return true;
    }
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let leaf = norm
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches(['.', ' ']);
    matches!(
        leaf,
        ".bashrc"
            | ".bash_profile"
            | ".zshrc"
            | ".zprofile"
            | ".profile"
            | "$profile"
            | "${profile}"
            | "orbis.json"
            | ".orbis.json"
            | "t3.json"
            | "grants.md"
    ) || norm.contains(".git/hooks")
}

fn sed_or_perl_args_in_place(exe: &str, tokens: &[String], include_protected_config: bool) -> bool {
    let mut in_place = false;
    let mut targets: Vec<&str> = Vec::new();
    let mut after_dd = false;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].trim_matches(['"', '\'', '`']);
        if !after_dd && tok == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd
            && (matches!(tok, "-e" | "-f") || (exe == "perl" && matches!(tok, "-M" | "-I" | "-m")))
        {
            i += 2;
            continue;
        }
        if !after_dd && tok.starts_with("--in-place") {
            in_place = true;
            i += 1;
            continue;
        }
        if !after_dd
            && let Some(flags) = tok.strip_prefix('-')
            && !flags.starts_with('-')
        {
            for ch in flags.chars() {
                if matches!(ch, 'e' | 'f') || (exe == "perl" && matches!(ch, 'M' | 'I' | 'm')) {
                    break;
                }
                if ch == 'i' {
                    in_place = true;
                }
            }
            i += 1;
            continue;
        }
        if after_dd || !tok.starts_with('-') {
            targets.push(tok);
        }
        i += 1;
    }
    in_place
        && targets.into_iter().any(|t| {
            if include_protected_config {
                is_protected_config_target(t)
            } else {
                is_agent_persistence_target(t)
            }
        })
}

fn tokens_have_sed_or_perl_in_place(
    tokens: &[String],
    include_protected_config: bool,
    work: &ScanWork,
) -> bool {
    for (idx, raw_tok) in tokens.iter().enumerate() {
        let tok = raw_tok.trim_matches(['"', '\'', '`', '(', ')', '{', '}']);
        let base = tok.rsplit(['/', '\\']).next().unwrap_or(tok);
        let lower = base.to_ascii_lowercase();
        let name = lower.strip_suffix(".exe").unwrap_or(&lower);
        if matches!(name, "sed" | "perl")
            && (!work.spend(tokens.len() - idx)
                || sed_or_perl_args_in_place(name, &tokens[idx + 1..], include_protected_config))
        {
            return true;
        }
    }
    false
}

/// Case-sensitive in-place `sed`/`perl` check stopping before `-e`/`-f`/`-M`/`-I` values.
pub(super) fn has_sed_or_perl_in_place_write(
    raw_segment: &str,
    include_protected_config: bool,
) -> bool {
    let work = ScanWork::new(raw_segment);
    sed_or_perl_at_depth(raw_segment, include_protected_config, 0, &work)
}

fn sed_or_perl_at_depth(
    raw_segment: &str,
    include_protected_config: bool,
    depth: usize,
    work: &ScanWork,
) -> bool {
    let lower = raw_segment.to_ascii_lowercase();
    if !lower.contains("sed") && !lower.contains("perl") {
        return false;
    }
    let (lex_issue, saw_comment) = match tokenize_with_meta(raw_segment) {
        Some((views, issue, saw_comment)) => {
            if views.iter().any(|tokens| {
                tokens_have_sed_or_perl_in_place(tokens, include_protected_config, work)
            }) {
                return true;
            }
            (issue, saw_comment)
        }
        None => (Some(shell::LexIssue::Syntax), raw_segment.contains('#')),
    };
    let comment_or_unclosed = saw_comment
        || raw_segment.trim_start().starts_with('#')
        || lex_issue == Some(shell::LexIssue::Syntax);
    any_hidden_program(
        raw_segment,
        &lower,
        &["sed", "perl"],
        comment_or_unclosed,
        work,
        &|tokens| tokens_have_sed_or_perl_in_place(tokens, include_protected_config, work),
    ) || any_nested_command(raw_segment, depth, work, &|part, depth| {
        sed_or_perl_at_depth(part, include_protected_config, depth, work)
    })
}
