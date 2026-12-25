use super::*;

// Positions in the default rules. The tier picks the model on a fallback.
const LIGHT: usize = 0;
const COMPLEX: usize = 2;

/// The first provider fails and the task rule moves the prompt to Codex.
#[test]
fn a_failover_keeps_the_thread_level_the_next_model_supports() {
    let next_effort = |thread: Option<&str>, tier: usize, model: &str| {
        let exec = Runner {
            tool: false,
            failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
            calls: Mutex::default(),
        };
        let mut rule = crate::auto_task_routing::default_rules().remove(tier);
        rule.effort = crate::dispatch_eval::EffortLevel::Low;
        let mut ctx = context(true);
        ctx.task_rule = Some(rule);
        ctx.thread_effort = thread.map(str::to_owned);
        let mut req = request();
        req.effort = None;
        dispatch_auto(&exec, &req, None, ctx, &mut || {}).ok().unwrap();
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].provider, "codex");
        assert_eq!(calls[1].model.as_deref(), Some(model));
        calls[1].effort.clone()
    };
    assert_eq!(next_effort(Some("ultra"), COMPLEX, "gpt-6.3-astra").as_deref(), Some("ultra"));
    assert_eq!(next_effort(Some("high"), LIGHT, "gpt-6-luna").as_deref(), Some("high"));
    // The next model lacks the level, or the thread has none: the rule decides.
    assert_eq!(next_effort(Some("ultra"), LIGHT, "gpt-6-luna").as_deref(), Some("low"));
    assert_eq!(next_effort(None, COMPLEX, "gpt-6.3-astra").as_deref(), Some("low"));
}
