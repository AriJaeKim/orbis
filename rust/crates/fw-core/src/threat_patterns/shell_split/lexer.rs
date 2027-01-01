//! The state of one [`lex_words`](super::lex_words) reading and the order in which a
//! character is offered to its parts. The first part that takes it ends the step.

#[path = "nested.rs"]
mod nested;
#[path = "operators.rs"]
mod operators;
#[path = "word_parts.rs"]
mod word_parts;

use crate::threat_patterns::{
    balanced::Lookahead,
    braces::Braces,
    budget::{Budget, LexIssue},
    command::{CommandSegment, Lexed},
    groups::Marks,
    heredoc_lines::{Disputes, HeredocTracker, Reading},
    joined::Joined,
    shell_helpers::{is_invisible, push_word},
    sub::Substitution,
    words::push_hashtable_expressions,
};

/// The character being read. Offsets are in the joined text, except `source_at`.
#[derive(Clone, Copy)]
struct Step {
    c: char,
    at: usize,
    end: usize,
    source_at: usize,
    /// Whether `c` is the first character of a line.
    at_start: bool,
    next: Option<char>,
    after: Option<char>,
}

pub(super) struct Lexer<'a> {
    budget: &'a mut Budget,
    review: &'a mut Option<LexIssue>,
    braces: Option<&'a mut Braces>,
    reading: Reading,
    scan: bool,
    powershell: bool,
    posix: bool,
    text: Joined<'a>,
    /// The offset in `text` of the character that is read next.
    pos: usize,
    lookahead: Lookahead,
    cmds: Vec<CommandSegment>,
    words: Vec<String>,
    quoted: Vec<bool>,
    word: String,
    started: bool,
    word_quoted: bool,
    quote: Option<char>,
    escaped: bool,
    comment: bool,
    line_start: bool,
    here: Option<char>,
    depth: usize,
    case_depth: usize,
    arith_depths: Vec<usize>,
    assign_base: usize,
    hashtable_depth: usize,
    hashtable_body_start: Option<usize>,
    sub: Substitution,
    backtick: Option<String>,
    dq_subs: Vec<String>,
    heredocs: HeredocTracker,
    heredoc_expect_delim: Option<bool>,
    heredoc_texts: Vec<String>,
    disputed: Disputes,
    /// `<<` and separators are plain text up to here, as in `a[1<<2]=5`.
    subscript_end: usize,
    /// In a group within a command, as in `[[ (a) ]]`.
    in_group: bool,
    /// The end of the last such group.
    after_group: usize,
    /// The ends of `$(a)`, `@(a)` and other words with parentheses.
    marks: Marks,
}

impl<'a> Lexer<'a> {
    pub(super) fn new(
        text: &'a str,
        budget: &'a mut Budget,
        review: &'a mut Option<LexIssue>,
        scan: Option<bool>,
        braces: Option<&'a mut Braces>,
        reading: Reading,
    ) -> Self {
        let (scan, powershell) = (scan.is_some(), scan == Some(true));
        let text = Joined::new(text);
        let lookahead = Lookahead::for_text(&text);
        Self {
            budget,
            review,
            braces,
            reading,
            scan,
            powershell,
            posix: scan && !powershell,
            text,
            pos: 0,
            sub: Substitution::new(reading, lookahead.clone()),
            lookahead,
            cmds: Vec::new(),
            words: Vec::new(),
            quoted: Vec::new(),
            word: String::new(),
            started: false,
            word_quoted: false,
            quote: None,
            escaped: false,
            comment: false,
            line_start: true,
            here: None,
            depth: 0,
            case_depth: 0,
            arith_depths: Vec::new(),
            assign_base: 0,
            hashtable_depth: 0,
            hashtable_body_start: None,
            backtick: None,
            dq_subs: Vec::new(),
            heredocs: HeredocTracker::default(),
            heredoc_expect_delim: None,
            heredoc_texts: Vec::new(),
            disputed: Disputes::default(),
            subscript_end: 0,
            in_group: false,
            after_group: usize::MAX,
            marks: Marks::default(),
        }
    }

    pub(super) fn run(mut self) -> Result<Lexed, LexIssue> {
        while let Some(c) = self.next_char() {
            let step = self.read_step(c)?;
            self.take(step)?;
        }
        self.finish()
    }

    fn next_char(&mut self) -> Option<char> {
        let c = self.text[self.pos..].chars().next()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn skip(&mut self, count: usize) -> Result<(), LexIssue> {
        let mut chars = self.text[self.pos..].chars();
        let charged = self.budget.skip(&mut chars, count);
        self.pos = self.text.len() - chars.as_str().len();
        charged
    }

    /// Charges `c`, joins an operator that line breaks split and looks ahead.
    fn read_step(&mut self, c: char) -> Result<Step, LexIssue> {
        self.budget.charge(1)?;
        if self.lookahead.is_spent() {
            return Err(LexIssue::ParserBudgetExceeded);
        }
        let end = self.pos;
        let at = end - c.len_utf8();
        let source_at = self.text.original(at);
        let joins = if self.sub.is_active() {
            self.sub.joins_after(c)
        } else {
            self.heredocs.joins_after(c)
        };
        if self.posix && joins && !self.comment && self.quote != Some('\'') && self.backtick.is_none() {
            let breaks = self.text.join_operator(c, end, false, &mut self.subscript_end, &self.lookahead);
            self.budget.charge(2 * breaks.len())?;
            self.budget.folds.extend(breaks);
        }
        let mut ahead = self.text[end..].chars();
        let (next, after) = (ahead.next(), ahead.next());
        if self.budget.ended_with_closed_backtick && c == '\n' && self.quote.is_none() {
            self.budget.after_backticks.push(source_at);
        }
        self.budget.trailing_line_continuation = false;
        self.budget.ended_with_closed_backtick = false;
        let at_start = self.line_start;
        self.line_start = c == '\n' || (c == '\r' && !self.posix);
        // Check controls even in comments, here-strings and escaped text.
        if self.scan && is_invisible(c, self.word.chars().next_back()) {
            *self.review = Some(LexIssue::Invisible);
        }
        Ok(Step {
            c,
            at,
            end,
            source_at,
            at_start,
            next,
            after,
        })
    }

    fn take(&mut self, s: Step) -> Result<(), LexIssue> {
        if self.comment && !self.line_start {
            return Ok(());
        }
        self.comment = false;
        let taken = self.heredoc_line(s)?
            || self.substitution(s)?
            || self.backtick_body(s)?
            || self.heredoc_body(s)?
            || self.escaped_char(s)
            || self.here_string(s)?
            || self.comment_start(s)?
            || self.backslash(s)?
            || self.here_string_start(s)
            || (self.scan
                && (self.expansion(s)?
                    || self.subscript(s)
                    || self.argument_paren(s)?
                    || self.marked_escape(s)?))
            || self.hashtable(s)?
            || self.named_or_brace_word(s)?;
        if taken { Ok(()) } else { self.word_char(s) }
    }

    fn push_word(&mut self, word: String, word_quoted: bool) -> Result<(), LexIssue> {
        let words = (&mut self.words, &mut self.quoted);
        push_word((word, word_quoted), words, &mut self.braces, self.budget)
    }

    /// Closes what the end of the text leaves open and returns the commands.
    fn finish(mut self) -> Result<Lexed, LexIssue> {
        if self.started
            && let Some(strip_tabs) = self.heredoc_expect_delim.take()
            && !self.heredocs.queue(self.word.clone(), strip_tabs, self.word_quoted)
        {
            self.review.get_or_insert(LexIssue::Syntax);
        }
        // The last heredoc may end with the text, or be cut short by it.
        let inside = self.sub.is_active() || self.backtick.is_some();
        self.disputed.heredocs |= self.heredocs.finish(&self.text, inside, &mut self.heredoc_texts);
        if self.disputed.heredocs {
            self.review.get_or_insert(LexIssue::Syntax);
        }
        let heredoc_unclosed = self.posix && (self.heredoc_expect_delim.is_some() || self.heredocs.has_unclosed());
        if self.quote.is_some()
            || self.here.is_some()
            || self.hashtable_depth > 0
            || self.sub.is_active()
            || self.backtick.is_some()
            || heredoc_unclosed
        {
            if let Some(start) = self.hashtable_body_start.take() {
                push_hashtable_expressions(&self.word[start..], &mut self.dq_subs);
            }
            self.sub.flush_unclosed(&mut self.dq_subs);
            if let Some(body) = self.backtick {
                self.dq_subs.push(body);
            }
            if !self.scan {
                return Err(LexIssue::Syntax);
            }
            self.review.get_or_insert(LexIssue::Syntax);
        }
        if self.started {
            let finished = (self.word, self.word_quoted);
            push_word(finished, (&mut self.words, &mut self.quoted), &mut self.braces, self.budget)?;
        }
        if let Some(braces) = &mut self.braces {
            braces.finish_command(&mut self.words, &mut self.quoted);
        }
        if !self.words.is_empty() {
            self.cmds.push(CommandSegment {
                words: self.words,
                quoted: self.quoted,
                separator_after: None,
                double_quoted_subs: self.dq_subs,
            });
        } else if !self.dq_subs.is_empty()
            && let Some(last) = self.cmds.last_mut()
        {
            last.double_quoted_subs.append(&mut self.dq_subs);
        }
        Ok(Lexed {
            cmds: self.cmds,
            heredocs: self.heredoc_texts,
            disputed: self.disputed,
        })
    }
}
