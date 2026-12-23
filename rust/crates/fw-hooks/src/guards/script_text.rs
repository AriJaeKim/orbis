//! Commands, words, and here-documents of a shell text by their offsets. Text is read, never
//! executed.
#![forbid(unsafe_code)]

use super::{ansi_c, fetch_subst, heredoc};
use std::ops::Range;

const OPERATORS: [&str; 10] = ["<<<", "<<-", "<<", "<&", "<>", "<", ">>", ">|", ">&", ">"];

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
            b'$' if next == Some(b'\'') && doubles == 0 => {
                ansi_c::find_ansi_c_span_end(text, at + 1).unwrap_or(text.len())
            }
            b'$' if next == Some(b'(') => fetch_subst::body_end(text, at + 2) + 1,
            b'<' | b'>' if next == Some(b'(') && doubles == 0 => {
                fetch_subst::body_end(text, at + 2) + 1
            }
            b'$' if next == Some(b'{') => {
                open.push(b'}');
                at + 2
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

/// The word at `i`, or after the blanks there.
fn word(text: &str, mut i: usize) -> Range<usize> {
    let bytes = text.as_bytes();
    while let Some(b) = bytes.get(i) {
        i += match b {
            b' ' | b'\t' | b'\r' => 1,
            _ => match continuation(&bytes[i..]) {
                0 => break,
                length => length,
            },
        };
    }
    let start = i;
    while let Some(b) = bytes.get(i) {
        let substitution = matches!(b, b'<' | b'>') && bytes.get(i + 1) == Some(&b'(');
        if *b == b'(' && text[start..i].ends_with('=') {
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
    word.replace("\\\r\n", "")
        .replace("\\\n", "")
        .replace("$'", "'")
        .replace("$\"", "\"")
        .replace(['\'', '"', '\\'], "")
}

/// A redirection operator at `i` and the word after it.
pub(super) fn redirection(text: &str, i: usize) -> (&'static str, Range<usize>) {
    let rest = &text[i..];
    let operator = OPERATORS.into_iter().find(|op| rest.starts_with(op));
    let operator = operator.unwrap_or(">");
    (operator, word(text, i + operator.len()))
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
    fn read(text: &str, at: usize, line: usize) -> Self {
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
        let end =
            heredoc::find_heredoc_close(text, line, &delimiter, op.strip_tabs, !op.quoted, None);
        match end.ok().flatten() {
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
    pub end: usize,
    /// The words without quotes and redirections.
    pub words: Vec<String>,
    pub separator: Separator,
}

/// A text with its here-documents.
pub(super) struct Script<'a> {
    pub text: &'a str,
    documents: Vec<Document>,
}

impl<'a> Script<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        let mut documents = Vec::new();
        let bytes = text.as_bytes();
        // The operators of this line.
        let mut pending = Vec::new();
        let mut i = if text.contains("<<") { 0 } else { text.len() };
        while let Some(&b) = bytes.get(i) {
            if b == b'\n' {
                i += 1;
                for at in pending.drain(..) {
                    let document = Document::read(text, at, i);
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
        Self { text, documents }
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

pub(super) struct Commands<'a> {
    script: &'a Script<'a>,
    /// The text up to the end of the part.
    text: &'a str,
    at: Option<usize>,
}

impl Iterator for Commands<'_> {
    type Item = Command;

    fn next(&mut self) -> Option<Command> {
        let text = self.text;
        let bytes = text.as_bytes();
        let start = word(text, self.at.take()?).start;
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
                i = redirection(text, i).1.end;
            } else if b == b'&' && next == Some(b'>') {
                i += 1;
            } else if b";|&()\n".contains(&b) {
                let (separator, length) = match (b, next) {
                    (b'|', Some(b'|')) | (b'&', Some(b'&')) => (Separator::Other, 2),
                    (b'|', Some(b'&')) => (Separator::Pipe, 2),
                    (b'|', _) => (Separator::Pipe, 1),
                    (b'(', _) => (Separator::Open, 1),
                    (b')', _) => (Separator::Close, 1),
                    _ => (Separator::Other, 1),
                };
                let mut after = i + length;
                if b == b'\n' {
                    after = self.script.after_documents(after);
                }
                self.at = Some(after).filter(|after| *after < text.len());
                break separator;
            } else {
                let found = word(text, i);
                if !found.is_empty() {
                    words.push(unquote(&text[found.clone()]));
                    last = Some(found.end);
                }
                i = found.end;
            }
        };
        Some(Command {
            start,
            end: i,
            words,
            separator,
        })
    }
}
