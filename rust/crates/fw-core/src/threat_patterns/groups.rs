//! Tells from the text before a parenthesis whether it opens a group.
#![forbid(unsafe_code)]

use super::balanced::Lookahead;

/// What a reader found in the text before a parenthesis.
#[derive(Default)]
pub(super) struct Marks {
    /// The ends of `a=(b)`, `@(b)` and `$(b)`, in order. No command ends there.
    pub words: Vec<usize>,
    /// The start and the end of each `[[ a ]]`, in order.
    tests: Vec<(usize, usize)>,
    /// Where a `[[` without its `]]` starts.
    open: Option<usize>,
    /// The open parentheses since then.
    depth: usize,
    /// Whether another command may have started since then.
    divided: bool,
}

impl Marks {
    /// A word without quotes ends at `end`.
    pub fn word(&mut self, word: &str, end: usize) {
        if word == "[[" && (self.open.is_none() || self.divided) {
            (self.open, self.depth, self.divided) = (end.checked_sub(2), 0, false);
        } else if word == "]]"
            && let Some(start) = self.open.take()
        {
            self.tests.push((start, end));
        }
    }

    /// Reads the word at `at`, if it is a `[[` or a `]]`.
    pub fn word_at(&mut self, text: &str, at: usize) {
        let ends = |c: char| c.is_ascii_whitespace() || ";|&()".contains(c);
        let word = text.get(at..at + 2).unwrap_or_default();
        let before = &text[..at];
        let starts = before.is_empty() || (before.ends_with(ends) && !is_escaped(before));
        if matches!(word, "[[" | "]]") && starts {
            let after = &text[at + 2..];
            if after.is_empty() || after.starts_with(ends) {
                self.word(word, at + 2);
            }
        }
    }

    /// Reads a `c` that is no part of a word. A test may hold any of these but a `;`. A
    /// `)` without its `(` ends a pattern of `case`, as in `[[)`.
    pub fn operator(&mut self, c: char) {
        match c {
            '(' => self.depth += 1,
            ')' if self.depth > 0 => self.depth -= 1,
            ')' | ';' => self.open = None,
            _ => {}
        }
        self.divided |= matches!(c, '\n' | '|' | '&');
    }

    /// Where the test that ends at `end` starts.
    fn test_start(&self, end: usize) -> Option<usize> {
        let at = self.tests.binary_search_by_key(&end, |&(_, end)| end);
        at.ok().map(|at| self.tests[at].0)
    }
}

/// Whether a backslash stands before the last character of `text`.
fn is_escaped(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next_back().is_some() && ends_with_escape(chars.as_str())
}

/// The `(` after `before` opens a group, so a `#` right after its `)` starts a comment.
/// A word goes on after `a=(b)`, `@(b)` and the pattern in `=~ (b)`.
pub(super) fn opens_group(before: &str, marks: &Marks, lookahead: &Lookahead) -> bool {
    let ends_command =
        |text: &str| ends_command(text) && marks.words.binary_search(&text.len()).is_err();
    let before = trim_joined_breaks(before);
    let (start, negated) = match before.strip_suffix('!') {
        Some(start) => (start, true),
        None => (before, false),
    };
    let left = trim_blanks(start);
    let adjacent = left.len() == start.len();
    if adjacent && !ends_command(left) {
        return false;
    }
    if negated {
        return may_negate(left, ends_command, marks, lookahead);
    }
    if adjacent && left.ends_with(['|', ')']) && !left.ends_with("||") {
        // The patterns in `=~ a|(b)`, `=~ (a)(b)` and `@(a|(b))` go on.
        let (rest, word) = left.rsplit_once([' ', '\t', '\n']).unwrap_or(("", left));
        let pattern = |at: usize| word[..at].ends_with(['@', '?', '*', '+', '!']);
        return !rest.trim_end().ends_with("=~")
            && !(left.ends_with('|') && word.match_indices('(').any(|(at, _)| pattern(at)));
    }
    !left.trim_end().ends_with("=~") && !ends_with_escape(left)
}

/// Whether a `!` after `left` negates a command or a test. In `ls !(a)` and
/// `[[ b == !(a)` it starts a pattern.
fn may_negate(
    mut left: &str,
    ends_command: impl Fn(&str) -> bool,
    marks: &Marks,
    lookahead: &Lookahead,
) -> bool {
    // The word after `left`, if a keyword may follow it or it is an option of `time`.
    let mut next = "";
    loop {
        left = trim_blanks(left);
        let options = matches!(next, "-p" | "--");
        if ends_command(left) {
            return !options;
        }
        let (mut rest, word) = split_last_word(left);
        match word {
            "-p" | "--" if options || matches!(next, "" | "!") => {}
            "time" => {}
            _ if options => return false,
            "if" | "elif" | "while" | "until" | "then" | "else" | "do" | "!" | "{" | "}" | "[["
            | "fi" | "done" | "esac" | "coproc" => {}
            "]]" if next == "then" || next == "do" => {
                let Some(start) = marks.test_start(left.len()) else {
                    return false;
                };
                lookahead.charge((left.len() - start) / 64);
                rest = &left[..start];
            }
            // Bash 5.3 runs commands in `${ ...; }`.
            _ if word.ends_with("${") => return true,
            // `for a do`, `function a {`
            _ => {
                let (before, keyword) = split_last_word(trim_blanks(rest));
                let named = matches!(keyword, "for" | "select" | "function" | "coproc");
                if next.is_empty() || !named {
                    return false;
                }
                rest = before;
            }
        }
        (left, next) = (rest, word);
    }
}

/// Whether a new command starts after `text`.
fn ends_command(text: &str) -> bool {
    let Some(before) = text.strip_suffix(['\n', ';', '&', '|', '(', ')']) else {
        return text.is_empty();
    };
    // `>|` and `>&` take a file.
    let redirect = before.ends_with(['<', '>']) && text.ends_with(['&', '|']);
    !redirect && !ends_with_escape(before)
}

fn ends_with_escape(text: &str) -> bool {
    text.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

fn split_last_word(text: &str) -> (&str, &str) {
    let blank = |c: char| c.is_ascii_whitespace() || ";&|()".contains(c);
    let at = text.rfind(blank).map_or(0, |at| at + 1);
    text.split_at(at)
}

/// `text` without the joined line breaks at its end.
pub(super) fn trim_joined_breaks(text: &str) -> &str {
    text.trim_end_matches("\\\n")
}

/// `text` without the blanks at its end. A line break ends a command, so it stays.
fn trim_blanks(mut text: &str) -> &str {
    while let Some(left) = text
        .strip_suffix("\\\n")
        .or_else(|| text.strip_suffix([' ', '\t']))
    {
        text = left;
    }
    text
}
