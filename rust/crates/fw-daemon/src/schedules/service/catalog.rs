//! Native catalog requests and the shared scheduler dispatch contract.

use super::*;
use crate::modular_choices::{
    CALIBRATION_GUARDRAIL, CALIBRATION_ID, LoopCatalogEntry, ModularChoicesStore,
    POLYMATH_GUARDRAIL, POLYMATH_ID, WORKTREE_CLEANUP_ID, WORKTREE_GUARDRAIL, find_catalog_loop,
    resolve_entry,
};

impl ScheduleService {
    /// Queue one explicit firing even when recurrence is off. Never enroll the
    /// loop or move its cadence. The worker applies the catalog admission limits.
    pub fn run_catalog_loop_now(&self, id: &str, now_ms: i64) -> Result<String, ScheduleError> {
        let spec = find_catalog_loop(id).ok_or_else(|| ScheduleError::NotFound(id.into()))?;
        let store = self
            .modular_choices
            .as_ref()
            .filter(|_| self.dispatcher_executes())
            .ok_or_else(|| ScheduleError::Io("catalog scheduler unavailable".into()))?;
        self.ensure_worker()?;
        let config = store
            .load_loops_config()
            .map_err(|err| ScheduleError::Io(err.to_string()))?;
        let entry = resolve_entry(spec, &config);
        let mut pending = self.reserve_pending()?;
        let run = self.catalog_run(store, &entry, now_ms, true);
        let occurrence_id = run.occurrence_id.clone();
        self.lock_retries().manual_lease_ids.insert(occurrence_id.clone());
        pending.push_back(run);
        self.wake.notify_all();
        Ok(occurrence_id)
    }

    pub(super) fn catalog_run(
        &self,
        store: &ModularChoicesStore,
        entry: &LoopCatalogEntry,
        scheduled_for_ms: i64,
        manual: bool,
    ) -> DueScheduleRun {
        // One counter per known ID across cadence changes, re-enrollment and
        // manual requests, including two firings in the same millisecond.
        let run_number = {
            let mut counts = self
                .loop_counts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let count = counts.entry(entry.id.clone()).or_default();
            *count = count.saturating_add(1);
            *count
        };
        let schedule_id = format!("{BUILTIN_LOOP_SCHEDULE_PREFIX}{}", entry.id);
        let epoch = self.store.fleet_epoch();
        let occurrence_id = if epoch.is_some() && !manual {
            crate::schedules::occurrence::fleet_once_id(&schedule_id, scheduled_for_ms)
        } else {
            occurrence_id_for(&schedule_id, run_number, scheduled_for_ms)
        };
        DueScheduleRun {
            core_id: None,
            category: if entry.id == CALIBRATION_ID {
                ScheduleCategory::ModelCalibration
            } else {
                ScheduleCategory::Autopilot
            },
            schedule_id,
            name: entry.name.clone(),
            prompt: dispatch_prompt(store, entry),
            legacy_target: false,
            execution_mode: ExecutionMode::Direct,
            routing: ScheduleRouting {
                fence_epoch: epoch.unwrap_or_default(),
                read_only: false, target_node: None,
                actions_mode: entry.actions_mode,
                ..Default::default()
            },
            use_schedule_provider: false,
            target_thread_id: None,
            provider: explicit_schedule_provider(&entry.provider).map(str::to_owned),
            model: None,
            compute: entry.compute,
            reasoning_effort: None,
            scheduled_for_ms,
            run_number,
            occurrence_id,
        }
    }
}

fn dispatch_prompt(store: &ModularChoicesStore, entry: &LoopCatalogEntry) -> String {
    let tail = loop_guardrail(entry.actions_mode);
    let body = entry.prompt.as_str();
    if entry.id == crate::oss_harvest::OSS_HARVEST_ID {
        return crate::oss_harvest::dispatch_prompt(&entry.name, body, &tail);
    }
    let mut header = format!("[Fleet Watch Loop: {} ({})] ", entry.name, entry.id);
    let guard = match entry.id.as_str() {
        WORKTREE_CLEANUP_ID => WORKTREE_GUARDRAIL,
        CALIBRATION_ID => CALIBRATION_GUARDRAIL,
        POLYMATH_ID => POLYMATH_GUARDRAIL,
        _ => "",
    };
    if !guard.is_empty() {
        header.push_str(guard);
        header.push(' ');
    }
    if entry.id == POLYMATH_ID {
        let fixed = header.len() + " ".len() + tail.len();
        let expanded = crate::packs::polymath_investigation_prompt(
            store.state_dir(),
            body,
            crate::packs::POLYMATH_MAX_PROMPT_BYTES.saturating_sub(fixed),
        );
        return format!("{header}{expanded} {tail}");
    }
    format!("{header}{body} {tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modular_choices::{LOOPS_CONFIG_FILE_NAME, LoopsConfig};

    #[test]
    fn broken_catalog_still_reports_each_tick_and_rearms_after_repair() {
        let dir = crate::storage::tests::TempDir::new("catalog-log");
        let path = dir.path().join(LOOPS_CONFIG_FILE_NAME);
        let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(RecordOnlyDispatcher))
            .with_modular_choices(ModularChoicesStore::new(dir.path()));
        std::fs::write(&path, b"{").unwrap();
        for tick in 0..3 {
            assert!(service.tick(tick).loops_error.is_some());
        }
        assert_eq!(service.catalog_log.suppressed(), 2);
        std::fs::write(&path, serde_json::to_vec(&LoopsConfig::default()).unwrap()).unwrap();
        assert!(service.tick(3).loops_error.is_none());
        std::fs::write(&path, b"{").unwrap();
        assert!(service.tick(4).loops_error.is_some());
        assert_eq!(service.catalog_log.suppressed(), 0);
    }
}
