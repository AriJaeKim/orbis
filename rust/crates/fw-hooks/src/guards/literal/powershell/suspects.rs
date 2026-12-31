//! Finds what may run Git in a text that the reader could not read.
//!
//! PowerShell runs nothing of a text that it cannot read, but the reader may be the one that is
//! wrong. So nothing here builds on its rules. Each name of Git counts wherever it stands, also
//! in quotes and comments. That proves no command, so it is only worth a question.

use std::sync::LazyLock;

use regex::Regex;

use super::{is_break, is_double, is_name, is_quote, is_single, keyword};

/// How many bytes are read at most, as each name of Git starts anew.
const LIMIT: usize = 1 << 22;

/// What has yet to end.
#[derive(Clone, Copy, PartialEq)]
enum Open {
    Single,
    Double,
    Group,
}

/// The places right after each name of Git in `text`. Quotes and backticks may stand in it.
pub(super) fn names(text: &str) -> Vec<usize> {
    let mut before = None;
    let mut found = Vec::new();
    for (at, c) in text.char_indices() {
        let within = before.is_some_and(|c| is_name(c) || matches!(c, '.' | '-'));
        if !within && c.eq_ignore_ascii_case(&'g') {
            found.extend(name_end(text, at));
        }
        before = Some(c);
    }
    found
}

/// Where the name of Git ends that starts at `from`, if one does.
fn name_end(text: &str, from: usize) -> Option<usize> {
    let mut name = String::new();
    let mut end = from;
    for (at, c) in text[from..].char_indices() {
        if c == '`' || is_quote(c) {
            continue;
        }
        if c.is_whitespace() || ",;|&(){}<>".contains(c) {
            break;
        }
        name.push(c.to_ascii_lowercase());
        if !"git.exe".starts_with(&*name) {
            return None;
        }
        end = from + at + c.len_utf8();
    }
    matches!(&*name, "git" | "git.exe").then_some(end)
}

/// The words of a command.
#[derive(Default)]
struct Words {
    /// Each word, and whether it stands in a group.
    found: Vec<(String, bool)>,
    word: String,
    /// Whether the next word is the name of a file.
    target: bool,
    /// The word around each open group with its `target`. A `$`, `@` or `(` stands for a
    /// whole group, and a `{` for a block, which Git gets as the text in it.
    outer: Vec<(String, bool)>,
}

impl Words {
    fn end_word(&mut self) {
        let word = std::mem::take(&mut self.word);
        if !word.is_empty() && !std::mem::take(&mut self.target) {
            self.found.push((word, !self.outer.is_empty()));
        }
    }

    /// Starts a group with `c`. `goes_on` says whether it belongs to the current word, as in
    /// `a$(b)`.
    fn start_group(&mut self, c: char, goes_on: bool) {
        if !goes_on {
            self.end_word();
            self.word.push(c);
        }
        let word = std::mem::take(&mut self.word);
        self.outer.push((word, std::mem::take(&mut self.target)));
    }

    /// Ends a group. In quotes, the word around it always goes on.
    fn end_group(&mut self, quoted: bool) {
        self.end_word();
        (self.word, self.target) = self.outer.pop().unwrap_or_default();
        if !quoted && is_group(&self.word) {
            self.end_word();
        }
    }
}

/// Whether nothing but a group is in `word`.
fn is_group(word: &str) -> bool {
    matches!(word, "$" | "@" | "(" | "{")
}

/// Reads the arguments at the start of `text`, up to the end of the command. Returns also how
/// many bytes that took. With `quotes`, no blank in quotes ends an argument.
fn arguments(text: &str, quotes: bool) -> (Vec<(String, bool)>, usize) {
    let mut words = Words::default();
    let mut open: Vec<Open> = Vec::new();
    // Whether a comma stands before this place, so that the command goes on in the next line.
    let mut lists = false;
    let mut before = '\0';
    let mut len = text.len();
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next = chars.peek().map(|&(_, c)| c);
        let last = open.last().copied();
        let quoted = matches!(last, Some(Open::Single | Open::Double));
        let before = std::mem::replace(&mut before, c);
        let group = c == '(' && before == '$' && last != Some(Open::Single);
        match c {
            '`' if last != Some(Open::Single) => {
                if !next.is_some_and(is_break) {
                    words.word.extend(chars.next().map(|(_, c)| c));
                    continue;
                }
                chars.next();
                chars.next_if(|&(_, c)| c == '\n');
            }
            _ if is_quote(c) => {
                match last {
                    Some(Open::Single) if is_single(c) => drop(open.pop()),
                    Some(Open::Double) if is_double(c) => drop(open.pop()),
                    Some(Open::Single | Open::Double) => words.word.push(c),
                    _ if is_single(c) => open.push(Open::Single),
                    _ => open.push(Open::Double),
                }
                lists = false;
                continue;
            }
            _ if group || (!quoted && matches!(c, '(' | '{')) => {
                open.push(Open::Group);
                words.start_group(c, before == '$' || words.word == "@");
                lists = false;
                continue;
            }
            ')' | '}' if !quoted => {
                if open.pop().is_none() {
                    len = at;
                    break;
                }
                let quoted = matches!(open.last(), Some(Open::Single | Open::Double));
                words.end_group(quoted);
                lists = false;
                continue;
            }
            '<' if !quoted && next == Some('#') => {
                let end = text[at..].find("#>").map_or(text.len(), |end| at + end);
                while chars.next_if(|&(at, _)| at < end + 2).is_some() {}
            }
            '#' if !quoted && words.word.is_empty() => {
                while chars.next_if(|&(_, c)| !is_break(c)).is_some() {}
            }
            '>' if !quoted => {
                if matches!(&*words.word, "*" | "1" | "2" | "3" | "4" | "5" | "6") {
                    words.word.clear();
                }
                words.end_word();
                chars.next_if(|&(_, c)| c == '>');
                let merges = chars.next_if(|&(_, c)| c == '&').is_some()
                    && chars.next_if(|&(_, c)| c.is_ascii_digit()).is_some();
                words.target = !merges;
                continue;
            }
            ';' | '|' | '&' | '\r' | '\n' if open.is_empty() && !(lists && is_break(c)) => {
                len = at;
                break;
            }
            _ if !quoted || !quotes => {
                // A bracket here is in quotes, or right after those that hold the command.
                if !(c.is_whitespace() || ",;|&<>()".contains(c)) {
                    words.word.push(c);
                    lists = false;
                    continue;
                }
            }
            _ => {
                words.word.push(c);
                continue;
            }
        }
        lists |= c == ',';
        words.end_word();
    }
    words.end_word();
    (words.found, len)
}

/// Whether `text` has a `<` where no PowerShell can read it, such as a heredoc of Bash. Only
/// plain words and whole strings may stand before that. None of them can hide it in a string, a
/// comment or the text after `--%`, so this holds in whatever way the reader fails.
fn is_foreign(text: &str) -> bool {
    static FOREIGN: LazyLock<Regex> = LazyLock::new(|| {
        // A label such as `:a"b` may hold a quote.
        let plain = r"(?-u:[\w\s./\\=,+~%*?!|;&>$^-]|@\w|\w:)";
        let single = r"'[\x00-\x7f&&[^']]*'";
        let double = r#""(?:[\x00-\x7f&&[^"`$]]|\$(?-u:\w))*""#;
        // A `-` alone, as in `python - <<E`, is an argument or an operator. Neither helps.
        let word = r"(?:(?-u:\w)|[ \t]-)[ \t]+";
        let nested = format!(r#"(?:"\$\({plain}*?{word})?"#);
        let pattern = format!("^(?:{plain}|{single}|{double})*?{word}{nested}<[^#]");
        Regex::new(&pattern).expect("a valid pattern")
    });
    let Some(found) = FOREIGN.find(text) else {
        return false;
    };
    // After a keyword, as in `return <a` and `break a <a`, that is the name of a command.
    let before = &text[..text[..found.end()].rfind('<').unwrap_or_default()];
    let mut words = before.trim_end().rsplit(|c| !is_name(c));
    let follows = words.next().is_some_and(|word| !keyword::is_keyword(word));
    let mut words = words.map(str::to_lowercase);
    let stops = before.replace(is_quote, "").contains("--%");
    follows && !stops && !words.any(|word| word == "break" || word == "continue")
}

/// The arguments of each Git in `text`, in turn. Nothing if they are too many or hidden too
/// well to tell.
pub(super) fn find(text: &str) -> Option<Vec<Vec<String>>> {
    if is_foreign(text) {
        return Some(Vec::new());
    }
    if text.contains("`u{") {
        return None;
    }
    let mut left = LIMIT;
    let mut found = Vec::new();
    for at in names(text) {
        // These may end the name.
        let rest = text[at..].trim_start_matches(is_quote);
        // The quotes may also belong to a text with the whole command in it.
        for quotes in [true, false] {
            let (words, len) = arguments(rest, quotes);
            left = left.checked_sub(len)?;
            // A group may be one value, or hold the arguments themselves.
            let whole = words.iter().filter(|(_, inner)| !inner);
            let parts = words.iter().filter(|(word, _)| !is_group(word));
            found.push(whole.map(|(word, _)| word.clone()).collect());
            found.push(parts.map(|(word, _)| word.clone()).collect());
        }
    }
    Some(found)
}
