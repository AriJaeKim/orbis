//! Which tools a turn called, taken from its live trace before that expires.

use super::super::{PromptTraceEvent, PromptTraceStore};
use crate::threads::{MAX_TOOL_CALLS, ToolCallRecord, bounded_tool_calls, valid_tool_call_id};
use serde_json::Value;

/// The turn's tool calls as stored JSON, or `None` when it made none.
pub(super) fn collect(store: &PromptTraceStore, prompt_id: &str) -> Option<Value> {
    bounded_tool_calls(&store.tool_calls(prompt_id))
}

/// Add one event to `calls`, which holds one record per call in call order and
/// at most the newest [`MAX_TOOL_CALLS`]. Only ids, names and outcomes are read:
/// titles and details can hold commands and output.
pub(in super::super) fn record(calls: &mut Vec<ToolCallRecord>, event: &PromptTraceEvent) {
    let Some(id) = event
        .tool_call_id
        .as_deref()
        .filter(|id| valid_tool_call_id(id))
    else {
        return;
    };
    let known = calls.iter().rposition(|call| call.tool_call_id == id);
    let status = match (event.kind.as_str(), known) {
        // CLIs repeat a call while its input streams. An answered id starts a new call.
        ("tool_call", Some(at)) if calls[at].status.is_none() => return,
        ("tool_call", _) => None,
        // The first result stands. Later ones repeat it.
        ("tool_result", Some(at)) => {
            calls[at].status.get_or_insert_with(|| event.status.clone());
            return;
        }
        // Some tools only report completion, and the bounded list can lose a call.
        ("tool_result", None) => Some(event.status.clone()),
        _ => return,
    };
    if calls.len() >= MAX_TOOL_CALLS {
        calls.remove(0);
    }
    calls.push(ToolCallRecord {
        tool_call_id: id.to_owned(),
        tool_name: event.tool_name.clone(),
        status,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_host_routes::parse_cli_stream_line;

    fn parsed(lines: &[&str]) -> Vec<(String, Option<String>, Option<String>)> {
        let store = PromptTraceStore::new();
        for event in lines.iter().flat_map(|line| parse_cli_stream_line(line)) {
            store.push_event("prompt_tools", event);
        }
        let Some(value) = collect(&store, "prompt_tools") else {
            return Vec::new();
        };
        for private in ["secret-arg", "private output"] {
            assert!(!value.to_string().contains(private), "{value}");
        }
        serde_json::from_value::<Vec<ToolCallRecord>>(value)
            .unwrap()
            .into_iter()
            .map(|c| (c.tool_call_id, c.tool_name, c.status))
            .collect()
    }

    fn row(
        id: &str,
        name: Option<&str>,
        status: Option<&str>,
    ) -> (String, Option<String>, Option<String>) {
        (id.into(), name.map(Into::into), status.map(Into::into))
    }

    #[test]
    fn claude_calls_pair_with_results_and_repeats_collapse() {
        assert_eq!(
            parsed(&[
                r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","id":"toolu_01AbCdEfGhIjKlMnOpQrStUv","name":"Bash","input":{}}}}"#,
                concat!(
                    r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_01AbCdEfGhIjKlMnOpQrStUv","name":"Bash","input":{"command":"secret-arg"}}"#,
                    r#",{"type":"tool_use","id":"toolu_02","name":"Read","input":{"file_path":"secret-arg"}}]}}"#
                ),
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_01AbCdEfGhIjKlMnOpQrStUv","is_error":true,"content":"private output"}]}}"#,
            ]),
            [
                row(
                    "toolu_01AbCdEfGhIjKlMnOpQrStUv",
                    Some("Bash"),
                    Some("error")
                ),
                row("toolu_02", Some("Read"), None)
            ]
        );
    }

    #[test]
    fn codex_items_keep_their_id_without_the_command_or_query() {
        assert_eq!(
            parsed(&[
                r#"{"type":"item.started","item":{"id":"item_0","type":"command_execution","command":"secret-arg"}}"#,
                r#"{"type":"item.updated","item":{"id":"item_0","type":"command_execution","command":"secret-arg"}}"#,
                r#"{"type":"item.completed","item":{"id":"item_0","type":"command_execution","command":"secret-arg","aggregated_output":"private output","exit_code":0}}"#,
                r#"{"type":"item.completed","item":{"id":"item_1","type":"file_change","changes":[{"path":"secret-arg"}]}}"#,
                r#"{"type":"item.started","item":{"id":"item_2","type":"web_search","query":"secret-arg"}}"#,
                r#"{"type":"item.started","item":{"id":"item_3","type":"mcp_tool_call","tool":"search","arguments":{"q":"secret-arg"}}}"#,
                r#"{"type":"item.completed","item":{"id":"item_3","type":"mcp_tool_call","tool":"search","result":"private output"}}"#,
            ]),
            [
                row("item_0", Some("command_execution"), Some("ok")),
                row("item_1", Some("file_change"), Some("ok")),
                row("item_2", Some("web_search"), None),
                row("item_3", Some("search"), Some("ok")),
            ]
        );
    }

    #[test]
    fn generic_and_agy_events_are_kept_and_events_without_ids_are_not() {
        assert_eq!(
            parsed(&[
                r#"{"type":"tool_call","name":"grep","call_id":"c1","input":{"q":"secret-arg"}}"#,
                r#"{"type":"tool_result","tool_call_id":"c1","output":"private output"}"#,
                r#"{"type":"tool_call","name":"grep"}"#,
                r#"{"type":"tool_call","name":"grep","id":"not an id"}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file"}}"#,
            ]),
            [
                row("c1", Some("grep"), Some("ok")),
                row("agy-step-2", Some("read_file"), Some("ok"))
            ]
        );
        assert!(parsed(&[r#"{"type":"text","text":"hi"}"#]).is_empty());
    }

    #[test]
    fn a_reused_id_is_a_new_call_after_its_result() {
        let start = r#"{"type":"item.started","item":{"id":"item_0","type":"command_execution","command":"a"}}"#;
        let done = r#"{"type":"item.completed","item":{"id":"item_0","type":"command_execution","command":"a"}}"#;
        let name = Some("command_execution");
        assert_eq!(
            parsed(&[start, done, done, start]),
            [row("item_0", name, Some("ok")), row("item_0", name, None)]
        );
    }

    #[test]
    fn calls_survive_a_long_reply_that_fills_the_event_ring() {
        let call = r#"{"type":"tool_call","name":"grep","call_id":"c1"}"#;
        let result = r#"{"type":"tool_result","tool_call_id":"c1","output":"private output"}"#;
        let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}}"#;
        assert_eq!(parse_cli_stream_line(delta).len(), 1);
        let expected = [row("c1", Some("grep"), Some("ok"))];

        let mut lines = vec![call, result];
        lines.extend([delta; 150]);
        assert_eq!(parsed(&lines), expected);

        // A slow tool: the call has left the ring before its result arrives.
        let mut lines = vec![call];
        lines.extend([delta; 150]);
        lines.push(result);
        assert_eq!(parsed(&lines), expected);
    }

    #[test]
    fn only_the_newest_calls_are_kept() {
        let lines: Vec<String> = (0..MAX_TOOL_CALLS + 6)
            .map(|n| format!(r#"{{"type":"tool_call","name":"grep","call_id":"c{n}"}}"#))
            .collect();
        let kept = parsed(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(kept.len(), MAX_TOOL_CALLS);
        assert_eq!(kept[0].0, "c6");
        assert_eq!(kept.last().unwrap().0, format!("c{}", MAX_TOOL_CALLS + 5));
    }

    /// Each AGY tool step shape: a call, a finished `tool` step, a `tool_result`.
    fn agy_ids(fields: &str) -> Vec<Option<String>> {
        [
            r#""step_type":"tool_call""#,
            r#""step_type":"tool","state":"DONE""#,
            r#""step_type":"tool_result""#,
        ]
        .iter()
        .flat_map(|step| {
            parse_cli_stream_line(&format!(
                r#"{{"event":"step_update","step_update":{{{step},"tool_name":"grep"{fields}}}}}"#
            ))
        })
        .map(|event| event.tool_call_id)
        .collect()
    }

    #[test]
    fn agy_keeps_explicit_ids_with_or_without_a_step_index() {
        let explicit = vec![Some("call_7".to_owned()); 3];
        assert_eq!(agy_ids(r#","tool_call_id":"call_7""#), explicit);
        assert_eq!(
            agy_ids(r#","tool_call_id":"call_7","step_index":4"#),
            explicit
        );
    }

    #[test]
    fn agy_calls_and_results_share_the_step_index_fallback() {
        let fallback = vec![Some("agy-step-4".to_owned()); 3];
        assert_eq!(agy_ids(r#","step_index":4"#), fallback);
        assert_eq!(agy_ids(r#","tool_call_id":"","step_index":4"#), fallback);
        assert_eq!(agy_ids(""), vec![None; 3]);
        assert_eq!(
            parsed(&[
                r#"{"event":"step_update","step_update":{"step_index":4,"step_type":"tool_call","tool_name":"grep"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":4,"step_type":"tool_result","output":"private output"}}"#,
            ]),
            [row("agy-step-4", Some("grep"), Some("ok"))]
        );
    }
}
