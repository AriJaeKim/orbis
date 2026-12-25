//! The words in `${x:-words}`, which Bash uses in the place of the expansion. Text only.
#![forbid(unsafe_code)]

use super::ansi_c::{is_shell_comment_start, skip_continuations, skip_dollar};
use super::shell::NESTING;
use super::{ends, lex_words, wrappers};

/// The offset after the parameter of the expansion whose `{` is before `at`: a name, a number, or a
/// special character, with an optional index.
pub(super) fn name_end(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let named = |i: usize| {
        bytes
            .get(i)
            .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_')
    };
    let special = |i: usize| bytes.get(i).is_some_and(|b| b"$#-!?*@".contains(b));
    let mut i = skip_continuations(bytes, at);
    // `${!x}` reads the variable that `x` names. `${!}` is a parameter itself, so `${!-x}` is that
    // parameter with a default word, and only these special names can follow the `!`.
    let next = skip_continuations(bytes, i + 1);
    let operator = bytes.get(skip_continuations(bytes, next + 1));
    let names = bytes.get(next).is_some_and(|b| b"#?@*".contains(b));
    let indirect = names && operator.is_some_and(|b| b":-=+".contains(b));
    if bytes.get(i) == Some(&b'!') && (named(next) || indirect) {
        i = next;
    }
    if special(i) {
        i = skip_continuations(bytes, i + 1);
    } else {
        while named(i) {
            i = skip_continuations(bytes, i + 1);
        }
    }
    if bytes.get(i) == Some(&b'[') {
        i = index_end(text, i).map_or(i, |end| skip_continuations(bytes, end));
    }
    i
}

/// The most bytes of an index such as `[0]`.
const MAX_INDEX: usize = 4096;

/// The offset after the `]` of the index at `open`: the first one outside of quotes and other
/// indexes that the end of the expansion or an operator follows. Without one, the first that these
/// follow.
fn index_end(text: &str, open: usize) -> Option<usize> {
    let bytes = &text.as_bytes()[..text.len().min(open + MAX_INDEX)];
    let (mut depth, mut quote, mut first) = (0usize, None, None);
    let mut i = open;
    while let Some(&b) = bytes.get(i) {
        i += 1;
        match b {
            b'\\' if quote != Some(b'\'') => i += 1,
            b'"' | b'\'' if quote.is_none() => quote = Some(b),
            _ if quote == Some(b) => quote = None,
            b'[' if quote.is_none() => depth += 1,
            b']' => {
                depth = depth.saturating_sub(usize::from(quote.is_none()));
                let next = bytes.get(skip_continuations(bytes, i));
                if next.is_some_and(|b| b"}:-=+?#%/^,@".contains(b)) {
                    if depth == 0 && quote.is_none() {
                        return Some(i);
                    }
                    first = first.or(Some(i));
                }
            }
            _ => {}
        }
    }
    first
}

/// Which words a reading keeps. The variable of the others has the value that leaves them out.
#[derive(Clone, Copy, PartialEq)]
enum Keep {
    All,
    /// The words of `-` and `=`, for a variable without a value.
    Defaults,
    /// The words of `+`, for a variable with one.
    Alternatives,
    /// The words of the expansions at these places in their command, among those that can be empty.
    /// The expansions in the words stay, and get their own readings.
    At(u32),
}

/// The most expansions of one command of which each choice is read.
const MAX_CHOICES: usize = 4;
/// The most of which some choices are read.
const MAX_PLACES: usize = 12;

impl Keep {
    fn keeps(self, operator: u8, place: usize) -> bool {
        match self {
            Self::All => true,
            Self::Defaults => operator != b'+',
            Self::Alternatives => operator == b'+',
            Self::At(places) => place < 32 && places >> place & 1 == 1,
        }
    }

    /// The choices for a command with this many expansions: all of them, or else those without the
    /// first ones, with a single one, and without a single one.
    fn choices(count: usize) -> Vec<Self> {
        let all = (1u32 << count.min(MAX_PLACES)) - 1;
        let choices: Vec<u32> = if count <= MAX_CHOICES {
            (0..=all).collect()
        } else {
            (0..MAX_PLACES)
                .flat_map(|place| [all << place & all, 1 << place, all & !(1 << place)])
                .collect()
        };
        choices.into_iter().map(Self::At).collect()
    }
}

/// The offset of the words in the expansion whose `{` is at `open`, and the operator before them.
fn words_start(text: &str, open: usize) -> Option<(usize, u8)> {
    let bytes = text.as_bytes();
    let name = name_end(text, open + 1);
    if name == open + 1 {
        return None;
    }
    let operator = if bytes.get(name) == Some(&b':') {
        skip_continuations(bytes, name + 1)
    } else {
        name
    };
    let sign = *bytes.get(operator)?;
    matches!(sign, b'-' | b'=' | b'+').then_some((operator + 1, sign))
}

/// How to find out which expansions are inside double quotes.
#[derive(Clone, Copy, PartialEq)]
enum Quotes {
    /// Follow quotes, comments, and substitutions.
    Shell,
    /// Read every `${` as an expansion outside quotes, as in the lines of a here-document.
    Unquoted,
}

struct Words {
    quotes: Quotes,
    keep: Keep,
    /// The operators of the expansions.
    operators: Vec<u8>,
    /// The number of expansions so far in this command that can be empty, and the most in one.
    place: usize,
    most: usize,
    /// Whether the command only has expansions so far.
    start: bool,
    steps: usize,
    truncated: bool,
}

impl Words {
    fn new(text: &str, quotes: Quotes, keep: Keep) -> Self {
        Self {
            quotes,
            keep,
            operators: Vec::new(),
            place: 0,
            most: 0,
            start: true,
            steps: 8 * text.len() + 65_536,
            truncated: false,
        }
    }
}

/// The readings of the text in which each `${x:-words}` has been replaced with its words, which
/// Bash uses when the variable has no value, or for `+` when it has one. The words of a quoted
/// expansion stay in the quotes around it. Other readings use only one kind of words, or the words of
/// some of the expansions in a command. Also returns whether a limit left some of them out.
pub(super) fn default_words(text: &str) -> (Vec<String>, bool) {
    let mut found: Vec<String> = Vec::new();
    let mut truncated = false;
    if !text.contains("${") {
        return (found, truncated);
    }
    let document = text.contains("<<").then_some(Quotes::Unquoted);
    let mut add = |reading: String| {
        if !found.contains(&reading) {
            found.push(reading);
        }
    };
    for quotes in [Quotes::Shell].into_iter().chain(document) {
        let mut others = Vec::new();
        for keep in [Keep::All, Keep::Defaults, Keep::Alternatives] {
            if keep != Keep::All && !others.contains(&keep) {
                continue;
            }
            let mut words = Words::new(text, quotes, keep);
            let mut out = String::with_capacity(text.len());
            words.copy(text, false, 0, &mut out);
            truncated |= words.truncated || words.steps == 0;
            if keep == Keep::All {
                others = other_kinds(&words.operators);
            }
            if !words.operators.is_empty() && words.steps > 0 {
                add(out);
            }
        }
        // The value of each variable is its own, so any of the words can be left out.
        let mut choices = vec![Keep::At(u32::MAX)];
        while let Some(keep) = choices.pop() {
            let mut words = Words::new(text, quotes, keep);
            let mut out = String::with_capacity(text.len());
            words.copy(text, false, 0, &mut out);
            if words.operators.is_empty() || words.steps == 0 {
                break;
            }
            add(out);
            if keep == Keep::At(u32::MAX) {
                truncated |= words.most > MAX_CHOICES;
                choices = Keep::choices(words.most);
            }
        }
    }
    let (simple, operators) = by_braces(text, Keep::All);
    if !operators.is_empty() {
        add(simple);
    }
    for keep in other_kinds(&operators) {
        add(by_braces(text, keep).0);
    }
    (found, truncated)
}

/// The readings in which only one kind of the words is used, when the operators have both kinds or
/// `+`, whose variable often has no value.
fn other_kinds(operators: &[u8]) -> Vec<Keep> {
    if !operators.contains(&b'+') {
        return Vec::new();
    }
    let defaults = operators.iter().any(|&operator| operator != b'+');
    let alternatives = defaults.then_some(Keep::Alternatives);
    [Keep::Defaults].into_iter().chain(alternatives).collect()
}

/// Whether the command can start after this word: a keyword, an assignment, or a wrapper with its
/// options.
fn is_prefix(word: &str) -> bool {
    let name = word.rsplit('/').next().unwrap_or("");
    matches!(word, "{" | "time")
        || wrappers::is_env_assignment(word)
        || word.starts_with('-')
        || wrappers::is_shell_keyword(name)
        || wrappers::is_wrapper(name)
}

impl Words {
    fn copy(&mut self, text: &str, outside: bool, depth: usize, out: &mut String) {
        let bytes = text.as_bytes();
        let shell = self.quotes == Quotes::Shell;
        let (mut quoted, mut i) = (outside, 0);
        // The start of a word at which the command could start.
        let mut word = None;
        while let Some(ch) = text[i..].chars().next().filter(|_| self.steps > 0) {
            let mut end = i + ch.len_utf8();
            match ch {
                '\\' => end += text[end..].chars().next().map_or(0, char::len_utf8),
                '\'' if shell && !quoted => end = ends::single_quote(text, i),
                '"' if shell => quoted = !quoted,
                '#' if shell && !quoted && is_shell_comment_start(text, i) => {
                    end = i + text[i..].find('\n').unwrap_or(text.len() - i);
                }
                '$' if skip_dollar(text, i, quoted || !shell).is_some() => {
                    end = skip_dollar(text, i, quoted || !shell).unwrap_or(end);
                }
                '$' if bytes.get(end) == Some(&b'(') => {
                    let close = ends::body_end_within(text, end + 1, &mut self.steps);
                    if depth < NESTING {
                        out.push_str("$(");
                        let place = std::mem::take(&mut self.place);
                        self.start = true;
                        self.copy(&text[end + 1..close], false, depth + 1, out);
                        (self.place, self.start) = (place, false);
                        i = close;
                        continue;
                    }
                    self.truncated = true;
                }
                '$' if bytes.get(end) == Some(&b'{') => {
                    if let Some(close) = self.expansion(text, end, quoted && shell, depth, out) {
                        i = close + 1;
                        continue;
                    }
                }
                ';' | '|' | '&' | '\n' | '(' | ')' if !(shell && quoted) => {
                    // `2>&1`, `&>file`, and `>|file` do not end the command.
                    let redirects =
                        i > 0 && matches!(bytes[i - 1], b'<' | b'>') || text[i..].starts_with("&>");
                    if !redirects {
                        (self.place, self.start) = (0, true);
                    }
                }
                // A group starts a command in any place, as after the name of a function.
                '{' if !quoted && text[end..].starts_with(char::is_whitespace) => {
                    (self.place, self.start) = (0, true);
                }
                _ => {}
            }
            let ends = ch.is_whitespace() && !quoted;
            if ends && word.take().is_some_and(|from| is_prefix(&text[from..i])) {
                self.start = true;
            }
            if self.start && !matches!(ch, ';' | '|' | '&' | '(' | ')' | '"') && !ch.is_whitespace()
            {
                (word, self.start) = (Some(i), false);
            }
            out.push_str(&text[i..end]);
            i = end;
        }
    }

    /// Write the expansion whose `{` is at `open`, and return the offset of its `}`.
    fn expansion(
        &mut self,
        text: &str,
        open: usize,
        quoted: bool,
        depth: usize,
        out: &mut String,
    ) -> Option<usize> {
        let shell = self.quotes == Quotes::Shell;
        let param = lex_words::param(text, open, quoted || !shell, false, &mut self.steps);
        if param.is_err() || depth >= NESTING {
            // The rest of the text is not read either.
            (self.truncated, self.steps) = (true, 0);
            return None;
        }
        let close = param.ok()??.end;
        let name = name_end(text, open + 1);
        self.truncated |= text[name..].starts_with('[') && close - name.min(close) >= MAX_INDEX;
        match words_start(text, open).filter(|&(start, _)| start <= close) {
            Some((start, operator)) => {
                self.operators.push(operator);
                // `${x:-words}` is not empty, but another program than the words can be there.
                let colon = text[name..start].starts_with(':') && operator != b'+';
                let place = (!colon || self.start).then_some(self.place);
                self.place += usize::from(place.is_some());
                self.most = self.most.max(self.place);
                let kept = match self.keep {
                    Keep::At(_) => place.is_none_or(|place| self.keep.keeps(operator, place)),
                    _ => self.keep.keeps(operator, 0),
                };
                if !kept {
                    return Some(close);
                }
                let mut words = String::new();
                if matches!(self.keep, Keep::At(_)) {
                    words.push_str(&text[start..close]);
                } else {
                    self.copy(&text[start..close], quoted, depth + 1, &mut words);
                }
                if quoted && !words.contains(['(', '`']) {
                    out.extend(words.split('"'));
                } else {
                    out.push_str(&words);
                }
            }
            None => {
                self.start = false;
                out.push_str("${");
                self.copy(&text[open + 1..close], quoted, depth + 1, out);
                out.push('}');
            }
        }
        Some(close)
    }
}

/// The same with only the braces and double quotes, for a text whose quotes do not match. Also
/// returns the operators.
fn by_braces(text: &str, keep: Keep) -> (String, Vec<u8>) {
    const MAX_DEPTH: usize = 16;
    let mut out = String::with_capacity(text.len());
    let mut open: Vec<(usize, bool)> = Vec::new();
    let (mut quoted, mut operators) = (false, Vec::new());
    for ch in text.chars() {
        if ch == '}' {
            if let Some((start, outside)) = open.pop() {
                quoted = outside;
                if let Some((at, operator)) = words_start(&out[start..], 1) {
                    let words = out.split_off(start + at);
                    out.truncate(start);
                    operators.push(operator);
                    if !keep.keeps(operator, 0) {
                        continue;
                    }
                    if quoted && !words.contains(['(', '`']) {
                        out.extend(words.split('"'));
                    } else {
                        out.push_str(&words);
                    }
                    continue;
                }
            }
        } else if ch == '{' && out.ends_with('$') && open.len() < MAX_DEPTH {
            open.push((out.len() - 1, std::mem::take(&mut quoted)));
        } else if ch == '"' && !out.ends_with('\\') {
            quoted = !quoted;
        }
        out.push(ch);
    }
    (out, operators)
}
