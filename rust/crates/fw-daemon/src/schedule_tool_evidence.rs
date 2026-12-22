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

    #[test]
    fn tool_result_without_tool_call_is_unknown_never_zero() {
        let evidence = ToolEvidence::default();
        evidence.trace.push_event(ID, event("status"));
        evidence.trace.cli_started(ID);
        evidence.trace.push_event(ID, event("tool_result"));
        evidence.trace.cli_stream_complete(ID);
        assert_eq!(evidence.tool_calls(ID, true), None);
    }

    /// What one finished Claude or Codex run with this stdout is recorded as.
    fn count_from_stream(lines: &[&str]) -> Option<u64> {
        let evidence = ToolEvidence::default();
        evidence.trace.push_event(ID, event("status"));
        evidence.trace.cli_started(ID);
        let saw_terminal = AtomicBool::new(false);
        let started = Instant::now();
        for line in lines {
            cli_runner_io::emit_stream_line_to_trace(
                line.as_bytes(),
                ID,
                &evidence.trace,
                started,
                &saw_terminal,
            );
        }
        evidence.trace.cli_stream_complete(ID);
        evidence.tool_calls(ID, true)
    }

    #[test]
    fn uncertain_claude_output_never_yields_zero() {
        const FAILED: &str = r#"{"type":"result","subtype":"error","is_error":true,"result":"boom"}"#;
        for block in ["server_tool_use", "mcp_tool_use", "web_search_tool_result", "future_tool_block"] {
            let content = format!(r#"{{"type":"{block}","id":"b1","name":"web_search"}}"#);
            let start = format!(r#"{{"type":"content_block_start","index":0,"content_block":{content}}}"#);
            for line in [
                format!(r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"hi"}},{content}]}}}}"#),
                format!(r#"{{"type":"user","message":{{"content":[{content}]}}}}"#),
                format!(r#"{{"type":"stream_event","event":{start}}}"#),
                format!(r#"{{"type":"stream_event","event":{{"type":"stream_event","event":{start}}}}}"#),
                start.clone(),
            ] {
                assert_eq!(count_from_stream(&[&line, FAILED]), None, "{line}");
            }
        }
        for line in [
            r#"{"type":"future_event","id":"x"}"#,
            r#"{"type":"stream_event","event":{"type":"future_event"}}"#,
            r#"{"type":"stream_event"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_u"#,
            r#"["tool_use"]"#,
            "plain text",
        ] {
            assert_eq!(count_from_stream(&[line, FAILED]), None, "{line}");
        }
    }

    #[test]
    fn known_claude_frames_without_tools_still_yield_zero() {
        let lines = [
            r#"{"type":"system","subtype":"init","model":"m"}"#,
            r#"{"type":"stream_event","event":{"type":"message_start","message":{"content":[]}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"x"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"x"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_stop","index":0}}"#,
            r#"{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"}}}"#,
            r#"{"type":"stream_event","event":{"type":"message_stop"}}"#,
            r#"{"type":"stream_event","event":{"type":"ping"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"redacted_thinking","data":"x"}]}}"#,
            r#"{"type":"user","message":{"content":"text"}}"#,
            "",
            r#"{"type":"result","subtype":"error","is_error":true,"result":"boom"}"#,
        ];
        assert_eq!(count_from_stream(&lines), Some(0));
    }

    #[test]
    fn completed_only_subagent_and_unknown_codex_items_never_yield_zero() {
        let cases: &[(&str, &[&str], Option<u64>)] = &[
            (
                "completed_only_local_shell",
                &[
                    r#"{"type":"item.completed","item":{"type":"local_shell","command":"echo hi","exit_code":0}}"#,
                    r#"{"type":"turn.failed","error":{"message":"boom"}}"#,
                ],
                None,
            ),
            (
                "completed_only_file_change",
                &[
                    r#"{"type":"item.completed","item":{"type":"file_change","changes":[{"path":"a.rs"}]}}"#,
                    r#"{"type":"turn.failed","error":{"message":"boom"}}"#,
                ],
                None,
            ),
            (
                "started_collab_tool_call",
                &[
                    r#"{"type":"item.started","item":{"type":"collab_tool_call","tool":"spawn_agent","prompt":"check"}}"#,
                    r#"{"type":"turn.failed","error":{"message":"boom"}}"#,
                ],
                Some(1),
            ),
            (
                "completed_only_collab_tool_call",
                &[
                    r#"{"type":"item.completed","item":{"type":"collab_tool_call","tool":"spawn_agent","status":"completed"}}"#,
                    r#"{"type":"turn.failed","error":{"message":"boom"}}"#,
                ],
                None,
            ),
            (
                "started_sub_agent_activity",
                &[
                    r#"{"type":"item.started","item":{"type":"sub_agent_activity","action":"run","status":"running"}}"#,
                    r#"{"type":"turn.failed","error":{"message":"boom"}}"#,
                ],
                Some(1),
            ),
            (
                "completed_only_sub_agent_activity",
                &[
                    r#"{"type":"item.completed","item":{"type":"sub_agent_activity","action":"run","status":"completed"}}"#,
                    r#"{"type":"turn.failed","error":{"message":"boom"}}"#,
                ],
                None,
            ),
            (
                "unknown_item_type",
                &[
                    r#"{"type":"item.completed","item":{"type":"future_side_effect","id":"x"}}"#,
                    r#"{"type":"turn.failed","error":{"message":"boom"}}"#,
                ],
                None,
            ),
        ];
        for (name, lines, expected) in cases {
            let count = count_from_stream(lines);
            assert_ne!(count, Some(0), "{name} must never report Some(0)");
            assert_eq!(count, *expected, "{name}");
        }
    }
}
