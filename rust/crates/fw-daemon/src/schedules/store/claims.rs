//! Cross-process live schedule claim probing and orphan recovery metadata.

use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

const MAX_CLAIM_METADATA_BYTES: usize = 512;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimMetadata {
    delegate_root: String,
}

/// Schedule occurrence settled by orphan recovery whose persisted delegate or
/// thread restart record may still need reconciliation in `ThreadStore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecoveredOrphan {
    pub(crate) delegate_root: String,
    pub(crate) thread_ids: Vec<String>,
}

pub(super) fn orphan_record_for(record: &ScheduleRecord, occurrence_id: &str) -> RecoveredOrphan {
    let mut thread_ids = Vec::new();
    if record.core_id.is_none() && record.route != RunRoute::Backlog {
        if record.route == RunRoute::WorkThread {
            thread_ids.push(crate::threads::scheduled_work_thread_id(&record.id));
        } else {
            let target = record
                .target_thread_id
                .as_deref()
                .filter(|t| !t.is_empty())
                .unwrap_or(crate::threads::MAIN_CONSOLE_THREAD_ID);
            thread_ids.push(target.to_owned());
            if record.legacy_target && target != crate::threads::MAIN_CONSOLE_THREAD_ID {
                thread_ids.push(crate::threads::MAIN_CONSOLE_THREAD_ID.to_owned());
            }
        }
    }
    RecoveredOrphan {
        delegate_root: crate::execution_journal::schedule_root(occurrence_id),
        thread_ids,
    }
}

/// Strip a `-cloud-<digits>` failover suffix from a schedule delegate ID to recover its root ID.
pub(crate) fn schedule_delegate_root(run_id: &str) -> &str {
    if let Some((root, suffix)) = run_id.rsplit_once("-cloud-")
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return root;
    }
    run_id
}

/// Live cross-process schedule delegate claims probed from active `.started`
/// OS file locks and `.claim` / `schedules.json` metadata.
#[derive(Debug, Default)]
pub(crate) struct LiveScheduleClaims {
    pub(crate) delegate_roots: BTreeSet<String>,
    /// Set when schedule storage or `.started` claim probing failed or saw an
    /// unattributed live lock; fails closed by protecting only `sched-*`
    /// delegates without aborting unrelated interactive thread/delegate recovery.
    pub(crate) protect_all_schedule_delegates: bool,
}

impl LiveScheduleClaims {
    pub(crate) fn is_live_delegate(&self, run_id: &str) -> bool {
        let root = schedule_delegate_root(run_id);
        if self.protect_all_schedule_delegates && root.starts_with("sched-") {
            return true;
        }
        self.delegate_roots.contains(root)
    }
}

fn read_claim_delegate_root(path: &Path) -> Option<String> {
    let bytes = crate::storage::read(path, MAX_CLAIM_METADATA_BYTES).ok()?;
    let meta: ClaimMetadata = serde_json::from_slice(&bytes).ok()?;
    if meta.delegate_root.starts_with("sched-")
        && crate::threads::validate_id(&meta.delegate_root).is_ok()
    {
        Some(meta.delegate_root)
    } else {
        None
    }
}

/// Probe live schedule delegate claims directly from active `.started` locks on
/// disk (surviving schedule deletion) plus `schedules.json` fallback for legacy
/// markers. Never aborts caller recovery on corrupt/unreadable schedule storage;
/// logs a warning and fails closed for `sched-*` delegates only.
pub(crate) fn live_schedule_claims(state_dir: &Path) -> LiveScheduleClaims {
    let mut claims = LiveScheduleClaims::default();
    let mut pending_roots: BTreeMap<(String, u64), String> = BTreeMap::new();
    let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
    match crate::storage::regular_exists_no_follow(&schedules_path) {
        Ok(true) => match ScheduleStore::open(&schedules_path)
            .and_then(|store| store.snapshot(false).map(|records| records.clone()))
        {
            Ok(records) => {
                for record in records.values() {
                    for entry in &record.run_history {
                        if entry.status == OccurrenceStatus::Pending {
                            pending_roots.insert(
                                (record.id.clone(), entry.run_number),
                                crate::execution_journal::schedule_root(&entry.occurrence_id),
                            );
                        }
                    }
                }
            }
            Err(err) => {
                eprintln!(
                    "warning: schedule claim recovery failed reading {SCHEDULES_FILE_NAME}: {err}"
                );
                claims.protect_all_schedule_delegates = true;
            }
        },
        Ok(false) => {}
        Err(err) => {
            eprintln!(
                "warning: schedule claim recovery failed probing {SCHEDULES_FILE_NAME}: {err}"
            );
            claims.protect_all_schedule_delegates = true;
        }
    }

    let outputs_dir = state_dir.join("schedule-outputs");
    match fs::symlink_metadata(&outputs_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return claims,
        Err(err) => {
            eprintln!("warning: schedule claim recovery failed probing schedule-outputs: {err}");
            claims.protect_all_schedule_delegates = true;
            return claims;
        }
        Ok(meta) => {
            if crate::storage::is_reparse_or_symlink(&meta) || !meta.is_dir() {
                eprintln!("warning: schedule claim recovery skipped invalid schedule-outputs dir");
                claims.protect_all_schedule_delegates = true;
                return claims;
            }
        }
    }
    if let Err(err) = crate::storage::verify_dir_no_reparse(&outputs_dir) {
        eprintln!("warning: schedule claim recovery failed verifying schedule-outputs: {err}");
        claims.protect_all_schedule_delegates = true;
        return claims;
    }
    let entries = match fs::read_dir(&outputs_dir) {
        Ok(entries) => entries,
        Err(err) => {
            eprintln!("warning: schedule claim recovery failed reading schedule-outputs: {err}");
            claims.protect_all_schedule_delegates = true;
            return claims;
        }
    };
    for sched_entry in entries {
        let sched_entry = match sched_entry {
            Ok(entry) => entry,
            Err(err) => {
                eprintln!(
                    "warning: schedule claim recovery failed iterating schedule-outputs: {err}"
                );
                claims.protect_all_schedule_delegates = true;
                continue;
            }
        };
        let sched_path = sched_entry.path();
        let sched_meta = match fs::symlink_metadata(&sched_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                eprintln!("warning: schedule claim recovery failed reading schedule dir: {err}");
                claims.protect_all_schedule_delegates = true;
                continue;
            }
        };
        if crate::storage::is_reparse_or_symlink(&sched_meta) {
            eprintln!("warning: schedule claim recovery skipped redirected schedule-outputs entry");
            claims.protect_all_schedule_delegates = true;
            continue;
        }
        if !sched_meta.is_dir() {
            continue;
        }
        let Some(sched_id) = sched_path.file_name().and_then(|name| name.to_str()) else {
            claims.protect_all_schedule_delegates = true;
            continue;
        };
        let files = match fs::read_dir(&sched_path) {
            Ok(files) => files,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                eprintln!("warning: schedule claim recovery failed reading {sched_id}: {err}");
                claims.protect_all_schedule_delegates = true;
                continue;
            }
        };
        for file_entry in files {
            let file_entry = match file_entry {
                Ok(entry) => entry,
                Err(err) => {
                    eprintln!(
                        "warning: schedule claim recovery failed iterating {sched_id}: {err}"
                    );
                    claims.protect_all_schedule_delegates = true;
                    continue;
                }
            };
            let marker = file_entry.path();
            let Some(file_name) = marker.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(num_str) = file_name.strip_suffix(".started") else {
                continue;
            };
            let Ok(run_number) = num_str.parse::<u64>() else {
                continue;
            };
            let is_live = match crate::storage::is_locked(&marker) {
                Ok(live) => live,
                Err(err) => {
                    eprintln!(
                        "warning: schedule claim lock probe failed for {sched_id}/{run_number}: {err}"
                    );
                    true
                }
            };
            if !is_live {
                continue;
            }
            if let Some(root) = read_claim_delegate_root(&marker.with_extension("claim")) {
                claims.delegate_roots.insert(root);
            } else if let Some(root) = pending_roots.get(&(sched_id.to_owned(), run_number)) {
                claims.delegate_roots.insert(root.clone());
            } else {
                eprintln!(
                    "warning: live schedule claim {sched_id}/{run_number} missing metadata; protecting schedule delegates"
                );
                claims.protect_all_schedule_delegates = true;
            }
        }
    }
    claims
}
