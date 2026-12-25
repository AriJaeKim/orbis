//! Signs for what the splitter drops: which words have a `$(...)`, which commands only run if the
//! one before them fails, and where a subshell with a `cd` ends.

use super::bash_quotes::is_assignment;
use super::powershell::UNKNOWN;

/// Stands after a `||`, before what may not run.
pub(super) const OTHERWISE: &str = "\u{e002}";

/// Stands where the last one of these ends.
pub(super) const AGAIN: &str = "\u{e003}";

/// Stands in a `cd` within a subshell, where the shell may leave the repository.
pub(super) const LEAVES: &str = "\u{e004}";

/// Stands where a subshell with one of those ends.
pub(super) const RETURNS: &str = "\u{e005}";

/// What has yet to end.
#[derive(Clone, Copy, PartialEq)]
enum Open {
    Expansion { assignment: bool },
    Tick { assignment: bool },
    Group,
    /// Such as the `if` before a `fi`.
    Keyword,
}

#[derive(Default)]
struct Marker {
    out: String,
    open: Vec<Open>,
    /// How many groups stood open at each `||` that still counts.
    choices: Vec<usize>,
    /// How many groups stand open in each subshell, and whether it has a `cd`.
    shells: Vec<(usize, bool)>,
    word: String,
    /// Whether the current word is not the first one of its command.
    begun: bool,
    /// Whether the current word in command position continues a prefix assignment.
    assigned: bool,
    /// Whether the previous word was a wrapper (`command`, `builtin`, `time`) that accepts flags.
    wrapper: bool,
}

/// Adds these signs to `text`. A sign stands before each `$(...)` and `` `...` `` that no quotes
/// hold, and before what goes on with the same word. The splitter ends the command there, so
/// nothing else tells that a word has one.
pub(super) fn mark(text: &str) -> String {
    let mut marker = Marker::default();
    let (mut quote, mut before) = (None, ' ');
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let before = std::mem::replace(&mut before, c);
        let next = chars.peek().copied();
        if c == '\\' && quote != Some('\'') {
            marker.push(c);
            chars.next().into_iter().for_each(|c| marker.push(c));
            continue;
        }
        if quote.is_some() || matches!(c, '\'' | '"') {
            quote = match quote {
                None => Some(c),
                open => open.filter(|&open| open != c),
            };
            marker.push(c);
            continue;
        }
        match c {
            '$' if next == Some('(') => {
                chars.next();
                marker.start(UNKNOWN, "$(", Open::Expansion { assignment: false });
            }
            '`' => match marker
                .open
                .iter()
                .rposition(|open| matches!(open, Open::Tick { .. }))
            {
                Some(at) => {
                    let assignment = matches!(marker.open[at], Open::Tick { assignment: true });
                    marker.open.truncate(at);
                    marker.end(c, next, assignment);
                }
                None => marker.start(UNKNOWN, "`", Open::Tick { assignment: false }),
            },
            '(' => {
                marker.end_word();
                marker.start("", "(", Open::Group);
            }
            ')' => {
                marker.end_word();
                let last = marker.open.last().copied();
                // The one after a pattern of a `case` ends no group.
                if !matches!(last, Some(Open::Expansion { .. } | Open::Group)) {
                    marker.next_command(")");
                    continue;
                }
                marker.open.pop();
                let assignment = matches!(last, Some(Open::Expansion { assignment: true }));
                let expansion = matches!(last, Some(Open::Expansion { .. }));
                marker.end(c, next.filter(|_| expansion), assignment);
            }
            '|' if next == Some('|') => {
                chars.next();
                marker.end_word();
                marker.next_command("||");
                marker.choices.push(marker.open.len());
                marker.out.extend([" ", OTHERWISE, " "]);
            }
            '&' if next == Some('&') => {
                chars.next();
                marker.end_command("&&");
            }
            '&' if before != '>' && next != Some('>') => marker.end_command("&"),
            ';' => marker.end_command(";"),
            '\n' => marker.end_command("\n"),
            '|' => {
                marker.end_word();
                marker.next_command("|");
            }
            _ if c.is_whitespace() => {
                marker.end_word();
                marker.out.push(c);
            }
            _ => marker.push(c),
        }
    }
    marker.out
}

impl Marker {
    fn push(&mut self, c: char) {
        self.word.push(c);
        self.out.push(c);
    }

    /// Starts a group, which has commands of its own.
    fn start(&mut self, sign: &str, text: &str, mut open: Open) {
        let assignment = !self.begun && (self.assigned || is_assignment(&self.word));
        match &mut open {
            Open::Expansion { assignment: slot } | Open::Tick { assignment: slot } => {
                *slot = assignment;
                if !self.begun && !assignment {
                    if let Some((_, leaves @ false)) = self.shells.last_mut() {
                        *leaves = true;
                        let at = self.out.len() - self.word.len();
                        self.out.insert_str(at, &format!(" {LEAVES} "));
                    }
                }
            }
            Open::Group | Open::Keyword => {}
        }
        self.out.push_str(sign);
        self.open.push(open);
        self.shells.push((self.open.len(), false));
        self.next_command(text);
    }

    /// Ends a group with `c`. `next` goes on with the word around it.
    fn end(&mut self, c: char, next: Option<char>, assignment: bool) {
        self.out.push(c);
        self.word.clear();
        self.begun = !assignment;
        self.wrapper = false;
        self.settle(self.open.len() + 1);
        while self
            .shells
            .last()
            .is_some_and(|shell| shell.0 > self.open.len())
        {
            if self.shells.pop().is_some_and(|(_, leaves)| leaves) {
                self.out.extend([" ", RETURNS, " "]);
            }
        }
        let word_ends = |c: char| c.is_whitespace() || ";|&()<>".contains(c);
        self.assigned = assignment && next.is_some_and(|c| !word_ends(c));
        let ends = |c: char| word_ends(c) || "`}".contains(c);
        if next.is_some_and(|c| !ends(c)) {
            self.out.push_str(UNKNOWN);
        }
    }

    /// Ends the choices that stand in at least `depth` groups.
    fn settle(&mut self, depth: usize) {
        while self.choices.last().is_some_and(|&at| at >= depth) {
            self.choices.pop();
            self.out.extend([" ", AGAIN, " "]);
        }
    }

    /// Goes on after `text`, where a command starts.
    fn next_command(&mut self, text: &str) {
        self.out.push_str(text);
        self.word.clear();
        self.begun = false;
        self.assigned = false;
        self.wrapper = false;
    }

    /// Ends a command and the choice that it is in with `text`.
    fn end_command(&mut self, text: &str) {
        self.end_word();
        let begun = self.begun;
        self.next_command(text);
        // The command may stand in the line after the `||`.
        if begun {
            self.settle(self.open.len());
        }
    }

    /// Ends a word, which may be a keyword.
    fn end_word(&mut self) {
        let word = std::mem::take(&mut self.word);
        let assigned = std::mem::take(&mut self.assigned);
        if self.begun || assigned || word.is_empty() {
            return;
        }
        match &*word {
            "{" | "if" | "while" | "until" => {
                self.wrapper = false;
                self.open.push(Open::Keyword);
            }
            "for" | "case" | "select" => {
                self.open.push(Open::Keyword);
                self.begun = true;
                self.wrapper = false;
            }
            "}" | "fi" | "done" | "esac" => {
                self.begun = true;
                self.wrapper = false;
                if self.open.last() == Some(&Open::Keyword) {
                    self.open.pop();
                    self.settle(self.open.len() + 1);
                }
            }
            "then" | "do" | "else" | "elif" | "!" => self.wrapper = false,
            "time" => self.wrapper = true,
            _ if is_assignment(&word) => {}
            _ => match &*unquote(&word) {
                "builtin" | "command" => self.wrapper = true,
                flag if self.wrapper
                    && flag
                        .strip_prefix('-')
                        .is_some_and(|f| !f.is_empty() && f.bytes().all(|b| b == b'p')) => {}
                "--" if self.wrapper => self.wrapper = false,
                cmd if matches!(
                    cmd,
                    "cd" | "pushd" | "popd" | "chdir" | "eval" | "source" | "."
                ) || cmd.contains(['$', '`']) =>
                {
                    self.begun = true;
                    self.wrapper = false;
                    if let Some((_, leaves @ false)) = self.shells.last_mut() {
                        *leaves = true;
                        self.out.extend([" ", LEAVES]);
                    }
                }
                _ => {
                    self.begun = true;
                    self.wrapper = false;
                }
            },
        }
    }
}

/// Removes shell quotes and escapes from a single word.
fn unquote(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut quote = None;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c == '\\' && quote != Some('\'') {
            if let Some(next) = chars.next() {
                if quote == Some('"') && !matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                    out.push(c);
                }
                out.push(next);
            }
            continue;
        }
        if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
            continue;
        }
        if quote == Some(c) {
            quote = None;
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignment_prefix_survives_brace_and_backtick_boundaries() {
        assert!(mark("(a=${x:-$(echo 1)} cd ../other && git switch topic)").contains(LEAVES));
        assert!(mark("(a=${x:-`echo 1`} cd ../other && git switch topic)").contains(LEAVES));
        assert!(mark("(a=${x:-$(echo 1)}y cd ../other && git switch topic)").contains(LEAVES));
        assert!(!mark("(a=$(echo 1)`echo 2` git switch topic)").contains(LEAVES));
        assert!(!mark("(a=$(echo 1)`echo 2` git switch topic)").contains(RETURNS));
    }
}
