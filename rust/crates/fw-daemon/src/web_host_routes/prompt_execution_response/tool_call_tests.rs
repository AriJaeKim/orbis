//! Tool-call ids reach storage on every way a turn can end.

use super::super::{
    PROMPT_INTERRUPT, PROMPT_INTERRUPTED, PromptError, PromptExecutionOutput, PromptExecutor,
    PromptTraceEvent, PromptTraceStore, ResolvedPromptRequest, Snapshot, WebHostConfig, durable_turn::Journal,
    parse_cli_stream_line, respond_api_prompt_with_all_stores,
};
use crate::threads::{NewThread, ThreadStore};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, atomic::Ordering};

const PROMPT: &str = "prompt_tool_calls";

#[derive(Clone, Copy, PartialEq)]
enum End {
    Reply,
    Stop,
    Fail,
}

/// Emits one finished and one unanswered call, streams a reply long enough to
/// push both out of the event ring, then ends as told.
struct Cli(Arc<PromptTraceStore>, End);

impl PromptExecutor for Cli {
    fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        for line in [
            r#"{"type":"item.started","item":{"id":"item_0","type":"command_execution","command":"private-command"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_0","type":"command_execution","command":"private-command","aggregated_output":"private-output"}}"#,
            r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"private-command"}}"#,
        ] {
            for event in parse_cli_stream_line(line) {
                self.0.push_event(PROMPT, event);
            }
        }
        for _ in 0..150 {
            self.0.push_event(
                PROMPT,
                PromptTraceEvent::new("delta", "Response", "hi", "running", 0),
            );
        }
        match self.1 {
            End::Fail => return Err(PromptError::Backend("cli failed".into())),
            End::Stop => PROMPT_INTERRUPT.with_borrow(|signal| {
                signal
                    .as_ref()
                    .unwrap()
                    .store(PROMPT_INTERRUPTED, Ordering::Release);
            }),
            End::Reply => {}
        }
        Ok(PromptExecutionOutput {
            reply: "answer".into(),
            provider: request.provider.clone(),
            model: request.model.clone().unwrap_or_default(),
            latency_ms: Some(1),
        })
    }
}

#[test]
fn every_outcome_keeps_the_ids_and_no_payload() {
    for (mode, end, status) in [
        ("log_in_thread", End::Reply, "completed"),
        ("log_in_thread", End::Stop, "interrupted"),
        ("log_in_thread", End::Fail, "failed"),
        ("record_in_thread", End::Reply, "completed"),
        ("record_in_thread", End::Stop, "interrupted"),
        ("record_in_thread", End::Fail, "failed"),
    ] {
        let dir = crate::storage::tests::TempDir::new("turn-tool-calls");
        let now = chrono::Utc::now();
        let store = ThreadStore::open(dir.path()).unwrap();
        store
            .create_thread(
                NewThread {
                    id: Some("thr_chat".into()),
                    title: "hello".into(),
                    provider: "claude".into(),
                    model: "claude-sonnet-4-5".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let trace = Arc::new(PromptTraceStore::new());
        let mut config = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_trace_store(trace.clone())
            .with_prompt_executor(Arc::new(Cli(trace, end)));
        config.journal = Some(Arc::new(Journal::open(dir.path()).unwrap()));
        let mut body = json!({"prompt":"hello", "thread_id":"thr_chat", "prompt_id":PROMPT});
        body[mode] = json!(true);
        if mode == "log_in_thread" {
            body["provider"] = json!("claude");
        }
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let empty = json!({});
        let response = respond_api_prompt_with_all_stores(
            None,
            body.to_string().as_bytes(),
            &Snapshot {
                status: &empty.into(),
                providers: &providers,
            },
            Some(&config),
            None,
            None,
            None,
            None,
            now,
        );
        let label = format!(
            "{mode} {status}: {}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(response.status == 200, end == End::Reply, "{label}");

        let expected = json!([
            {"tool_call_id":"item_0", "tool_name":"command_execution", "status":"ok"},
            {"tool_call_id":"item_1", "tool_name":"command_execution"}
        ]);
        let journal = Journal::open(dir.path()).unwrap();
        let turn = journal.lookup(PROMPT).unwrap();
        assert_eq!(turn["status"], status, "{label}");
        assert_eq!(turn["tool_calls"], expected, "{label}");

        // Reload from disk. A recorded turn without a reply saves only the prompt.
        let thread = ThreadStore::open(dir.path())
            .unwrap()
            .get_thread("thr_chat")
            .unwrap();
        let last = thread.messages.last().unwrap();
        if mode == "record_in_thread" && end != End::Reply {
            assert!(last.tool_calls().is_empty(), "{label}");
        } else {
            assert_ne!(last.role, "user", "{label}");
            assert_eq!(json!(last.tool_calls()), expected, "{label}");
        }
        let saved: Value = json!([thread, turn]);
        assert!(!saved.to_string().contains("private-"), "{label}");
    }
}
