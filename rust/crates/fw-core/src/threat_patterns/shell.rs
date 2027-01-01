//! Bounded, literal shell tokenizer shared by skill screening and live command guards.
//! No expansions, filesystem access or subprocesses.
#![forbid(unsafe_code)]

#[path = "shell_split/lexer.rs"]
mod lexer;

use super::{
    braces::Braces,
    command::{Lexed, split_at_keywords},
    heredoc_lines::Reading,
    ps_reading::ps_reading,
    readings::lex_posix,
    stdin_script::add_heredoc_scripts,
};

pub use super::budget::{Budget, LexIssue};
pub use super::command::{CLOSE_BRACE, CommandSegment, NEXT_READING, OPEN_BRACE};

pub const PARAM_PREFIX: [char; 5] = ['-', '/', '\u{2013}', '\u{2014}', '\u{2015}'];
pub const BYTES: usize = 64 * 1024;
pub const STEPS: usize = 48 * 1024;
pub const TOKENS: usize = 4096;
pub const NESTING: usize = 32;

// Keep the original word and separator semantics for branch and Coach callers.
// Each input scalar costs one step and each word or operator costs one token.
pub fn lex(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    scan: bool,
    powershell: bool,
) -> Result<Vec<CommandSegment>, LexIssue> {
    lex_with(text, budget, review, scan, powershell, None)
}

/// [`lex`], or with `braces` the reading described in [`super::braces`].
pub(super) fn lex_with(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    scan: bool,
    powershell: bool,
    braces: Option<&mut Braces>,
) -> Result<Vec<CommandSegment>, LexIssue> {
    if text.len() > BYTES {
        return Err(LexIssue::ParserBudgetExceeded);
    }
    if scan && !powershell {
        let mut lexed = lex_posix(text, budget, review, braces)?;
        split_at_keywords(&mut lexed.cmds);
        add_heredoc_scripts(&mut lexed.cmds, lexed.heredocs);
        return Ok(lexed.cmds);
    }
    let text = if scan { ps_reading(text) } else { text.into() };
    let reading = Reading::default();
    let mut lexed = lex_words(
        &text,
        budget,
        review,
        scan.then_some(powershell),
        braces,
        reading,
    )?;
    if !powershell {
        split_at_keywords(&mut lexed.cmds);
    }
    Ok(lexed.cmds)
}

/// One reading of `text`, before heredocs are matched with the shells that run them.
/// `scan` holds `powershell` when the text is scanned. PowerShell text must come from
/// [`ps_reading`].
pub(super) fn lex_words(
    text: &str,
    budget: &mut Budget,
    review: &mut Option<LexIssue>,
    scan: Option<bool>,
    braces: Option<&mut Braces>,
    reading: Reading,
) -> Result<Lexed, LexIssue> {
    lexer::Lexer::new(text, budget, review, scan, braces, reading).run()
}
