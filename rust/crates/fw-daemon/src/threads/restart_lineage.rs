#![forbid(unsafe_code)]

//! Storage of restart continuation lineage in `prompt-turns.sqlite3`.
//!
//! Older binaries kept one `sessions/restart-runs/<thread>.json` per thread. A
//! file that is still present is newer than the database row, because only an
//! older binary writes it. It is imported and then removed.

use super::*;
use crate::restart_continuation::{ContinuationPlan, DEFAULT_MAX_CONSECUTIVE_RESTARTS, RunRecord};
use crate::web_host_routes::durable_turn::{Lineage, LineageEvent, LineageRecord};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

const MAX_RESTART_RECORD_BYTES: usize = 4096;

/// Shape of a legacy `restart-runs` file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRecordedRun {
    runs: Vec<RunRecord>,
    continuation: Option<ContinuationPlan>,
}

fn sqlite(error: rusqlite::Error) -> StoreError {
    StoreError::Io(io::Error::other(error))
}

fn validated(record: LineageRecord) -> Result<LineageRecord, StoreError> {
    if record.runs.is_empty() || record.runs.len() > DEFAULT_MAX_CONSECUTIVE_RESTARTS as usize + 1 {
        return Err(StoreError::Corrupt("invalid restart run history length".into()));
    }
    for run in &record.runs {
        validate_id(&run.id).map_err(|error| StoreError::Corrupt(error.to_string()))?;
    }
    Ok(record)
}

impl ThreadStore {
    /// Shared handle on the lineage rows, connected on first use. Call this
    /// before taking `thread_lock`: connecting takes the database's own sidecar
    /// lock, and no SQLite write transaction is open while either is awaited.
    pub(super) fn lineage(&self) -> Result<Arc<Lineage>, StoreError> {
        let mut slot = self
            .lineage
            .lock()
            .map_err(|_| StoreError::Io(io::Error::other("lineage handle poisoned")))?;
        if let Some(lineage) = slot.as_ref() {
            return Ok(Arc::clone(lineage));
        }
        let lineage = Arc::new(Lineage::for_dir(self.state_dir()).map_err(sqlite)?);
        *slot = Some(Arc::clone(&lineage));
        Ok(lineage)
    }

    /// Threads that still have a legacy file. A non-directory at the legacy
    /// path fails closed instead of being read through.
    pub(super) fn legacy_restart_threads(&self) -> Result<Vec<String>, StoreError> {
        match fs::symlink_metadata(&self.restart_runs_dir) {
            Ok(meta) if !crate::storage::is_reparse_or_symlink(&meta) && meta.is_dir() => {}
            Ok(_) => return Err(StoreError::Io(crate::storage::invalid("invalid restart-runs dir"))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        }
        let mut threads = Vec::new();
        for entry in fs::read_dir(&self.restart_runs_dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && let Some(thread_id) = path.file_stem().and_then(|name| name.to_str())
                && validate_id(thread_id).is_ok()
            {
                threads.push(thread_id.to_owned());
            }
        }
        Ok(threads)
    }

    /// Move one thread's legacy file into the database. The caller holds `thread_lock`.
    fn import_legacy_restart_run(&self, lineage: &Lineage, thread_id: &str) -> Result<(), StoreError> {
        crate::storage::verify_dir_no_reparse(&self.restart_runs_dir)?;
        let path = self.restart_runs_dir.join(format!("{thread_id}.json"));
        let raw = match read(&path, MAX_RESTART_RECORD_BYTES) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let legacy: LegacyRecordedRun = parse_strict_record(&raw, MAX_RESTART_RECORD_BYTES)?;
        let record = validated(LineageRecord {
            runs: legacy.runs,
            continuation: legacy.continuation,
            halt_reason: None,
        })?;
        lineage.save(thread_id, &record, None).map_err(sqlite)?;
        // A file left behind would overwrite newer rows on the next read.
        fs::remove_file(&path)?;
        // Best effort: the directory stays while any other thread's file does.
        let _ = fs::remove_dir(&self.restart_runs_dir);
        Ok(())
    }

    /// The caller holds `thread_lock`.
    pub(super) fn read_recorded_run(
        &self,
        lineage: &Lineage,
        thread_id: &str,
    ) -> Result<Option<LineageRecord>, StoreError> {
        self.load_restart_run(lineage, thread_id, true)
    }

    pub(super) fn load_restart_run(
        &self, lineage: &Lineage, thread_id: &str, check_legacy: bool,
    ) -> Result<Option<LineageRecord>, StoreError> {
        validate_id(thread_id)?;
        if check_legacy {
            self.import_legacy_restart_run(lineage, thread_id)?;
        }
        lineage.load(thread_id).map_err(sqlite)?.map(validated).transpose()
    }

    /// The caller holds `thread_lock`.
    pub(super) fn write_recorded_run(
        lineage: &Lineage,
        thread_id: &str,
        record: &LineageRecord,
        event: Option<LineageEvent<'_>>,
    ) -> Result<(), StoreError> {
        lineage.save(thread_id, record, event).map_err(sqlite)
    }

    /// The recorded lineage of one thread, for callers outside this module.
    #[cfg(test)]
    pub(crate) fn recorded_run(&self, thread_id: &str) -> Result<Option<LineageRecord>, StoreError> {
        validate_id(thread_id)?;
        let lineage = self.lineage()?;
        let _guard = self.thread_lock()?;
        self.read_recorded_run(&lineage, thread_id)
    }

    /// Threads whose newest run is still `Running` or halted (for note repair), legacy files included.
    pub(super) fn unsettled_restart_threads(
        &self, lineage: &Lineage, legacy: &HashSet<String>,
    ) -> Result<BTreeSet<String>, StoreError> {
        let mut threads: BTreeSet<String> = legacy.iter().cloned().collect();
        threads.extend(lineage.running_threads().map_err(sqlite)?);
        threads.extend(lineage.halted_threads().map_err(sqlite)?);
        Ok(threads)
    }
}
