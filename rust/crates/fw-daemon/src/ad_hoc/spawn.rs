impl AdHocStore {
    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is a separate optional store or request field"
    )]
    fn spawn_tracked(
        &self,
        req: AdHocCreateRequest,
        snap: &Snapshot<'_>,
        config: Option<&WebHostConfig>,
        auto_policy: Option<&AutoPolicyStore>,
        provider_eval: Option<&ProviderEvalStore>,
        now: DateTime<Utc>,
        mutated: &mut bool,
    ) -> Result<AdHocThreadRecord, AdHocError> {
        if crate::estop::active(self.state_dir()) {
            return Err(AdHocError::ManagedPolicy(503, crate::estop::BLOCKED));
        }
        let project = validate_spawn_input(&req)?;
        let mut prompt = req.prompt;

        let requested_model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
            .map(str::to_owned);
        if let Some(ref model) = requested_model {
            if !valid_meta_token(model) {
                return Err(AdHocError::InvalidInput("invalid_model"));
            }
            if is_forbidden_model(model) {
                return Err(AdHocError::ForbiddenModel);
            }
        }

        let effort = match req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let norm = raw.to_ascii_lowercase();
                if !valid_effort(&norm) {
                    return Err(AdHocError::InvalidInput("invalid_effort"));
                }
                if norm == "auto" { None } else { Some(norm) }
            }
            None => None,
        };

        let raw_provider = req
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(ref p) = raw_provider
            && !valid_meta_token(p)
        {
            return Err(AdHocError::InvalidInput("invalid_provider"));
        }

        let prompt_id = match req
            .prompt_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                if !validate_adhoc_id(raw) {
                    return Err(AdHocError::InvalidInput("invalid_prompt_id"));
                }
                raw.to_owned()
            }
            None => {
                let n = nonce().map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
                format!("adhoc_p_{n}")
            }
        };

        let device_tier_override = match req
            .device_tier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match DeviceTier::parse(raw) {
                Some(tier) => Some(tier),
                None => return Err(AdHocError::InvalidInput("invalid_device_tier")),
            },
            None => None,
        };

        let mode = match req
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                if !valid_meta_token(raw) {
                    return Err(AdHocError::InvalidInput("invalid_mode"));
                }
                Some(raw.to_owned())
            }
            None => None,
        };

        let Some(executor) = config.and_then(|cfg| cfg.prompt_executor.clone()) else {
            return Err(AdHocError::ExecutorUnavailable);
        };
        let trace_store: Option<Arc<PromptTraceStore>> =
            config.map(|cfg| Arc::clone(&cfg.prompt_trace_store));
        let dynamic_rag: Option<Arc<DynamicRagStage>> =
            config.and_then(|cfg| cfg.dynamic_rag.clone());

        let prompt_preview = bound_redacted(&prompt, MAX_ADHOC_PREVIEW_CHARS);
        let frozen = config.and_then(|cfg| cfg.frozen_context.as_ref());
        let mut core = crate::frozen_context::Core::load(frozen, project.as_deref())
            .map_err(AdHocError::InvalidInput)?;
        let original_len = prompt.len();
        let memory = config.filter(|cfg|cfg.authenticated_user && !cfg.demo_mode)
            .and(frozen).and_then(|store|crate::project_memory::routine::Capture::parse(
                Some(&store.source.0),&prompt,project.as_deref(),None));
        let packet_store=frozen.cloned();
        if frozen.is_some() {
            core.classify(&mut prompt);
        } else {
            executor.append_project_rules(project.as_deref(), &mut prompt);
        }
        if prompt.len() > MAX_ADHOC_PROMPT_BYTES {
            return Err(AdHocError::InvalidInput("prompt_too_large"));
        }
        let is_auto = matches!(raw_provider.as_deref(), None | Some("auto"));
        let has_image = req.attachments.iter().any(is_image_attachment);
        let local_auto_fallback = executor.supports_local_auto_fallback();
        let toggle_state = config
            .and_then(|cfg| cfg.task_routing_toggles.as_ref())
            .map(|store| store.load())
            .transpose();
        if is_auto && toggle_state.is_err() {
            return Err(AdHocError::NoEligibleProvider);
        }
        let toggle_state = toggle_state.ok().flatten();
        let pacing_status = match &toggle_state {
            Some(state) if is_auto => std::borrow::Cow::Owned(std::sync::Arc::new(
                crate::dispatch_eval::usage::routing_status(snap.status, state),
            )),
            _ => std::borrow::Cow::Borrowed(snap.status),
        };
        let providers = snap.providers;
        let snap = &Snapshot { status: &pacing_status, providers };
        let managed = crate::managed::load(config)
            .map_err(|_| AdHocError::ManagedPolicy(503, crate::managed::UNAVAILABLE))?;
        let mut auto_route_policy = if is_auto {
            let mut policy = AutoRoutePolicy::from_stores(
                auto_policy,
                provider_eval,
                &prompt,
                &req.touched_paths,
                now,
            );
            if config.is_some_and(|cfg| cfg.task_routing_toggles.is_some()) || toggle_state.is_some() {
                policy.sync_ml_isolation(toggle_state.as_ref());
            }
            policy.managed = managed.clone();
            apply_pacing_holds_to_policy(
                &mut policy,
                snap.status,
                snap.providers,
                toggle_state.as_ref(),
            );
            Some(policy)
        } else {
            None
        };

        let cloud_risk = if auto_route_policy
            .as_ref()
            .is_some_and(|policy| policy.is_high_risk)
        {
            RiskLevel::High
        } else {
            RiskLevel::Medium
        };

        let (configured_route, configured_rule) = if let Some(policy) = auto_route_policy.as_mut()
            && requested_model.is_none()
            && !has_image
        {
            match configured_task_route_with_rule(
                config,
                toggle_state.as_ref(),
                policy,
                &prompt,
                &req.touched_paths,
                snap,
                now,
            ) {
                Ok(Some((route, rule))) => {
                    policy.task_routing_applied = true;
                    (Some(route), Some(rule))
                }
                Ok(None) => (None, None),
                Err(_) => return Err(AdHocError::NoEligibleProvider),
            }
        } else {
            (None, None)
        };
        let explicit_effort = effort.is_some();
        let mut effort = effort.or_else(|| {
            configured_route
                .as_ref()
                .map(|route| route.effort.as_str().to_owned())
        });
        let (provider, resolved_model) = if is_auto && has_image {
            let route = select_vision_candidate_from_map(
                snap.status,
                snap.providers,
                Some(executor.as_ref()),
                auto_route_policy.as_ref().expect("auto image policy"),
                cloud_risk,
                toggle_state.as_ref(),
                now,
            )
            .map_err(AdHocError::Vision)?;
            effort.get_or_insert_with(|| route.effort.as_str().to_owned());
            (route.provider, Some(route.model))
        } else if let Some(route) = configured_route {
            (route.provider, Some(route.model))
        } else if is_auto {
            let policy = auto_route_policy
                .as_ref()
                .expect("auto_route_policy initialized for auto");
            if policy.is_high_risk {
                match select_cloud_candidate(
                    snap.status,
                    snap.providers,
                    RiskLevel::High,
                    Some(policy),
                    toggle_state.as_ref(),
                    true,
                    now,
                ) {
                    Ok(route) => {
                        if requested_model.is_none() && effort.is_none() {
                            effort = Some(route.effort.as_str().to_owned());
                        }
                        (route.provider.as_str().to_owned(), requested_model.clone().or(Some(route.model)))
                    }
                    Err("forbidden_model") => return Err(AdHocError::ForbiddenModel),
                    Err(_) => return Err(AdHocError::NoEligibleProvider),
                }
            } else if local_auto_fallback
                && (policy.allows_tier(AutoRouteTier::Local)
                    || policy.allows_tier(AutoRouteTier::Colab))
            {
                ("auto".to_owned(), requested_model.clone())
            } else if policy.allows_tier(AutoRouteTier::Cloud) {
                match select_cloud_candidate(
                    snap.status,
                    snap.providers,
                    RiskLevel::Medium,
                    Some(policy),
                    toggle_state.as_ref(),
                    false,
                    now,
                ) {
                    Ok(route) => {
                        if requested_model.is_none() && effort.is_none() {
                            effort = Some(route.effort.as_str().to_owned());
                        }
                        (route.provider.as_str().to_owned(), requested_model.clone().or(Some(route.model)))
                    }
                    Err("forbidden_model") => return Err(AdHocError::ForbiddenModel),
                    Err(_) => return Err(AdHocError::NoEligibleProvider),
                }
            } else {
                return Err(AdHocError::NoEligibleProvider);
            }
        } else {
            (
                raw_provider.unwrap_or_else(|| "auto".to_owned()),
                requested_model.clone(),
            )
        };

        if explicit_effort
            && let (Some(model), Some(level)) = (resolved_model.as_deref(), effort.as_deref())
            && crate::web_host_routes::supported_thread_effort(
                Some(level), Some(model), &provider, snap.providers,
            ).is_none()
        {
            return Err(AdHocError::InvalidInput("invalid_effort"));
        }
        if let Some(ref model) = resolved_model
            && is_forbidden_model(model)
        {
            return Err(AdHocError::ForbiddenModel);
        }

        if provider != "auto" && !crate::managed::allows(managed.as_ref(), &provider) {
            return Err(AdHocError::ManagedPolicy(403, crate::managed::DENIED));
        }
        if has_image && !is_vision_provider(&provider) {
            return Err(AdHocError::Vision(vision_unavailable()));
        }
        let category = auto_route_policy.as_ref().map(|policy| policy.category.clone());
        let is_high_risk = auto_route_policy.as_ref().is_some_and(|policy| policy.is_high_risk);
        let route = if let Some(policy) = auto_route_policy {
            DetachedRoute::Auto(Box::new(AutoFallbackContext {
                restore: None,
                scheduled_auto: false,
                status: pacing_status.into_owned(),
                providers: providers.clone(),
                policy,
                cloud_risk,
                has_image,
                local_auto_fallback,
                requested_model,
                task_rule: configured_rule,
                toggles: toggle_state,
                now, thread_effort: None,
            }))
        } else {
            let mut explicit = AutoRoutePolicy::default();
            explicit.sync_ml_isolation(toggle_state.as_ref());
            explicit.set_task_context(&prompt, &req.touched_paths);
            if let Some(code) = explicit.explicit_ml_exclusion(&provider, resolved_model.as_deref()) {
                return Err(AdHocError::ManagedPolicy(409, code));
            }
            DetachedRoute::Explicit(Box::new(explicit))
        };
        let tier = if is_high_risk { crate::auto_task_routing::TaskTier::Deep }
            else { crate::auto_task_routing::TaskTier::Standard };
        let effort = crate::dispatch_eval::effort_matrix::explicit_gemini_effort(resolved_model.as_deref(), effort, tier);
        let mut worker_guard = self.try_reserve_worker_slot()?;
        let (attachments, mut uploads) = stage_prompt_attachments(
            req.attachments,
            config.and_then(|cfg| cfg.uploads_dir.as_deref()),
            now,
        ).map_err(AdHocError::Attachment)?;
        let n = nonce().map_err(|e| AdHocError::StoreUnavailable(e.to_string()))?;
        let thread_id = format!("adhoc_{n}");
        // Tracked before the record is persisted so a concurrent read never fails it as orphaned.
        worker_guard.track(&thread_id);
        let now_ms = now.timestamp_millis();
        let record = AdHocThreadRecord {
            id: thread_id.clone(),
            prompt_id: prompt_id.clone(),
            prompt_preview,
            project: project.clone(),
            provider: provider.clone(),
            model: resolved_model.clone(),
            effort: effort.clone(),
            status: AdHocStatus::Running,
            reply: None,
            error: None,
            category: category.clone(),
            is_high_risk,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            finished_at_ms: None,
            duration_ms: None,
        };
        self.insert_running(record.clone())?;
        *mutated = true;

        let rag_category = match category {
            Some(category) => category,
            None => auto_policy
                .and_then(|store| store.load().ok())
                .unwrap_or_default()
                .classify_prompt(&prompt, &req.touched_paths)
                .suggested_category,
        };
        let touched_paths = req.touched_paths;
        let rag_auto_inject = req.rag_auto_inject;

        if frozen.is_some() {
            prompt.truncate(original_len);
        }
        let resolved_req = ResolvedPromptRequest {
            prompt,
            provider,
            model: resolved_model,
            effort,
            project,
            attachments,
            history: Vec::new(),
            prompt_id: Some(prompt_id),
            permission_mode: None,
            agy_mode: crate::web_host_routes::HeadlessMode::resolve(
                mode.as_deref(), false, managed.as_ref().and_then(|p| p.limits.max_runtime_mode),
            )
            .limit(req.thread_limit.unwrap_or(crate::runner::PermissionMode::FullAccess)),
        };

        let store_clone = self.clone();
        let spawn_result = thread::Builder::new()
            .name(ADHOC_WORKER_THREAD_NAME.to_owned())
            .spawn(crate::runtime::interrupt::inherit(move || {
                let _guard = worker_guard;
                let started = Instant::now();
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let mut worker_req = resolved_req;
                    let rag_input = RagRouteInput {
                        prompt: &worker_req.prompt,
                        category: Some(rag_category.as_str()),
                        touched_paths: &touched_paths,
                        project: worker_req.project.as_deref(),
                        mode: mode.as_deref(),
                        device_tier_override,
                        rag_auto_inject_override: rag_auto_inject,
                        has_inline_file_context: !worker_req.attachments.is_empty(),
                    };
                    let stage = dynamic_rag.unwrap_or_default();
                    let mut prompt = worker_req.prompt.clone();
                    append_workspace_grounding(&mut prompt, worker_req.project.as_deref());
                    let rag_result = stage.execute_turn_until(&rag_input, &prompt, &worker_req.history, &|| false);
                    let raw=std::mem::replace(&mut worker_req.prompt,rag_result.prompt);
                    if let Some(store)=packet_store {
                        crate::web_host_routes::routine::assemble(
                            &store, &mut core, &mut worker_req, &raw, Some(&thread_id),
                        ).map_err(|_|PromptError::InvalidInput("protected_context_too_large".into()))?;
                    }
                    core.attach(&mut worker_req, Some(&thread_id), String::new(), false);
                    if let (Some(pid), Some(store)) =
                        (worker_req.prompt_id.as_deref(), trace_store.as_deref())
                    {
                        store.record_rag_stage(pid, rag_result.trace);
                    }
                    run_detached_worker(
                        executor.as_ref(),
                        &worker_req,
                        trace_store.as_deref(),
                        route,
                        &mut || {
                            if let Some(pref)=memory.as_ref() && pref.save(now_ms,None).is_err() {
                                eprintln!("routine memory unavailable");
                            }
                            uploads.commit();
                        },
                    )
                }));
                if let Some(pref)=memory.as_ref() && pref.complete().is_err() {
                    eprintln!("routine archive unavailable");
                }
                drop(uploads);
                let elapsed_ms =
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                match outcome {
                    Ok(Ok(out)) => {
                        if is_forbidden_model(&out.model) {
                            store_clone.finalize_record(
                                &thread_id,
                                AdHocStatus::Failed,
                                Some(out.provider),
                                None,
                                None,
                                Some("forbidden_model".to_owned()),
                                elapsed_ms,
                            );
                        } else {
                            store_clone.finalize_record(
                                &thread_id,
                                AdHocStatus::Completed,
                                Some(out.provider),
                                Some(out.model),
                                Some(out.reply),
                                None,
                                out.latency_ms.unwrap_or(elapsed_ms),
                            );
                        }
                    }
                    Ok(Err(err)) => {
                        store_clone.finalize_record(
                            &thread_id,
                            AdHocStatus::Failed,
                            None,
                            None,
                            None,
                            Some(err.to_string()),
                            elapsed_ms,
                        );
                    }
                    Err(_) => {
                        store_clone.finalize_record(
                            &thread_id,
                            AdHocStatus::Failed,
                            None,
                            None,
                            None,
                            Some(ADHOC_PANIC_ERROR.to_owned()),
                            elapsed_ms,
                        );
                    }
                }
            }));

        if let Err(err) = spawn_result {
            self.finalize_record(
                &record.id,
                AdHocStatus::Failed,
                None,
                None,
                None,
                Some(format!("spawn_failed: {err}")),
                0,
            );
            return Err(AdHocError::StoreUnavailable(format!(
                "failed to spawn ad-hoc worker: {err}"
            )));
        }

        Ok(record)
    }
}

enum DetachedRoute {
    Auto(Box<AutoFallbackContext>),
    Explicit(Box<AutoRoutePolicy>),
}
