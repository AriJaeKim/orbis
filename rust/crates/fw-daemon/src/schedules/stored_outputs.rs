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
                let artifacts: [&Path; 6] = [
                    &file,
                    &started,
                    &claim,
                    &file.with_extension("full"),
                    &file.with_extension("meta"),
                    &file.with_extension("staged"),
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

    pub(in crate::schedules) fn prune_staged_outputs(snapshot: &mut super::store::ScheduleSnapshot) {
        if snapshot.staged_outputs.is_empty() {
            return;
        }
        let records = &snapshot.records;
        snapshot.staged_outputs.retain(|occ| {
            records
                .values()
                .any(|r| r.run_history.iter().any(|e| e.occurrence_id == *occ))
        });
    }

    pub(in crate::schedules) fn stage_outputs(
        &self,
        path: &Path,
        publications: &[(String, String, &Output)],
    ) -> Result<(), ScheduleError> {
        let mut staged_files = Vec::with_capacity(publications.len());
        for (id, occ, output) in publications {
            let result = output_path(path, id, occ).and_then(|file| {
                output.stage(&file)?;
                Ok(file)
            });
            match result {
                Ok(file) => staged_files.push(file),
                Err(err) => {
                    eprintln!("schedule output stage failed ({id}/{occ}): {err}");
                    for file in staged_files {
                        if let Err(rm_err) = artifacts::remove_staged(&file) {
                            eprintln!(
                                "schedule staged output cleanup failed ({}): {rm_err}",
                                file.display()
                            );
                        }
                    }
                    return Err(ScheduleError::Io(format!(
                        "schedule output stage failed ({id}/{occ}): {err}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(in crate::schedules) fn publish_outputs(
        &self,
        path: &Path,
        publications: &[(String, String, &Output)],
    ) -> Vec<(String, String, Output)> {
        let mut failed = Vec::new();
        let result = self.mutate_and_persist(|staged| {
            for (id, occ, output) in publications {
                if !staged
                    .get(id)
                    .is_some_and(|r| r.run_history.iter().any(|e| e.occurrence_id == *occ))
                {
                    if let Ok(file) = output_path(path, id, occ)
                        && let Err(err) = artifacts::remove_staged(&file)
                    {
                        eprintln!("schedule staged output remove failed ({id}/{occ}): {err}");
                    }
                    continue;
                }
                #[cfg(test)]
                if std::env::var_os("FW_TEST_EXIT_BEFORE_SCHEDULE_OUTPUT").is_some() {
                    std::process::exit(44);
                }
                if let Err(err) = output_path(path, id, occ).and_then(|file| {
                    crate::storage::ensure_dir_no_reparse(file.parent().unwrap())?;
                    output.write(&file)
                }) {
                    eprintln!("schedule output write failed ({id}/{occ}): {err}");
                    failed.push((id.clone(), occ.clone(), (*output).clone()));
                }
                #[cfg(test)]
                if std::env::var_os("FW_TEST_EXIT_AFTER_SCHEDULE_OUTPUT").is_some() {
                    std::process::exit(43);
                }
            }
            Ok((false, ()))
        });
        if result.is_err() {
            self.mark_output_recovery();
            return publications
                .iter()
                .map(|(id, occ, out)| (id.clone(), occ.clone(), (*out).clone()))
                .collect();
        }
        if !failed.is_empty() {
            self.mark_output_recovery();
        }
        failed
    }

    pub(in crate::schedules) fn finish_staged_outputs(&self) -> Result<(), ScheduleError> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        if !self.take_output_recovery() {
            return Ok(());
        }
        let mut first_err: Option<ScheduleError> = None;
        let mut retry = false;
        let res = self.mutate_snapshot(|snapshot| {
            if snapshot.staged_outputs.is_empty() {
                return Ok((false, ()));
            }
            let mut changed = false;
            for (id, record) in &snapshot.records {
                for entry in &record.run_history {
                    if entry.status == OccurrenceStatus::Pending
                        || !snapshot.staged_outputs.contains(&entry.occurrence_id)
                    {
                        continue;
                    }
                    let Ok(file) = output_path(path, id, &entry.occurrence_id) else {
                        continue;
                    };
                    match artifacts::read_staged(&file) {
                        Ok(None) => {}
                        Ok(Some(output)) => {
                            if let Err(err) = output.write(&file) {
                                eprintln!(
                                    "schedule staged output write failed ({id}/{}): {err}",
                                    entry.occurrence_id
                                );
                                first_err.get_or_insert_with(|| ScheduleError::Io(err.to_string()));
                                retry = true;
                            } else {
                                snapshot.staged_outputs.remove(&entry.occurrence_id);
                                changed = true;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                            eprintln!(
                                "schedule staged output corrupt ({id}/{}): {err}; removing",
                                entry.occurrence_id
                            );
                            if let Err(rm_err) = artifacts::remove_staged(&file) {
                                eprintln!(
                                    "schedule staged output remove failed ({id}/{}): {rm_err}",
                                    entry.occurrence_id
                                );
                            }
                            snapshot.staged_outputs.remove(&entry.occurrence_id);
                            changed = true;
                        }
                        Err(err) => {
                            first_err.get_or_insert_with(|| ScheduleError::Io(err.to_string()));
                            retry = true;
                        }
                    }
                }
            }
            Ok((changed, ()))
        });
        if retry || res.is_err() {
            self.mark_output_recovery();
        }
        res?;
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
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
