//! Reading and pruning the output files kept for retained schedule runs.
use super::*;

impl ScheduleStore {
    pub(in crate::schedules) fn prune_outputs(
        &self,
        old: &BTreeMap<String, ScheduleRecord>,
        new: &BTreeMap<String, ScheduleRecord>,
    ) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        for (id, record) in old {
            let retained = new.get(id);
            if retained.is_some_and(|r| r.run_count == record.run_count) {
                continue;
            }
            for entry in &record.run_history {
                if retained.is_some_and(|r| {
                    r.run_history
                        .iter()
                        .any(|e| e.occurrence_id == entry.occurrence_id)
                }) {
                    continue;
                }
                let Ok(file) = output_path(path, id, &entry.occurrence_id) else {
                    continue;
                };
                if crate::storage::verify_parent_no_reparse(&file).is_err() {
                    continue;
                }
                let started = file.with_extension("started");
                let claim = file.with_extension("claim");
                // After a crash, deletion must leave the unlocked claim for the primary tick.
                let keep_claim = (retained.is_none() && entry.status == OccurrenceStatus::Pending)
                    || crate::storage::is_locked(&started).unwrap_or(true);
                let artifacts: [&Path; 5] = [
                    &file, &started, &claim, &file.with_extension("full"), &file.with_extension("meta"),
                ];
                for artifact in artifacts {
                    if keep_claim && (artifact == started || artifact == claim) { continue; }
                    if !crate::storage::regular_exists_no_follow(artifact).unwrap_or(false) { continue; }
                    if let Err(e) = crate::storage::remove_if_present(artifact) && e.kind() != io::ErrorKind::NotFound {
                        eprintln!("fw-daemon: cannot prune schedule output: {e}");
                    }
                }
                if retained.is_none() {
                    let _ = std::fs::remove_dir(file.parent().unwrap());
                }
            }
        }
    }

    pub(crate) fn run_artifact(
        &self,
        id: &str,
        number: u64,
    ) -> Result<serde_json::Value, ScheduleError> {
        // Only retained runs own output. Never resolve an artifact_ref supplied by a client.
        let missing = || ScheduleError::NotFound(id.into());
        let path = self.path.as_deref().ok_or_else(missing)?;
        let record = self.get(id)?.ok_or_else(missing)?;
        let run = record
            .run_history
            .iter()
            .find(|run| run.run_number == number)
            .ok_or_else(missing)?;
        let file = output_path(path, id, &run.occurrence_id)?;
        artifacts::read_artifact(&file).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => missing(),
            _ => err.into(),
        })
    }

    pub(crate) fn detail(&self, id: &str) -> Result<serde_json::Value, ScheduleError> {
        let record = self
            .get(id)?
            .ok_or_else(|| ScheduleError::NotFound(id.into()))?;
        let mut value = serde_json::json!(record);
        if let Some(path) = self.path.as_deref() {
            for (index, entry) in record.run_history.iter().enumerate() {
                if let Ok(file) = output_path(path, id, &entry.occurrence_id)
                    && let Ok(bytes) = crate::storage::read(&file, LIMIT)
                    && let Ok(output) = String::from_utf8(bytes)
                {
                    let row = &mut value["run_history"][index];
                    row["output"] = output.into();
                    artifacts::attach_metadata(&file, row);
                }
            }
        }
        Ok(value)
    }
}
