use super::super::command::build_command_plan_with_effort;
use super::super::completion::truncate_at_char_boundary;
use super::super::{
    CommandPlan, CompletionEvent, CompletionSink, MAX_PROMPT_BYTES, PermissionMode,
    ProvisionedWorktree, RunRequest, ServiceError, StartDelegateRequest, WorktreeIsolation,
    validate_delegate_fields,
};
use super::SessionService;
use super::launch::Prepared;
use fw_core::output_schema::{OutputSchema, append_output_contract, parse_output_schema};
use crate::dispatch_mode_limit::{DomainEvent, runtime_mode_ceiling_refusal};
use crate::threads::{
    DelegateLineage, DelegateRun, DelegateState, MAX_SUMMARY_BYTES, NewDelegate, StoreError,
    validate_id, validate_model,
};
use crate::wake_inbox::{BatchAdmissionError, DelegateBatch};
use chrono::{DateTime, Utc};
use fw_core::managed_policy::{ManagedPolicy, read_managed_policy_file};
use std::collections::HashMap;
use std::path::PathBuf;

type RefillAdmission<'a> = &'a mut dyn FnMut(usize, &crate::toggles::ToggleState) -> Result<(), ServiceError>;
type PromptApproval<'a> = &'a mut dyn FnMut(&str, &crate::toggles::ToggleState) -> bool;
type PrePersistCheck<'a> = &'a mut dyn FnMut(&crate::threads::ThreadStore) -> Result<(), ServiceError>;

/// The callbacks run under the creation lock before the write. The flag is set only after the write succeeds.
type RefillDispatch<'a> = (RefillAdmission<'a>, PromptApproval<'a>, &'a mut bool);

#[derive(Debug)]
pub(crate) struct RefillFailure {
    pub error: ServiceError,
    pub persisted: bool,
}

impl SessionService {
    pub(crate) fn check_stream_limits(
        store: &crate::threads::ThreadStore,
        settings: &crate::toggles::ToggleState,
        target: &str,
        refill_admission: Option<RefillAdmission<'_>>,
    ) -> Result<(), ServiceError> {
        let global = settings.auto_delegation.as_ref()
            .and_then(|d| d.max_streams.parse::<usize>().ok());
        let aliases = crate::web_host_routes::provider_name_aliases(target);
        let matches_provider = |id: &str| id == target || aliases.contains(&id);
        let provider = settings.provider_granularity.iter()
            .filter(|(id, _)| matches_provider(id))
            .filter_map(|(_, prefs)| prefs.stream_limit.flatten())
            .chain(settings.provider_pacing.iter()
                .filter(|(id, _)| matches_provider(id))
                .filter_map(|(_, prefs)| prefs.max_streams.and_then(std::num::NonZeroU64::new)))
            .filter_map(|n| usize::try_from(n.get()).ok())
            .min();
        if global.is_some() || provider.is_some() || refill_admission.is_some() {
            let (mut active, mut matching) = (0, 0);
            let mut blocked = None;
            store.all_delegates(
                || true,
                |run| {
                    if !run.state.is_terminal() {
                        active += 1;
                        matching += usize::from(matches_provider(&run.provider));
                        blocked = global.filter(|&n| active >= n)
                            .or_else(|| provider.filter(|&n| matching >= n));
                    }
                    blocked.is_none()
                },
            )?;
            if let Some(limit) = blocked {
                return Err(ServiceError::Runner(super::super::RunnerError::AtCapacity { limit }));
            }
            // Only a complete scan may supply occupancy to refill admission.
            if let Some(admit) = refill_admission {
                admit(active, settings)?;
            }
        }
        Ok(())
    }

    pub(crate) fn authorized_delegate_mode(
        &self,
        parent_thread_id: &str,
        requested_mode: Option<PermissionMode>,
        provider: Option<&str>,
    ) -> Result<PermissionMode, ServiceError> {
        let parent_ceiling = {
            let store = self
                .store
                .lock()
                .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
            store
                    .permission_ceiling(parent_thread_id)
                    .map_err(|error| match error {
                        StoreError::Corrupt(ref message)
                            if message == "parent permission ceiling is missing" =>
                        {
                            ServiceError::Conflict("parent_ceiling_uninitialized".into())
                        }
                        other => ServiceError::from(other),
                    })?
        };
        authorized_mode(&self.managed_policy_path, parent_thread_id, requested_mode, provider, parent_ceiling)
    }

    pub(crate) fn delegate_policy(&self, provider: Option<&str>) -> Result<Option<ManagedPolicy>, ServiceError> {
        delegate_policy(&self.managed_policy_path, provider)
    }

    /// Persists the run with its verified lineage in one write, before any
    /// worker starts, so a worker never observes default lineage.
    #[allow(clippy::too_many_arguments)]
    fn persist_delegate(
        &self,
        mut input: NewDelegate,
        lineage: Option<DelegateLineage>,
        batch: Option<&DelegateBatch>,
        refill_admission: Option<RefillAdmission<'_>>,
        prompt_approval: Option<(&str, PromptApproval<'_>)>,
        pre_persist: Option<PrePersistCheck<'_>>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        if !self.inbox.available() {
            return Err(ServiceError::Unavailable("completion_outbox_unavailable"));
        }
        // Both local and subprocess delegates pass here. Count Starting as occupied
        // under the same lock as creation, across parents and independent of fan-out.
        let mut pre_persist = pre_persist;
        let persist = |input| {
            store.create_delegate_checked(input, lineage, now, |provider| {
                if let Some(check) = pre_persist.as_mut() {
                    check(&store)?;
                }
                let settings = crate::toggles::ToggleStore::new(store.state_dir())
                    .load()
                    .map_err(|_| ServiceError::Unavailable("toggle_store_unavailable"))?;
                Self::check_stream_limits(&store, &settings, provider, refill_admission)?;
                if let Some((prompt, approve)) = prompt_approval
                    && !approve(prompt, &settings)
                {
                    return Err(ServiceError::Unavailable("refill_requires_approval"));
                }
                Ok(())
            })
        };
        let Some(batch) = batch else {
            return persist(input);
        };
        let id = match input.id.take() {
            Some(id) => id,
            None => crate::threads::generate_id("del")?,
        };
        input.id = Some(id.clone());
        let parent = input.parent_thread_id.clone();
        self.inbox
            .register_batch_member(&parent, batch, &id, || persist(input))
            .map_err(|err| match err {
                BatchAdmissionError::AtCapacity => {
                    ServiceError::Unavailable("delegate_batch_at_capacity")
                }
                BatchAdmissionError::Conflict => {
                    ServiceError::Conflict("delegate batch membership conflict".into())
                }
                BatchAdmissionError::Persist(err) => err,
            })
    }

    pub(crate) fn check_estop(&self) -> Result<(), ServiceError> {
        if crate::estop::active(self.read_store()?.state_dir()) {
            return Err(ServiceError::Unavailable(crate::estop::BLOCKED));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_loopback_delegate(
        &self,
        mut input: NewDelegate,
        custom: Option<crate::provider_ingest::CustomProviderRecord>,
        lineage: Option<DelegateLineage>,
        prompt: String,
        output_schema: Option<&serde_json::Value>,
        pinned: Option<(crate::web_host_routes::HarnessPromptExecutor, String)>,
        local_limit: Option<usize>,
        batch: Option<DelegateBatch>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, ServiceError> {
        use crate::web_host_routes::{PromptError, ResolvedPromptRequest, is_forbidden_model};
        self.check_estop()?;
        let unavailable = match input.provider.as_str() {
            "qwen4" => "qwen4_unavailable",
            "colab" => "colab_unavailable",
            "bonsai" => "bonsai_unavailable",
            id if custom.as_ref().is_some_and(|p| p.id == id) => "custom_provider_unavailable",
            _ => {
                return Err(ServiceError::InvalidInput(
                    "invalid loopback provider".into(),
                ));
            }
        };
        let schema = requested_schema(output_schema)?;
        let prompt = with_contract(prompt, schema.as_ref());
        validate_model(&input.model)?;
        if input.worktree.is_some()
            || lineage.as_ref().is_some_and(|l| l.capability_grant != fw_contract::delegation_contract::CapabilityGrant::NONE)
            || is_forbidden_model(&input.model)
            || prompt.trim().is_empty()
            || prompt.len() > MAX_PROMPT_BYTES
            || prompt.contains('\0')
        {
            return Err(ServiceError::InvalidInput(
                "invalid text-only delegate".into(),
            ));
        }
        self.authorized_delegate_mode(&input.parent_thread_id, Some(PermissionMode::ReadOnly), Some(&input.provider))?;
        let endpoint = if custom.is_some() {
            None
        } else {
            let (executor, model) = pinned.or_else(|| {
                self.loopback_executor.as_ref()?.delegate_endpoint(&input.provider)
            }).ok_or(ServiceError::Unavailable(unavailable))?;
            if input.model == "auto" {
                input.model = model;
            }
            let reserved = local_limit
                .filter(|_| matches!(input.provider.as_str(), "qwen4" | "bonsai"))
                .map(|limit| executor.reserve_pinned_local(limit)
                    .ok_or(ServiceError::Unavailable("local_request_limit_reached")))
                .transpose()?;
            Some((executor, reserved))
        };
        let runner = self
            .runner
            .as_ref()
            .ok_or(ServiceError::RunnerUnconfigured)?;
        let permit = runner.reserve_capacity().map_err(ServiceError::Runner)?;
        let request = ResolvedPromptRequest {
            prompt,
            provider: input.provider.clone(),
            model: Some(input.model.clone()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
            agy_mode: Default::default(),
        };
        // Register before the persisted ID can be cancelled. The worker never
        // needs the store lock to interrupt an in-flight socket.
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signals = self.loopback_cancels.clone();
        let mut pending = signals.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let run = self.persist_delegate(input, lineage, batch.as_ref(), None, None, None, now)?;
        pending.insert(run.id.clone(), cancelled.clone());
        drop(pending);
        let sink = self.coordinated_sink();
        let worker_sink = match self.structured_sink(sink.clone(), &run.id, schema, None) {
            Ok(worker_sink) => worker_sink,
            Err(e) => {
                self.loopback_cancels.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&run.id);
                self.emit_launch_failure(&run, "output_schema_store_failed", now);
                return Err(e);
            }
        };
        let mut event = CompletionEvent {
            run_id: run.id.clone(),
            parent_thread_id: run.parent_thread_id.clone(),
            provider: run.provider.clone(),
            model: run.model.clone(),
            state: DelegateState::Failed,
            summary: Some(unavailable.into()),
            emitted_at: now.to_rfc3339(),
            survivors: None,
        };
        let spawn_failure = event.clone();
        let guard = sink.guard_launch(
            &run.id, &run.parent_thread_id, &run.provider, PermissionMode::ReadOnly,
        );
        let worker = guard.map_err(std::io::Error::other).and_then(|guard| std::thread::Builder::new()
            .name("loopback-delegate".into())
            .spawn(move || {
                let _live = guard.live;
                let _permit = permit;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let stopped = || cancelled.load(std::sync::atomic::Ordering::Acquire);
                    if let Some((executor, reserved)) = endpoint {
                        executor.execute_loopback(&request, None, reserved, None, &stopped)
                    } else if let Some(record) = custom.filter(|_| !stopped()) {
                        crate::provider_ingest::runtime::CustomPrompt {
                            record, quote: None, monitor: None,
                        }.execute_cancellable(&request, &mut || {}, &stopped)
                    } else {
                        Err(PromptError::Unavailable("delegate_cancelled".into()))
                    }
                }));
                signals.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&event.run_id);
                if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    // cancel_delegate owns the single terminal event.
                    return;
                }
                let mut reply = None;
                if matches!(result, Ok(Err(PromptError::Timeout(_)))) {
                    event.summary = Some("loopback_timeout".into());
                } else if matches!(result, Ok(Err(PromptError::Backend(_) | PromptError::ProviderOutage(_)))) {
                    event.summary = Some("loopback_backend_error".into());
                } else if matches!(result, Ok(Err(PromptError::InvalidInput(_) | PromptError::ForbiddenModel(_)))) {
                    event.summary = Some("loopback_request_rejected".into());
                } else if matches!(&result, Ok(Err(err)) if !crate::web_host_routes::schedule_can_fail_over(err))
                    || matches!(&result, Ok(Ok(output)) if output.reply.trim().is_empty())
                {
                    event.summary = Some("loopback_response_failed".into());
                } else if result.is_err() {
                    event.summary = Some("loopback_worker_failed".into());
                } else if let Ok(Ok(output)) = result
                    && !output.reply.trim().is_empty()
                {
                    event.state = worker_sink.successful_state(&event.provider, &output.reply);
                    event.summary = Some(
                        truncate_at_char_boundary(&output.reply, MAX_SUMMARY_BYTES)
                            .0
                            .into(),
                    );
                    event.model = crate::harness_api::redact_text(&output.model);
                    reply = Some(output.reply);
                }
                event.emitted_at = Utc::now().to_rfc3339();
                worker_sink.emit_with_reply(event, reply.as_deref());
            }));
        if worker.is_err() {
            self.loopback_cancels.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&run.id);
            if !self.cancellation_pending(&run.id) {
                sink.emit(spawn_failure);
            }
            return Err(ServiceError::Unavailable("delegate_worker_unavailable"));
        }
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        let current = store.get_delegate(&run.id)?;
        if current.state == DelegateState::Starting {
            Ok(store.transition_delegate(&run.id, DelegateState::Working, None, now)?)
        } else {
            Ok(current)
        }
    }

    /// Persist a new delegate run, build its provider [`CommandPlan`], start it on the
    /// configured [`super::AgentRunner`], and wire completion-event delivery for parent wakeups.
    pub fn create_delegate(
        &self,
        input: StartDelegateRequest,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan), ServiceError> {
        self.create_delegate_isolated(input, None, None, None, now)
            .map(|(run, plan, _)| (run, plan))
    }

    pub(crate) fn create_refill_delegate(
        &self,
        input: StartDelegateRequest,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        mut approve_prompt: impl FnMut(&str, &crate::toggles::ToggleState) -> bool,
        admit: RefillAdmission<'_>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan), RefillFailure> {
        let mut persisted = false;
        self.start_delegate(input, None, effort, None, Some((admit, &mut approve_prompt, &mut persisted)), now)
            .map(|(run, plan, _)| (run, plan))
            .map_err(|error| RefillFailure { error, persisted })
    }

    /// Like [`Self::create_delegate`], optionally provisioning a dedicated Git
    /// worktree (`isolation: "worktree"`) whose path becomes the delegate's working directory.
    /// The worktree id equals the delegate id and the branch is `fw-delegate/<id>`. It is
    /// released again when the delegate cannot be persisted or started, and kept after the
    /// run finishes so the parent can review the child's changes.
    pub(crate) fn create_delegate_isolated(
        &self,
        input: StartDelegateRequest,
        isolation: Option<WorktreeIsolation>,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        batch: Option<DelegateBatch>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan, Option<ProvisionedWorktree>), ServiceError> {
        self.start_delegate(input, isolation, effort, batch, None, now)
    }

    pub(crate) fn ml_isolation_enabled(&self) -> bool {
        self.store
            .lock()
            .ok()
            .is_none_or(|store| crate::toggles::ml_isolation_enabled(store.state_dir()))
    }

    #[allow(clippy::too_many_arguments)]
    fn start_delegate(
        &self,
        mut input: StartDelegateRequest,
        isolation: Option<WorktreeIsolation>,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        batch: Option<DelegateBatch>,
        refill: Option<RefillDispatch<'_>>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan, Option<ProvisionedWorktree>), ServiceError> {
        let ml_isolation = self.ml_isolation_enabled();
        validate_delegate_fields(
            &input.provider,
            &input.model,
            &input.prompt,
            ml_isolation,
        )?;
        self.prepare_delegate_prompt(
            &input.parent_thread_id,
            isolation.as_ref(),
            input.worktree.as_deref(),
            &mut input.prompt,
        )?;
        self.create_prepared_delegate(
            input,
            None,
            isolation,
            effort,
            batch,
            refill,
            Some(ml_isolation),
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_prepared_delegate(
        &self,
        input: StartDelegateRequest,
        lineage: Option<DelegateLineage>,
        isolation: Option<WorktreeIsolation>,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        batch: Option<DelegateBatch>,
        refill: Option<RefillDispatch<'_>>,
        ml_isolation: Option<bool>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan, Option<ProvisionedWorktree>), ServiceError> {
        self.create_prepared_delegate_checked(input, lineage, isolation, effort, batch, refill, None, ml_isolation, now)
    }

    #[allow(clippy::too_many_arguments)]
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
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan, Option<ProvisionedWorktree>), ServiceError> {
        self.check_estop()?;
        let Some(runner) = self.runner.as_ref() else {
            return Err(ServiceError::RunnerUnconfigured);
        };
        if let Some(ref id) = input.id {
            validate_id(id)?;
        }
        validate_id(&input.parent_thread_id)?;
        let schema = requested_schema(input.output_schema.as_ref())?;
        input.prompt = with_contract(input.prompt, schema.as_ref());
        let ml_isolation = ml_isolation.unwrap_or_else(|| self.ml_isolation_enabled());
        let provider = validate_delegate_fields(
            &input.provider,
            &input.model,
            &input.prompt,
            ml_isolation,
        )?;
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
        let permission_mode =
            self.authorized_delegate_mode(&input.parent_thread_id, input.permission_mode, Some(provider.as_str()))?;

        // Reserve runner capacity BEFORE persisting the delegate record so a 503
        // AtCapacity rejection never consumes the delegate ID or emits a failure wake.
        let permit = runner.reserve_capacity().map_err(ServiceError::Runner)?;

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

        let refilled = refill.is_some();
        let (admission, approve_prompt, persisted) = match refill {
            Some((a, p, b)) => (Some(a), Some(p), Some(b)),
            None => (None, None, None),
        };
        let created = self.persist_delegate(
            NewDelegate {
                id: input.id,
                parent_thread_id: input.parent_thread_id,
                provider: provider.as_str().into(),
                model: input.model,
                worktree: input.worktree,
            },
            lineage,
            batch.as_ref(),
            admission,
            approve_prompt.map(|f| (input.prompt.as_str(), f)),
            pre_persist,
            now,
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
        let mut plan = match build_command_plan_with_effort(&request, effort) {
            Ok(plan) => plan,
            Err(e) => {
                if let Some(batch) = &batch {
                    self.inbox.unregister_batch_member(&created.parent_thread_id, batch, &created.id);
                }
                release_provisioned(&provisioned);
                self.emit_launch_failure(&created, &e.to_string(), now);
                return Err(ServiceError::InvalidInput(e.to_string()));
            }
        };

        if !refilled {
            self.track_checkpoints(&request, effort, created.checkpoint.as_ref(), &mut plan);
        }

        self.launch_prepared(
            Prepared { runner: runner.clone(), created, request, plan, effort, schema, permit, provisioned, refilled },
            now,
        )
    }
}

fn requested_schema(schema: Option<&serde_json::Value>) -> Result<Option<OutputSchema>, ServiceError> {
    schema.map(parse_output_schema).transpose()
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
            thread_id.clone(),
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
        &self, id: &str, parent: &str, provider: &str, mode: PermissionMode,
    ) -> Result<crate::runner::LaunchGuard, ServiceError> {
        self.guard_spawn(id, parent, provider, mode, true)
    }

    /// For a second process of a delegate whose first run still holds its live lock.
    pub(super) fn guard_relaunch(
        &self, id: &str, parent: &str, provider: &str, mode: PermissionMode,
    ) -> Result<crate::runner::LaunchGuard, ServiceError> {
        self.guard_spawn(id, parent, provider, mode, false)
    }

    fn guard_spawn(
        &self, id: &str, parent: &str, provider: &str, mode: PermissionMode, first: bool,
    ) -> Result<crate::runner::LaunchGuard, ServiceError> {
        let store = self.store.lock().map_err(|_| ServiceError::Internal("store poisoned".into()))?;
        if crate::estop::active(store.state_dir()) {
            return Err(ServiceError::Unavailable(crate::estop::BLOCKED));
        }
        // Keep recovery and terminal writes excluded until the OS accepts the spawn.
        let (guard, ceiling) = store.locked_permission_ceiling(parent)?;
        let run = store.get_delegate(id)?;
        let cancel_reasons = self.cancel_reasons.lock().map_err(|_| ServiceError::Internal("cancel lock poisoned".into()))?;
        let pred_cancelled = if let Some(pred) = run.checkpoint.as_ref().and_then(|c| c.continued_from.as_deref()) {
            store.get_delegate(pred)?.state != DelegateState::Continued
                || cancel_reasons.contains_key(pred)
                || store.delegate_cancel_intent(pred)?.is_some()
        } else {
            false
        };
        let launchable = run.state == DelegateState::Starting
            || (!first && run.state == DelegateState::Working);
        if !launchable || run.parent_thread_id != parent
            || run.provider != provider
            || cancel_reasons.contains_key(id)
            || store.delegate_cancel_intent(id)?.is_some()
            || pred_cancelled
        {
            return Err(ServiceError::Conflict("delegate no longer launchable".into()));
        }
        drop(cancel_reasons);
        if authorized_mode(&self.managed_policy_path, parent, Some(mode), Some(provider), ceiling)? != mode {
            return Err(ServiceError::RuntimeModeCeiling);
        }
        let live = if first {
            Some(crate::storage::lock(&store.delegate_live_path(id)?)
                .map_err(crate::threads::StoreError::Io)?
                .ok_or_else(|| ServiceError::Conflict("delegate already launching".into()))?)
        } else {
            None
        };
        Ok(crate::runner::LaunchGuard { _store: guard, live })
    }
}
