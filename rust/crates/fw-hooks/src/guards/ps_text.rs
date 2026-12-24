//! PowerShell lexical rules: quote characters, here-strings, block comments, and .NET static
//! call arguments. Text only. Nothing here evaluates PowerShell.
#![forbid(unsafe_code)]

use super::Failure;
use regex::Regex;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::OnceLock;

const MAX_NESTING: usize = 32;
const MAX_CALLS: usize = 256;
/// Unclosed strings to step over before the rest is read as plain code.
const MAX_UNCLOSED: usize = 16;

/// The ASCII quote that PowerShell reads `c` as.
pub(super) fn quote_kind(c: char) -> Option<char> {
    match c {
        '\'' | '\u{2018}'..='\u{201b}' => Some('\''),
        '"' | '\u{201c}'..='\u{201e}' => Some('"'),
        _ => None,
    }
}

pub(super) fn fold_quotes(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|c| quote_kind(c).unwrap_or(c))
            .collect::<String>(),
    )
}

/// Whether the text after `@"` or `@'` starts a here-string: only blanks may follow on the line.
pub(super) fn opens_here_string(after_quote: &str) -> bool {
    after_quote
        .trim_start_matches([' ', '\t'])
        .starts_with(['\r', '\n'])
}

fn starts_literal(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some('@') => {
            chars.next().and_then(quote_kind).is_some() && opens_here_string(chars.as_str())
        }
        Some(c) => quote_kind(c).is_some(),
        None => false,
    }
}

/// End of the string literal or here-string at `start`, if one starts there and is closed.
pub(super) fn string_end(text: &str, start: usize) -> Option<usize> {
    literal_end(text, start, 0)
}

fn literal_end(text: &str, start: usize, depth: usize) -> Option<usize> {
    if depth > MAX_NESTING {
        return None;
    }
    let mut chars = text[start..].chars();
    let first = chars.next()?;
    if first == '@' {
        let kind = quote_kind(chars.next()?)?;
        let body = chars.as_str();
        if !opens_here_string(body) {
            return None;
        }
        let base = text.len() - body.len();
        return body.match_indices(['\r', '\n']).find_map(|(at, _)| {
            let mut line = body[at + 1..].chars();
            (line.next().and_then(quote_kind) == Some(kind) && line.next() == Some('@'))
                .then(|| base + body.len() - line.as_str().len())
        });
    }
    let kind = quote_kind(first)?;
    let mut i = start + first.len_utf8();
    while let Some(c) = text[i..].chars().next() {
        let next = i + c.len_utf8();
        if quote_kind(c) == Some(kind) {
            // A doubled quote is a literal quote character.
            match text[next..].chars().next() {
                Some(d) if quote_kind(d) == Some(kind) => i = next + d.len_utf8(),
                _ => return Some(next),
            }
        } else if kind == '"' && c == '`' {
            i = next + text[next..].chars().next().map_or(0, char::len_utf8);
        } else if kind == '"' && text[i..].starts_with("$(") {
            i = arguments(text, i + 2, depth + 1)?.1;
        } else {
            i = next;
        }
    }
    None
}

/// Split the text after an opening parenthesis at its top-level commas. Also returns the offset
/// after the matching `)`, or `None` when it never closes.
pub(super) fn arguments(text: &str, start: usize, depth: usize) -> Option<(Vec<&str>, usize)> {
    if depth > MAX_NESTING {
        return None;
    }
    let mut out = Vec::new();
    let (mut open, mut from, mut i) = (0usize, start, start);
    while let Some(c) = text[i..].chars().next() {
        if starts_literal(&text[i..]) {
            // An unclosed string leaves the whole list unclosed.
            i = literal_end(text, i, depth)?;
            continue;
        }
        if starts_line_comment(text, i) {
            // A `)` in a comment closes nothing.
            i += text[i..].find(['\r', '\n'])?;
            continue;
        }
        if text[i..].starts_with("<#") && !continues_word(text, i) {
            i += text[i..].find("#>")? + 2;
            continue;
        }
        match c {
            '`' => i += text[i + 1..].chars().next().map_or(0, char::len_utf8),
            '(' => open += 1,
            ')' if open == 0 => {
                out.push(&text[from..i]);
                return Some((out, i + 1));
            }
            ')' => open -= 1,
            ',' if open == 0 => {
                out.push(&text[from..i]);
                from = i + 1;
            }
            _ => {}
        }
        i += c.len_utf8();
    }
    None
}

pub(super) fn starts_line_comment(text: &str, i: usize) -> bool {
    text[i..].starts_with('#') && starts_token(text, i)
}

fn starts_token(text: &str, i: usize) -> bool {
    text[..i]
        .chars()
        .next_back()
        .is_none_or(|p| p.is_whitespace() || ";|&(){},".contains(p))
}

/// Whether `<#` at `i` can follow a bare word. An argument keeps it as text, while an
/// expression such as `$x.y<# c #>` ends there.
fn continues_word(text: &str, i: usize) -> bool {
    if text[..i].ends_with('=') {
        let from = text[..i].rfind(|c: char| c.is_whitespace() || ";|&(){},".contains(c));
        let word = &text[from.map_or(0, |at| at + 1)..i];
        // `$a=` ends before a comment, and `a=` is the start of a bare word.
        return word.len() > 1 && !word.starts_with(['$', '[', '"', '\'', '+', '-', '*', '/', '%']);
    }
    !starts_token(text, i) && !text[..i].ends_with(|p: char| p == ':' || quote_kind(p).is_some())
}

/// Whether an argument that starts with this word ends after it, as `$x.member` and `$x[0]` do.
/// A `#` after it then starts a comment.
pub(super) fn is_member_access(word: &str) -> bool {
    let name = |text: &str| {
        text.find(|c: char| !c.is_alphanumeric() && c != '_')
            .unwrap_or(text.len())
    };
    let mut rest = word;
    if let Some(option) = word.strip_prefix('-') {
        let Some((_, value)) = option.split_once(':').filter(|x| name(x.0) == x.0.len()) else {
            return false;
        };
        if value.is_empty() {
            return true;
        }
        rest = value;
    }
    let Some(variable) = rest.strip_prefix('$') else {
        return false;
    };
    let mut end = match variable.strip_prefix('{') {
        Some(braced) => braced.find('}').map_or(variable.len(), |at| at + 2),
        None => name(variable),
    };
    let after = &variable[end..];
    if after.starts_with(':') && !after.starts_with("::") {
        end += 1 + name(&after[1..]);
    }
    rest = &variable[end..];
    let mut accessed = false;
    while !rest.is_empty() {
        let access = rest.strip_prefix('?').unwrap_or(rest);
        if let Some(index) = access.strip_prefix('[') {
            let Some(close) = index.find(']') else {
                return false;
            };
            rest = &index[close + 1..];
        } else if let Some(member) = access.strip_prefix("::").or(access.strip_prefix('.')) {
            let end = name(member);
            let quoted = member[end..].starts_with(['"', '\'']);
            if member.starts_with(|c: char| c.is_ascii_digit())
                || (end == 0 && !quoted && !member.is_empty())
            {
                return false;
            }
            rest = &member[end..];
            if quoted {
                let Some(close) = string_end(member, end) else {
                    return false;
                };
                rest = &member[close..];
            }
        } else {
            return false;
        }
        accessed = true;
    }
    accessed
}

/// What starts or ends in code, outside of strings and comments.
#[derive(Default)]
struct Parts {
    comments: Vec<Range<usize>>,
    strings: Vec<Range<usize>>,
    /// The end of each block of statements. A hash table is not one.
    blocks: Vec<usize>,
}

/// Walk code and report its parts. `glued` also counts a comment written against a bare word.
fn walk(text: &str, glued: bool) -> Parts {
    let mut parts = Parts::default();
    let mut braces = Vec::new();
    let (mut unclosed, mut open_brace) = (0, false);
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        let rest = &text[i..];
        if let Some(comment) = rest
            .strip_prefix("<#")
            .filter(|_| glued || !continues_word(text, i))
        {
            let end = comment.find("#>").map_or(text.len(), |at| i + at + 4);
            parts.comments.push(i..end);
            i = end;
            continue;
        }
        if !open_brace && rest.starts_with("${") {
            // A braced variable name may contain any other character.
            if let Some(end) = rest.find('}') {
                i += end + 1;
                continue;
            }
            open_brace = true;
        }
        if starts_line_comment(text, i) {
            i += rest.find(['\r', '\n']).unwrap_or(rest.len());
            continue;
        }
        if c == '`' {
            i += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
            continue;
        }
        if unclosed < MAX_UNCLOSED && starts_literal(rest) {
            let at = i;
            if let Some(end) = string_end(text, i) {
                // A string that starts an argument also ends it.
                if text[end..].starts_with('#') && starts_token(text, i) {
                    i = end + text[end..].find(['\r', '\n']).unwrap_or(text.len() - end);
                } else {
                    i = end;
                }
                parts.strings.push(at..end);
                continue;
            }
            unclosed += 1;
        }
        if c == '{' {
            braces.push(!text[..i].ends_with(['@', '$']));
        }
        i += c.len_utf8();
        if c == '}' && braces.pop() == Some(true) {
            parts.blocks.push(i);
        }
    }
    parts
}

/// The text with a line end after each block that text follows. The end of the block in
/// `if (1) { 1 } echo a` ends the statement, so `echo` starts the next one.
pub(super) fn split_after_blocks(text: &str) -> Option<String> {
    if !text.contains('}') {
        return None;
    }
    let mut out = String::with_capacity(text.len() + 1);
    let mut from = 0;
    for end in walk(text, false).blocks {
        let mut next = &text[end..];
        loop {
            next = next.trim_start_matches([' ', '\t']);
            let line = next
                .strip_prefix("`\r\n")
                .or_else(|| next.strip_prefix("`\n"));
            let Some(line) = line else { break };
            next = line;
        }
        let starts =
            |c: char| c.is_alphanumeric() || "&.$([`_".contains(c) || quote_kind(c).is_some();
        if next.starts_with(starts) && !next.starts_with("&&") {
            out.push_str(&text[from..end]);
            out.push('\n');
            from = text.len() - next.len();
        }
    }
    out.push_str(&text[from..]);
    (from > 0).then_some(out)
}

/// Replace every `<# ... #>` outside a string with a space.
pub(super) fn strip_block_comments(text: &str) -> Cow<'_, str> {
    strip(text, false)
}

/// The text without the block comments that touch a bare word, when there are any.
pub(super) fn strip_glued_comments(text: &str) -> Option<String> {
    let stripped = strip(text, true);
    (stripped != strip(text, false)).then(|| stripped.into_owned())
}

/// Another reading of the text: without glued comments, and with `./` before each quoted array
/// element such as `'-Exclude:a',b`. The quotes make it a path, and they are lost with the words.
pub(super) fn second_reading(text: &str) -> Option<String> {
    static ESCAPED: OnceLock<Regex> = OnceLock::new();
    let stripped = strip_glued_comments(text);
    let current = stripped.as_deref().unwrap_or(text);
    // A backtick before the dash has the same effect as quotes.
    let escaped = ESCAPED.get_or_init(|| {
        let name = "[-\u{2013}-\u{2015}](?:exc|inc)[a-z]*:";
        Regex::new(&format!("(?i)`({name}[^\\r\\n;|,]*,)")).unwrap()
    });
    let marked = escaped.replace_all(current, "./$1");
    let mut out = String::new();
    let mut from = 0;
    for literal in walk(&marked, false).strings {
        let body = literal.start
            + marked[literal.start..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        let next =
            marked[literal.end..].trim_start_matches(|c: char| c.is_whitespace() || c == ')');
        if next.starts_with(',') && is_filter_name(&marked[body..literal.end]) {
            out.push_str(&marked[from..body]);
            out.push_str("./");
            from = body;
        }
    }
    if from > 0 {
        out.push_str(&marked[from..]);
        return Some(out);
    }
    match marked {
        Cow::Owned(marked) => Some(marked),
        Cow::Borrowed(_) => stripped,
    }
}

/// Whether text starts with `-Exclude:` or `-Include:`, which can be cut short.
fn is_filter_name(text: &str) -> bool {
    text.strip_prefix(['-', '\u{2013}', '\u{2014}', '\u{2015}'])
        .and_then(|name| name.split_once(':'))
        .is_some_and(|(name, _)| {
            let name = name.to_ascii_lowercase();
            name.starts_with("exc") || name.starts_with("inc")
        })
}

fn strip(text: &str, glued: bool) -> Cow<'_, str> {
    if !text.contains("<#") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for comment in walk(text, glued).comments {
        out.push_str(&text[from..comment.start]);
        out.push(' ');
        from = comment.end;
    }
    out.push_str(&text[from..]);
    Cow::Owned(out)
}

/// One `[IO.File]::Name(...)` or `[IO.Directory]::Name(...)` call.
pub(super) struct DotnetCall<'a> {
    /// Lowercase and without the optional `System.` namespace: `[io.file]::copy`.
    pub(super) name: String,
    arguments: Vec<&'a str>,
}

impl DotnetCall<'_> {
    /// The literal pieces of every argument, without parentheses and quotes.
    pub(super) fn literals(&self) -> impl Iterator<Item = String> + '_ {
        self.arguments
            .iter()
            .flat_map(|a| a.split(|c| matches!(c, '(' | ')' | ',') || quote_kind(c).is_some()))
            .map(|piece| piece.trim().to_ascii_lowercase())
            .filter(|piece| !piece.is_empty())
    }

    /// Whether `[IO.Directory]::Delete` removes children: any second argument that is not
    /// literally false.
    pub(super) fn deletes_tree(&self) -> bool {
        self.name == "[io.directory]::delete"
            && self.arguments.get(1).is_some_and(|flag| {
                let flag = flag
                    .trim_matches(|c: char| {
                        c.is_whitespace() || matches!(c, '(' | ')') || quote_kind(c).is_some()
                    })
                    .to_ascii_lowercase();
                !matches!(flag.as_str(), "" | "$false" | "0")
            })
    }
}

/// Every static file or directory call written outside a string.
pub(super) fn dotnet_calls(text: &str) -> Result<Vec<DotnetCall<'_>>, Failure> {
    static CALL: OnceLock<Regex> = OnceLock::new();
    if !text.contains("::") {
        return Ok(Vec::new());
    }
    let call = CALL.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\[\s*(?:system\s*\.\s*)?io\s*\.\s*(file|directory)\s*\]\s*::\s*",
            r#"["']?(\w+)["']?\s*\("#
        ))
        .unwrap()
    });
    let mut out = Vec::new();
    let mut strings: Option<Vec<Range<usize>>> = None;
    for cap in call.captures_iter(text) {
        if out.len() >= MAX_CALLS {
            return Err(Failure::ParserBudgetExceeded);
        }
        let found = cap.get(0).unwrap().range();
        let strings = strings.get_or_insert_with(|| walk(text, false).strings);
        let before = strings.partition_point(|s| s.start <= found.start);
        if before > 0 && strings[before - 1].end > found.start {
            continue;
        }
        let arguments = arguments(text, found.end, 0)
            .map_or_else(|| text[found.end..].split(',').collect(), |(args, _)| args);
        out.push(DotnetCall {
            name: format!("[io.{}]::{}", &cap[1], &cap[2]).to_ascii_lowercase(),
            arguments,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_end_only_outside_strings() {
        for (text, expected) in [
            ("<# x #> rm", "  rm"),
            ("a<#b#>c", "a<#b#>c"),
            ("'a'<#b#>c", "'a' c"),
            ("'a'# <#\nrm <#x#>", "'a'# <#\nrm  "),
            ("'<#'; rm; '#>'", "'<#'; rm; '#>'"),
            ("\"$('<#')\" <# ' #> rm", "\"$('<#')\"   rm"),
            ("@'\n<# x #>\n'@ <#y#>", "@'\n<# x #>\n'@  "),
            ("# <#\nrm", "# <#\nrm"),
            ("rm <# open", "rm  "),
        ] {
            assert_eq!(strip_block_comments(text), expected, "{text:?}");
        }
    }

    #[test]
    fn unclosed_openers_have_bounded_cost() {
        for unit in ["@'\n", "\"$(", "@\"\n$(", "<", "('"] {
            let text = unit.repeat(65_536 / unit.len()) + "<#";
            assert!(!strip_block_comments(&text).is_empty());
        }
        assert!(dotnet_calls(&"[io.file]::copy(".repeat(4096)).is_err());
    }

    #[test]
    fn call_arguments_keep_nested_parentheses() {
        let calls =
            dotnet_calls("[System.IO.Directory]::Delete(('C:\\a, b'), ($true)); x").unwrap();
        assert_eq!(calls[0].arguments, ["('C:\\a, b')", " ($true)"]);
        assert!(calls[0].deletes_tree());
        let calls = dotnet_calls("[IO.Directory]::Delete('C:\\a', $false)").unwrap();
        assert!(!calls[0].deletes_tree());
        assert!(dotnet_calls("echo '[IO.File]::Delete(x)'")
            .unwrap()
            .is_empty());
    }
}
