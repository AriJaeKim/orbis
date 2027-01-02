impl SessionService {
    #[allow(
        clippy::too_many_arguments,
        reason = "the checkpoint relaunch passes each launch input separately"
    )]
    pub(super) fn create_prepared_delegate_checked(
        &self,
        mut input: StartDelegateRequest,
        lineage: Option<DelegateLineage>,
        isolation: Option<WorktreeIsolation>,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        batch: Option<DelegateBatch>,
        refill: Option<RefillDispatch<'_>>,
        pre_persist: Option<PrePersistCheck<'_>>,
        ml_isolation: Option<bool>,
        incoming_priority: Option<i32>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan, Option<ProvisionedWorktree>), ServiceError> {
        self.check_estop()?;
        let runner = self.require_runner()?;
        if let Some(ref id) = input.id {
            validate_id(id)?;
        }
        validate_id(&input.parent_thread_id)?;
        let schema = requested_schema(input.output_schema.as_ref())?;
        input.prompt = with_contract(input.prompt, schema.as_ref());
        let ml_isolation = ml_isolation.unwrap_or_else(|| self.ml_isolation_enabled());
        let provider =
            validate_delegate_fields(&input.provider, &input.model, &input.prompt, ml_isolation)?;
        self.check_delegate_transport(provider.as_str())?;
        if let Some(ref worktree) = input.worktree {
            let trimmed = worktree.trim();
            if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(ServiceError::InvalidInput(
                    "worktree must be non-empty and free of control characters".into(),
                ));
            }
        }
        let provisioner = match isolation {
            Some(_) if input.worktree.is_some() => {
                return Err(ServiceError::InvalidInput(
                    "worktree and isolation=worktree are mutually exclusive".into(),
                ));
            }
            Some(_) => Some(
                self.worktrees
                    .as_ref()
                    .ok_or(ServiceError::Unavailable("worktree_isolation_unavailable"))?,
            ),
            None => None,
        };
        let permission_mode = self.authorized_delegate_mode(
            &input.parent_thread_id,
            input.permission_mode,
            Some(provider.as_str()),
        )?;

        // Reserve runner capacity BEFORE persisting the delegate record so a 503
        // AtCapacity rejection never consumes the delegate ID or emits a failure wake.
        // If the runner is at capacity and this request carries a higher priority than
        // an unshielded tracked child, yield that victim while holding slot priority
        // until our launch completes.
        let (permit, _preempt_hold) =
            self.reserve_capacity_or_preempt(runner, incoming_priority, now)?;

        let mut provisioned = None;
        if let (Some(provisioner), Some(isolation)) = (provisioner, isolation.as_ref()) {
            let id = match input.id.take() {
                Some(id) => id,
                None => crate::threads::generate_id("del")?,
            };
            {
                let store = self
                    .store
                    .lock()
                    .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
                if store.get_delegate(&id).is_ok() {
                    return Err(ServiceError::Conflict(format!(
                        "delegate {id} already exists"
                    )));
                }
            }
            let branch = format!("fw-delegate/{id}");
            let worktree = provisioner.provision(
                &id,
                &branch,
                isolation.base_branch.as_deref(),
                isolation.repo_path.as_deref(),
            )?;
            input.worktree = Some(worktree.path.clone());
            input.id = Some(id);
            provisioned = Some(worktree);
        }
        let release_provisioned = |provisioned: &Option<ProvisionedWorktree>| {
            if let (Some(provisioner), Some(worktree)) = (self.worktrees.as_ref(), provisioned) {
                let _ = provisioner.release(&worktree.id);
            }
        };

        let (admission, approve_prompt, reserve, persisted) = match refill {
            Some((a, p, r, b)) => (Some(a), Some(p), Some(r), Some(b)),
            None => (None, None, None, None),
        };
        let created = self.persist_delegate(
            NewDelegate {
                id: input.id,
                parent_thread_id: input.parent_thread_id,
                provider: provider.as_str().into(),
                model: input.model,
                worktree: input.worktree,
            },
            PersistContext {
                lineage,
                batch: batch.as_ref(),
                refill_admission: admission,
                prompt_approval: approve_prompt.map(|f| (input.prompt.as_str(), f)),
                pre_persist,
                now,
            },
        );
        let created = match created {
            Ok(created) => created,
            Err(err) => {
                release_provisioned(&provisioned);
                return Err(err);
            }
        };

        if let Some(persisted) = persisted {
            *persisted = true;
        }

        let request = RunRequest {
            run_id: created.id.clone(),
            parent_thread_id: created.parent_thread_id.clone(),
            provider,
            model: created.model.clone(),
            prompt: input.prompt,
            worktree: created.worktree.as_ref().map(PathBuf::from),
            permission_mode,
        };
        let abandon = |error: ServiceError, detail: &str| {
            if let Some(batch) = &batch {
                self.inbox.unregister_batch_member(
                    &created.parent_thread_id,
                    batch,
                    &created.id,
                );
            }
            release_provisioned(&provisioned);
            self.emit_launch_failure(&created, detail, now);
            error
        };
        let mut plan = build_command_plan_with_effort(&request, effort).map_err(|e| {
            let detail = e.to_string();
            abandon(ServiceError::InvalidInput(detail.clone()), &detail)
        })?;
        if reserve.is_none() {
            self.track_checkpoints(&request, effort, created.checkpoint.as_ref(), &mut plan);
            if let Some(priority) = incoming_priority {
                let _ = self.set_run_preemption_context(&request.run_id, priority, None);
            }
        }

        self.launch_prepared(
            Prepared {
                runner: runner.clone(),
                created,
                request,
                plan,
                effort,
                schema,
                permit,
                provisioned,
            },
            reserve,
            now,
        )
    }
}

fn requested_schema(
    schema: Option<&serde_json::Value>,
) -> Result<Option<OutputSchema>, ServiceError> {
    schema
        .map(parse_output_schema)
        .transpose()
        .map_err(|e| ServiceError::InvalidInput(format!("{}: {}", e.code, e.path)))
}

/// A relaunched child inherits a prompt that may already carry the contract.
fn with_contract(prompt: String, schema: Option<&OutputSchema>) -> String {
    match schema {
        Some(schema) if !prompt.contains(append_output_contract("", schema).trim()) => {
            append_output_contract(&prompt, schema)
        }
        _ => prompt,
    }
}

pub(super) fn authorized_mode(
    path: &std::path::Path,
    parent_thread_id: &str,
    requested_mode: Option<PermissionMode>,
    provider: Option<&str>,
    ceiling: String,
) -> Result<PermissionMode, ServiceError> {
    let parent_ceiling = PermissionMode::parse(&ceiling).map_err(|e| {
        ServiceError::InvalidInput(format!("invalid stored parent permission ceiling: {e}"))
    })?;
    // `parent_permission_ceiling` remains for request compatibility, but authority comes
    // from the server-owned parent record so callers cannot raise the ceiling.
    let permission_mode = PermissionMode::enforce_ceiling(requested_mode, Some(parent_ceiling))
        .map_err(|e| ServiceError::InvalidInput(e.to_string()))?;

    if let Some(policy) = delegate_policy(path, provider)?
        && let Some(ceiling) = policy.limits.max_runtime_mode
    {
        let thread_id = parent_thread_id.to_owned();
        let events = [DomainEvent::RunCreated {
            thread_id: thread_id.clone(),
        }];
        let modes = HashMap::from([(
            thread_id,
            permission_mode.dispatch_modes().runtime_mode,
        )]);
        if runtime_mode_ceiling_refusal(ceiling, &events, &modes).is_some() {
            return Err(ServiceError::RuntimeModeCeiling);
        }
    }

    Ok(permission_mode)
}

fn delegate_policy(
    path: &std::path::Path,
    provider: Option<&str>,
) -> Result<Option<ManagedPolicy>, ServiceError> {
    let policy = read_managed_policy_file(path)
        .map_err(|_| ServiceError::Unavailable(crate::managed::UNAVAILABLE))?;
    if provider.is_some_and(|id| !crate::managed::allows(policy.as_ref(), id)) {
        return Err(ServiceError::ManagedProviderDenied);
    }
    Ok(policy)
}

impl super::CoordinatedSink {
    pub(super) fn guard_launch(
        &self,
        id: &str,
        parent: &str,
        provider: &str,
        mode: PermissionMode,
    ) -> Result<crate::runner::LaunchGuard, ServiceError> {
        self.guard_spawn(id, parent, provider, mode, true)
    }

    /// For a second process of a delegate whose first run still holds its live lock.
    pub(super) fn guard_relaunch(
        &self,
        id: &str,
        parent: &str,
        provider: &str,
        mode: PermissionMode,
    ) -> Result<crate::runner::LaunchGuard, ServiceError> {
        self.guard_spawn(id, parent, provider, mode, false)
    }

    fn guard_spawn(
        &self,
        id: &str,
        parent: &str,
        provider: &str,
        mode: PermissionMode,
        first: bool,
    ) -> Result<crate::runner::LaunchGuard, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store poisoned".into()))?;
        if crate::estop::active(store.state_dir()) {
            return Err(ServiceError::Unavailable(crate::estop::BLOCKED));
        }
        // Keep recovery and terminal writes excluded until the OS accepts the spawn.
        let (guard, ceiling) = store.locked_permission_ceiling(parent)?;
        let run = store.get_delegate(id)?;
        let cancel_reasons = self
            .cancel_reasons
            .lock()
            .map_err(|_| ServiceError::Internal("cancel lock poisoned".into()))?;
        let pred_cancelled = if let Some(pred) = run
            .checkpoint
            .as_ref()
            .and_then(|c| c.continued_from.as_deref())
        {
            store.get_delegate(pred)?.state != DelegateState::Continued
                || cancel_reasons.contains_key(pred)
                || store.delegate_cancel_intent(pred)?.is_some()
        } else {
            false
        };
        let launchable =
            run.state == DelegateState::Starting || (!first && run.state == DelegateState::Working);
        if !launchable
            || run.parent_thread_id != parent
            || run.provider != provider
            || cancel_reasons.contains_key(id)
            || store.delegate_cancel_intent(id)?.is_some()
            || pred_cancelled
        {
            return Err(ServiceError::Conflict(
                "delegate no longer launchable".into(),
            ));
        }
        drop(cancel_reasons);
        if authorized_mode(
            &self.managed_policy_path,
            parent,
            Some(mode),
            Some(provider),
            ceiling,
        )? != mode
        {
            return Err(ServiceError::RuntimeModeCeiling);
        }
        let live = if first {
            Some(
                crate::storage::lock(&store.delegate_live_path(id)?)
                    .map_err(crate::threads::StoreError::Io)?
                    .ok_or_else(|| ServiceError::Conflict("delegate already launching".into()))?,
            )
        } else {
            None
        };
        Ok(crate::runner::LaunchGuard {
            _store: guard,
            live,
        })
    }
}
