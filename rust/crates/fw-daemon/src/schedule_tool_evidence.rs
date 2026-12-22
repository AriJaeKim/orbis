//! Evidence of tool calls made by one scheduled run.
//!
//! The zero-tool retry ladder may only re-run work that provably did nothing, so
//! an unobserved run is unknown (`None`) and never counts as zero.

use super::*;
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Reached {
    /// Refused before any executor or route was called.
    #[default]
    Nothing,
    /// Every executor call was refused before a provider took the prompt.
    Refused,
    /// A provider may have taken the prompt outside an observed CLI stream.
    Provider,
}

/// Private per-run trace. It is never published, stored or shared with other runs.
#[derive(Default)]
pub(in crate::web_host_routes) struct ToolEvidence {
    trace: PromptTraceStore,
    reached: Cell<Reached>,
}

impl ToolEvidence {
    /// Mark a hand-off whose tool use this process cannot see.
    pub(super) fn opaque(&self) {
        self.reached.set(Reached::Provider);
    }

    pub(in crate::web_host_routes) fn execute(
        &self,
        executor: &SchedulePromptExecutor,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let result = executor.execute_with_trace(request, &self.trace);
        let refused = matches!(
            &result,
            Err(PromptError::InvalidInput(_)
                | PromptError::ForbiddenModel(_)
                | PromptError::QuotaExhausted(_)
                | PromptError::Busy(_)
                | PromptError::Unavailable(_))
        );
        if refused && self.reached.get() == Reached::Nothing {
            self.reached.set(Reached::Refused);
        } else if !refused {
            self.reached.set(Reached::Provider);
        }
        result
    }

    /// Tool calls attempted under `prompt_id`, or `None` when they cannot be proven.
    pub(super) fn tool_calls(&self, prompt_id: &str, failed: bool) -> Option<u64> {
        self.trace.cli_tool_calls(prompt_id).unwrap_or_else(|| {
            // No CLI started, so only a refusal proves that no tool ran.
            (failed && self.reached.get() != Reached::Provider).then_some(0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "p_evidence";

    fn event(kind: &str) -> PromptTraceEvent {
        PromptTraceEvent::new(kind, "step", "", "running", 0)
    }

    #[test]
    fn unlaunched_failures_are_zero_and_unlaunched_successes_are_unknown() {
        let evidence = ToolEvidence::default();
        assert_eq!(evidence.tool_calls(ID, true), Some(0));
        assert_eq!(evidence.tool_calls(ID, false), None);
        evidence.opaque();
        assert_eq!(evidence.tool_calls(ID, true), None);
    }

    #[test]
    fn a_complete_cli_stream_reports_its_exact_count() {
        let evidence = ToolEvidence::default();
        evidence.reached.set(Reached::Provider);
        evidence.trace.push_event(ID, event("status"));
        evidence.trace.cli_started(ID);
        assert_eq!(evidence.tool_calls(ID, true), None, "open stream is unknown");
        evidence.trace.cli_stream_complete(ID);
        assert_eq!(evidence.tool_calls(ID, true), Some(0));
        evidence.trace.push_event(ID, event("tool_call"));
        evidence.trace.push_event(ID, event("tool_result"));
        assert_eq!(evidence.tool_calls(ID, true), Some(1));
    }

    #[test]
    fn a_failed_over_attempt_without_a_complete_stream_stays_unknown() {
        let evidence = ToolEvidence::default();
        evidence.trace.push_event(ID, event("status"));
        evidence.trace.cli_started(ID);
        evidence.trace.cli_started(ID);
        evidence.trace.cli_stream_complete(ID);
        assert_eq!(evidence.tool_calls(ID, true), None);
    }

    #[test]
    fn lost_stream_lines_make_the_count_unknown() {
        let evidence = ToolEvidence::default();
        evidence.trace.push_event(ID, event("status"));
        evidence.trace.cli_started(ID);
        evidence.trace.block_replay(ID);
        evidence.trace.cli_stream_complete(ID);
        assert_eq!(evidence.tool_calls(ID, true), None);
    }
}
