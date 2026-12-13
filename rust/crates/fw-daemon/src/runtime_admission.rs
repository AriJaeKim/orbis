use super::*;

pub(crate) struct Admission<'a> {
    pub prompt: &'a str,
    pub touched_paths: &'a [String],
    pub requested_model: Option<String>,
    pub has_image: bool,
    pub executor: Option<&'a dyn PromptExecutor>,
    pub auto_policy: Option<&'a AutoPolicyStore>,
    pub provider_eval: Option<&'a ProviderEvalStore>,
    pub toggles: Option<&'a ToggleStore>,
    pub tools_required: bool,
    pub orchestrator: bool,
}

pub(crate) struct Route {
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub fallback: AutoFallbackContext,
}

pub(crate) enum Denial {
    Code(&'static str),
    Vision(PromptError),
}

impl AutoFallbackFailure {
    /// Persist the same public denial as the HTTP adapter, never provider stderr.
    pub(crate) fn code(&self, has_image: bool) -> &'static str {
        if self.no_eligible_cloud_after_loopback && !thread_prompt_interrupted() {
            return "no_eligible_provider";
        }
        match self.error {
            PromptError::InvalidInput(_) => "invalid_request",
            PromptError::ForbiddenModel(_) => "forbidden_model",
            PromptError::QuotaExhausted(_) => "quota_exhausted",
            PromptError::Busy(_) => PROVIDER_BUSY_ERROR_CODE,
            PromptError::Unavailable(_) if has_image => VISION_UNAVAILABLE_CODE,
            PromptError::Unavailable(_) => "prompt_executor_unavailable",
            PromptError::Timeout(_) => "prompt_timeout",
            PromptError::Backend(_) => "prompt_backend_error",
        }
    }
}

impl Admission<'_> {
    /// Freeze settings, policy and telemetry together for selection and every retry.
    pub(crate) fn assemble_and_route(
        self,
        snap: &Snapshot<'_>,
        now: DateTime<Utc>,
    ) -> Result<Route, Denial> {
        if self
            .requested_model
            .as_deref()
            .is_some_and(is_forbidden_model)
        {
            return Err(Denial::Code("forbidden_model"));
        }
        let mut status = snap.status.clone();
        let mut providers = snap.providers.clone();
        if self.tools_required {
            disable_provider_in_map(&mut providers, "bonsai");
        }
        let loaded = self.toggles.map(ToggleStore::load).transpose();
        let unavailable = loaded.is_err();
        let toggles = loaded.ok().flatten();
        if let Some(state) = &toggles {
            crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut status, state);
            crate::runtime::overlay_persisted_pacing_modes(&mut status, &Value::Null, Some(state));
        } else if unavailable && let Some(map) = status.as_object_mut() {
            map.insert(
                "pre_reset_burn_settings_unavailable".into(),
                Value::Bool(true),
            );
        }
        let mut policy = AutoRoutePolicy::from_stores(
            self.auto_policy,
            self.provider_eval,
            self.prompt,
            self.touched_paths,
            now,
        );
        apply_pacing_holds_to_policy(&mut policy, &status, &providers, toggles.as_ref());
        let cloud_risk = if policy.is_high_risk {
            RiskLevel::High
        } else {
            RiskLevel::Medium
        };
        let local_auto_fallback = !self.tools_required
            && self
                .executor
                .is_some_and(PromptExecutor::supports_local_auto_fallback);
        let mut ctx = AutoFallbackContext {
            status,
            providers,
            policy,
            cloud_risk,
            has_image: self.has_image,
            local_auto_fallback,
            requested_model: self.requested_model,
            task_rule: None,
            toggles,
            now,
        };
        let mut effort = None;
        let (provider, model) = if ctx.has_image {
            select_vision_candidate_from_map(
                &ctx.status,
                &ctx.providers,
                self.executor,
                cloud_risk,
                ctx.toggles.as_ref(),
                now,
            )
            .map_err(Denial::Vision)?
        } else if ctx.requested_model.is_none() && self.toggles.is_some() {
            if ctx
                .policy
                .matched_rules
                .iter()
                .any(|r| r == "auto_policy_unavailable")
            {
                return Err(Denial::Code("auto_policy_unavailable"));
            }
            let state = ctx
                .toggles
                .as_ref()
                .ok_or(Denial::Code("auto_routing_unavailable"))?;
            let rule = resolve_rule(
                &state.auto_routing_rules,
                self.prompt,
                self.touched_paths,
                ctx.policy.is_high_risk,
            );
            let route = select_task_route(
                &Snapshot {
                    status: &ctx.status,
                    providers: &ctx.providers,
                },
                &rule,
                Some(&ctx.policy),
                now,
            )
            .map_err(Denial::Code)?;
            ctx.policy.task_routing_applied = true;
            ctx.task_rule = Some(rule);
            effort = Some(route.effort.as_str().to_owned());
            (route.provider, Some(route.model))
        } else {
            select_text(&ctx, self.tools_required, self.orchestrator).map_err(Denial::Code)?
        };
        if model.as_deref().is_some_and(is_forbidden_model) {
            return Err(Denial::Code("forbidden_model"));
        }
        Ok(Route {
            provider,
            model,
            effort,
            fallback: ctx,
        })
    }
}

fn select_text(
    ctx: &AutoFallbackContext,
    tools_required: bool,
    orchestrator: bool,
) -> Result<(String, Option<String>), &'static str> {
    let policy = &ctx.policy;
    let inferred = ctx
        .requested_model
        .as_deref()
        .and_then(infer_provider_from_model);
    if let Some(p) = inferred {
        let local = is_local_provider(p) || p == "colab";
        let disabled = SCHEDULE_TOOL_CAPABLE_PROVIDERS.into_iter().any(|kind| {
            provider_aliases(kind).contains(&p)
                && crate::dispatch_eval::provider_is_disabled(&ctx.providers, kind)
        });
        if !disabled
            && policy.allows_endpoint(p)
            && !endpoint_is_held(&ctx.status, &ctx.providers, ctx.toggles.as_ref(), p)
            && (!local
                || (!tools_required
                    && !policy.is_high_risk
                    && policy.is_candidate_capable(
                        p,
                        ctx.requested_model.as_deref().unwrap_or_default(),
                    )))
        {
            // Preserve model affinity only if its provider passes normal admission.
            let mut candidates = ctx.providers.clone();
            for kind in SCHEDULE_TOOL_CAPABLE_PROVIDERS {
                if !provider_aliases(kind).contains(&p) {
                    disable_provider_in_map(&mut candidates, kind.as_str());
                }
            }
            if local
                || select_cloud_candidate(
                    &ctx.status,
                    &candidates,
                    ctx.cloud_risk,
                    Some(policy),
                    ctx.toggles.as_ref(),
                    true,
                    ctx.now,
                )
                .is_ok()
            {
                return Ok((p.to_owned(), ctx.requested_model.clone()));
            }
        }
    }
    if !policy.is_high_risk
        && ctx.local_auto_fallback
        && (policy.allows_tier(AutoRouteTier::Local) || policy.allows_tier(AutoRouteTier::Colab))
    {
        return Ok((
            "auto".into(),
            ctx.requested_model.clone().filter(|_| inferred.is_none()),
        ));
    }
    if !policy.allows_tier(AutoRouteTier::Cloud) {
        return Err("no_eligible_provider");
    }
    match select_cloud_candidate(
        &ctx.status,
        &ctx.providers,
        ctx.cloud_risk,
        Some(policy),
        ctx.toggles.as_ref(),
        tools_required || policy.is_high_risk,
        ctx.now,
    ) {
        Ok((p, m)) => Ok((
            p,
            ctx.requested_model
                .clone()
                .filter(|_| inferred.is_none() && !policy.is_high_risk)
                .or(m),
        )),
        Err("no_eligible_provider") if orchestrator => {
            // Orchestrators can use a held CLI, never a disabled or policy-denied one.
            let request = DispatchEvalRequest {
                task_kind: TaskKind::Implementation,
                risk_level: ctx.cloud_risk,
                scope_size: Some(ScopeSize::Medium),
                author_provider: None,
                touched_paths: None,
            };
            evaluate_at(&request, &ctx.status, &ctx.providers, None, ctx.now)
                .considered_providers
                .into_iter()
                .find(|c| {
                    SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&c.provider)
                        && policy.allows_endpoint(c.provider.as_str())
                        && matches!(
                            c.reason.as_str(),
                            "provider_pacing_hold" | "hard_cap" | "session_review_reserve"
                        )
                })
                .and_then(|c| {
                    Some((
                        c.provider.as_str().to_owned(),
                        Some(c.model.filter(|m| !is_forbidden_model(m))?),
                    ))
                })
                .ok_or("no_eligible_provider")
        }
        Err(code) => Err(code),
    }
}
