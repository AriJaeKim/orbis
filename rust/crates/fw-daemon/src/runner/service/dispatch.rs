use crate::runner::PermissionModeExt;
use super::super::command::build_command_plan_with_effort;
use super::super::completion::truncate_at_char_boundary;
use super::super::{
    CommandPlan, CompletionEvent, MAX_PROMPT_BYTES, PermissionMode,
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

/// Takes the permanent, replicated launch reservation. It calls other computers, so it runs
/// without the creation lock, after every local check and before the worker starts.
pub(crate) type LaunchReservation<'a> = &'a mut dyn FnMut() -> Result<(), ServiceError>;

/// The first two callbacks run under the creation lock before the write. The flag is set only
/// after the write succeeds.
type RefillDispatch<'a> = (RefillAdmission<'a>, PromptApproval<'a>, LaunchReservation<'a>, &'a mut bool);

/// The lineage, batch and checks that apply while one run is saved.
struct PersistContext<'a, 'r, 'p> {
    lineage: Option<DelegateLineage>,
    batch: Option<&'a DelegateBatch>,
    refill_admission: Option<RefillAdmission<'r>>,
    prompt_approval: Option<(&'a str, PromptApproval<'r>)>,
    pre_persist: Option<PrePersistCheck<'p>>,
    now: DateTime<Utc>,
}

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
    fn persist_delegate(
        &self,
        mut input: NewDelegate,
        context: PersistContext<'_, '_, '_>,
    ) -> Result<DelegateRun, ServiceError> {
        let PersistContext {
            lineage,
            batch,
            refill_admission,
            prompt_approval,
            mut pre_persist,
            now,
        } = context;
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        if !self.inbox.available() {
            return Err(ServiceError::Unavailable("completion_outbox_unavailable"));
        }
        // Both local and subprocess delegates pass here. Count Starting as occupied
        // under the same lock as creation, across parents and independent of fan-out.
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

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is a separate optional launch input"
    )]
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
                self.loopback_executor.as_ref()?.delegate_endpoint(&input.provider, (input.model != "auto").then_some(input.model.as_str()), |_| true)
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
        let run = self.persist_delegate(input, PersistContext {
            lineage,
            batch: batch.as_ref(),
            refill_admission: None,
            prompt_approval: None,
            pre_persist: None,
            now,
        })?;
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
        let parent = fw_core::trace_context::current();
        let guard = self.read_store()
            .and_then(|store| store.record_launch_intent(&run.id).map_err(ServiceError::from))
            .and_then(|()| sink.guard_launch(
                &run.id, &run.parent_thread_id, &run.provider, PermissionMode::ReadOnly,
            ));
        let worker = guard.map_err(std::io::Error::other).and_then(|guard| std::thread::Builder::new()
            .name("loopback-delegate".into())
            .spawn(move || {
                use fw_core::trace_context::{Hop, Span};
                let mut trace = Span::start(Hop::Delegate, parent);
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
                trace.set_success(matches!(&result, Ok(Ok(output)) if !output.reply.trim().is_empty()));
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
                self.emit_launch_failure(&run, unavailable, now);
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

    /// Like [`Self::create_delegate`], attaching an explicit scheduling `priority`
    /// (higher = more urgent) used for preemption victim selection and Gittins shielding.
    pub fn create_delegate_with_priority(
        &self,
        input: StartDelegateRequest,
        priority: i32,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan), ServiceError> {
        self.start_delegate_with_priority(input, None, None, None, None, Some(priority), now)
            .map(|(run, plan, _)| (run, plan))
    }

    pub(crate) fn create_refill_delegate(
        &self,
        input: StartDelegateRequest,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        mut approve_prompt: impl FnMut(&str, &crate::toggles::ToggleState) -> bool,
        admit: RefillAdmission<'_>,
        reserve: LaunchReservation<'_>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan), RefillFailure> {
        let mut persisted = false;
        self.start_delegate_with_priority(
            input,
            None,
            effort,
            None,
            Some((admit, &mut approve_prompt, reserve, &mut persisted)),
            None,
            now,
        )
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
        self.start_delegate_with_priority(input, isolation, effort, batch, None, None, now)
    }

    pub(crate) fn ml_isolation_enabled(&self) -> bool {
        self.store
            .lock()
            .ok()
            .is_none_or(|store| crate::toggles::ml_isolation_enabled(store.state_dir()))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is a separate optional launch input"
    )]
    fn start_delegate_with_priority(
        &self,
        mut input: StartDelegateRequest,
        isolation: Option<WorktreeIsolation>,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        batch: Option<DelegateBatch>,
        refill: Option<RefillDispatch<'_>>,
        priority: Option<i32>,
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
        self.create_prepared_delegate_checked(
            input,
            None,
            isolation,
            effort,
            batch,
            refill,
            None,
            Some(ml_isolation),
            priority,
            now,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is a separate optional launch input"
    )]
    pub(crate) fn create_prepared_delegate_with_priority(
        &self,
        input: StartDelegateRequest,
        lineage: Option<DelegateLineage>,
        isolation: Option<WorktreeIsolation>,
        effort: Option<crate::dispatch_eval::EffortLevel>,
        batch: Option<DelegateBatch>,
        refill: Option<RefillDispatch<'_>>,
        ml_isolation: Option<bool>,
        priority: Option<i32>,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, CommandPlan, Option<ProvisionedWorktree>), ServiceError> {
        self.create_prepared_delegate_checked(
            input,
            lineage,
            isolation,
            effort,
            batch,
            refill,
            None,
            ml_isolation,
            priority,
            now,
        )
    }
}

include!("dispatch/preparation.rs");
