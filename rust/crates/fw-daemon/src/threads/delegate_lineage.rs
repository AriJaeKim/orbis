#![forbid(unsafe_code)]
//! Delegation lineage, task packets and result receipts on stored delegates.
//!
//! Every delegated run is a worker at depth 1. The stored record carries its
//! role, depth and grant so that a restart, rename or edited record can never
//! lift it into an orchestrator or let it start workers of its own.

use super::{
    model::{DelegateLineage, DelegateRun, StoreError},
    store::ThreadStore,
    validation::validate_id,
};
use chrono::{DateTime, Utc};
use fw_contract::delegation_contract::{
    DelegationError, MAX_DELEGATION_DEPTH, ResultReceipt, check_grant_matches_packet,
    enforce_worker_capabilities, validate_result_receipt, validate_task_id, validate_task_packet,
};

fn corrupt(err: DelegationError) -> StoreError {
    StoreError::Corrupt(format!("delegate lineage: {err}"))
}

fn invalid(err: DelegationError) -> StoreError {
    StoreError::InvalidInput(err.code().into())
}

/// Checks the lineage fields of a record read from disk; fails closed.
pub(super) fn validate_stored(run: &DelegateRun) -> Result<(), StoreError> {
    enforce_worker_capabilities(run.execution_role, &run.capability_grant).map_err(corrupt)?;
    if !(1..=MAX_DELEGATION_DEPTH).contains(&run.delegation_depth) {
        return Err(StoreError::Corrupt(format!(
            "delegate depth {} is outside 1..={MAX_DELEGATION_DEPTH}",
            run.delegation_depth
        )));
    }
    for id in [&run.seat_id, &run.parent_run_id].into_iter().flatten() {
        validate_id(id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
    }
    if let Some(root) = &run.root_task_id {
        validate_task_id(root).map_err(corrupt)?;
    }
    if let Some(packet) = &run.task_packet {
        validate_task_packet(packet).map_err(corrupt)?;
    }
    check_grant_matches_packet(&run.capability_grant, run.task_packet.as_ref()).map_err(corrupt)?;
    if let Some(receipt) = &run.result_receipt {
        validate_result_receipt(receipt, run.task_packet.as_ref()).map_err(corrupt)?;
    }
    Ok(())
}

/// Puts verified lineage on a run before its first write, so the record a
/// worker can observe never carries default lineage. A missing root task falls
/// back to the run id.
pub(super) fn apply_lineage(run: &mut DelegateRun, lineage: DelegateLineage) -> Result<(), StoreError> {
    run.seat_id = lineage.seat_id;
    run.root_task_id = Some(lineage.root_task_id.unwrap_or_else(|| run.id.clone()));
    run.parent_run_id = lineage.parent_run_id;
    run.delegation_depth = lineage.delegation_depth;
    run.capability_grant = lineage.capability_grant;
    run.prompt_fingerprint = lineage.prompt_fingerprint;
    run.task_packet = lineage.task_packet;
    validate_stored(run).map_err(|e| StoreError::InvalidInput(e.to_string()))
}

impl ThreadStore {
    /// Stores a worker's receipt after checking it against the run's packet.
    /// The host, not the worker, fills in provider and model.
    pub fn attach_result_receipt(
        &self,
        id: &str,
        mut receipt: ResultReceipt,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        let _guard = self.thread_lock()?;
        let mut run = self.get_delegate(id)?;
        receipt.provider = Some(run.provider.clone());
        receipt.model = Some(run.model.clone());
        validate_result_receipt(&receipt, run.task_packet.as_ref()).map_err(invalid)?;
        run.result_receipt = Some(receipt);
        run.updated_at = now.to_rfc3339();
        self.write_delegate(&run, self.delivery_pending(id)?)?;
        Ok(run)
    }
}
