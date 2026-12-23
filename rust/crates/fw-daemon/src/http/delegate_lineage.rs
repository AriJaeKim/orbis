//! Server-side checks for the delegation contract on `POST /v1/delegates`.
//!
//! The daemon, never the caller, decides a run's role and depth. Every delegate
//! is a worker; a request that names a parent run, in the body or through the
//! `X-FW-Run-Id` header a delegated runner sends, must pass the depth limit and
//! the parent's `delegate` grant. Workers that may not delegate get a 403 with a
//! stable code so they can return a blocked receipt to their owner instead.

use super::{CreateDelegateBody, Response, error};
use crate::{
    runner::{PermissionMode, ServiceError, SessionService},
    threads::{DelegateLineage, DelegateRun, MAX_ID_LEN, validate_id},
};
use fw_contract::delegation_contract::{
    CapabilityGrant, DelegationError, ExecutionRole, MAX_SEAT_ID_BYTES, ORCHESTRATOR_DEPTH,
    check_grant_matches_packet, enforce_delegation_depth, enforce_worker_capabilities,
    validate_task_packet,
};

/// Request header naming the delegated run that sends the request. The runner
/// exports the same id to every worker as `FW_RUN_ID`.
pub(crate) const RUN_ID_HEADER: &str = "x-fw-run-id";

const _: () = assert!(MAX_SEAT_ID_BYTES == MAX_ID_LEN, "seat ids use the daemon id rule");

/// Lineage checked before creation; the root task falls back to the new run id.
pub(super) struct PendingLineage {
    seat_id: Option<String>,
    root_task_id: Option<String>,
    parent_run_id: Option<String>,
    delegation_depth: u8,
    capability_grant: CapabilityGrant,
    task_packet: Option<fw_contract::delegation_contract::TaskPacket>,
}

impl PendingLineage {
    /// Applies the packet's isolation and the grant's write limit to the request
    /// before runtime isolation and permission mode are resolved.
    pub(super) fn enforce_on(&self, input: &mut CreateDelegateBody) -> Result<(), Response> {
        if let Some(packet) = &self.task_packet
            && packet.requires_worktree()
        {
            match input.isolation.as_deref() {
                _ if input.worktree.is_some() => {
                    return Err(error(400, "task_packet_requires_worktree_isolation"));
                }
                None => input.isolation = Some("worktree".into()),
                Some("worktree") => {}
                Some(_) => return Err(error(400, "task_packet_requires_worktree_isolation")),
            }
        }
        let read_only = !self.capability_grant.edit
            || self.task_packet.as_ref().is_some_and(|p| p.is_read_only());
        if read_only {
            input.permission_mode = Some(PermissionMode::ReadOnly);
        }
        Ok(())
    }

    /// The lineage to write with the run's first record.
    pub(super) fn into_lineage(self) -> DelegateLineage {
        DelegateLineage {
            seat_id: self.seat_id,
            root_task_id: self.root_task_id,
            parent_run_id: self.parent_run_id,
            delegation_depth: self.delegation_depth,
            capability_grant: self.capability_grant,
            task_packet: self.task_packet,
            prompt_fingerprint: None,
            checkpoint: None,
        }
    }
}

fn reject(err: &DelegationError) -> Response {
    error(if err.is_forbidden() { 403 } else { 400 }, err.code())
}

/// Validates the caller's lineage claims before any placement work.
/// `caller_run_id` is the `X-FW-Run-Id` header, when the caller sent one.
pub(super) fn resolve(
    svc: &SessionService,
    input: &CreateDelegateBody,
    caller_run_id: Option<&str>,
) -> Result<PendingLineage, Response> {
    if input.execution_role.is_some_and(ExecutionRole::is_orchestrator) {
        return Err(reject(&DelegationError::RoleNotAllowed(ExecutionRole::Orchestrator)));
    }
    if let Some(packet) = &input.task_packet {
        validate_task_packet(packet).map_err(|e| reject(&e))?;
    }
    let packet_grant = input.task_packet.as_ref().map(|p| p.constraints.capabilities);
    let capability_grant = input
        .capability_grant
        .or(packet_grant)
        .unwrap_or(CapabilityGrant::WORKER_DEFAULT);
    check_grant_matches_packet(&capability_grant, input.task_packet.as_ref())
        .map_err(|_| error(400, "capability_grant_mismatch"))?;
    enforce_worker_capabilities(ExecutionRole::Worker, &capability_grant)
        .map_err(|e| reject(&e))?;
    if let Some(seat) = &input.seat_id {
        validate_id(seat).map_err(|_| error(400, "invalid_seat_id"))?;
    }
    if let Some(caller) = caller_run_id {
        validate_id(caller).map_err(|_| error(400, "invalid_caller_run_id"))?;
    }
    // A runner that identifies its run is that run's child request, whether or
    // not the body repeats it, so omitting `parent_run_id` cannot reset depth.
    let parent_ref = match (input.parent_run_id.as_deref(), caller_run_id) {
        (Some(body), Some(header)) if body != header => {
            return Err(error(400, "parent_run_id_mismatch"));
        }
        (body, header) => body.or(header),
    };
    let packet_root = input.task_packet.as_ref().map(|p| p.task_id.clone());
    let Some(parent_id) = parent_ref else {
        return Ok(PendingLineage {
            seat_id: input.seat_id.clone(),
            root_task_id: packet_root,
            parent_run_id: None,
            delegation_depth: enforce_delegation_depth(ORCHESTRATOR_DEPTH)
                .map_err(|e| reject(&e))?,
            capability_grant,
            task_packet: input.task_packet.clone(),
        });
    };
    validate_id(parent_id).map_err(|_| error(400, "invalid_parent_run_id"))?;
    let parent: DelegateRun = match svc.get_delegate(parent_id) {
        Ok(parent) => parent,
        Err(ServiceError::NotFound(_)) => return Err(error(400, "unknown_parent_run")),
        Err(err) => return Err(super::map_service_error(err)),
    };
    let delegation_depth =
        enforce_delegation_depth(parent.delegation_depth).map_err(|e| reject(&e))?;
    if !parent.capability_grant.delegate {
        return Err(reject(&DelegationError::CapabilityNotAllowed("delegate")));
    }
    if parent.parent_thread_id != input.parent_thread_id {
        return Err(error(400, "parent_run_thread_mismatch"));
    }
    Ok(PendingLineage {
        seat_id: input.seat_id.clone(),
        root_task_id: parent.root_task_id.or(packet_root),
        parent_run_id: Some(parent.id),
        delegation_depth,
        capability_grant,
        task_packet: input.task_packet.clone(),
    })
}
