use super::service::SUBSCRIBER_OUTPUT_QUEUE_CAPACITY;
use super::*;
use crate::storage::tests::temp_root;
use crate::threads::{DelegateState, NewThread, ThreadStore};
use crate::wake_inbox::KIND_DELEGATE_COMPLETION;
use chrono::Utc;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

mod cancel_intent;
mod capacity;
mod checkpoint;
mod commands;
mod isolation;
mod lifecycle;
mod policy;
mod restart_launch;
mod scripted;
mod subscribers;

fn sample_request(provider: AgentProvider, model: &str) -> RunRequest {
    RunRequest {
        run_id: "del_001".into(),
        parent_thread_id: "thr_001".into(),
        provider,
        model: model.into(),
        prompt: "Run unit checks".into(),
        worktree: Some(PathBuf::from("/tmp/wt-1")),
        permission_mode: PermissionMode::default(),
    }
}

pub(crate) struct CappedStubRunner {
    inner: StubAgentRunner,
    limit: usize,
    reserved: Arc<Mutex<usize>>,
    owner_id: u64,
}

impl CappedStubRunner {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            inner: StubAgentRunner::new(),
            limit,
            reserved: Arc::new(Mutex::new(0)),
            owner_id: 42,
        }
    }

    pub(crate) fn finish_success(
        &self,
        run_id: &str,
        summary: impl Into<String>,
    ) -> Result<CompletionEvent, RunnerError> {
        self.inner.finish_success(run_id, summary)
    }

    fn active_runs(&self) -> usize {
        self.inner
            .recorded_runs()
            .into_iter()
            .filter(|r| !r.state.is_terminal())
            .count()
    }
}

impl AgentRunner for CappedStubRunner {
    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        let mut reserved = self
            .reserved
            .lock()
            .map_err(|_| RunnerError::ExecutionFailed("lock poisoned".into()))?;
        if self.active_runs() + *reserved >= self.limit {
            return Err(RunnerError::AtCapacity { limit: self.limit });
        }
        *reserved += 1;
        drop(reserved);
        let reserved_arc = Arc::clone(&self.reserved);
        Ok(RunnerPermit::for_owner(self.owner_id, move || {
            if let Ok(mut guard) = reserved_arc.lock() {
                *guard = guard.saturating_sub(1);
            }
        }))
    }

    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        let permit = self.reserve_capacity()?;
        self.start_reserved(request, plan, sink, permit)
    }

    fn start_reserved(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        mut permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
        let taken = {
            let mut reserved = self
                .reserved
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("lock poisoned".into()))?;
            let taken = permit.consume_for_owner(self.owner_id);
            if taken.is_some() {
                *reserved = reserved.saturating_sub(1);
            } else if self.active_runs() + *reserved >= self.limit {
                return Err(RunnerError::AtCapacity { limit: self.limit });
            }
            taken
        };
        drop(taken);
        self.inner.start(request, plan, sink)
    }

    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        self.inner.cancel(run_id)
    }
}

pub(in crate::runner) fn parent_thread(svc: &SessionService, id: &str) {
    svc.create_thread(
        NewThread {
            id: Some(id.into()),
            title: "Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        Utc::now(),
    )
    .unwrap();
}

pub(in crate::runner) fn delegate_request(id: &str, parent: &str) -> StartDelegateRequest {
    StartDelegateRequest {
        id: Some(id.into()),
        parent_thread_id: parent.into(),
        provider: "codex".into(),
        model: "gpt-5.3-codex".into(),
        prompt: "Do the work".into(),
        worktree: None,
        ..Default::default()
    }
}

fn delegate_messages(svc: &SessionService, parent: &str) -> Vec<crate::threads::ThreadMessage> {
    svc.get_thread(parent)
        .unwrap()
        .messages
        .into_iter()
        .filter(|m| m.role == "delegate")
        .collect()
}

/// (worktree id, branch, base ref, repo path) per provision call.
pub(crate) type ProvisionCall = (String, String, Option<String>, Option<String>);

#[derive(Default)]
pub(crate) struct FakeWorktrees {
    pub(crate) provisioned: Mutex<Vec<ProvisionCall>>,
    pub(crate) released: Mutex<Vec<String>>,
    pub(crate) fail: Mutex<Option<ServiceError>>,
}

impl DelegateWorktrees for FakeWorktrees {
    fn provision(
        &self,
        worktree_id: &str,
        branch: &str,
        base_ref: Option<&str>,
        repo_path: Option<&str>,
    ) -> Result<ProvisionedWorktree, ServiceError> {
        if let Some(err) = self.fail.lock().unwrap().take() {
            return Err(err);
        }
        self.provisioned.lock().unwrap().push((
            worktree_id.into(),
            branch.into(),
            base_ref.map(str::to_owned),
            repo_path.map(str::to_owned),
        ));
        Ok(ProvisionedWorktree {
            id: worktree_id.into(),
            path: format!("C:/wt/{worktree_id}"),
            branch: branch.into(),
        })
    }

    fn release(&self, worktree_id: &str) -> Result<(), ServiceError> {
        self.released.lock().unwrap().push(worktree_id.into());
        Ok(())
    }
}
