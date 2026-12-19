//! Prompt/run/action binding and durable `waiting_for_input` runtime requests.
//! Bound requests live in the same `approval_inbox.json` records: an approval
//! executes at most once, and only for the exact prompt, run and action fingerprint
//! it was requested for. Cancellation, expiry and a changed fingerprint all fail closed.
use super::*;

pub use fw_contract::payload::RuntimeRequestKind;

pub const STATE_WAITING: &str = "waiting_for_input";
pub const STATE_DECIDED: &str = "decided";
pub const STATE_CONSUMED: &str = "consumed";
pub const STATE_CANCELLED: &str = "cancelled";
pub const STATE_EXPIRED: &str = "expired";
/// Cancellation reason recorded when a request outlives `expires_at_ms`.
pub const REASON_EXPIRED: &str = "expired";
/// Cancellation reason recorded when a newer request replaces this one.
pub const REASON_SUPERSEDED: &str = "superseded";
pub const MAX_RUNTIME_RESPONSE_LEN: usize = 2_000;
/// Longest allowed runtime request lifetime: 7 days.
pub const MAX_RUNTIME_REQUEST_TTL_SECONDS: u64 = 7 * 24 * 60 * 60;
pub(crate) const MILLIS_PER_SECOND: i64 = 1_000;
const SHA256_HEX_LEN: usize = 64;

/// Optional binding of a request to the run and action it gates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestBinding {
    #[serde(default, skip_serializing_if = "is_approval")]
    pub kind: RuntimeRequestKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Lowercase hex SHA-256 over the action, target and permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

fn is_approval(kind: &RuntimeRequestKind) -> bool {
    *kind == RuntimeRequestKind::Approval
}

/// Why and when an open request was closed without execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRecord {
    pub reason: String,
    pub at_ms: i64,
}

pub use fw_contract::payload::RuntimeRequestConsume as ConsumeInput;

pub(crate) fn valid_sha256(s: &str) -> bool {
    s.len() == SHA256_HEX_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Answers may span lines; other control characters are refused.
pub(crate) fn valid_response(response: Option<&str>) -> bool {
    response.is_none_or(|s| {
        s.chars().count() <= MAX_RUNTIME_RESPONSE_LEN
            && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
    })
}

impl RequestBinding {
    pub(crate) fn is_unbound(&self) -> bool {
        *self == Self::default()
    }

    /// An approval names the action and the prompt or run it executes in.
    pub(crate) fn binds_action(&self) -> bool {
        self.action_sha256.is_some() && (self.prompt_id.is_some() || self.run_id.is_some())
    }

    pub(crate) fn is_valid(&self) -> bool {
        [&self.thread_id, &self.prompt_id, &self.run_id]
            .into_iter()
            .flatten()
            .all(|id| valid_field(id))
            && self.action_sha256.as_deref().is_none_or(valid_sha256)
            && self.expires_at_ms.is_none_or(|at| at >= 0)
    }

    pub(crate) fn extend_wire(&self, wire: &mut Value) {
        if self.is_unbound() {
            return;
        }
        wire["kind"] = json!(self.kind);
        for (key, value) in [
            ("thread_id", &self.thread_id),
            ("prompt_id", &self.prompt_id),
            ("run_id", &self.run_id),
            ("action_sha256", &self.action_sha256),
        ] {
            if let Some(value) = value {
                wire[key] = json!(value);
            }
        }
        if let Some(at) = self.expires_at_ms {
            wire["expires_at"] = json!(rfc3339(at));
        }
    }

    // Same producer, kind and run scope: a newer request supersedes the older one.
    fn same_scope(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.thread_id == other.thread_id
            && self.prompt_id == other.prompt_id
            && self.run_id == other.run_id
    }
}

impl ApprovalRecord {
    /// Lifecycle state at `now_ms`.
    #[must_use]
    pub fn state(&self, now_ms: i64) -> &'static str {
        match (&self.cancelled, self.consumed_at_ms, &self.decided) {
            (Some(c), _, _) if c.reason == REASON_EXPIRED => STATE_EXPIRED,
            (Some(_), _, _) => STATE_CANCELLED,
            (None, Some(_), _) => STATE_CONSUMED,
            (None, None, Some(d)) if d.decision == ApprovalDecision::Expire => STATE_EXPIRED,
            _ if self.past_expiry(now_ms) => STATE_EXPIRED,
            (None, None, Some(_)) => STATE_DECIDED,
            (None, None, None) => STATE_WAITING,
        }
    }

    fn past_expiry(&self, now_ms: i64) -> bool {
        self.binding.expires_at_ms.is_some_and(|at| now_ms >= at)
    }

    /// Fail closed for a cancelled, expired or already consumed request.
    pub(crate) fn closed_error(&self) -> Result<(), ApprovalError> {
        if let Some(cancel) = &self.cancelled {
            return Err(if cancel.reason == REASON_EXPIRED {
                ApprovalError::Expired
            } else {
                ApprovalError::Cancelled {
                    reason: cancel.reason.clone(),
                }
            });
        }
        if self.consumed_at_ms.is_some() {
            return Err(ApprovalError::AlreadyConsumed);
        }
        Ok(())
    }

    fn close(&mut self, reason: &str, now_ms: i64) {
        self.cancelled = Some(CancelRecord {
            reason: reason.to_owned(),
            at_ms: now_ms,
        });
    }
}

/// Close open, unconsumed requests whose deadline passed. Rejected requests keep
/// their decision. Returns whether anything changed.
pub(crate) fn sweep_expired(items: &mut [ApprovalRecord], now_ms: i64) -> bool {
    let mut changed = false;
    for record in items.iter_mut() {
        let grantable = record
            .decided
            .as_ref()
            .is_none_or(|d| d.decision == ApprovalDecision::Approve);
        if record.is_open() && grantable && record.past_expiry(now_ms) {
            record.close(REASON_EXPIRED, now_ms);
            changed = true;
        }
    }
    changed
}

/// Filter for runtime request listings. `None` matches anything. An unscoped
/// listing also returns unbound approvals (legacy and policy-raised) so they
/// stay visible and decidable in the inbox.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RuntimeFilter {
    pub thread_id: Option<String>,
    pub prompt_id: Option<String>,
    pub run_id: Option<String>,
    /// List every state, not only `waiting_for_input`.
    pub all_states: bool,
}

impl RuntimeFilter {
    fn matches(&self, record: &ApprovalRecord, now_ms: i64) -> bool {
        let b = &record.binding;
        let eq = |want: &Option<String>, have: &Option<String>| want.is_none() || want == have;
        let scoped = self.thread_id.is_some() || self.prompt_id.is_some() || self.run_id.is_some();
        (!scoped || !b.is_unbound())
            && eq(&self.thread_id, &b.thread_id)
            && eq(&self.prompt_id, &b.prompt_id)
            && eq(&self.run_id, &b.run_id)
            && (self.all_states || record.state(now_ms) == STATE_WAITING)
    }
}

impl ApprovalInboxStore {
    /// Persist a bound request. An open request with the same producer, kind and
    /// run scope is returned as is when the fingerprint is unchanged, and closed as
    /// `superseded` when it changed, so a decision on the old one cannot execute.
    pub fn create_runtime_request(
        &self,
        new: NewApproval,
        binding: RequestBinding,
        now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        if binding.is_unbound() || (is_approval(&binding.kind) && !binding.binds_action()) {
            return Err(ApprovalError::InvalidInput("missing_binding"));
        }
        let _guard = self.write_lock()?;
        let mut items = self.load()?;
        sweep_expired(&mut items, now_ms);
        for record in items.iter_mut().filter(|r| {
            r.is_open() && r.requested_by == new.requested_by && r.binding.same_scope(&binding)
        }) {
            if record.decided.is_none() && record.binding.action_sha256 == binding.action_sha256 {
                return Ok(record.clone());
            }
            if record.decided.is_none()
                || record.decided.as_ref().map(|d| d.decision) == Some(ApprovalDecision::Approve)
            {
                record.close(REASON_SUPERSEDED, now_ms);
            }
        }
        let record = Self::new_record(&items, new, binding, now_ms)?;
        items.push(record.clone());
        self.save(items)?;
        Ok(record)
    }

    /// Requests matching `filter`, oldest first.
    pub fn list_runtime_requests(
        &self,
        filter: &RuntimeFilter,
        now_ms: i64,
    ) -> Result<Vec<ApprovalRecord>, ApprovalError> {
        let mut items = self.load()?;
        items.retain(|r| filter.matches(r, now_ms));
        items.sort_by_key(|r| r.requested_at_ms);
        Ok(items)
    }

    /// Close an open request. Repeating the same cancellation returns the record.
    /// Cancelling an approved but unconsumed request revokes it.
    pub fn cancel_request(
        &self,
        id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        if !valid_field(reason) || reason == REASON_EXPIRED {
            return Err(ApprovalError::InvalidInput("invalid_reason"));
        }
        self.mutate(id, now_ms, |record| {
            if record.cancelled.as_ref().is_some_and(|c| c.reason == reason) {
                return Ok(false);
            }
            record.closed_error()?;
            record.close(reason, now_ms);
            Ok(true)
        })
    }

    /// Authorize one execution. The request must be approved, open, unexpired and
    /// bound to exactly the presented prompt, run and action fingerprint.
    pub fn consume_approval(
        &self,
        id: &str,
        input: &ConsumeInput,
        now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        let presented = [&input.prompt_id, &input.run_id]
            .into_iter()
            .flatten()
            .all(|v| valid_field(v))
            && input.action_sha256.as_deref().is_none_or(valid_sha256);
        if !presented {
            return Err(ApprovalError::InvalidInput("invalid_binding"));
        }
        self.mutate(id, now_ms, |record| {
            if !is_approval(&record.binding.kind) || !record.binding.binds_action() {
                return Err(ApprovalError::InvalidInput("missing_binding"));
            }
            record.closed_error()?;
            let granted = record
                .decided
                .as_ref()
                .is_some_and(|d| d.decision == ApprovalDecision::Approve);
            if !granted {
                return Err(ApprovalError::NotGranted);
            }
            let b = &record.binding;
            for (field, bound, given) in [
                ("prompt_id", &b.prompt_id, &input.prompt_id),
                ("run_id", &b.run_id, &input.run_id),
                ("action_sha256", &b.action_sha256, &input.action_sha256),
            ] {
                if bound.is_some() && bound != given {
                    return Err(ApprovalError::FingerprintMismatch(field));
                }
            }
            record.consumed_at_ms = Some(now_ms);
            Ok(true)
        })
    }

    // Load, expire, apply `change` to one record and save when anything changed.
    // An expiry found here is persisted even when `change` refuses.
    fn mutate(
        &self,
        id: &str,
        now_ms: i64,
        change: impl FnOnce(&mut ApprovalRecord) -> Result<bool, ApprovalError>,
    ) -> Result<ApprovalRecord, ApprovalError> {
        let _guard = self.write_lock()?;
        let mut items = self.load()?;
        let swept = sweep_expired(&mut items, now_ms);
        let index = items
            .iter()
            .position(|r| r.id == id)
            .ok_or(ApprovalError::NotFound)?;
        match change(&mut items[index]) {
            Ok(changed) => {
                // Keep the changed record last so pruning never evicts it in this write.
                if changed {
                    items[index..].rotate_left(1);
                }
                let record = items[if changed { items.len() - 1 } else { index }].clone();
                if changed || swept {
                    self.save(items)?;
                }
                Ok(record)
            }
            Err(err) => {
                if swept {
                    self.save(items)?;
                }
                Err(err)
            }
        }
    }
}
