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
pub(crate) fn preflight_audit(dir: &Path) -> io::Result<()> {
    let paths = super::resolve_siblings(dir)?;
    let _lock = storage::store_lock(&paths.lock_path)?;
    storage::verify_dir_no_reparse(&paths.absolute)?;
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(&paths.absolute)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    state_vdir.regular_exists(AUDIT_FILE)?;
    state_vdir.regular_exists(AUDIT_BACKUP_FILE)?;
    Ok(())
}

/// Append one sanitized ESTOP mutation record to `<state_dir>/estop-audit.jsonl`
/// using directory-handle-relative rotating append serialized under the ESTOP lock.
pub(crate) fn record_audit(dir: &Path, mut record: EstopAuditRecord) -> io::Result<()> {
    let paths = super::resolve_siblings(dir)?;
    record.actor = super::clean_text(record.actor).unwrap_or_else(|| "unknown".into());
    record.reason = sanitize_field(record.reason);
    record.prior_activated_by = sanitize_field(record.prior_activated_by);
    record.error = sanitize_field(record.error);
    let mut line = serde_json::to_string(&record)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    line.push('\n');
    // Acquire the ESTOP sibling lock BEFORE VerifiedDir::strict so directory
    // verification and append happen atomically against concurrent replacement.
    let _lock = storage::store_lock(&paths.lock_path)?;
    storage::verify_dir_no_reparse(&paths.absolute)?;
    let parent_vdir = VerifiedDir::strict(&paths.parent)?;
    let state_vdir = VerifiedDir::strict(&paths.absolute)?;
    parent_vdir.verify_subdir(&paths.dir_name, &state_vdir)?;
    state_vdir.rotating_append(
        AUDIT_FILE,
        AUDIT_BACKUP_FILE,
        MAX_AUDIT_FILE_BYTES,
        line.as_bytes(),
    )?;
    super::sync_verified_dir(&state_vdir)
}
