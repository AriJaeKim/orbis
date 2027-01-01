//! Durable operator-outcome helpers for peer link/unlink/role mutations.
use super::{Response, Value};
use chrono::{DateTime, Utc};
use fw_core::config_sync::PeerRole;
use std::path::Path;

pub(super) struct PendingPeerAudit {
    action: &'static str,
    target: String,
    outcome: &'static str,
    reason: Option<&'static str>,
    refresh_error: Option<&'static str>,
}

impl PendingPeerAudit {
    pub(super) fn new(
        action: &'static str,
        target: String,
        outcome: &'static str,
        reason: Option<&'static str>,
        refresh_error: Option<&'static str>,
    ) -> Self {
        Self { action, target, outcome, reason, refresh_error }
    }

    pub(super) fn record_committed(self, state_dir: &Path, now: DateTime<Utc>, corr: &str) -> Option<&'static str> {
        crate::operator_outcomes::record_or_warn(
            state_dir,
            crate::operator_outcomes::build_record(
                now,
                self.action,
                crate::operator_outcomes::ACTOR_OWNER,
                &self.target,
                corr,
                self.outcome,
                true,
                None,
                self.reason,
                self.refresh_error,
            ),
        )
    }
}

pub(super) fn role_label(role: PeerRole) -> &'static str {
    match role {
        PeerRole::Main => "main",
        PeerRole::Backup => "backup",
        PeerRole::Worker => "worker",
    }
}

pub(super) fn response_error_code(resp: &Response) -> &'static str {
    serde_json::from_slice::<Value>(&resp.body)
        .ok()
        .and_then(|v| v.pointer("/error/code").and_then(Value::as_str).map(str::to_owned))
        .map(|code| match code.as_str() {
            "unknown_peer" => "unknown_peer",
            "peer_not_main" => "peer_not_main",
            "invalid_peer_credentials" => "invalid_peer_credentials",
            "peer_store_unavailable" => "peer_store_unavailable",
            "unauthorized" => "unauthorized",
            "forbidden" => "forbidden",
            _ => "peer_mutation_failed",
        })
        .unwrap_or("peer_mutation_failed")
}

pub(super) struct PeerAuditCtx<'a> {
    pub(super) state_dir: &'a Path,
    pub(super) now: DateTime<Utc>,
    pub(super) corr: &'a str,
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate field of the audit entry"
)]
pub(super) fn record_outcome(
    ctx: PeerAuditCtx<'_>,
    action: &str,
    target: &str,
    outcome: &str,
    committed: bool,
    error_code: Option<&str>,
    reason: Option<&str>,
    refresh_error: Option<&str>,
) {
    let _ = crate::operator_outcomes::record_or_warn(
        ctx.state_dir,
        crate::operator_outcomes::build_record(
            ctx.now,
            action,
            crate::operator_outcomes::ACTOR_OWNER,
            target,
            ctx.corr,
            outcome,
            committed,
            error_code,
            reason,
            refresh_error,
        ),
    );
}

pub(super) fn record_failed(
    ctx: PeerAuditCtx<'_>,
    action: &str,
    target: &str,
    outcome: &str,
    error_code: &str,
    reason: Option<&str>,
    refresh_error: Option<&str>,
) {
    record_outcome(
        ctx,
        action,
        target,
        outcome,
        false,
        Some(error_code),
        reason,
        refresh_error,
    );
}
