/// On-disk thread body without `clear_events`, keeping thread files readable by
/// older `#[serde(deny_unknown_fields)]` parsers on rollback.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredThreadBody {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pending_title: bool,
    pub(super) id: String,
    pub(super) title: String,
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    pub(super) messages: Vec<ThreadMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) role: Option<String>,
}

impl From<&ThreadRecord> for StoredThreadBody {
    fn from(thread: &ThreadRecord) -> Self {
        Self {
            pending_title: thread.pending_title,
            id: thread.id.clone(),
            title: thread.title.clone(),
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            created_at: thread.created_at.clone(),
            updated_at: thread.updated_at.clone(),
            messages: thread.messages.clone(),
            project_id: thread.project_id.clone(),
            role: thread.role.clone(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredThread {
    pub(super) schema_version: u8,
    pub(super) thread: StoredThreadBody,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) message_count: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredPermissionCeiling {
    pub(super) schema_version: u8,
    pub(super) permission_ceiling: String,
    /// Set when a user chose `supervised`, which is also the value every new thread
    /// starts with. Other values can only come from a choice, so they need no marker.
    /// Rollback note: older builds enforce `deny_unknown_fields` on this file, so threads
    /// explicitly set to `supervised` fail closed until re-selected after rolling back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) user_selected: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredClearEvents {
    pub(super) schema_version: u8,
    pub(super) thread_id: String,
    pub(super) clear_events: Vec<ThreadClearEvent>,
}

/// Durable request to cancel a delegate, written before any process is signalled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelIntent {
    pub cancel_requested_at: String,
    pub reason: String,
}

/// On-disk legacy-compatible delegate states (matching base `bb4a0497`).
/// `DelegateState::Continued` is stored on disk as `Blocked` with envelope `continued: true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StoredDelegateState {
    Starting,
    Working,
    Completed,
    Blocked,
    NoChange,
    Failed,
    Cancelled,
}

impl From<DelegateState> for StoredDelegateState {
    fn from(state: DelegateState) -> Self {
        match state {
            DelegateState::Starting => Self::Starting,
            DelegateState::Working => Self::Working,
            DelegateState::Completed => Self::Completed,
            DelegateState::Blocked | DelegateState::Continued => Self::Blocked,
            DelegateState::NoChange => Self::NoChange,
            DelegateState::Failed => Self::Failed,
            DelegateState::Cancelled => Self::Cancelled,
        }
    }
}

impl StoredDelegateState {
    pub(super) fn into_delegate_state(self, continued: bool) -> Result<DelegateState, StoreError> {
        if continued {
            if self != Self::Blocked {
                return Err(StoreError::Corrupt(
                    "continued envelope requires blocked on-disk state".into(),
                ));
            }
            return Ok(DelegateState::Continued);
        }
        Ok(match self {
            Self::Starting => DelegateState::Starting,
            Self::Working => DelegateState::Working,
            Self::Completed => DelegateState::Completed,
            Self::Blocked => DelegateState::Blocked,
            Self::NoChange => DelegateState::NoChange,
            Self::Failed => DelegateState::Failed,
            Self::Cancelled => DelegateState::Cancelled,
        })
    }
}

/// On-disk delegate body matching base `bb4a0497`'s `#[serde(deny_unknown_fields)]`
/// `DelegateRun` (no `checkpoint` field and only legacy `StoredDelegateState` variants)
/// so rollback to an older binary remains readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredDelegateBody {
    pub(super) id: String,
    pub(super) parent_thread_id: String,
    pub(super) provider: String,
    pub(super) model: String,
    #[serde(default)]
    pub(super) worktree: Option<String>,
    pub(super) state: StoredDelegateState,
    #[serde(default)]
    pub(super) summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) started_at: Option<String>,
    pub(super) updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) restart_continuation: Option<crate::restart_continuation::ContinuationPlan>,
    #[serde(default)]
    pub(super) execution_role: ExecutionRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) seat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) root_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent_run_id: Option<String>,
    #[serde(default = "legacy_delegation_depth")]
    pub(super) delegation_depth: u8,
    #[serde(default)]
    pub(super) capability_grant: CapabilityGrant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_packet: Option<TaskPacket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) result_receipt: Option<ResultReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prompt_fingerprint: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct StoredDelegate {
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) pending_delivery: bool,
    /// Only newly queued runs prove that the runner has not yet been called.
    /// Missing on legacy Starting records, where execution is uncertain.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) awaiting_launch: bool,
    /// Positive evidence that the runner never accepted this task. Legacy failures
    /// and failures reported by a running worker must not trigger a second launch.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) failed_to_start: bool,
    // Envelope-level so binaries without these fields still read the run on rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cancel_intent: Option<CancelIntent>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) continued: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) checkpoint: Option<DelegateCheckpoint>,
    pub(super) schema_version: u8,
    pub(super) delegate: StoredDelegateBody,
}

impl StoredDelegate {
    pub(super) fn from_run(
        run: &DelegateRun,
        pending_delivery: bool,
        cancel_intent: Option<CancelIntent>,
    ) -> Self {
        Self {
            pending_delivery,
            awaiting_launch: false,
            failed_to_start: false,
            cancel_intent,
            continued: run.state == DelegateState::Continued,
            checkpoint: run.checkpoint.clone(),
            schema_version: STORE_SCHEMA_VERSION,
            delegate: StoredDelegateBody {
                id: run.id.clone(),
                parent_thread_id: run.parent_thread_id.clone(),
                provider: run.provider.clone(),
                model: run.model.clone(),
                worktree: run.worktree.clone(),
                state: StoredDelegateState::from(run.state),
                summary: run.summary.clone(),
                started_at: run.started_at.clone(),
                updated_at: run.updated_at.clone(),
                restart_continuation: run.restart_continuation.clone(),
                execution_role: run.execution_role,
                seat_id: run.seat_id.clone(),
                root_task_id: run.root_task_id.clone(),
                parent_run_id: run.parent_run_id.clone(),
                delegation_depth: run.delegation_depth,
                capability_grant: run.capability_grant,
                task_packet: run.task_packet.clone(),
                result_receipt: run.result_receipt.clone(),
                prompt_fingerprint: run.prompt_fingerprint.clone(),
            },
        }
    }

    pub(super) fn into_loaded(self) -> Result<LoadedDelegate, StoreError> {
        let state = self.delegate.state.into_delegate_state(self.continued)?;
        let body = self.delegate;
        Ok(LoadedDelegate {
            pending_delivery: self.pending_delivery,
            awaiting_launch: self.awaiting_launch,
            failed_to_start: self.failed_to_start,
            cancel_intent: self.cancel_intent,
            delegate: DelegateRun {
                id: body.id,
                parent_thread_id: body.parent_thread_id,
                provider: body.provider,
                model: body.model,
                worktree: body.worktree,
                state,
                summary: body.summary,
                started_at: body.started_at,
                updated_at: body.updated_at,
                restart_continuation: body.restart_continuation,
                execution_role: body.execution_role,
                seat_id: body.seat_id,
                root_task_id: body.root_task_id,
                parent_run_id: body.parent_run_id,
                delegation_depth: body.delegation_depth,
                capability_grant: body.capability_grant,
                task_packet: body.task_packet,
                result_receipt: body.result_receipt,
                prompt_fingerprint: body.prompt_fingerprint,
                checkpoint: self.checkpoint,
            },
        })
    }
}

/// Decoded delegate envelope projected into memory.
#[derive(Debug)]
pub(super) struct LoadedDelegate {
    pub(super) awaiting_launch: bool,
    pub(super) pending_delivery: bool,
    pub(super) failed_to_start: bool,
    pub(super) cancel_intent: Option<CancelIntent>,
    pub(super) delegate: DelegateRun,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredContextPolicy {
    pub(super) schema_version: u8,
    pub(super) context_policy: ContextPolicy,
}
