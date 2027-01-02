use super::*;

// Positions in the default rules. The tier picks the model on a fallback.
const LIGHT: usize = 0;
const COMPLEX: usize = 2;

#[test]
fn auto_fallback_rechecks_sol_effort_after_ml_switch_to_astra() {
    let exec = Runner {
        tool: false,
        failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
        calls: Mutex::default(),
    };
    let mut req = request();
    req.provider = "codex".into();
    req.model = Some("gpt-6.2-sol".into());
    req.effort = Some("high".into());
    let setup = || {
        let mut ctx = context(true);
        ctx.policy.claude_ml_context_isolation = true;
        ctx.policy.matched_rules.push("ml_isolation".into());
        ctx.requested_model = Some("gpt-6.2-sol".into());
        ctx.providers["codex"]["models"] = json!([
            {"id":"gpt-6.2-sol", "supported_effort_levels":["high","medium"]},
            {"id":"gpt-6.3-astra", "supported_effort_levels":["medium"]}
        ]);
        ctx
    };
    let failure = dispatch_auto(&exec, &req, None, setup(), &mut || {}).err().unwrap();
    assert!(matches!(failure.error, PromptError::InvalidInput(code) if code == "invalid_effort"));
    assert!(exec.calls.lock().unwrap().is_empty());
    req.effort = Some("medium".into());
    assert!(dispatch_auto(&exec, &req, None, setup(), &mut || {}).is_ok());
    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls[0].model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(calls[0].effort.as_deref(), Some("medium"));
}

#[test]
fn auto_fallback_light_retry_never_reclassifies_an_exhausted_rule_as_standard() {
    for has_luna in [false, true] {
        let exec = Runner {
            tool: false,
            failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
            calls: Mutex::default(),
        };
        let mut ctx = context(true);
        ctx.providers["claude"]["enabled"] = json!(true);
        ctx.providers["codex"]["models"] = json!([
            "gpt-6.2-sol", {"id":"gpt-6-luna", "enabled":has_luna, "supported_effort_levels":["low"]}
        ]);
        ctx.thread_effort = Some("high".into());
        std::sync::Arc::make_mut(&mut ctx.status)["model_burn_modes"] = json!({"gpt-6.2-sol":true});
        ctx.task_rule = Some(crate::auto_task_routing::default_rules().remove(LIGHT));
        let mut req = request();
        req.provider = "claude".into();
        req.model = Some("claude-haiku-5-5".into());
        req.effort = Some("low".into());
        let result = dispatch_auto(&exec, &req, None, ctx, &mut || {});
        assert_eq!(result.is_ok(), has_luna);
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 1 + usize::from(has_luna));
        if has_luna {
            assert_eq!(calls[1].model.as_deref(), Some("gpt-6-luna"));
            assert_eq!(calls[1].effort.as_deref(), Some("low"));
        }
    }
}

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

#[test]
fn auto_fallback_unclassified_cloud_retry_uses_the_admitted_effort_when_saved_level_is_unavailable() {
    let exec = Runner {
        tool: false,
        failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
        calls: Mutex::default(),
    };
    let mut ctx = context(true);
    ctx.task_rule = None;
    ctx.local_auto_fallback = false;
    ctx.thread_effort = Some("high".into());
    ctx.providers["codex"]["models"] = json!([{
        "id":"gpt-6.2-sol", "supported_effort_levels":["medium"]
    }]);
    let mut req = request();
    req.effort = Some("high".into());
    dispatch_auto(&exec, &req, None, ctx, &mut || {}).ok().unwrap();
    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls[1].model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(calls[1].effort.as_deref(), Some("medium"));
}

#[test]
fn vision_auto_fallback_uses_the_next_models_admitted_effort() {
    let exec = Runner {
        tool: false,
        failure: PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
        calls: Mutex::default(),
    };
    let mut ctx = context(true);
    ctx.has_image = true;
    ctx.providers["codex"]["models"] = json!([{
        "id":"gpt-6.2-sol", "supported_effort_levels":["medium"]
    }]);
    let mut req = request();
    req.effort = Some("high".into());
    dispatch_auto(&exec, &req, None, ctx, &mut || {}).ok().unwrap();
    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(calls[1].effort.as_deref(), Some("medium"));
}
