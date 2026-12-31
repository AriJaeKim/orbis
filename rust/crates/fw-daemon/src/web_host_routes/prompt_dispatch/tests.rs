use super::*;
use crate::dispatch_eval::{EffortLevel, FallbackRoute};
use crate::http::schedule_dispatch::ComputeAttempts;

struct FailedFirst(bool);

impl PromptExecutor for FailedFirst {
    fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        unreachable!()
    }

    fn execute_with_trace(
        &self,
        req: &ResolvedPromptRequest,
        store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let store = store.unwrap();
        let id = req.prompt_id.as_deref().unwrap();
        if req.provider == "codex" {
            let snapshot = store.snapshot(id, None);
            assert!(!snapshot.done);
            assert_eq!(snapshot.attempts.len(), 1);
            assert_eq!(snapshot.attempts[0].provider, "agy");
            assert_eq!(snapshot.attempts[0].status, "failed");
            if self.0 {
                store.push_event(id, PromptTraceEvent::new("done", "Done", "ok", "ok", 1));
                return Ok(PromptExecutionOutput {
                    provider: req.provider.clone(),
                    model: req.model.clone().unwrap(),
                    reply: "ok".into(),
                    latency_ms: None,
                });
            }
        }
        store.push_event(id, PromptTraceEvent::new("error", "Failed", "", "error", 1));
        Err(PromptError::Unavailable("cli_spawn_failed: private details".into()))
    }
}

#[test]
fn classified_retry_records_each_attempt_and_emits_one_terminal_event() {
    let plan = ComputeAttempts {
        local: None,
        alternatives: vec![FallbackRoute {
            provider: ProviderKind::Codex,
            model: "gpt-6.3-astra".into(),
            effort: EffortLevel::Medium,
        }],
    };
    for success in [true, false] {
        let store = PromptTraceStore::new();
        let mut req = ResolvedPromptRequest {
            prompt_id: Some("classified".into()),
            prompt: "test".into(),
            provider: "agy".into(),
            model: Some("gemini-4-neon".into()),
            effort: None,
            project: None,
            attachments: vec![],
            history: vec![],
            permission_mode: None,
            agy_mode: Default::default(),
        };
        let (result, attempts) = dispatch_classified(
            &FailedFirst(success),
            &mut req,
            Some(&store),
            &plan,
            None,
            &Value::Null,
            None,
            &mut || {},
            |_, _| true,
        );
        assert_eq!(result.is_ok(), success);
        let trace = store.snapshot("classified", None);
        assert!(trace.done);
        assert_eq!(trace.attempts, attempts);
        assert_eq!(trace.attempts.len(), 2);
        assert_eq!(trace.attempts[1].provider, "codex");
        assert_eq!(trace.attempts[1].attempt, 2);
        assert!(
            !serde_json::to_string(&trace)
                .unwrap()
                .contains("private details")
        );
        let terminals: Vec<_> = trace
            .events
            .iter()
            .map(|e| e.kind.as_str())
            .filter(|k| matches!(*k, "done" | "error"))
            .collect();
        assert_eq!(terminals, [if success { "done" } else { "error" }]);
    }
}

#[test]
fn classified_retry_keeps_a_thread_level_the_alternative_supports() {
    let restricted = json!({"codex":{"models":[{"id":"gpt-6.3-astra","supported_effort_levels":["medium"]}]}});
    for (thread, model, providers, expected) in [
        (Some("ultra"), "gpt-6.3-astra", &Value::Null, "ultra"),
        (Some("ultra"), "gpt-6.3-astra", &restricted, "medium"),
        (Some("ultra"), "gpt-6-luna", &Value::Null, "medium"),
        (None, "gpt-6.3-astra", &Value::Null, "medium"),
    ] {
        let plan = ComputeAttempts {
            local: None,
            alternatives: vec![FallbackRoute {
                provider: ProviderKind::Codex,
                model: model.into(),
                effort: EffortLevel::Medium,
            }],
        };
        let store = PromptTraceStore::new();
        let mut req = ResolvedPromptRequest {
            prompt_id: Some("classified".into()),
            prompt: "test".into(),
            provider: "agy".into(),
            model: Some("gemini-4-neon".into()),
            effort: None,
            project: None,
            attachments: vec![],
            history: vec![],
            permission_mode: None,
            agy_mode: Default::default(),
        };
        let (result, _) = dispatch_classified(
            &FailedFirst(true), &mut req, Some(&store), &plan, thread, providers, None, &mut || {}, |_, _| true,
        );
        assert!(result.is_ok());
        assert_eq!(req.effort.as_deref(), Some(expected), "{thread:?} on {model}");
    }
}
