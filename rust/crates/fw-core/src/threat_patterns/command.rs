//! What the shell tokenizer returns: commands, and how they are separated.
#![forbid(unsafe_code)]

use super::heredoc_lines::Disputes;

/// `separator_after` of a command that an unquoted brace cuts short. The brace may
/// hold more arguments, as in `curl {a,b}`, or open a block, as in `function f {`.
pub const OPEN_BRACE: &str = " { ";
/// The same for a closing brace. POSIX shells read it as a plain argument here, so
/// the next words belong to the same command.
pub const CLOSE_BRACE: &str = " } ";
/// `separator_after` of the last command in one reading of a text that shells read in
/// different ways. The next commands read the same text again from its start.
pub const NEXT_READING: &str = " ;; ";

#[derive(Clone, Debug)]
pub struct CommandSegment {
    pub quoted: Vec<bool>,
    pub words: Vec<String>,
    pub separator_after: Option<&'static str>,
    pub double_quoted_subs: Vec<String>,
}

pub(super) struct Lexed {
    pub cmds: Vec<CommandSegment>,
    /// Text of each heredoc as the program receives it.
    pub heredocs: Vec<String>,
    pub disputed: Disputes,
}

impl CommandSegment {
    /// The word at `at` if it has no quotes, so that it may be a keyword.
    fn plain(&self, at: usize) -> &str {
        match self.quoted.get(at) {
            Some(false) => &self.words[at],
            _ => "",
        }
    }

    /// Shells read this word as a keyword directly after the end of a compound command.
    fn continues(&self, at: usize) -> bool {
        matches!(
            self.plain(at),
            "then" | "do" | "else" | "elif" | "fi" | "done" | "esac"
        )
    }

    /// Where the next command starts if `]]` ends a test before it, up to `limit`.
    fn after_test(&self, from: usize, limit: usize) -> Option<usize> {
        (from..limit)
            .find(|&at| self.plain(at) == "]]" && self.continues(at + 1))
            .map(|at| at + 1)
    }

    /// Where a keyword starts a new command, if the words from `from` begin with
    /// keywords.
    fn after_compound(&self, from: usize) -> Option<usize> {
        let mut at = from;
        loop {
            at += match self.plain(at) {
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "{" => 1,
                "time" => {
                    1 + (1..3)
                        .take_while(|i| matches!(self.plain(at + i), "-p" | "--"))
                        .count()
                }
                "function" => 2,
                // A name may come before the command.
                "coproc" => match self.plain(at + 2) {
                    "[[" | "if" | "while" | "until" | "for" | "select" | "case" => 2,
                    _ => 1,
                },
                "for" | "select" => return (self.plain(at + 2) == "do").then_some(at + 2),
                "fi" | "done" | "esac" => return self.continues(at + 1).then_some(at + 1),
                "[[" => return self.after_test(at, self.words.len()),
                _ => return None,
            };
        }
    }
}

/// Splits commands at keywords that need no separator before them, as in
/// `if [[ a ]] then b; fi`, `for x do b; done` and `if if a; then b; fi then c; fi`.
/// Where the words may also be arguments, the commands follow in both readings.
pub(super) fn split_at_keywords(cmds: &mut Vec<CommandSegment>) {
    let (mut uncertain, mut after_brace, mut splits) = (false, false, Vec::new());
    for (index, cmd) in cmds.iter().enumerate() {
        let mut from = 0;
        loop {
            // The test may start in an earlier command, as `&&` and `||` end a command
            // here. Dash knows no test, so it runs `cat` in `[[ a || cat ]] then b`.
            let compound = cmd.after_compound(from);
            let limit = compound.unwrap_or(cmd.words.len());
            let Some(at) = cmd
                .after_test(from, limit)
                .into_iter()
                .chain(compound)
                .min()
            else {
                break;
            };
            uncertain |= after_brace || compound != Some(at);
            splits.push((index, at));
            from = at;
        }
        // Words after a brace may be arguments of the command before it.
        after_brace = matches!(cmd.separator_after, Some(OPEN_BRACE | CLOSE_BRACE));
    }
    if splits.is_empty() {
        return;
    }
    let mut whole = Vec::new();
    if uncertain {
        whole.clone_from(cmds);
        // The other reading holds the substitutions.
        whole
            .iter_mut()
            .for_each(|cmd| cmd.double_quoted_subs.clear());
        if let Some(last) = whole.last_mut() {
            last.separator_after = Some(NEXT_READING);
        }
    }
    let mut splits = splits.into_iter().peekable();
    for (index, mut cmd) in std::mem::take(cmds).into_iter().enumerate() {
        let (mut words, mut quoted) = (cmd.words.into_iter(), cmd.quoted.into_iter());
        let mut from = 0;
        while let Some((_, at)) = splits.next_if(|(of, _)| *of == index) {
            whole.push(CommandSegment {
                quoted: quoted.by_ref().take(at - from).collect(),
                words: words.by_ref().take(at - from).collect(),
                separator_after: Some(" ; "),
                double_quoted_subs: Vec::new(),
            });
            from = at;
        }
        (cmd.words, cmd.quoted) = (words.collect(), quoted.collect());
        whole.push(cmd);
    }
    *cmds = whole;
}
