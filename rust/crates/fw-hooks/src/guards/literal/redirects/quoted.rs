//! Reads the commands that stand in quotes, and the lines of heredocs.

use super::{read_within, unescaped, unit, Reader, Reading, NESTING};
use crate::guards::literal::bash_escapes::unescape;
use crate::guards::literal::bash_quotes::{first_expansion, requote_all, strip_quotes, Heredocs, Rules};

/// With only these after a `$(`, as in `a['$(']`, it runs nothing.
const ENDS: [char; 5] = ['\'', '"', ')', ']', '}'];

/// The text between the backticks at the start of `text` without the backslashes before
/// `escapes`, and the bytes it takes.
pub(super) fn backticks(text: &str, escapes: &[char]) -> (String, usize) {
    let body = &text[1..];
    let end = unescaped(body, '`').unwrap_or(body.len());
    (unescape(&body[..end], escapes), text.len().min(end + 2))
}

impl Reader<'_> {
    /// Finds the line `end` of a heredoc after the current position. Returns where it starts
    /// and where the next one does.
    fn end_line(&mut self, operator: &str, end: &str) -> Option<(usize, usize)> {
        let (text, mut at) = (self.text, self.at);
        let mut starts = true;
        while at < text.len() {
            let Some(steps) = self.steps.checked_sub(1) else {
                self.whole = false;
                return None;
            };
            self.steps = steps;
            let rest = &text[at..];
            if starts {
                let len = rest.find('\n').unwrap_or(rest.len());
                let line = rest[..len].strip_suffix('\r').unwrap_or(&rest[..len]);
                let line = match operator {
                    "<<-" => line.trim_start_matches('\t'),
                    _ => line,
                };
                if line == end {
                    return Some((at, text.len().min(at + len + 1)));
                }
            }
            starts = rest.starts_with('\n');
            // A line within quotes is no end.
            at += unit(rest);
        }
        None
    }

    /// Reads the lines of the heredocs that start here. Each stands on its own, so nothing
    /// that is open in it, such as a `(`, goes on after its end.
    pub(super) fn heredoc_lines(&mut self) {
        let text = self.text;
        for (operator, end) in std::mem::take(&mut self.top().pending) {
            let Some((last, next)) = self.end_line(operator, &end) else {
                continue;
            };
            let (from, bodies) = (self.at, self.bodies);
            let known = bodies.borrow_mut().remove(&(from, last));
            let (body, whole) = known.unwrap_or_else(|| {
                let nesting = (self.depth, self.heredocs + 1);
                let read = read_within(&text[from..last], false, nesting, self.reading, self.left);
                // Its lines may be any text, so they may leave something open.
                (read.text, read.whole)
            });
            self.whole &= whole;
            let top = self.top();
            top.out.push_str(&body);
            top.out.push_str(&text[last..next]);
            top.begin();
            bodies.borrow_mut().insert((from, last), (body, whole));
            self.at = next;
        }
    }

    /// Adds the commands in `text`, which stood in quotes.
    pub(super) fn quoted_commands(&mut self, text: &str) {
        self.commands_within(text, self.depth + 1);
    }

    fn commands_within(&mut self, text: &str, depth: usize) {
        let (mut rest, reading) = (text, self.reading);
        let (bash, heredocs) = (reading == Reading::Bash, Heredocs::Commands);
        let rules = Rules { bash, heredocs };
        let mut steps = text.len().saturating_mul(16);
        while let Some(at) = rest.find(['$', '`']) {
            // PowerShell has no such escape.
            let escaped = reading != Reading::Typed
                && rest[..at].bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1;
            rest = &rest[at + usize::from(escaped)..];
            if escaped {
                continue;
            }
            let (mut commands, mut within, mut len) = (String::new(), Vec::new(), 1);
            if rest.starts_with('`') {
                // A shell runs nothing after one without an end.
                if reading != Reading::Typed && unescaped(&rest[1..], '`').is_none() {
                    rest = &rest[1..];
                    continue;
                }
                // In `"..."` a shell drops the backslash of `\"`, too.
                (commands, len) = backticks(rest, &['`', '\\', '$', '"']);
                if reading != Reading::Typed {
                    // It has quotes of its own, as in `"$(a "b")"`.
                    (commands, within) = requote_all(&commands, rules);
                }
            } else if rest.starts_with("$(") && reading == Reading::Typed {
                let (commands, end) = self.read(&rest[2..], true, depth);
                self.add(commands, false);
                len = end + 2;
            } else if rest.starts_with("$(") && !rest[2..].trim_matches(ENDS).is_empty() {
                let Some(found) = first_expansion(rest, rules, &mut steps) else {
                    // It runs nothing without an end, but what follows it may.
                    self.whole &= steps > 0;
                    rest = &rest[2..];
                    continue;
                };
                (commands, within, len) = found;
            }
            let (commands, _) = self.read(&commands, false, depth);
            self.add(commands, false);
            self.whole &= depth < NESTING || within.is_empty();
            for text in within.iter().filter(|_| depth < NESTING) {
                self.commands_within(text, depth + 1);
            }
            rest = &rest[len..];
        }
    }

    /// Adds the commands in the subscript of a descriptor such as `_['...']`. They run before
    /// the command with the redirect, like the ones in the name of its file.
    pub(super) fn subscript(&mut self, word: &str) {
        let (bash, heredocs) = (true, Heredocs::Commands);
        let word = strip_quotes(word, Heredocs::Text);
        // Bash runs the ones in `"$(a "$(b)")"`, each of which stands on its own.
        let (written, within) = requote_all(&word, Rules { bash, heredocs });
        for text in within {
            self.quoted_commands(&text);
        }
        // As arithmetic, it also runs the ones in `'$(a)'`.
        self.quoted_commands(&word);
        let text = format!(">{written}");
        let (commands, _) = self.read(&text, false, self.depth + 1);
        self.add(commands, false);
    }
}
