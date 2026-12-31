//! Reads a POSIX command line as each shell would, where shells disagree on it.
#![forbid(unsafe_code)]

use super::{
    balanced::Brackets,
    braces::Braces,
    command::Lexed,
    heredoc_lines::{HeredocReading, Reading},
    shell::{Budget, LexIssue, NEXT_READING, lex_words},
};

impl Lexed {
    /// Adds the commands of another reading of the same text.
    fn add(&mut self, other: Self) {
        if let Some(last) = self.cmds.last_mut()
            && !other.cmds.is_empty()
        {
            last.separator_after = Some(NEXT_READING);
        }
        self.cmds.extend(other.cmds);
        for text in other.heredocs {
            if !self.heredocs.contains(&text) {
                self.heredocs.push(text);
            }
        }
        self.disputed.add(other.disputed);
    }
}

/// The commands of `text` in each reading that a shell may give it. The commands of
/// one reading follow those of another, after [`NEXT_READING`].
pub(super) fn lex_posix(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    mut braces: Option<&mut Braces>,
) -> Result<Lexed, LexIssue> {
    if !text.contains('\r') {
        return lex_brackets(text, budget, review, braces);
    }
    // The Bash of Git for Windows drops all carriage returns. Others keep them, and
    // read few scripts with Windows line ends correctly. That alone needs no review.
    let mut kept_review = None;
    let kept = lex_brackets(text, budget, &mut kept_review, braces.as_deref_mut())?;
    if text.replace("\r\n", "").contains(['\r', '\n']) {
        *review = review.or(kept_review);
    }
    let dropped = text.replace('\r', "");
    let mut lexed = lex_brackets(&dropped, &mut Budget::default(), review, braces)?;
    lexed.add(kept);
    Ok(lexed)
}

/// Reads `text` as Bash does, and again as shells do that look for commands in
/// `((...))` and `a[...]` if that may make a difference.
fn lex_brackets(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    mut braces: Option<&mut Braces>,
) -> Result<Lexed, LexIssue> {
    let own = braces.as_deref_mut();
    let mut lexed = lex_heredocs(text, budget, review, own, Brackets::Whole)?;
    if !lexed.disputed.brackets {
        return Ok(lexed);
    }
    let mut own = braces.is_some().then(Braces::new);
    let (mut limits, mut other_review) = (Budget::default(), None);
    let other = lex_heredocs(
        text,
        &mut limits,
        &mut other_review,
        own.as_mut(),
        Brackets::Split,
    );
    if let (Some(braces), Some(own)) = (braces, own) {
        braces.changed |= own.changed;
    }
    match other {
        Ok(other) => lexed.add(other),
        Err(issue) => other_review = Some(issue),
    }
    // In `((1 << 2))` a shift looks like a heredoc without an end. That alone needs no
    // review, since its text is inspected in the first reading.
    if other_review != Some(LexIssue::Syntax) || lexed.disputed.plain {
        *review = review.or(other_review);
    }
    Ok(lexed)
}

/// Reads `text` once, and again for each other way to end its heredocs if needed.
fn lex_heredocs(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    mut braces: Option<&mut Braces>,
    brackets: Brackets,
) -> Result<Lexed, LexIssue> {
    let reading = Reading {
        heredocs: HeredocReading::default(),
        brackets,
    };
    let own = braces.as_deref_mut();
    let mut lexed = lex_words(text, budget, review, Some(false), own, reading)?;
    if !lexed.disputed.heredocs {
        return Ok(lexed);
    }
    for heredocs in HeredocReading::OTHERS {
        let reading = Reading { heredocs, brackets };
        let mut own = braces.is_some().then(Braces::new);
        // Each reading gets its own limits, so that one cannot use up those of another.
        let mut limits = Budget::default();
        let other = lex_words(
            text,
            &mut limits,
            &mut None,
            Some(false),
            own.as_mut(),
            reading,
        );
        if let (Some(braces), Some(own)) = (&mut braces, own) {
            braces.changed |= own.changed;
        }
        match other {
            Ok(other) => lexed.add(other),
            Err(issue) => *review = Some(issue),
        }
    }
    Ok(lexed)
}
