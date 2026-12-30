//! Reads the parts of a text that hold commands.

use super::written::plain;
use super::{ends_word, Heredocs, Kind, Piece, Reader};
use crate::guards::literal::bash_escapes::unescape;
use crate::guards::literal::git_names::{names_git, names_interpreter, runs_text, starts_programs};
use crate::guards::literal::heredocs::heredoc;

/// Whether a `}` in `text` ends something that starts before it.
fn ends_brace(text: &str) -> bool {
    let (mut open, mut quote, mut chars) = (0_usize, None, text.chars());
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote != Some('\'') => {
                chars.next();
            }
            '\'' | '"' if quote.is_none() => quote = Some(c),
            _ if quote == Some(c) => quote = None,
            _ if quote.is_some() => {}
            '{' => open += 1,
            '}' if open == 0 => return true,
            '}' => open -= 1,
            _ => {}
        }
    }
    false
}

impl Reader<'_> {
    /// Reads `c` at `from`, which is not in quotes, where commands stand.
    pub(super) fn command(&mut self, c: char, from: usize) {
        let (text, bash, raw) = (self.text, self.rules.bash, self.raw.is_some());
        let rest = &text[self.at..];
        let test = self.top().words.test();
        let mut ends = false;
        match c {
            '<' | '>' if !bash || !rest.starts_with('(') => self.descriptor(from),
            '[' | ']' | '(' | '<' | '>' if bash => self.bracket(c, from),
            _ => {}
        }
        match c {
            // Quotes in a comment mean nothing.
            '#' if self.top().start => {
                self.at += rest.find('\n').unwrap_or(rest.len());
                return;
            }
            '#' => return self.put(Piece::Quoted(c)),
            // A brace within a word starts or ends no group.
            '{' | '}' if !self.top().start || !ends_word(rest) => {
                self.begin_word(from);
                return self.put(Piece::Quoted(c));
            }
            // Only Windows reads it as part of a line break.
            '\r' if !rest.starts_with('\n') => {
                self.begin_word(from);
                return self.put(Piece::Quoted(c));
            }
            '[' if bash && self.top().takes_subscript(text, from) => {
                self.begin_word(from);
                self.put(Piece::Plain(c));
                return self.push_frame(Kind::Brackets(0), from);
            }
            // `[[ a =~ b|(c) ]]` has one pattern.
            '|' if test && !rest.starts_with('|') && !text[..from].ends_with('|') => {}
            // In `>|`, `>&` and `&>` it belongs to a redirect.
            '|' | '&'
                if (self.top().target
                    && self.top().start
                    && text[..from].ends_with(['<', '>']))
                    || (bash && !test && c == '&' && rest.starts_with('>')) =>
            {
                self.end_word(from);
            }
            ' ' | '\t' | '\n' | ';' | '|' | '&' => {
                // Quotes or a word may stand between the two in `;;`.
                let joined = self.top().start;
                self.end_word(from);
                let top = self.top();
                if !" \t".contains(c) && !test {
                    top.target = false;
                    let before = text[..from].trim_end_matches("\\\n");
                    let before = before.chars().next_back().filter(|_| joined);
                    top.words.separator(c, before, top.cases > 0);
                    ends = true;
                }
            }
            '<' | '>' if bash && rest.starts_with('(') => {
                self.begin_word(from);
                self.at += 1;
                self.put_text(&text[from..self.at], |_| false);
                return self.push_frame(Kind::Substitution, from);
            }
            '<' if rest.starts_with("<<") => {
                self.end_word(from);
                self.at += 2;
                self.top().target = true;
                return self.put_text("<<<", |_| false);
            }
            '<' if rest.starts_with('<') && (raw || self.rules.heredocs != Heredocs::Ignored) => {
                self.end_word(from);
                let (heredoc, len) = heredoc(&text[from..]);
                self.at = from + len;
                self.put_text(if heredoc.tabs { "<<-" } else { "<<" }, |_| false);
                self.put_text(&heredoc.end, |_| true);
                self.sure &= !heredoc.end.is_empty() && !text[from..self.at].contains(['`', '(']);
                self.waiting += 1;
                self.top().target = true;
                let place = self.place();
                self.top().pending.push((place, heredoc));
                self.begin_word(from);
                return;
            }
            '<' | '>' => {
                self.end_word(from);
                self.top().target = !test;
            }
            '(' => return self.parenthesis(from),
            ')' => {
                self.end_word(from);
                self.put(Piece::Plain(c));
                let out = self.out.len();
                let top = self.top();
                if top.cases == 0 && !matches!(top.kind, Kind::Text) {
                    self.close();
                } else {
                    // The end of a pattern of `case`.
                    top.words.end_pattern();
                    top.command = out;
                }
                return;
            }
            _ => self.begin_word(from),
        }
        self.put(Piece::Plain(c));
        if c == '\n' {
            self.lines(from);
        }
        if ends {
            self.top().command = self.out.len();
        }
    }

    /// Reads the `<(...)` at `from` in a `${...}` such as `${a:-<(b)}`, where Bash runs it.
    /// Returns false if there is none.
    pub(super) fn process_in_name(&mut self, from: usize) -> bool {
        let rest = &self.text[from..];
        if !self.rules.bash
            || self.raw.is_some()
            || !rest[1..].starts_with('(')
            || !rest.contains(')')
        {
            return false;
        }
        let Some(nesting) = self.nesting.checked_sub(1) else {
            self.sure = false;
            return false;
        };
        let mut reader = Reader::new(rest, self.rules, self.steps, nesting);
        reader.one = true;
        reader.read();
        self.steps = reader.steps;
        let ends = reader.frames.len() == 1 && reader.steps > 0;
        // Some shells look for the `}` first, so `${a#<(}` may hold none.
        if !ends || ends_brace(&rest[..reader.at]) {
            self.sure &= !ends && reader.steps > 0;
            return false;
        }
        self.sure &= reader.sure;
        self.at = from + reader.at;
        self.take_parts(&mut reader, true);
        self.out.append(&mut reader.out);
        true
    }

    fn parenthesis(&mut self, from: usize) {
        let (text, bash) = (self.text, self.rules.bash);
        let double = text[self.at..].starts_with('(');
        let top = self.top();
        let word = if top.start { "" } else { &text[top.word..from] };
        let compares = matches!(top.last, "=~" | "==" | "!=" | "=");
        let (test, command) = (top.words.test(), top.words.command());
        let kind = if word.is_empty() {
            if bash && !test && (command || top.last == "for") && double {
                return self.open_arithmetic(from, false);
            }
            if test && compares {
                Kind::Pattern
            } else {
                Kind::Group
            }
        } else if word.ends_with('=') {
            Kind::Array
        } else if word == "!" && if test { !compares } else { command } {
            Kind::Group
        } else if test || word.ends_with(['@', '?', '*', '+', '!']) {
            Kind::Pattern
        } else {
            Kind::Group
        };
        self.begin_word(from);
        self.put(Piece::Plain('('));
        self.push_frame(kind, from);
    }

    /// Reads the lines of the heredocs that the command before the line break at `from`
    /// starts.
    fn lines(&mut self, from: usize) {
        let text = self.text;
        let top = self.top();
        let header = &text[std::mem::replace(&mut top.line, from + 1)..from];
        let pending = std::mem::take(&mut top.pending);
        self.waiting -= pending.len();
        self.sure &= self.waiting == 0;
        if pending.is_empty() {
            return;
        }
        let shell = runs_text(header);
        let interpreter = !shell && names_interpreter(header);
        for (place, heredoc) in pending {
            let (start, mut last) = (self.at, None);
            while last.is_none() && self.at < text.len() {
                let line = self.at;
                let rest = &text[line..];
                self.at += rest.find('\n').map_or(rest.len(), |end| end + 1);
                let read = &text[line..self.at];
                let read = read.strip_suffix('\n').unwrap_or(read);
                let read = match heredoc.tabs {
                    true => read.trim_start_matches('\t'),
                    false => read,
                };
                let plain = read.strip_suffix('\r').unwrap_or(read);
                if plain == heredoc.end {
                    // Not every shell drops the `\r`.
                    self.sure &= heredoc.windows == (plain != read);
                    last = Some(line);
                }
            }
            self.sure &= last.is_some();
            let end = last.unwrap_or(self.at);
            let body = &text[start..end];
            // Only running such a text tells what it does.
            let acts = interpreter && ["push", "commit"].iter().any(|verb| body.contains(verb));
            self.sure &= !(acts && starts_programs(body) && names_git(body));
            // A shell joins lines at a backslash before it looks for the end.
            if !heredoc.literal && body.contains("\\\n") {
                let joined = unescape(body, &['\\', '\n']);
                self.sure &= joined.ends_with('\n') && !heredoc.ends(&joined);
            }
            let omitted = self.raw.is_none() && self.rules.heredocs == Heredocs::Omitted;
            if omitted && !heredoc.literal {
                self.expansions(body, place);
            }
            let commands = self.rules.heredocs == Heredocs::Commands || (omitted && shell);
            let mut pieces = None;
            if self.raw.is_none() && commands {
                pieces = if heredoc.literal {
                    self.nested(body, false)
                } else {
                    self.nested(&unescape(body, &['`', '\\', '$', '\n']), false)
                };
                // The next reader finds the end by its text.
                pieces = pieces.filter(|pieces| !heredoc.ends(&plain(pieces)));
                self.sure &= pieces.is_some() || !shell;
                self.bodies.push(start..end, pieces.is_some());
            }
            if let Some(pieces) = pieces {
                self.out.extend(pieces);
            } else if !omitted {
                self.put_text(body, |c| matches!(c, '\'' | '"' | '\\'));
            }
            self.put_text(&text[end..self.at], |c| matches!(c, '\'' | '"' | '\\'));
        }
        self.top().line = self.at;
    }
}
