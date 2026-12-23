//! Commands, words, and here-documents of a shell text by their offsets. Text is read, never
//! executed.
#![forbid(unsafe_code)]

use super::{
    ansi_c, deobfuscate::ScanBudget, fetch_subst, heredoc, lex_words, redirects,
    subst_state::SubstParenState,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ops::Range,
    rc::Rc,
};

const OPERATORS: [&str; 10] = ["<<<", "<<-", "<<", "<&", "<>", "<", ">>", ">|", ">&", ">"];
/// Expansions inside others whose commands are read.
const MAX_NESTED: usize = 8;

/// The offset after the quote, the expansion, or the character at `i`. One that does not end takes
/// the rest of the text.
pub(super) fn skip(text: &str, i: usize) -> usize {
    let bytes = text.as_bytes();
    // The characters that end the open quotes and expansions, and the number of open `"`.
    let (mut open, mut doubles) = (Vec::new(), 0_usize);
    let mut at = i;
    while let Some(&b) = bytes.get(at) {
        let next = bytes.get(at + 1).copied();
        let last = open.last().copied();
        at = match b {
            b'\\' => at + 2,
            _ if last == Some(b) => {
                open.pop();
                doubles -= usize::from(b == b'"');
                at + 1
            }
            _ if last == Some(b'`') => at + 1,
            b'\'' if doubles == 0 => {
                let end = text[at + 1..].find('\'');
                end.map_or(text.len(), |end| at + end + 2)
            }
            b'$' => match (ansi_c::skip_dollar(text, at, doubles > 0), next) {
                (Some(end), _) => end,
                (_, Some(b'(')) => fetch_subst::body_end(text, at + 2) + 1,
                (_, Some(b'{')) => {
                    open.push(b'}');
                    at + 2
                }
                _ => at + 1,
            },
            b'<' | b'>' if next == Some(b'(') && doubles == 0 => {
                fetch_subst::body_end(text, at + 2) + 1
            }
            b'"' | b'`' => {
                open.push(b);
                doubles += usize::from(b == b'"');
                at + 1
            }
            _ => at + 1,
        };
        if open.is_empty() {
            break;
        }
    }
    while at < text.len() && !text.is_char_boundary(at) {
        at += 1;
    }
    at.min(text.len())
}

/// The length of a line continuation at the start of some bytes.
fn continuation(bytes: &[u8]) -> usize {
    match bytes {
        [b'\\', b'\n', ..] => 2,
        [b'\\', b'\r', b'\n', ..] => 3,
        _ => 0,
    }
}

/// The end of the brace list at `i`, which the lexer reads as a part of a word. It reads all other
/// braces that are not in quotes as separators.
fn braces(script: &Script, text: &str, i: usize, starts_word: bool) -> Option<usize> {
    let next = text.as_bytes().get(i + 1);
    if text.as_bytes()[i] != b'{' || (starts_word && next.is_none_or(u8::is_ascii_whitespace)) {
        return None;
    }
    let read = |steps: &mut usize| lex_words::brace_word(text, i, false, steps);
    script.steps.charged(read).flatten()
}

/// The offset after the `"..."` at `i` as the lexer reads it. A `"` inside `$(...)` ends it, and
/// one inside `${...}` does not. The commands inside such a `${...}` are added to the list.
fn double_quoted(script: &Script, text: &str, i: usize, bodies: &mut Vec<Range<usize>>) -> usize {
    let bytes = text.as_bytes();
    let mut at = i + 1;
    while let Some(b) = bytes.get(at) {
        at += match (b, bytes.get(at + 1)) {
            (b'"', _) => return at + 1,
            (b'\\', Some(b'"' | b'\\' | b'$' | b'`')) | (b'$', Some(b'$')) => 2,
            (b'$', Some(b'{')) => {
                let read = |steps: &mut usize| lex_words::param(text, at + 1, true, false, steps);
                match script.steps.charged(read).flatten() {
                    Some(param) if text[at..param.end].contains('"') => {
                        bodies.extend(param.bodies);
                        param.end + 1 - at
                    }
                    _ => 1,
                }
            }
            _ => 1,
        };
    }
    text.len()
}

/// The script that gives the steps, and the commands inside each `${...}` that was read.
type Bodies<'a> = (&'a Script<'a>, &'a mut Vec<Range<usize>>);

/// The word at `i`, or after the blanks there. With `inline` it ends where the commands of a
/// substitution start, and the ones inside `${...}` are added to the list.
fn word(text: &str, mut i: usize, mut inline: Option<Bodies<'_>>) -> Range<usize> {
    let bytes = text.as_bytes();
    while let Some(b) = bytes.get(i) {
        i += match b {
            b' ' | b'\t' | b'\r' | b'\x0c' => 1,
            _ => match continuation(&bytes[i..]) {
                0 => break,
                length => length,
            },
        };
    }
    let start = i;
    while let Some(b) = bytes.get(i) {
        let next = bytes.get(i + 1);
        let substitution = matches!(b, b'<' | b'>') && next == Some(&b'(');
        if let Some((script, bodies)) = &mut inline {
            if b.is_ascii_whitespace() || b";|&()<>`".contains(b) {
                break;
            }
            if *b == b'$' && next == Some(&b'(') {
                i += 1;
                continue;
            }
            if *b == b'$' && next == Some(&b'{') {
                let read = |steps: &mut usize| lex_words::param(text, i + 1, false, false, steps);
                let Some(param) = script.steps.charged(read).flatten() else {
                    // A stage can end inside it. The lexer then reads on after the `$`.
                    i += 1;
                    continue;
                };
                bodies.extend(param.bodies);
            }
            i = match b {
                b'"' => double_quoted(script, text, i, bodies),
                b'{' | b'}' => match braces(script, text, i, i == start) {
                    Some(end) => end + 1,
                    None => break,
                },
                _ => skip(text, i),
            };
        } else if *b == b'(' && text[start..i].ends_with('=') {
            // The values of an array.
            i = (fetch_subst::body_end(text, i + 1) + 1).min(text.len());
        } else if !substitution && (b.is_ascii_whitespace() || b";|&()<>".contains(b)) {
            break;
        } else {
            i = skip(text, i);
        }
    }
    start..i
}

/// A word without its quotes.
pub(super) fn unquote(word: &str) -> String {
    let decoded = word
        .contains('$')
        .then(|| ansi_c::expand_ansi_c_quotes(word, &mut ScanBudget::default()).ok())
        .flatten();
    decoded
        .as_deref()
        .unwrap_or(word)
        .replace("\\\r\n", "")
        .replace("\\\n", "")
        .replace(['\'', '"', '\\'], "")
}

/// A redirection operator at `i` and the word after it.
pub(super) fn redirection(text: &str, i: usize) -> (&'static str, Range<usize>) {
    let operator = operator(text, i);
    (operator, word(text, i + operator.len(), None))
}

fn operator(text: &str, i: usize) -> &'static str {
    let rest = &text[i..];
    let operator = OPERATORS.into_iter().find(|op| rest.starts_with(op));
    operator.unwrap_or(">")
}

/// The steps that are left to read a text more than once.
pub(super) struct Steps {
    /// `None` after a reader that needed more than were left.
    left: RefCell<Option<ScanBudget>>,
    /// Whether a part was not read because it nests too deep. The other parts are still read.
    nested: Cell<bool>,
}

impl Default for Steps {
    fn default() -> Self {
        Self {
            left: RefCell::new(Some(ScanBudget::default())),
            nested: Cell::new(false),
        }
    }
}

impl Steps {
    /// Whether no other text is read, because one needed more steps than were left.
    pub(super) fn exhausted(&self) -> bool {
        self.left.borrow().is_none()
    }

    /// Whether a part of the text was not read.
    pub(super) fn incomplete(&self) -> bool {
        self.exhausted() || self.nested.get()
    }

    /// Take the steps to read a text of this length. After a text that needs more than are left, no
    /// other one is read.
    pub(super) fn spend(&self, length: usize) -> bool {
        let mut left = self.left.borrow_mut();
        let spent = left.as_mut().is_some_and(|s| s.spend(length).is_ok());
        if !spent {
            *left = None;
        }
        spent
    }

    /// What a reader finds that takes its own steps. One that fails with steps left stopped at a
    /// text that nests too deep, and one that needs more than are left leaves none.
    pub(super) fn charged<T, E>(&self, read: impl FnOnce(&mut usize) -> Result<T, E>) -> Option<T> {
        let mut left = self.left.borrow_mut();
        let budget = left.as_mut()?;
        let found = read(budget.steps()).ok();
        if found.is_none() {
            if *budget.steps() == 0 {
                *left = None;
            } else {
                self.nested.set(true);
            }
        }
        found
    }
}

/// The lines that a `<<` gives.
pub(super) struct Document {
    /// The offset of the operator.
    at: usize,
    pub body: Range<usize>,
    /// Whether a line ends it. Otherwise it goes on to the end of the text.
    closed: bool,
    /// Whether the text is given as it is.
    pub quoted: bool,
}

impl Document {
    /// The document for the operator at `at`, with lines that start at `line`.
    fn read(text: &str, at: usize, line: usize, steps: &Steps) -> Self {
        let open = Self {
            at,
            body: line..text.len(),
            closed: false,
            quoted: false,
        };
        let Some(op) = heredoc::parse_heredoc_operator(text, at) else {
            return open;
        };
        let mut delimiter = op.delimiter;
        if text.as_bytes().get(op.end) == Some(&b'\r') {
            // The shell reads the end of a Windows line as a part of the word.
            delimiter.push('\r');
        }
        let mut steps = steps.left.borrow_mut();
        let end = steps.as_mut().map(|steps| {
            heredoc::find_heredoc_close(
                text,
                line,
                &delimiter,
                op.strip_tabs,
                !op.quoted,
                Some(steps),
            )
        });
        if matches!(end, Some(Err(_))) {
            *steps = None;
        }
        match end.and_then(Result::ok).flatten() {
            Some(end) => Self {
                body: line..end,
                closed: true,
                quoted: op.quoted,
                ..open
            },
            None => Self {
                quoted: op.quoted,
                ..open
            },
        }
    }
}

/// What ends a command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Separator {
    Pipe,
    Open,
    Close,
    /// The end of a line, a list operator, or the end of the text.
    Other,
}

/// A command, or the empty text between two separators.
pub(super) struct Command {
    pub start: usize,
    /// Where the command starts that goes on here after a substitution, if these are its last words.
    around: Option<usize>,
    /// The words without quotes and redirections.
    pub words: Vec<String>,
    pub separator: Separator,
}

/// A text with its here-documents.
pub(super) struct Script<'a> {
    pub text: &'a str,
    documents: Vec<Document>,
    steps: Rc<Steps>,
}

impl<'a> Script<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self::with_steps(text, Rc::default())
    }

    /// A text inside this one. Both share the steps that are left.
    pub(super) fn nested<'b>(&self, text: &'b str) -> Script<'b> {
        Script::with_steps(text, Rc::clone(&self.steps))
    }

    /// The steps that all readers of this script share.
    pub(super) fn steps(&self) -> &Steps {
        &self.steps
    }

    fn with_steps(text: &'a str, steps: Rc<Steps>) -> Self {
        let mut documents = Vec::new();
        let bytes = text.as_bytes();
        // The operators of this line.
        let mut pending = Vec::new();
        let mut i = if text.contains("<<") { 0 } else { text.len() };
        while let Some(&b) = bytes.get(i) {
            if b == b'\n' {
                i += 1;
                for at in pending.drain(..) {
                    let document = Document::read(text, at, i, &steps);
                    if document.closed {
                        i = document.body.end;
                    }
                    documents.push(document);
                }
            } else if ansi_c::is_shell_comment_start(text, i) {
                i += text[i..].find('\n').unwrap_or(text.len() - i);
            } else if b == b'<' && bytes.get(i + 1) == Some(&b'<') {
                let (operator, target) = redirection(text, i);
                if operator != "<<<" {
                    pending.push(i);
                }
                i = target.end;
            } else {
                i = skip(text, i);
            }
        }
        Self {
            text,
            documents,
            steps,
        }
    }

    /// The document for the operator at `at`.
    pub(super) fn document(&self, at: usize) -> Document {
        if let Ok(found) = self.documents.binary_search_by_key(&at, |found| found.at) {
            let Document { body, .. } = &self.documents[found];
            return Document {
                body: body.clone(),
                ..self.documents[found]
            };
        }
        // An operator inside a substitution.
        let line = self.text[at..].find('\n');
        Document::read(
            self.text,
            at,
            line.map_or(self.text.len(), |end| at + end + 1),
            &self.steps,
        )
    }

    /// The text with blanks for the lines of all documents that end, unless there are none.
    pub(super) fn without_documents(&self) -> Option<String> {
        let mut out = String::with_capacity(self.text.len());
        for document in self.documents.iter().filter(|document| document.closed) {
            out.push_str(&self.text[out.len()..document.body.start]);
            let body = self.text[document.body.clone()].bytes();
            out.extend(body.map(|b| if b == b'\n' { '\n' } else { ' ' }));
        }
        if out.is_empty() {
            return None;
        }
        out.push_str(&self.text[out.len()..]);
        Some(out)
    }

    /// The commands in a part of the text that are not inside quotes, substitutions, or documents.
    pub(super) fn commands(&self, part: Range<usize>) -> Commands<'_> {
        Commands {
            script: self,
            text: &self.text[..part.end],
            at: Some(part.start),
            states: vec![SubstParenState::new()],
            inline: None,
        }
    }

    /// The commands in a part of the text in the order in which the lexer gives them. It also reads
    /// the ones inside substitutions that are not in quotes.
    fn inline(&self, part: Range<usize>, depth: usize, found: &mut VecDeque<Command>) {
        let mut commands = Commands {
            inline: Some(Inline::default()),
            ..self.commands(part)
        };
        while let Some(command) = commands.next() {
            let bodies = commands.inline.as_mut().map(|inline| &mut inline.bodies);
            for body in bodies.map(std::mem::take).unwrap_or_default() {
                if depth < MAX_NESTED {
                    self.inline(body, depth + 1, found);
                }
            }
            if !command.words.is_empty() {
                found.push_back(command);
            }
        }
    }

    /// The offset after the documents that start at `line`.
    fn after_documents(&self, mut line: usize) -> usize {
        let first = self.documents.partition_point(|d| d.body.start < line);
        for document in &self.documents[first..] {
            if document.body.start != line {
                break;
            }
            if document.closed {
                line = document.body.end;
            }
        }
        line
    }
}

/// Finds the places of the commands that the lexer gives for a part of a script.
pub(super) struct Places<'a> {
    script: &'a Script<'a>,
    part: Range<usize>,
    /// The commands that were not found yet.
    commands: Option<VecDeque<Command>>,
    last: Vec<usize>,
}

impl<'a> Places<'a> {
    pub(super) fn new(script: &'a Script<'a>, part: Range<usize>) -> Self {
        Self {
            script,
            last: vec![part.start],
            part,
            commands: None,
        }
    }

    /// Where the next command with these words can start. `runs` tells whether a command is of the
    /// same kind, when the words there are written another way.
    pub(super) fn next(&mut self, words: &[String], runs: impl Fn(&[String]) -> bool) -> &[usize] {
        let words = redirects::plain(words);
        let commands = self.commands.get_or_insert_with(|| {
            let mut commands = VecDeque::new();
            self.script.inline(self.part.clone(), 0, &mut commands);
            commands
        });
        let like = commands
            .iter()
            .position(|command| command.words == words || runs(&command.words));
        // Without a place that is left, the lexer read a command from a text that is not read here.
        if let Some(like) = like {
            let same = commands.iter().skip(like).find(|c| c.words == words);
            self.last = [commands.get(like), same]
                .into_iter()
                .flatten()
                .flat_map(|command| [Some(command.start), command.around])
                .flatten()
                .collect();
            self.last.dedup();
            commands.drain(..=like);
        }
        &self.last
    }
}

/// What is known when the commands inside substitutions are read with the ones around them.
#[derive(Default)]
struct Inline {
    /// For each open parenthesis or backtick: where the command around it starts, and whether it is
    /// a backtick.
    open: Vec<(usize, bool)>,
    /// Where the command starts that goes on after the last substitution.
    around: Option<usize>,
    /// The commands inside each `${...}` that was read.
    bodies: Vec<Range<usize>>,
}

pub(super) struct Commands<'a> {
    script: &'a Script<'a>,
    /// The text up to the end of the part.
    text: &'a str,
    at: Option<usize>,
    /// What is known about the commands around this place, for each open substitution.
    states: Vec<SubstParenState>,
    inline: Option<Inline>,
}

impl Commands<'_> {
    /// Note the word at `i`.
    fn note(&mut self, i: usize) {
        let state = self.states.last_mut();
        match (state, self.text.as_bytes().get(i)) {
            (Some(state), Some(b'\\' | b'\'' | b'"' | b'$')) => state.note_word_at(self.text, i),
            (Some(state), Some(_)) => _ = state.observe(self.text, i),
            _ => {}
        }
    }

    /// Note a separator that is read as one of this kind. The ones inside a pattern of `case` do
    /// not open or close anything.
    fn separate(&mut self, part: Range<usize>, separator: Separator) -> Separator {
        let first = self.text.as_bytes()[part.start];
        let before = part.start.checked_sub(1).map(|i| self.text.as_bytes()[i]);
        let substitutes = first == b'`' || matches!(before, Some(b'$' | b'<' | b'>'));
        if substitutes && separator == Separator::Open {
            self.states.push(SubstParenState::new());
            return separator;
        }
        let pattern = self.states.last().is_some_and(SubstParenState::in_pattern);
        let mut closed = first == b'`' && separator == Separator::Close;
        if let Some(state) = self.states.last_mut().filter(|_| !closed) {
            for i in part {
                closed |= state.observe(self.text, i);
            }
        }
        if closed && self.states.len() > 1 {
            self.states.pop();
        }
        if pattern && first != b'`' {
            return Separator::Other;
        }
        separator
    }
}

impl Iterator for Commands<'_> {
    type Item = Command;

    fn next(&mut self) -> Option<Command> {
        let text = self.text;
        let bytes = text.as_bytes();
        let start = word(text, self.at.take()?, None).start;
        let around = self.inline.as_mut().and_then(|inline| inline.around.take());
        let mut words: Vec<String> = Vec::new();
        // Where the last word ends.
        let mut last = None;
        let mut i = start;
        let separator = loop {
            let Some(&b) = bytes.get(i) else {
                break Separator::Other;
            };
            let next = bytes.get(i + 1).copied();
            if ansi_c::is_shell_comment_start(text, i) {
                i += text[i..].find('\n').unwrap_or(text.len() - i);
            } else if matches!(b, b'<' | b'>') && next != Some(b'(') {
                let descriptor = |word: &mut String| {
                    word.bytes().all(|b| b.is_ascii_digit())
                        || (word.starts_with('{') && word.ends_with('}'))
                };
                if last == Some(i) {
                    words.pop_if(descriptor);
                }
                self.note(i);
                let script = self.script;
                let bodies = self
                    .inline
                    .as_mut()
                    .map(|inline| (script, &mut inline.bodies));
                i = word(text, i + operator(text, i).len(), bodies).end;
            } else if (b == b'&' && next == Some(b'>'))
                || (self.inline.is_some() && matches!(b, b'<' | b'>'))
            {
                i += 1;
            } else if b";|&()\n".contains(&b)
                || (self.inline.is_some()
                    && (b == b'`'
                        || (b"{}".contains(&b) && braces(self.script, text, i, true).is_none())))
            {
                let ticks = self.inline.as_ref().and_then(|inline| inline.open.last());
                let closes = ticks.is_some_and(|(_, tick)| *tick);
                let (separator, length) = match (b, next) {
                    (b'|', Some(b'|')) | (b'&', Some(b'&')) => (Separator::Other, 2),
                    (b'|', Some(b'&')) => (Separator::Pipe, 2),
                    (b'|', _) => (Separator::Pipe, 1),
                    (b'`', _) if closes => (Separator::Close, 1),
                    (b'(' | b'`', _) => (Separator::Open, 1),
                    (b')', _) => (Separator::Close, 1),
                    _ => (Separator::Other, 1),
                };
                let mut after = i + length;
                let separator = self.separate(i..after, separator);
                if b == b'\n' {
                    after = self.script.after_documents(after);
                }
                if let Some(inline) = &mut self.inline {
                    match separator {
                        Separator::Open => inline.open.push((around.unwrap_or(start), b == b'`')),
                        Separator::Close if closes == (b == b'`') => {
                            inline.around = inline.open.pop().map(|(start, _)| start);
                        }
                        _ => {}
                    }
                }
                self.at = Some(after).filter(|after| *after < text.len());
                break separator;
            } else {
                let script = self.script;
                let bodies = self
                    .inline
                    .as_mut()
                    .map(|inline| (script, &mut inline.bodies));
                let found = word(text, i, bodies);
                let raw = &text[found.clone()];
                if !raw.is_empty() {
                    words.push(unquote(raw));
                    last = Some(found.end);
                    self.note(found.start);
                }
                // Each step goes on in the text, also at a character that no rule here expects.
                i = found.end.max(i + 1);
            }
        };
        Some(Command {
            start,
            around,
            words,
            separator,
        })
    }
}
