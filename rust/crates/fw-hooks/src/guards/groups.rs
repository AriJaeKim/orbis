//! The groups of a shell text, also the ones inside substitutions that are not in quotes. Text is
//! read, never executed.
#![forbid(unsafe_code)]

use super::{
    ansi_c, fetch_exec, fetch_subst, inputs, lex_words,
    script_text::{skip, Steps},
    shell::NESTING,
    subst_state::SubstParenState,
    wrappers,
};
use std::ops::Range;

/// The stage before a group that starts inside a command, as in `x=$({ read -r f; })`. No command
/// has a NUL.
pub(super) const INNER: &str = "\0(";

/// Finds where groups open and close.
struct Walk<'a> {
    text: &'a str,
    /// The steps for the text of each expansion, which is read more than once. They are not the
    /// ones of the script, so that its redirections can still be read after a long walk.
    steps: Steps,
    /// The offset of each brace or parenthesis of a group, and whether it opens the group.
    edges: Vec<(usize, bool)>,
}

impl Walk<'_> {
    /// Read the commands in a part of the text, as long as there are steps left.
    fn read(&mut self, part: Range<usize>, depth: usize) {
        let base = part.start;
        let text = &self.text[part];
        let bytes = text.as_bytes();
        let mut state = SubstParenState::new();
        // For each open parenthesis or brace: whether it is a brace, and whether it is a group.
        let mut open: Vec<(bool, bool)> = Vec::new();
        let one = |body: Range<usize>| vec![body];
        let mut i = 0;
        while let Some(&b) = bytes.get(i) {
            let next = bytes.get(i + 1).copied();
            if ansi_c::is_shell_comment_start(text, i) {
                i += text[i..].find('\n').unwrap_or(text.len() - i);
                continue;
            }
            let quoted =
                matches!(b, b'\\' | b'\'' | b'"') || ansi_c::skip_dollar(text, i, false).is_some();
            let bodies = match (b, next) {
                _ if quoted => Vec::new(),
                (b'$' | b'<' | b'>', Some(b'(')) => one(i + 2..fetch_subst::body_end(text, i + 2)),
                (b'`', _) => {
                    let end = skip(text, i);
                    // One that does not end has no last backtick.
                    let closed = end > i + 1 && bytes[end - 1] == b'`';
                    one(i + 1..end - usize::from(closed))
                }
                (b'$', Some(b'{')) => self
                    .steps
                    .charged(|steps| lex_words::param(text, i + 1, false, false, steps))
                    .flatten()
                    .map_or_else(Vec::new, |param| param.bodies),
                _ => Vec::new(),
            };
            if quoted || matches!(b, b'$' | b'`') || !bodies.is_empty() {
                let end = skip(text, i);
                if !self.steps.spend(end - i) {
                    return;
                }
                state.note_word_at(text, i);
                for body in bodies {
                    if depth < NESTING {
                        self.read(base + body.start..base + body.end, depth + 1);
                    }
                }
                i = end;
                continue;
            }
            let (starts, pattern) = (state.starts_command(), state.in_pattern());
            state.observe(text, i);
            match b {
                b'(' if !pattern => {
                    open.push((false, starts));
                    self.edges.extend(starts.then_some((base + i, true)));
                }
                b')' if !pattern => {
                    // A brace that is still open here was a word.
                    while open.pop_if(|(brace, _)| *brace).is_some() {}
                    if open.pop().is_some_and(|(_, group)| group) {
                        self.edges.push((base + i, false));
                    }
                }
                b'{' if starts && SubstParenState::is_word(text, i, b"{") => {
                    open.push((true, true));
                    self.edges.push((base + i, true));
                }
                b'}' if starts
                    && SubstParenState::is_word(text, i, b"}")
                    && open.pop_if(|(brace, _)| *brace).is_some() =>
                {
                    self.edges.push((base + i, false));
                }
                _ => {}
            }
            i += 1;
        }
    }
}

/// Whether every word is a keyword or a `time` option that a command group can follow.
pub(super) fn precedes_group(prefix: &str) -> bool {
    let end = prefix.trim_end();
    // No such word has this many characters. The splitter asks again for each `(` of a long word.
    if end.len() > 64 && !end.chars().rev().take(16).any(char::is_whitespace) {
        return false;
    }
    let (mut words, mut after_time) = (end.split_whitespace(), false);
    while let Some(word) = words.clone().next() {
        let timed = std::mem::replace(&mut after_time, word == "time");
        after_time |= timed && word == "-p";
        // No more words tell what the first one is. The rest of the text can be long.
        let next: Vec<&str> = words.clone().take(3).collect();
        let count = match wrappers::keywords(&next) {
            0 if word == "time" || (timed && matches!(word, "-p" | "--")) => 1,
            0 => return false,
            count => count,
        };
        words.nth(count - 1);
    }
    true
}

/// The stages of a text, or none when it has nothing that gives input to a command. `read` also takes
/// the lines of a here-document.
pub(super) fn stages(text: &str, ps: bool) -> Vec<&str> {
    if ["|", "<(", "<<"].iter().any(|mark| text.contains(mark)) {
        return fetch_exec::split_pipe_stages(text, ps);
    }
    Vec::new()
}

/// The stages of a text with the groups that its structure has, or `None` when these are the same,
/// and whether a part of the text was not read. `stages` are parts of the text, and `(` and `)` for
/// the groups that start a stage. The groups that were found count even when the text is not read to
/// its end.
pub(super) fn structured<'a>(text: &'a str, stages: &[&'a str]) -> (Option<Vec<&'a str>>, bool) {
    if stages.is_empty() {
        return (None, false);
    }
    let mut walk = Walk {
        text,
        steps: Steps::default(),
        edges: Vec::new(),
    };
    walk.read(0..text.len(), 0);
    let incomplete = walk.steps.incomplete();
    let mut edges = walk.edges.into_iter().peekable();
    let mut out = Vec::with_capacity(stages.len());
    for &stage in stages {
        let Some(mut at) = inputs::offset(text, stage) else {
            if !matches!(stage, "(" | ")") {
                out.push(stage);
            }
            continue;
        };
        let end = at + stage.len();
        while let Some((edge, opens)) = edges.next_if(|(edge, _)| *edge < end) {
            let before = text.get(at..edge).unwrap_or("");
            let inner = !before.trim().is_empty();
            if inner {
                out.push(before);
            }
            out.push(match (opens, inner) {
                (true, true) => INNER,
                (true, false) => "(",
                (false, _) => ")",
            });
            at = at.max(edge + 1);
        }
        // A rest that is only the end of a substitution is not the marker of a group.
        out.push(match &text[at..end] {
            "(" | ")" => "",
            rest => rest,
        });
    }
    out.extend(edges.map(|(_, opens)| if opens { "(" } else { ")" }));
    ((out != stages).then_some(out), incomplete)
}
