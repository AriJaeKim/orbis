//! The heredocs of a command that is nested in double quotes or in another heredoc.
#![forbid(unsafe_code)]

use super::{
    deobfuscate::ScanBudget,
    ends,
    heredoc::{find_nested_close, parse_heredoc_operator, HeredocOp},
    subst_state::QuoteCtx,
    Failure,
};

/// The heredocs whose bodies start on the next line of a nested command.
#[derive(Default)]
pub(super) struct NestedDocuments {
    pending: Vec<HeredocOp>,
    unresolved: bool,
    /// The start and the end of the last arithmetic.
    arithmetic: (usize, usize),
}

impl NestedDocuments {
    /// Whether one of them has no known end, so that the end of its substitution is not known
    /// either. Each one is reported once.
    pub(super) fn take_unresolved(&mut self) -> bool {
        std::mem::take(&mut self.unresolved)
    }

    /// The end of the arithmetic that starts at `open`, or 0 when it is a group.
    fn arithmetic_end(&mut self, command: &str, open: usize) -> usize {
        if self.arithmetic.0 != open {
            let mut fuel = 2 * command.len() + 64;
            let end = ends::arithmetic_end(command, open, &mut fuel);
            self.arithmetic = (open, end.unwrap_or(0));
        }
        self.arithmetic.1
    }
}

/// Step over a heredoc written inside a `$(...)` that is itself in double quotes or in a heredoc.
/// Its body can hold a stray `)` or quote that would otherwise end the substitution early and hide
/// the commands after it. The enclosing substitution is reinspected on its own, where the heredoc
/// is at top level.
pub(super) fn skip_nested(
    command: &str,
    i: usize,
    stack: &[QuoteCtx],
    documents: &mut NestedDocuments,
    budget: &mut ScanBudget,
) -> Result<Option<usize>, Failure> {
    let Some(QuoteCtx::SubstParen(state)) = stack.last() else {
        if !documents.pending.is_empty()
            && !stack
                .iter()
                .any(|ctx| matches!(ctx, QuoteCtx::SubstParen(_)))
        {
            documents.pending.clear();
        }
        return Ok(None);
    };
    if !stack.contains(&QuoteCtx::Double) && !stack.contains(&QuoteCtx::Heredoc) {
        return Ok(None);
    }
    let rest = &command[i..];
    if rest.starts_with("<<<") {
        return Ok(Some(i + 3));
    }
    if rest.starts_with("<<") {
        if let Some(open) = state.arithmetic() {
            budget.spend(rest.len())?;
            if documents.arithmetic_end(command, open) > i {
                return Ok(Some(i + 2));
            }
        }
        let Some(op) = parse_heredoc_operator(command, i) else {
            documents.unresolved = true;
            return Ok(Some(i + 2));
        };
        let end = op.end;
        documents.pending.push(op);
        return Ok(Some(end));
    }
    if !rest.starts_with('\n') || documents.pending.is_empty() {
        return Ok(None);
    }
    budget.spend(rest.len())?;
    let mut cursor = i + 1;
    for op in std::mem::take(&mut documents.pending) {
        let Some(end) = find_nested_close(command, cursor, &op, true, Some(budget))? else {
            documents.unresolved = true;
            return Ok(None);
        };
        cursor = end;
    }
    // Leave the final newline so the next command starts after a separator.
    if command.as_bytes()[cursor - 1] == b'\n' {
        cursor -= 1;
    }
    Ok(Some(cursor).filter(|&end| end > i))
}
