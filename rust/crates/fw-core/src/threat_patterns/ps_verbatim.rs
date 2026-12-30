//! PowerShell's `--%`, which passes the rest of the line to a program as text.
#![forbid(unsafe_code)]

use super::ps_reading::{Mode, Reader, Tail, ends_token, is_double, is_single};

const STOP_PARSING: &str = "--%";

impl Reader<'_> {
    /// Length of the token at the current position if it stands for `--%`. Quotes and
    /// backticks do not change that, as in ``-"-`%"``, but a whole string is only text.
    pub(super) fn stop_parsing_len(&self) -> Option<usize> {
        let rest = self.rest();
        let first = rest.chars().next()?;
        let is_quote = |c: char| is_single(c) || is_double(c);
        let whole_string = is_quote(first);
        let may_start = match self.mode {
            Mode::Command => !whole_string,
            // `& '--%'` also names a program.
            Mode::Call => true,
            // Without a backtick or a splat before it, this is the operator `--`.
            Mode::Start => first == '`' || (first == '-' && self.out.ends_with('@')),
            Mode::Expression | Mode::Key => false,
        };
        if !may_start || self.wants_value || self.continues_word() {
            return None;
        }
        let mut expected = STOP_PARSING.chars();
        let (mut quote, mut escaped) = (None::<char>, false);
        for (at, c) in rest.char_indices() {
            if std::mem::take(&mut escaped) {
                if expected.next() != Some(c) {
                    return None;
                }
                continue;
            }
            let closes = quote.is_some_and(|quote| match quote {
                '"' => is_double(c),
                _ => is_single(c),
            });
            if closes {
                quote = None;
                if whole_string {
                    return expected.next().is_none().then_some(at + c.len_utf8());
                }
            } else if quote.is_none() && ends_token(c) {
                return expected.next().is_none().then_some(at);
            } else if c == '`' && quote != Some('\'') {
                escaped = true;
            } else if quote.is_none() && is_quote(c) {
                quote = Some(if is_double(c) { '"' } else { '\'' });
            } else if expected.next() != Some(c) {
                return None;
            }
        }
        (quote.is_none() && !escaped && expected.next().is_none()).then_some(rest.len())
    }

    /// Reads the token of `len` bytes that stands for `--%`, and the text after it.
    pub(super) fn stop_parsing(&mut self, len: usize) {
        self.separate();
        // Quoted, so that reading the result again leaves the words alone. A program
        // name needs quotes around a part of it for that.
        self.changed = true;
        self.out.push_str(match self.mode {
            Mode::Command => "'--%'",
            _ => "'--'%",
        });
        self.at += len;
        self.mode = Mode::Command;
        self.verbatim();
    }

    /// Text after `--%` reaches the program as it stands, up to a line break or an
    /// operator outside double quotes. Each word becomes one quoted argument.
    fn verbatim(&mut self) {
        let rest = self.rest();
        let mut quoted = false;
        let ends = |(at, c): &(usize, char)| {
            quoted ^= is_double(*c);
            matches!(c, '\n' | '\r') || !quoted && (*c == '|' || rest[*at..].starts_with("&&"))
        };
        let end = rest
            .char_indices()
            .find(ends)
            .map_or(rest.len(), |(at, _)| at);
        let special = |c: char| !c.is_ascii() || "'\"`$@#;&|(){}<>,".contains(c);
        let mut word = String::new();
        for c in rest[..end].chars().chain([' ']) {
            if !c.is_whitespace() {
                word.push(c);
                continue;
            }
            if word.contains(special) {
                self.changed = true;
                let plain = word.replace('"', "").replace(is_single, "''");
                self.out.extend(["'", plain.as_str(), "'"]);
            } else {
                self.out.push_str(&word);
            }
            word.clear();
            self.out.push(c);
        }
        // The last space was added to end the last word.
        self.out.pop();
        self.at += end;
        self.tail = Tail::Boundary;
    }
}
