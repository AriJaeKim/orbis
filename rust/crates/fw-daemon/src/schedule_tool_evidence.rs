//! Evidence of tool calls made by one scheduled run.
//!
//! The zero-tool retry ladder may only re-run work that provably did nothing, so
//! an unobserved run is unknown (`None`) and never counts as zero.

use super::*;
use crate::schedules::{Handoff, Submission};
use std::cell::Cell;

/// Private per-run trace. It is never published, stored or shared with other runs.
#[derive(Default)]
pub(in crate::web_host_routes) struct ToolEvidence {
    trace: PromptTraceStore,
    /// A provider may have taken the prompt outside a traced CLI process. No later
    /// attempt of the same run can take that back.
    unobserved: Cell<bool>,
    handoff: Handoff,
}

impl ToolEvidence {
    /// Mark a hand-off whose tool use this process cannot see.
    pub(super) fn opaque(&self) {
        self.untraced().mark();
    }

    /// Leave tool use unknown. The route reports a possible hand-off itself.
    pub(super) fn untraced(&self) -> &Handoff {
        self.unobserved.set(true);
        &self.handoff
    }

    /// What a failure under `prompt_id` proves about its prompt.
    pub(super) fn submission(&self, prompt_id: &str) -> Submission {
        if self.trace.cli_starts(prompt_id) > 0 {
            return Submission::Unknown;
        }
        self.handoff.submission()
    }

    pub(in crate::web_host_routes) fn execute(
        &self,
        executor: &SchedulePromptExecutor,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let id = request.prompt_id.as_deref().unwrap_or_default();
        let started_before = self.trace.cli_starts(id);
        let mut delivered = false;
        let result = executor.execute_with_trace_and_handoff(request, &self.trace, &mut || {
            delivered = true;
        });
        // The error alone cannot tell a refusal from a failure after delivery.
        if (delivered || result.is_ok()) && self.trace.cli_starts(id) == started_before {
            self.opaque();
        }
        result
    }

    /// Tool calls attempted under `prompt_id`, or `None` when they cannot be proven.
    pub(super) fn tool_calls(&self, prompt_id: &str, failed: bool) -> Option<u64> {
        if self.unobserved.get() {
            return None;
        }
        // Without a CLI or a hand-off, a failure was a refusal and no tool ran.
        self.trace
            .cli_tool_calls(prompt_id)
            .unwrap_or_else(|| failed.then_some(0))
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
    fn a_failure_is_unsubmitted_only_without_a_cli_and_a_handoff() {
        let refused = ToolEvidence::default();
        assert_eq!(refused.submission(ID), Submission::NotSubmitted);
        // Unknown tool use alone says nothing about the prompt.
        refused.untraced();
        assert_eq!(refused.submission(ID), Submission::NotSubmitted);
        refused.opaque();
        assert_eq!(refused.submission(ID), Submission::Unknown);
        let launched = ToolEvidence::default();
        launched.trace.push_event(ID, event("status"));
        launched.trace.cli_started(ID);
        assert_eq!(launched.submission(ID), Submission::Unknown);
    }

    #[test]
    fn a_complete_cli_stream_reports_its_exact_count() {
        let evidence = ToolEvidence::default();
        evidence.trace.push_event(ID, event("status"));
        evidence.trace.cli_started(ID);
        assert_eq!(evidence.tool_calls(ID, true), None, "open stream is unknown");
        evidence.trace.cli_stream_complete(ID);
        assert_eq!(evidence.tool_calls(ID, true), Some(0));
        evidence.trace.push_event(ID, event("tool_call"));
        evidence.trace.push_event(ID, event("tool_result"));
        assert_eq!(evidence.tool_calls(ID, true), Some(1));
        evidence.opaque();
        assert_eq!(evidence.tool_calls(ID, true), None, "another attempt went unseen");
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

    const FAILED: &str = r#"{"type":"result","subtype":"error","is_error":true,"result":"boom"}"#;

    #[test]
    fn frames_whose_tool_use_is_not_traced_never_yield_zero() {
        let block = |ty: &str| format!(r#"{{"type":"{ty}","id":"b1","name":"Bash"}}"#);
        let mut lines = vec![
            // Tool blocks in a frame that does not trace them.
            format!(r#"{{"type":"assistant","message":{{"content":[{}]}}}}"#, block("tool_result")),
            format!(r#"{{"type":"content_block_start","content_block":{}}}"#, block("tool_result")),
            format!(r#"{{"type":"user","message":{{"content":[{}]}}}}"#, block("tool_use")),
            // Content that is neither text nor a list.
            r#"{"type":"message","content":{"type":"tool_use"}}"#.to_owned(),
            r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{"}}"#.to_owned(),
            r#"{"type":"content_block_delta"}"#.to_owned(),
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#.to_owned(),
            // Frames without a type.
            r#"{"status":"ERROR","error":"boom"}"#.to_owned(),
            r#"{"event":"step_update","step_type":"browser_action"}"#.to_owned(),
            r#"{"event":"step_update","step_update":{"step_type":"browser_action"}}"#.to_owned(),
            r#"{"event":"step_update"}"#.to_owned(),
        ];
        for ty in ["message", "message_start"] {
            for tool in ["tool_use", "tool_result"] {
                lines.push(format!(r#"{{"type":"{ty}","message":{{"content":[{}]}}}}"#, block(tool)));
            }
        }
        for line in &lines {
            assert_eq!(count_from_stream(&[line, FAILED]), None, "{line}");
            let wrapped = format!(r#"{{"type":"stream_event","event":{line}}}"#);
            assert_eq!(count_from_stream(&[&wrapped, FAILED]), None, "{wrapped}");
        }
        let text = r#"{"event":"step_update","step_type":"agent_response","text_delta":"hi"}"#;
        assert_eq!(count_from_stream(&[text, FAILED]), Some(0));
    }

    #[test]
    fn uncertain_claude_output_never_yields_zero() {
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
