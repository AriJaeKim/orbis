//! Cross-process live schedule claim probing and orphan recovery metadata.

use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

#[derive(Debug, Default)]
pub(super) struct ClaimLogs {
    scan: crate::logging::LogThrottle,
    cleanup: crate::logging::LogThrottle,
}

const MAX_CLAIM_METADATA_BYTES: usize = 512;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimMetadata {
    delegate_root: String,
    // Legacy claims recorded only the root. An explicit empty list means no thread.
    thread_ids: Option<Vec<String>>,
}

/// Schedule occurrence settled by orphan recovery whose persisted delegate or
/// thread restart record may still need reconciliation in `ThreadStore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecoveredOrphan {
    pub(crate) delegate_root: String,
    pub(crate) thread_ids: Vec<String>,
    deleted_marker: Option<PathBuf>,
}

fn target_threads(
    schedule_id: &str,
    records_turn: bool,
    route: RunRoute,
    target: Option<&str>,
    legacy_target: bool,
) -> Vec<String> {
    let mut thread_ids = Vec::new();
    // A delegate references its parent, but never starts a turn on it.
    if records_turn && route != RunRoute::Backlog {
        let work_thread = crate::threads::scheduled_work_thread_id(schedule_id);
        if route == RunRoute::WorkThread {
            thread_ids.push(work_thread);
        } else {
            let explicit = target
                .map(str::trim)
                .filter(|t| !t.is_empty() && !crate::threads::is_main_console_id(t));
            match explicit {
                Some(target) => {
                    thread_ids.push(target.to_owned());
                    if legacy_target && target != work_thread {
                        thread_ids.push(work_thread);
                    }
                }
                None => thread_ids.push(work_thread),
            }
        }
    }
    thread_ids
}

pub(super) fn encode_claim(run: &DueScheduleRun) -> io::Result<Vec<u8>> {
    let metadata = ClaimMetadata {
        delegate_root: crate::execution_journal::schedule_root(&run.occurrence_id),
        thread_ids: Some(target_threads(
            &run.schedule_id,
            run.core_id.is_none() && run.execution_mode == ExecutionMode::Console,
            run.routing.route,
            run.target_thread_id.as_deref(),
            run.legacy_target,
        )),
    };
    serde_json::to_vec(&metadata).map_err(io::Error::other)
}

impl ScheduleStore {
    pub(super) fn orphan_record_for(
        &self,
        record: &ScheduleRecord,
        occurrence_id: &str,
    ) -> Result<RecoveredOrphan, ScheduleError> {
        let delegate_root = crate::execution_journal::schedule_root(occurrence_id);
        let metadata = if let Some(path) = &self.path {
            let file = schedule_output::output_path(path, &record.id, occurrence_id)?;
            read_claim(&file.with_extension("claim"))?
        } else {
            None
        };
        if metadata
            .as_ref()
            .is_some_and(|meta| meta.delegate_root != delegate_root)
        {
            return Err(ScheduleError::Io("schedule claim root mismatch".into()));
        }
        let thread_ids = metadata
            .and_then(|meta| meta.thread_ids)
            .unwrap_or_else(|| {
                target_threads(
                    &record.id,
                    record.core_id.is_none() && record.execution_mode == ExecutionMode::Console,
                    record.route,
                    record.target_thread_id.as_deref(),
                    record.legacy_target,
                )
            });
        if !valid_targets(&delegate_root, &thread_ids) {
            return Err(ScheduleError::Io("invalid schedule recovery targets".into()));
        }
        Ok(RecoveredOrphan {
            delegate_root,
            thread_ids,
            deleted_marker: None,
        })
    }

    /// Only the primary scans for claims that outlived deletion. Skip the run
    /// history directories of existing schedules on the idle path.
    pub(in crate::schedules) fn recovery_candidates(
        &self,
        owned: &BTreeSet<&String>,
    ) -> Result<(bool, Vec<RecoveredOrphan>), ScheduleError> {
        let Some(dir) = self.state_dir() else {
            return Ok((false, Vec::new()));
        };
        let mut candidates = Vec::new();
        let (unowned, mut recovered) = {
            let known = self.snapshot(true)?;
            let scan_error = visit_markers(
                dir,
                |id| !known.records.contains_key(id),
                |id, _, marker| {
                    if matches!(crate::storage::is_locked(marker), Ok(false)) {
                        candidates.push((id.to_owned(), marker.to_path_buf()));
                    }
                },
            );
            let unowned = known.records.values().any(|record| {
                record.run_history.iter().any(|entry| {
                    entry.status == OccurrenceStatus::Pending
                        && !owned.contains(&entry.occurrence_id)
                })
            });
            let retries = known.orphan_retries.iter().map(|(root, ids)| RecoveredOrphan {
                delegate_root: root.clone(),
                thread_ids: ids.clone(),
                deleted_marker: None,
            }).collect::<Vec<_>>();
            drop(known);
            self.claim_logs.scan.report("warning: schedule claim scan", scan_error);
            (unowned, retries)
        };
        if candidates.is_empty() {
            return Ok((unowned, recovered));
        }
        // A new schedule can have appeared since the initial snapshot.
        let mut attempted_cleanup = false;
        let mut cleanup_error = None;
        let result = self.mutate_and_persist(|records| {
            for (id, marker) in candidates {
                if records.contains_key(&id)
                    || !matches!(crate::storage::is_locked(&marker), Ok(false))
                {
                    continue;
                }
                match read_claim(&marker.with_extension("claim")) {
                    Ok(Some(meta)) => recovered.push(RecoveredOrphan {
                        delegate_root: meta.delegate_root,
                        thread_ids: meta.thread_ids.unwrap_or_default(),
                        deleted_marker: Some(marker),
                    }),
                    Ok(None) => {
                        attempted_cleanup = true;
                        if let Err(err) = crate::storage::remove_if_present(&marker) {
                            cleanup_error.get_or_insert_with(|| format!("{id}: {err}"));
                            continue;
                        }
                        if let Some(dir) = marker.parent() {
                            let _ = fs::remove_dir(dir);
                        }
                    }
                    Err(_) => continue, // An unreadable sidecar may be recoverable later.
                }
            }
            Ok((false, (unowned, recovered)))
        })?;
        if attempted_cleanup {
            self.claim_logs.cleanup.report("warning: claimless marker cleanup", cleanup_error);
        }
        Ok(result)
    }

    /// Retire completed roots and narrow partially successful retries. Never recreate
    /// a root or thread already cleared by another daemon.
    pub(in crate::schedules) fn save_recovery_progress(
        &self,
        before: &BTreeMap<String, RecoveredOrphan>,
        remaining: &BTreeMap<String, RecoveredOrphan>,
    ) -> Result<(), ScheduleError> {
        if before == remaining || before.values().all(|o| o.deleted_marker.is_some()) {
            return Ok(());
        }
        self.mutate_snapshot(|snapshot| {
            let mut changed = false;
            for (root, orphan) in before {
                if orphan.deleted_marker.is_some() {
                    continue;
                }
                if let Some(retry) = remaining.get(root) {
                    if let Some(ids) = snapshot.orphan_retries.get_mut(root) {
                        let old_len = ids.len();
                        ids.retain(|id| retry.thread_ids.contains(id));
                        changed |= ids.len() != old_len;
                    }
                } else {
                    changed |= snapshot.orphan_retries.remove(root).is_some();
                }
            }
            Ok((changed, ()))
        })
    }

    pub(in crate::schedules) fn finish_deleted_claim(
        &self,
        orphan: &RecoveredOrphan,
    ) -> Result<(), ScheduleError> {
        let Some(marker) = &orphan.deleted_marker else {
            return Ok(());
        };
        self.mutate_and_persist(|records| {
            let claim = marker.with_extension("claim");
            if let Some(dir) = marker.parent()
                && let Some(id) = dir.file_name().and_then(|id| id.to_str())
                && !records.contains_key(id)
                && !crate::storage::is_locked(marker)?
                && read_claim(&claim)?
                    .is_some_and(|meta| meta.delegate_root == orphan.delegate_root)
            {
                crate::storage::remove_if_present(marker)?;
                crate::storage::remove_if_present(&claim)?;
                let _ = fs::remove_dir(dir);
            }
            Ok((false, ()))
        })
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
    outstanding: Option<BTreeMap<String, Vec<String>>>,
    /// Set when schedule storage or `.started` claim probing failed or saw an
    /// unattributed live lock; fails closed by protecting only `sched-*`
    /// delegates without aborting unrelated interactive thread/delegate recovery.
    pub(crate) protect_all_schedule_delegates: bool,
}

impl LiveScheduleClaims {
    /// Another daemon may have completed a cached retry since the last tick.
    /// Intersect under the thread lock before visiting any newer turn.
    pub(crate) fn retain_outstanding(&self, orphan: &mut RecoveredOrphan) -> bool {
        if orphan.deleted_marker.is_some() {
            return true;
        }
        let Some(outstanding) = &self.outstanding else {
            return true; // Unreadable store is not evidence of completion.
        };
        let Some(ids) = outstanding.get(&orphan.delegate_root) else {
            return false;
        };
        orphan.thread_ids.retain(|id| ids.contains(id));
        true
    }

    pub(crate) fn is_live_delegate(&self, run_id: &str) -> bool {
        let root = schedule_delegate_root(run_id);
        if self.protect_all_schedule_delegates && root.starts_with("sched-") {
            return true;
        }
        self.delegate_roots.contains(root)
    }
}

pub(super) fn valid_targets(root: &str, ids: &[String]) -> bool {
    root.starts_with("sched-")
        && crate::threads::validate_id(root).is_ok()
        && ids.len() <= 2
        && ids.iter().all(|id| crate::threads::validate_id(id).is_ok())
}

fn read_claim(path: &Path) -> io::Result<Option<ClaimMetadata>> {
    let bytes = match crate::storage::read(path, MAX_CLAIM_METADATA_BYTES) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let meta: ClaimMetadata = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if valid_targets(&meta.delegate_root, meta.thread_ids.as_deref().unwrap_or_default()) {
        Ok(Some(meta))
    } else {
        Err(crate::storage::invalid("invalid schedule claim metadata"))
    }
}

/// Probe live schedule delegate claims directly from active `.started` locks on
/// disk (surviving schedule deletion) plus `schedules.json` fallback for legacy
/// markers. Never aborts caller recovery on corrupt/unreadable schedule storage;
/// logs a warning and fails closed for `sched-*` delegates only.
pub(crate) fn live_schedule_claims(
    state_dir: &Path,
    log: &crate::logging::LogThrottle,
) -> LiveScheduleClaims {
    let mut claims = LiveScheduleClaims::default();
    let mut warning = None;
    let mut pending_roots: BTreeMap<(String, String), String> = BTreeMap::new();
    let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
    match ScheduleStore::read_records(&schedules_path) {
        Ok(snapshot) => {
            claims.outstanding = Some(snapshot.orphan_retries);
            for record in snapshot.records.values() {
                for entry in &record.run_history {
                    if entry.status == OccurrenceStatus::Pending
                        && let Some((_, stem)) = parse_occurrence_id(&entry.occurrence_id)
                    {
                        pending_roots.insert(
                            (record.id.clone(), stem.to_owned()),
                            crate::execution_journal::schedule_root(&entry.occurrence_id),
                        );
                    }
                }
            }
        }
        Err(err) => {
            warning = Some(format!("reading {SCHEDULES_FILE_NAME}: {err}"));
            claims.protect_all_schedule_delegates = true;
        }
    }

    let scan_error = visit_markers(
        state_dir,
        |_| true,
        |sched_id, stem, marker| {
            let is_live = match crate::storage::is_locked(marker) {
                Ok(live) => live,
                Err(err) => {
                    warning.get_or_insert_with(|| {
                        format!("lock probe for {sched_id}/{stem}: {err}")
                    });
                    true
                }
            };
            if !is_live {
                return;
            }
            if let Ok(Some(meta)) = read_claim(&marker.with_extension("claim")) {
                claims.delegate_roots.insert(meta.delegate_root);
            } else if let Some(root) = pending_roots.get(&(sched_id.to_owned(), stem.to_owned())) {
                claims.delegate_roots.insert(root.clone());
            } else {
                warning.get_or_insert_with(|| {
                    format!("missing metadata for {sched_id}/{stem}; protecting schedule delegates")
                });
                claims.protect_all_schedule_delegates = true;
            }
        },
    );
    if scan_error.is_some() {
        claims.protect_all_schedule_delegates = true;
    }
    log.report("warning: live schedule claims", warning.or(scan_error));
    claims
}

/// Roots of occurrences that this host could still dispatch. `None` means that
/// the stores cannot prove it, so the caller must keep every schedule receipt.
pub(crate) fn refirable_occurrence_roots(state_dir: &Path) -> Option<BTreeSet<String>> {
    static LOG: std::sync::LazyLock<crate::logging::LogThrottle> =
        std::sync::LazyLock::new(Default::default);
    // Read the claims first. A run that settles between the reads is still in them,
    // and a run that starts there is already pending in the records.
    let claims = live_schedule_claims(state_dir, &LOG);
    let snapshot = ScheduleStore::read_records(&state_dir.join(SCHEDULES_FILE_NAME)).ok()?;
    // Another fleet host can hand the same slot back to this one after a failover.
    if claims.protect_all_schedule_delegates || snapshot.max_fence_epoch > 0 {
        return None;
    }
    let mut roots = claims.delegate_roots;
    roots.extend(snapshot.orphan_retries.into_keys());
    roots.extend(
        snapshot
            .records
            .values()
            .flat_map(|record| &record.run_history)
            .filter(|entry| entry.status == OccurrenceStatus::Pending)
            .map(|entry| crate::execution_journal::schedule_root(&entry.occurrence_id)),
    );
    Some(roots)
}

/// Return the first diagnostic from an incomplete scan. Continue visiting usable
/// siblings, but never treat a partial scan as proof a delegate is unclaimed.
fn visit_markers(
    state_dir: &Path,
    include: impl Fn(&str) -> bool,
    mut visit: impl FnMut(&str, &str, &Path),
) -> Option<String> {
    let mut warning = None;
    let outputs_dir = state_dir.join("schedule-outputs");
    match fs::symlink_metadata(&outputs_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => return Some(format!("probing schedule-outputs: {err}")),
        Ok(meta) => {
            if crate::storage::is_reparse_or_symlink(&meta) || !meta.is_dir() {
                return Some("invalid schedule-outputs directory".into());
            }
        }
    }
    if let Err(err) = crate::storage::verify_dir_no_reparse(&outputs_dir) {
        return Some(format!("verifying schedule-outputs: {err}"));
    }
    let entries = match fs::read_dir(&outputs_dir) {
        Ok(entries) => entries,
        Err(err) => return Some(format!("reading schedule-outputs: {err}")),
    };
    for sched_entry in entries {
        let sched_entry = match sched_entry {
            Ok(entry) => entry,
            Err(err) => {
                warning.get_or_insert_with(|| format!("iterating schedule-outputs: {err}"));
                continue;
            }
        };
        let sched_path = sched_entry.path();
        let sched_meta = match fs::symlink_metadata(&sched_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                warning.get_or_insert_with(|| format!("reading schedule directory: {err}"));
                continue;
            }
        };
        if crate::storage::is_reparse_or_symlink(&sched_meta) {
            warning.get_or_insert_with(|| "redirected schedule-outputs entry".into());
            continue;
        }
        if !sched_meta.is_dir() {
            continue;
        }
        let Some(sched_id) = sched_path.file_name().and_then(|name| name.to_str()) else {
            warning.get_or_insert_with(|| "invalid schedule directory name".into());
            continue;
        };
        if !include(sched_id) {
            continue;
        }
        let files = match fs::read_dir(&sched_path) {
            Ok(files) => files,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                warning.get_or_insert_with(|| format!("reading {sched_id}: {err}"));
                continue;
            }
        };
        for file_entry in files {
            let file_entry = match file_entry {
                Ok(entry) => entry,
                Err(err) => {
                    warning.get_or_insert_with(|| format!("iterating {sched_id}: {err}"));
                    continue;
                }
            };
            let marker = file_entry.path();
            let Some(file_name) = marker.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(stem) = file_name.strip_suffix(".started") else {
                continue;
            };
            if crate::schedules::occurrence::valid_artifact_stem(stem) {
                visit(sched_id, stem, &marker);
            }
        }
    }
    warning
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_output_root_is_throttled_but_still_protects_live_delegates() {
        let dir = crate::storage::tests::TempDir::new("claim-scan-log");
        let outputs = dir.path().join("schedule-outputs");
        let store = ScheduleStore::open(dir.path().join(SCHEDULES_FILE_NAME)).unwrap();
        let live_log = crate::logging::LogThrottle::default();
        let scan = || {
            store.recovery_candidates(&BTreeSet::new()).unwrap();
            let claims = live_schedule_claims(dir.path(), &live_log);
            assert!(!claims.is_live_delegate("unrelated"));
            claims.is_live_delegate("sched-protected")
        };
        fs::write(&outputs, b"not a directory").unwrap();
        for _ in 0..3 {
            assert!(scan());
        }
        assert_eq!(store.claim_logs.scan.suppressed(), 2);
        assert_eq!(live_log.suppressed(), 2);
        fs::remove_file(&outputs).unwrap();
        assert!(!scan());
        fs::write(&outputs, b"unavailable again").unwrap();
        assert!(scan());
        assert_eq!(store.claim_logs.scan.suppressed(), 0);
        assert_eq!(live_log.suppressed(), 0);
    }

    #[test]
    fn schedule_claim_main_console_target_maps_to_work_thread() {
        let expected = crate::threads::scheduled_work_thread_id("daily-check");
        assert_eq!(
            target_threads(
                "daily-check",
                true,
                RunRoute::Thread,
                Some(crate::threads::MAIN_CONSOLE_THREAD_ID),
                false,
            ),
            vec![expected.clone()]
        );
        assert_eq!(
            target_threads("daily-check", true, RunRoute::Thread, Some("  "), false),
            vec![expected.clone()]
        );
        assert_eq!(
            target_threads(
                "daily-check",
                true,
                RunRoute::Thread,
                Some("custom-thread"),
                true,
            ),
            vec!["custom-thread".to_owned(), expected]
        );
    }
}
