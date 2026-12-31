//! Durable append-only JSONL audit trail for Global ESTOP mutations.
#![forbid(unsafe_code)]

use crate::storage;
use fw_core::storage::VerifiedDir;
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

pub(crate) const AUDIT_FILE: &str = "estop-audit.jsonl";
const AUDIT_BACKUP_FILE: &str = "estop-audit.jsonl.1";
const MAX_AUDIT_FILE_BYTES: u64 = 256 * 1024;
const MAX_AUDIT_REASON_BYTES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EstopAuditRecord {
    pub timestamp: String,
    pub action: String,
    pub actor: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub active: bool,
    pub corrupt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prior_activated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prior_activated_by: Option<String>,
}

fn bound_utf8(text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn sanitize_field(value: Option<String>) -> Option<String> {
    value
        .and_then(super::clean_text)
        .map(|s| bound_utf8(s, MAX_AUDIT_REASON_BYTES))
}

/// Verify audit target and backup entries are not redirected before a destructive clear.
fn preflight_audit(dir: &Path) -> io::Result<()> {
    let paths = super::resolve_siblings(dir)?;
    storage::verify_dir_no_reparse(&paths.absolute)?;
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(&paths.absolute)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    state_vdir.regular_exists(AUDIT_FILE)?;
    state_vdir.regular_exists(AUDIT_BACKUP_FILE)?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn record_audit(dir: &Path, record: EstopAuditRecord) -> io::Result<()> {
    let _lock = storage::store_lock(&super::resolve_siblings(dir)?.lock_path)?;
    append_locked(dir, record)
}

#[cfg(test)]
thread_local! { pub(crate) static FAIL_APPEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Append one sanitized ESTOP mutation record to `<state_dir>/estop-audit.jsonl`
/// using directory-handle-relative rotating append serialized under the ESTOP lock.
fn append_locked(dir: &Path, mut record: EstopAuditRecord) -> io::Result<()> {
    let paths = super::resolve_siblings(dir)?;
    record.actor = super::clean_text(record.actor).unwrap_or_else(|| "unknown".into());
    record.reason = sanitize_field(record.reason);
    record.prior_activated_by = sanitize_field(record.prior_activated_by);
    record.error = sanitize_field(record.error);
    let mut line = serde_json::to_string(&record)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    line.push('\n');
    storage::verify_dir_no_reparse(&paths.absolute)?;
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(&paths.absolute)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    #[cfg(test)]
    if FAIL_APPEND.replace(false) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    state_vdir.rotating_append(
        AUDIT_FILE,
        AUDIT_BACKUP_FILE,
        MAX_AUDIT_FILE_BYTES,
        line.as_bytes(),
    )?;
    super::sync_verified_dir(&state_vdir)
}

pub(crate) fn mutate(
    dir: &Path,
    engage: bool,
    reason: Option<String>,
    now: chrono::DateTime<chrono::Utc>,
) -> io::Result<super::EstopStatus> {
    mutate_as(dir, engage, reason, now, "local_api", None)
}

pub(crate) fn clear_if_current(
    dir: &Path,
    activated_at: &str,
    activated_by: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> io::Result<super::EstopStatus> {
    mutate_as(dir, false, None, now, "local_api", Some((activated_at, activated_by)))
}

/// The receipt is the committed sentinel read under the mutation lock. Only
/// the verifier supplies the actor, never the request body. No remote clear.
pub(crate) fn engage_peer(
    dir: &Path,
    peer: &crate::peer_identity::VerifiedPeerRequest,
    reason: Option<String>,
    now: chrono::DateTime<chrono::Utc>,
) -> io::Result<super::EstopStatus> {
    let actor = format!("peer:{}:{}", peer.sender_peer_id, peer.key_id);
    let status = mutate_as(dir, true, reason, now, &actor, None)?;
    if !status.active || status.corrupt {
        return Err(io::Error::other("peer ESTOP receipt unavailable"));
    }
    Ok(status)
}

fn mutate_as(
    dir: &Path,
    engage: bool,
    reason: Option<String>,
    now: chrono::DateTime<chrono::Utc>,
    actor: &str,
    expected: Option<(&str, &str)>,
) -> io::Result<super::EstopStatus> {
    if engage {
        storage::ensure_dir_no_reparse(dir)?;
    }
    let paths = super::resolve_siblings(dir)?;
    let _lock = match storage::store_lock(&paths.lock_path) {
        Ok(lock) => lock,
        Err(err) => {
            // Even when locking fails, POST must attempt the state-directory pause.
            if engage && (actor == "local_api" || !super::active(dir)) {
                super::engage_locked(dir, reason, now, false, actor)?;
            }
            return Err(err);
        }
    };
    let prior = super::status(dir);
    // Compare under the same OS lock that protects the intent and the clear.
    if let Some((at, by)) = expected
        && (!prior.active || prior.corrupt
            || prior.activated_at.as_deref() != Some(at)
            || prior.activated_by.as_deref() != Some(by))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "estop_changed"));
    }
    let mut record = EstopAuditRecord {
        timestamp: now.to_rfc3339(),
        action: if engage { "engage" } else { "clear" }.into(),
        actor: actor.into(),
        outcome: "intent".into(),
        error: None,
        active: prior.active,
        corrupt: prior.corrupt,
        reason: if engage { reason.clone() } else { prior.reason },
        prior_activated_at: prior.activated_at,
        prior_activated_by: prior.activated_by,
    };
    // A peer may request a stop, never replace a committed stop's attribution.
    let result = if engage && actor != "local_api" && prior.active && !prior.corrupt {
        Ok(())
    } else if engage {
        super::engage_locked(dir, reason, now, true, actor)
    } else {
        preflight_audit(dir)?;
        append_locked(dir, record.clone())?;
        super::clear_locked(dir, || {})
    };
    let status = super::status(dir);
    record.active = status.active;
    record.corrupt = status.corrupt;
    record.outcome = if result.is_ok() { "ok" } else { "error" }.into();
    record.error = result.as_ref().err().map(|_| "estop_store_error".into());
    if let Err(err) = append_locked(dir, record) {
        // A committed clear already has a durable intent. Never report it as refused.
        eprintln!("orbis: estop audit completion failed: {err}");
        if engage {
            return Err(err);
        }
    }
    result?;
    Ok(status)
}
