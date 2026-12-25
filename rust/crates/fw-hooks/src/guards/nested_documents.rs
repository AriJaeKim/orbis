//! The heredocs of a command that is nested in double quotes or in another heredoc.
#![forbid(unsafe_code)]

use super::{
    deobfuscate::ScanBudget,
    ends,
    heredoc::{find_nested_close, parse_heredoc_operator, HeredocOp},
    subst_state::{QuoteCtx, SubstParenState},
    Failure,
};

/// The heredocs whose bodies start on the next line of a nested command.
#[derive(Default)]
pub(super) struct NestedDocuments {
    pending: Vec<HeredocOp>,
    unresolved: bool,
    ends: Option<ends::Arithmetic>,
    /// The end of the last arithmetic, in which `<<` is a shift.
    arithmetic: usize,
}

impl NestedDocuments {
    /// Whether one of them has no known end, so that the end of its substitution is not known
    /// either. Each one is reported once.
    pub(super) fn take_unresolved(&mut self) -> bool {
        std::mem::take(&mut self.unresolved)
    }

    /// Find the end of the arithmetic whose first or second parenthesis is at `i`.
    fn open_arithmetic(
        &mut self,
        command: &str,
        i: usize,
        state: &SubstParenState,
        budget: &mut ScanBudget,
    ) -> Result<(), Failure> {
        let ends = self
            .ends
            .get_or_insert_with(|| ends::Arithmetic::new(8 * command.len() + 4096));
        let before = ends.fuel;
        let expansion = command[..i].ends_with("$(").then(|| i - 1);
        let end = expansion
            .into_iter()
            .chain(state.starts_arithmetic().then_some(i))
            .find_map(|open| ends.end(command, open));
        self.arithmetic = end.unwrap_or(self.arithmetic);
        budget.spend(before - ends.fuel)?;
        if ends.fuel == 0 {
            return Err(Failure::ParserBudgetExceeded);
        }
        Ok(())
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
    if rest.starts_with('(') && i >= documents.arithmetic {
        documents.open_arithmetic(command, i, state, budget)?;
    }
    if rest.starts_with("<<<") {
        return Ok(Some(i + 3));
    }
    if rest.starts_with("<<") {
        if i < documents.arithmetic {
            return Ok(Some(i + 2));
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
