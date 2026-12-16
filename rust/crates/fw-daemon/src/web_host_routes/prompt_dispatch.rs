//! Execute the selected provider and enforce admission constraints on fallback.

use super::*;

use fw_core::managed_policy::ManagedPolicy;

pub(super) struct Dispatch<'a> {
    pub touched_paths: &'a [String],
    pub explicit: Option<AutoRoutePolicy>,
    pub executor: &'a dyn PromptExecutor,
    pub snap: &'a Snapshot<'a>,
    pub managed: Option<&'a ManagedPolicy>,
    pub assignment: Option<&'a [String]>,
    pub toggle_state: Option<ToggleState>,
    pub toggle_unavailable: bool,
    pub orchestrator: bool,
    pub has_image: bool,
    pub local_auto_fallback: bool,
    pub requested_model: Option<String>,
    pub cloud_risk: RiskLevel,
    pub configured_rule: Option<AutoRoutingRule>,
}

pub(super) struct Outcome {
    pub result: Result<PromptExecutionOutput, PromptError>,
    pub attempts: Vec<PromptAttemptRecord>,
    pub started: Instant,
}

pub(super) fn explicit_policy(
    auto: Option<&AutoRoutePolicy>,
    config: Option<&WebHostConfig>,
    toggles: Option<&ToggleState>,
    paths: &[String],
    raw_prompt: &str,
    resolved: &ResolvedPromptRequest,
) -> Result<Option<AutoRoutePolicy>, Response> {
    if auto.is_some() || config.is_some_and(|cfg| cfg.schedule_auto) {
        return Ok(None);
    }
    let mut policy = AutoRoutePolicy::default();
    policy.sync_ml_isolation(toggles);
    let mut task = DispatchEvalRequest::inferred(&policy.category, paths);
    task.inspect_prompt(raw_prompt);
    policy.task = Some(task);
    check_explicit(&mut policy, resolved)?;
    Ok(Some(policy))
}

/// Check both the initial context and the final outbound request before any thread write.
pub(super) fn check_explicit(
    policy: &mut AutoRoutePolicy,
    resolved: &ResolvedPromptRequest,
) -> Result<(), Response> {
    resolved.inspect_outbound(policy);
    if policy.excludes_ml_endpoint(&resolved.provider) {
        return Err(error(409, "claude_ml_context_excluded"));
    }
    Ok(())
}

pub(super) fn dispatch(
    dispatch: Dispatch<'_>,
    resolved: &mut ResolvedPromptRequest,
    auto_route_policy: Option<&AutoRoutePolicy>,
    services: PromptServices<'_>,
    turn: &mut PromptTurn<'_>,
    augmentation: &mut prompt_preparation::PromptAugmentation,
) -> Result<Outcome, Response> {
    let PromptServices { config, now, .. } = services;
    let Dispatch {
        touched_paths,
        explicit,
        executor,
        snap,
        managed,
        assignment,
        toggle_state,
        toggle_unavailable,
        orchestrator,
        has_image,
        local_auto_fallback,
        requested_model,
        cloud_risk,
        configured_rule,
    } = dispatch;
    let trace_store = config.map(|cfg| cfg.prompt_trace_store.as_ref());
    // An unpinned schedule inherits its thread's first choice. Keep the entire
    // fallback chain inside this turn so recording and execution stay single-shot.
    let scheduled_auto = config.is_some_and(|cfg| cfg.schedule_auto);
    let inherited = (scheduled_auto && auto_route_policy.is_none()).then(|| {
        let mut policy = AutoRoutePolicy::from_stores(
            services.auto_policy,
            services.provider_eval,
            &resolved.prompt,
            touched_paths,
            now,
        );
        policy.sync_ml_isolation(toggle_state.as_ref());
        policy.managed = managed.cloned();
        policy
    });
    let explicit = explicit.unwrap_or_default();
    let started = Instant::now();
    let prompt_id = resolved.prompt_id.clone();
    let mut handoff = || {
        if !turn.dispatched {
            turn.dispatched = true;
            augmentation.handoff(config, prompt_id.as_deref());
        }
    };
    let (exec_result, exec_attempts): (
        Result<PromptExecutionOutput, PromptError>,
        Vec<PromptAttemptRecord>,
    ) = if let Some(policy) = auto_route_policy.or(inherited.as_ref()) {
        let fallback_ctx = AutoFallbackContext {
            status: snap.status.clone(),
            providers: snap.providers.clone(),
            scheduled_auto,
            policy: policy.clone(),
            cloud_risk: if policy.is_high_risk {
                RiskLevel::High
            } else {
                cloud_risk
            },
            has_image,
            local_auto_fallback: local_auto_fallback && !scheduled_auto,
            requested_model: if scheduled_auto {
                None
            } else {
                requested_model
            },
            task_rule: configured_rule,
            toggles: toggle_state,
            now,
        };
        match auto_fallback::dispatch_auto(executor, resolved, trace_store, fallback_ctx, &mut handoff)
        {
            Ok(success) => (Ok(success.output), success.attempts),
            Err(failure) => {
                if failure.no_eligible_cloud_after_loopback && !thread_prompt_interrupted() {
                    return Err(error(503, "no_eligible_provider"));
                }
                (Err(failure.error), Vec::new())
            }
        }
    } else if thread_prompt_interrupted() {
        (
            Err(PromptError::InvalidInput("prompt_interrupted".into())),
            Vec::new(),
        )
    } else if let Some(compute) = config.and_then(|cfg| cfg.scheduled_compute.as_ref()) {
        return Ok(dispatch_classified(
            executor,
            resolved,
            trace_store,
            &compute.attempts,
            &mut handoff,
            |name| {
                !explicit.excludes_ml_endpoint(name)
                    && schedule_runner::admission::scheduled_allowed(name, managed)
                    && !toggle_unavailable
                    && (orchestrator
                        || !endpoint_is_held(
                            snap.status,
                            snap.providers,
                            toggle_state.as_ref(),
                            name,
                        ))
                    && assignment
                        .is_none_or(|ids| crate::threads::project_assignment::permits(ids, name))
            },
        ));
    } else {
        (
            executor.execute_with_handoff(resolved, trace_store, None, &mut handoff),
            Vec::new(),
        )
    };
    Ok(Outcome {
        result: exec_result,
        attempts: exec_attempts,
        started,
    })
}

// A classified turn uses its own ordered alternatives, but like ordinary Auto
// the turn owns the one terminal event, even when an executor emits its own.
fn dispatch_classified(
    executor: &dyn PromptExecutor,
    resolved: &mut ResolvedPromptRequest,
    store: Option<&PromptTraceStore>,
    plan: &crate::http::schedule_dispatch::ComputeAttempts,
    handoff: &mut dyn FnMut(),
    allowed: impl Fn(&str) -> bool,
) -> Outcome {
    let started = Instant::now();
    let trace = store.zip(resolved.prompt_id.as_deref());
    if let Some((store, id)) = trace {
        store.defer_terminal(id, true);
    }
    let mut attempts = Vec::new();
    let mut alternatives = plan.alternatives.iter();
    let mut local = plan.local.as_ref();
    let result = loop {
        let start = Instant::now();
        let result = match local.take() {
            Some(exec) => {
                exec.execute_loopback_with_handoff(resolved, None, None, store, &thread_prompt_interrupted, handoff)
            }
            None => executor.execute_with_handoff(resolved, store, None, handoff),
        }
        .and_then(|out| {
            if out.reply.trim().is_empty() {
                Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
            } else if is_forbidden_model(&out.model) {
                Err(PromptError::ForbiddenModel("forbidden model".into()))
            } else {
                Ok(out)
            }
        });
        let record = PromptAttemptRecord {
            attempt: attempts.len() + 1,
            provider: result
                .as_ref()
                .map_or(&resolved.provider, |out| &out.provider)
                .clone(),
            model: result
                .as_ref()
                .map_or_else(|_| resolved.model.clone(), |out| Some(out.model.clone())),
            status: if result.is_ok() { "ok" } else { "failed" },
            failure_reason: result.as_ref().err().map(retry_trace_detail),
            elapsed_ms: elapsed_millis_u64(start),
        };
        if let Some((store, id)) = trace {
            store.record_attempt(id, record.clone());
        }
        attempts.push(record);
        if thread_prompt_interrupted() {
            break Err(PromptError::InvalidInput("prompt_interrupted".into()));
        }
        if !result.as_ref().is_err_and(schedule_can_fail_over) {
            break result;
        }
        let Some(route) = alternatives.find(|r| allowed(r.provider.as_str())) else {
            break result;
        };
        resolved.provider = route.provider.as_str().into();
        resolved.model = Some(route.model.clone());
        resolved.effort = Some(route.effort.as_str().into());
    };
    if let Some((store, id)) = trace {
        store.defer_terminal(id, false);
        let interrupted = matches!(
            &result,
            Err(PromptError::InvalidInput(msg)) if msg == "prompt_interrupted"
        );
        if !interrupted {
            let ms = elapsed_millis_u64(started);
            let event = match &result {
                Ok(out) => PromptTraceEvent::new("done", "Done", &out.reply, "ok", ms),
                Err(err) => {
                    PromptTraceEvent::new("error", "Error", &retry_trace_detail(err), "error", ms)
                }
            };
            store.push_event(id, event);
        }
    }
    Outcome {
        result,
        attempts,
        started,
    }
}

#[cfg(test)]
mod tests {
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
            Err(PromptError::Unavailable("private details".into()))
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
            };
            let outcome =
                dispatch_classified(&FailedFirst(success), &mut req, Some(&store), &plan, &mut || {}, |_| {
                    true
                });
            assert_eq!(outcome.result.is_ok(), success);
            let trace = store.snapshot("classified", None);
            assert!(trace.done);
            assert_eq!(trace.attempts, outcome.attempts);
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
}
