//! Durable append-only JSONL audit trail for Global ESTOP mutations.
#![forbid(unsafe_code)]

use crate::storage;
use fw_core::storage::VerifiedDir;
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

pub(crate) const AUDIT_FILE: &str = "estop-audit.jsonl";
const LOG: crate::audit_chain::Log = crate::audit_chain::Log(AUDIT_FILE, "estop-audit.jsonl.1");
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

pub(crate) fn chain_status(dir: &Path) -> &'static str {
    LOG.status::<EstopAuditRecord>(dir)
}

fn sanitize_field(value: Option<String>) -> Option<String> {
    value.as_deref().and_then(|s| crate::audit_text::sanitize_bounded(s, MAX_AUDIT_REASON_BYTES))
}

/// Verify audit target and backup entries are not redirected before a destructive clear.
fn preflight_audit(dir: &Path) -> io::Result<()> {
    let paths = super::resolve_siblings(dir)?;
    storage::verify_dir_no_reparse(&paths.absolute)?;
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(&paths.absolute)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    state_vdir.regular_exists(AUDIT_FILE)?;
    state_vdir.regular_exists(LOG.1)?;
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
    storage::verify_dir_no_reparse(&paths.absolute)?;
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(&paths.absolute)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    #[cfg(test)]
    if FAIL_APPEND.replace(false) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    LOG.append_locked(&state_vdir, &record)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_after_rotation_requires_an_intact_backup() {
        for corrupt in [false, true] {
            let tmp = storage::tests::TempDir::new("estop-clear-rotation");
            let dir = tmp.path();
            mutate(dir, true, None, chrono::Utc::now()).unwrap();
            let backup = dir.join(LOG.1);
            std::fs::rename(dir.join(AUDIT_FILE), &backup).unwrap();
            if corrupt {
                std::fs::write(&backup, b"{").unwrap();
            }
            let clear = mutate(dir, false, None, chrono::Utc::now());
            if corrupt {
                assert!(clear.is_err());
                assert!(crate::estop::active(dir));
                assert!(!dir.join(AUDIT_FILE).exists());
                assert_eq!(chain_status(dir), "invalid");
            } else {
                assert!(!clear.unwrap().active);
                assert_eq!(chain_status(dir), "verified");
            }
        }
    }

    #[test]
    fn estop_audit_redacts_tab_and_newline_separated_bearer_tokens() {
        let tmp = storage::tests::TempDir::new("estop-audit-bearer");
        let dir = tmp.path();
        let secret = "example-private-value";
        let engaged = mutate(dir, true, Some(format!("Bearer\t{secret}")), chrono::Utc::now()).unwrap();
        // The clear record copies the sentinel reason, so the sentinel must keep the boundary too.
        assert_eq!(engaged.reason.as_deref(), Some("Bearer example-private-value"));
        mutate(dir, false, None, chrono::Utc::now()).unwrap();
        mutate(dir, true, Some(format!("Bearer\r\n{secret}")), chrono::Utc::now()).unwrap();
        mutate(dir, false, None, chrono::Utc::now()).unwrap();
        let raw = std::fs::read_to_string(dir.join(AUDIT_FILE)).unwrap();
        // engage, clear intent, clear ok; twice.
        assert_eq!(raw.lines().count(), 6, "{raw}");
        assert!(!raw.contains(secret), "{raw}");
        assert_eq!(raw.matches("Bearer <redacted>").count(), 6);
        assert_eq!(chain_status(dir), "verified");
    }
}
