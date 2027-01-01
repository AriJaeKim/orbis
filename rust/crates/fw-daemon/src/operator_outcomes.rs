//! Bounded, durable append-only JSONL audit log for operator mutations
//! (schedule deletion, peer link/unlink/role changes, and peer identity key changes).
//!
//! Reuses the field conventions and rotating-append safety pattern of
//! [`crate::estop::audit`] (`timestamp`, `action`, `actor`, `outcome`, `error`,
//! `reason`) plus opaque `target`, `correlation_id`, `committed`, and optional
//! `refresh_error` so committed mutations are distinguished from post-commit
//! view-refresh errors and partial unlinks.
//!
//! Prompts, keys, credentials, pairing codes, and raw error bodies are never written.
#![forbid(unsafe_code)]

use crate::{audit_text::sanitize_bounded, storage};
use chrono::{DateTime, SecondsFormat, Utc};
use fw_core::storage::VerifiedDir;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io, path::Path};

pub(crate) const OUTCOMES_FILE: &str = "operator-outcomes.jsonl";
const LOG: crate::audit_chain::Log = crate::audit_chain::Log(OUTCOMES_FILE, "operator-outcomes.jsonl.1");
/// Maximum byte length of identifier-like audit fields (action, actor, target, code).
const MAX_FIELD_BYTES: usize = 128;
/// Maximum byte length of sanitized reason codes.
const MAX_REASON_BYTES: usize = 512;
/// Random bytes encoded into generated correlation IDs (128 bits -> 32 hex chars).
const CORRELATION_ID_BYTES: usize = 16;
/// Error code returned to callers when persisting the audit line fails after commit.
pub(crate) const AUDIT_WRITE_FAILED_CODE: &str = "operator_audit_write_failed";
/// Trusted actor class for owner-authenticated local control mutations.
pub(crate) const ACTOR_OWNER: &str = "owner";
/// Fallback actor class when authentication context is unavailable.
pub(crate) const ACTOR_UNKNOWN: &str = "unknown";

/// Durable terminal record for one authenticated operator mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OperatorOutcomeRecord {
    pub timestamp: String,
    pub action: String,
    pub actor: String,
    pub target: String,
    pub correlation_id: String,
    pub outcome: String,
    pub committed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

pub(crate) fn chain_status(dir: &Path) -> &'static str {
    LOG.status::<OperatorOutcomeRecord>(dir)
}

fn is_safe_opaque_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_FIELD_BYTES
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        && !raw.contains("://")
}

/// Format an opaque, secret-free target token. Safe ASCII identifiers pass
/// through verbatim; arbitrary strings (such as URLs or free text that could
/// contain query tokens or credentials) are replaced with a truncated SHA-256 tag.
#[must_use]
pub(crate) fn opaque_target(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "none".to_owned();
    }
    if is_safe_opaque_id(trimmed) && !fw_core::redact::secret(trimmed, false) {
        return trimmed.to_owned();
    }
    let digest = hex::encode(Sha256::digest(trimmed.as_bytes()));
    format!("sha256:{}", &digest[..16])
}

/// Generate a 128-bit hex correlation ID for a single operator action.
#[must_use]
pub(crate) fn new_correlation_id() -> String {
    let mut bytes = [0u8; CORRELATION_ID_BYTES];
    if getrandom::fill(&mut bytes).is_err() {
        return "unavailable".to_owned();
    }
    hex::encode(bytes)
}

/// Construct a terminal [`OperatorOutcomeRecord`] with sanitized bounded fields.
#[must_use]
#[allow(clippy::too_many_arguments, reason = "each argument is one field of the audit record")]
pub(crate) fn build_record(
    now: DateTime<Utc>,
    action: &str,
    actor: &str,
    target: &str,
    correlation_id: &str,
    outcome: &str,
    committed: bool,
    error: Option<&str>,
    reason: Option<&str>,
    refresh_error: Option<&str>,
) -> OperatorOutcomeRecord {
    OperatorOutcomeRecord {
        timestamp: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        action: sanitize_bounded(action, MAX_FIELD_BYTES).unwrap_or_else(|| "unknown".into()),
        actor: sanitize_bounded(actor, MAX_FIELD_BYTES).unwrap_or_else(|| ACTOR_UNKNOWN.into()),
        target: opaque_target(target),
        correlation_id: sanitize_bounded(correlation_id, MAX_FIELD_BYTES)
            .unwrap_or_else(|| "unavailable".into()),
        outcome: sanitize_bounded(outcome, MAX_FIELD_BYTES).unwrap_or_else(|| "error".into()),
        committed,
        error: error.and_then(|s| sanitize_bounded(s, MAX_FIELD_BYTES)),
        reason: reason.and_then(|s| sanitize_bounded(s, MAX_REASON_BYTES)),
        refresh_error: refresh_error.and_then(|s| sanitize_bounded(s, MAX_FIELD_BYTES)),
    }
}

fn lock_path(dir: &Path) -> io::Result<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf, String)> {
    storage::verify_dir_no_reparse(dir)?;
    let absolute = std::path::absolute(dir)?;
    let dir_name = absolute
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| storage::invalid("missing state directory name"))?
        .to_owned();
    let parent = absolute
        .parent()
        .ok_or_else(|| storage::invalid("missing state parent directory"))?
        .to_owned();
    let lock = parent.join(format!(".{dir_name}.operator-outcomes-lock"));
    Ok((absolute, parent, lock, dir_name))
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_APPEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Append one bounded, sanitized terminal record to `<state_dir>/operator-outcomes.jsonl`.
///
/// Callers must never retry a committed mutation when this returns `Err`; instead
/// surface [`AUDIT_WRITE_FAILED_CODE`] visibly alongside the committed outcome.
pub(crate) fn record_outcome(dir: &Path, record: &OperatorOutcomeRecord) -> io::Result<()> {
    let (absolute, parent, lock, dir_name) = lock_path(dir)?;
    let _guard = storage::store_lock(&lock)?;
    storage::verify_dir_no_reparse(&absolute)?;
    let parent_vdir = VerifiedDir::strict(&parent)?;
    let state_vdir = VerifiedDir::strict(&absolute)?;
    parent_vdir.verify_subdir(&dir_name, &state_vdir)?;
    #[cfg(test)]
    if FAIL_APPEND.replace(false) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    LOG.append_locked(&state_vdir, record)?;
    #[cfg(unix)]
    if let Err(err) = state_vdir.sync()
        && !storage::is_ignorable_dir_sync_error(&err)
    {
        return Err(err);
    }
    Ok(())
}

/// Best-effort terminal audit write that logs failures and returns
/// `Some(AUDIT_WRITE_FAILED_CODE)` so callers can expose the failure without
/// retrying a committed mutation.
pub(crate) fn record_or_warn(dir: &Path, record: OperatorOutcomeRecord) -> Option<&'static str> {
    match record_outcome(dir, &record) {
        Ok(()) => None,
        Err(err) => {
            eprintln!("orbis: operator audit write failed ({}): {err}", record.action);
            Some(AUDIT_WRITE_FAILED_CODE)
        }
    }
}

/// Read persisted terminal records from `<state_dir>/operator-outcomes.jsonl`.
#[cfg(test)]
pub(crate) fn read_outcomes(dir: &Path) -> io::Result<Vec<OperatorOutcomeRecord>> {
    let path = dir.join(OUTCOMES_FILE);
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(Vec::new());
    }
    let bytes = storage::read(&path, crate::audit_chain::READ_BYTES)?;
    let text = String::from_utf8(bytes)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn operator_audit_opaque_target_never_leaks_urls_or_credentials() {
        assert_eq!(opaque_target("sched-1234abcd"), "sched-1234abcd");
        assert_eq!(opaque_target("node.example.org"), "node.example.org");
        assert_eq!(opaque_target(""), "none");
        let secret_url = "https://user:hunter2@peer.example.org:8444/v1/peers?token=secret";
        let hashed = opaque_target(secret_url);
        assert!(hashed.starts_with("sha256:"), "{hashed}");
        assert!(!hashed.contains("hunter2"));
        assert!(!hashed.contains("secret"));
        assert!(!hashed.contains("peer.example.org"));
    }

    #[test]
    fn operator_audit_persists_across_restart_and_surfaces_write_failure() {
        let dir = TempDir::new("op-audit-persist");
        let corr = new_correlation_id();
        assert_eq!(corr.len(), CORRELATION_ID_BYTES * 2);
        let rec = build_record(
            Utc::now(),
            "schedule.delete",
            ACTOR_OWNER,
            "sched-abc",
            &corr,
            "ok",
            true,
            None,
            None,
            None,
        );
        assert_eq!(record_or_warn(dir.path(), rec.clone()), None);
        let rows = read_outcomes(dir.path()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0], rec);
        assert_eq!(chain_status(dir.path()), "verified");

        FAIL_APPEND.set(true);
        assert_eq!(
            record_or_warn(dir.path(), rec),
            Some(AUDIT_WRITE_FAILED_CODE)
        );
        // No duplicate row was written on failure.
        assert_eq!(read_outcomes(dir.path()).unwrap().len(), 1);
    }

    #[test]
    fn operator_audit_redacts_tab_and_newline_separated_bearer_tokens() {
        let dir = TempDir::new("op-audit-bearer");
        let secret = "example-private-value";
        let rec = build_record(
            Utc::now(),
            "peer.link",
            ACTOR_OWNER,
            "peer-1",
            "corr-1",
            "error",
            false,
            Some(&format!("Bearer\n{secret}")),
            Some(&format!("Bearer\t{secret}")),
            Some(&format!("Bearer\r\n{secret}")),
        );
        assert_eq!(record_or_warn(dir.path(), rec), None);
        let raw = std::fs::read_to_string(dir.path().join(OUTCOMES_FILE)).unwrap();
        assert!(!raw.contains(secret), "{raw}");
        assert_eq!(raw.matches("Bearer <redacted>").count(), 3);
        assert_eq!(chain_status(dir.path()), "verified");
    }

    #[test]
    fn operator_audit_estop_toggle_remains_durable() {
        let dir = TempDir::new("op-audit-estop");
        let now = Utc::now();
        let engaged = crate::estop::audit::mutate(dir.path(), true, Some("drill".into()), now).unwrap();
        assert!(engaged.active);
        let cleared = crate::estop::audit::clear_if_current(
            dir.path(),
            engaged.activated_at.as_deref().unwrap(),
            engaged.activated_by.as_deref().unwrap(),
            now,
        )
        .unwrap();
        assert!(!cleared.active);
        let raw = std::fs::read_to_string(dir.path().join(crate::estop::audit::AUDIT_FILE)).unwrap();
        let actions: Vec<_> = raw
            .lines()
            .map(|line| {
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                (v["action"].as_str().unwrap().to_owned(), v["outcome"].as_str().unwrap().to_owned())
            })
            .collect();
        assert_eq!(
            actions,
            vec![
                ("engage".into(), "ok".into()),
                ("clear".into(), "intent".into()),
                ("clear".into(), "ok".into()),
            ]
        );
    }
}
