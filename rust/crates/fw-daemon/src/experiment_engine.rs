//! Editable, custom-creatable hill-climb experiment definitions for `fw-daemon`.
//!
//! Persists `<state_dir>/experiments.json` with schema-versioned atomic writes under an
//! in-process mutex plus a cross-process sidecar lock. Edits, deletes and epochs check the caller's
//! `expected_revision` (409 on mismatch) and bump `revision` with `checked_add(1)`. An
//! unknown or corrupt store fails closed (503) and is never overwritten. Experiments are
//! globally off by default (`settings.enabled = false`) and each one is off by default.
//! The seeded built-in `thread-rag-ranking` pilot is editable; DELETE resets it.
#![forbid(unsafe_code)]

use crate::experiment_eval::{
    self, EvalError, FloorCheck, MAX_CASES_PER_EPOCH, RatchetPolicy, ScoreSource, SplitScores,
    Verdict,
};
use crate::storage::{
    atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

/// Persisted store filename inside `<state_dir>`.
pub const EXPERIMENTS_FILE_NAME: &str = "experiments.json";
const EXPERIMENTS_LOCK_FILE_NAME: &str = "experiments.json.lock";
/// On-disk schema version this build reads and writes.
pub const EXPERIMENTS_SCHEMA_VERSION: u32 = 1;
/// Seeded built-in Thread RAG retrieval/ranking pilot.
pub const BUILTIN_THREAD_RAG_ID: &str = "thread-rag-ranking";
/// Reserved path segment that can never be an experiment id.
pub const RESERVED_SETTINGS_SEGMENT: &str = "settings";
const MAX_STORE_BYTES: usize = 8 << 20;
const MAX_EXPERIMENTS: usize = 64;
const STORE_LOCK_WAIT: Duration = Duration::from_millis(500);
const STORE_LOCK_POLL: Duration = Duration::from_millis(25);

static STORE_MUTEX: Mutex<()> = Mutex::new(());

#[path = "experiment_definition.rs"]
mod definition;
pub use definition::*;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u32,
    // Never reuse a revision when an id is renamed or deleted and recreated.
    last_revision: u64,
    settings: ExperimentSettings,
    experiments: Vec<Experiment>,
}

/// Store errors; [`ExperimentError::status_and_code`] maps them to HTTP.
#[derive(Clone, Debug, PartialEq)]
pub enum ExperimentError {
    Invalid(&'static str),
    NotFound,
    Duplicate,
    CapacityFull,
    RevisionConflict { current: u64 },
    Conflict(&'static str),
    Disabled(&'static str),
    UnsupportedSchema(u32),
    Unavailable(String),
}

impl From<EvalError> for ExperimentError {
    fn from(err: EvalError) -> Self {
        Self::Invalid(err.code())
    }
}

impl ExperimentError {
    /// HTTP status and stable machine-readable code.
    pub const fn status_and_code(&self) -> (u16, &'static str) {
        match self {
            Self::Invalid(code) => (400, code),
            Self::NotFound => (404, "experiment_not_found"),
            Self::Duplicate => (409, "experiment_already_exists"),
            Self::CapacityFull => (409, "experiment_registry_full"),
            Self::RevisionConflict { .. } => (409, "revision_conflict"),
            Self::Conflict(code) => (409, code),
            Self::Disabled(code) => (403, code),
            Self::UnsupportedSchema(_) => (503, "experiment_store_unsupported_schema"),
            Self::Unavailable(_) => (503, "experiment_store_unavailable"),
        }
    }
}

type Result<T> = std::result::Result<T, ExperimentError>;

fn unavailable(err: impl ToString) -> ExperimentError {
    ExperimentError::Unavailable(err.to_string())
}

fn bump(revision: u64) -> Result<u64> {
    revision
        .checked_add(1)
        .ok_or(ExperimentError::Conflict("revision_overflow"))
}

fn check_revision(current: u64, expected: u64) -> Result<()> {
    if current == expected {
        Ok(())
    } else {
        Err(ExperimentError::RevisionConflict { current })
    }
}

/// File-backed experiment store. Cheap to construct per request.
#[derive(Clone, Debug)]
pub struct ExperimentStore {
    state_dir: PathBuf,
    file_path: PathBuf,
    lock_path: PathBuf,
}

impl ExperimentStore {
    /// Store backed by `<state_dir>/experiments.json`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        let state_dir = state_dir.as_ref().to_path_buf();
        Self {
            file_path: state_dir.join(EXPERIMENTS_FILE_NAME),
            lock_path: state_dir.join(EXPERIMENTS_LOCK_FILE_NAME),
            state_dir,
        }
    }

    /// Global settings plus every experiment (built-in first).
    pub fn list(&self, now: DateTime<Utc>) -> Result<(ExperimentSettings, Vec<Experiment>)> {
        let _guard = STORE_MUTEX.lock().map_err(unavailable)?;
        let doc = self.load(now)?;
        Ok((doc.settings, doc.experiments))
    }

    /// One experiment by id.
    pub fn get(&self, id: &str, now: DateTime<Utc>) -> Result<Experiment> {
        let _guard = STORE_MUTEX.lock().map_err(unavailable)?;
        self.load(now)?
            .experiments
            .into_iter()
            .find(|e| e.id == id)
            .ok_or(ExperimentError::NotFound)
    }

    /// Edit the global default-off switch.
    pub fn put_settings(
        &self,
        expected_revision: u64,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<ExperimentSettings> {
        self.mutate(now, |doc| {
            check_revision(doc.settings.revision, expected_revision)?;
            doc.settings = ExperimentSettings {
                enabled,
                revision: bump(doc.settings.revision)?,
            };
            Ok(doc.settings.clone())
        })
    }

    /// Create a custom experiment (always non-builtin, default off).
    pub fn create(&self, fields: ExperimentFields, now: DateTime<Utc>) -> Result<Experiment> {
        let id = fields
            .id
            .clone()
            .ok_or(ExperimentError::Invalid("missing_experiment_id"))?;
        validate_id(&id)?;
        self.mutate(now, |doc| {
            if id == BUILTIN_THREAD_RAG_ID || doc.experiments.iter().any(|e| e.id == id) {
                return Err(ExperimentError::Duplicate);
            }
            if doc.experiments.len() >= MAX_EXPERIMENTS {
                return Err(ExperimentError::CapacityFull);
            }
            doc.last_revision = bump(doc.last_revision)?;
            let mut exp = Experiment {
                revision: doc.last_revision,
                id: id.clone(),
                name: id.clone(),
                domain: Domain::Custom,
                builtin: false,
                eval_suite: None,
                candidate_params: Map::new(),
                ..builtin_thread_rag(now)
            };
            apply_fields(&mut exp, ExperimentFields { id: None, ..fields })?;
            doc.experiments.push(exp.clone());
            Ok(exp)
        })
    }

    /// Rename or edit a definition, preserving its history and built-in identity.
    pub fn update(
        &self,
        id: &str,
        expected_revision: u64,
        mut fields: ExperimentFields,
        now: DateTime<Utc>,
    ) -> Result<Experiment> {
        self.mutate(now, |doc| {
            let new_id = fields.id.take().filter(|new| new != id);
            if let Some(new) = &new_id {
                validate_id(new)?;
                if doc.experiments.iter().any(|e| &e.id == new) {
                    return Err(ExperimentError::Duplicate);
                }
            }
            let exp = doc
                .experiments
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or(ExperimentError::NotFound)?;
            check_revision(exp.revision, expected_revision)?;
            if let Some(new) = new_id {
                if !exp.builtin && new == BUILTIN_THREAD_RAG_ID {
                    return Err(ExperimentError::Duplicate);
                }
                exp.id = new;
            }
            apply_fields(exp, fields)?;
            doc.last_revision = bump(doc.last_revision)?;
            exp.revision = doc.last_revision;
            exp.updated_at = now;
            Ok(exp.clone())
        })
    }

    /// Remove a custom experiment, or reset the built-in pilot to its defaults.
    pub fn delete(
        &self,
        id: &str,
        expected_revision: u64,
        now: DateTime<Utc>,
    ) -> Result<(bool, Experiment)> {
        self.mutate(now, |doc| {
            let idx = doc
                .experiments
                .iter()
                .position(|e| e.id == id)
                .ok_or(ExperimentError::NotFound)?;
            check_revision(doc.experiments[idx].revision, expected_revision)?;
            if doc.experiments[idx].builtin {
                doc.last_revision = bump(doc.last_revision)?;
                let reset = Experiment {
                    revision: doc.last_revision,
                    ..builtin_thread_rag(now)
                };
                doc.experiments[idx] = reset.clone();
                return Ok((true, reset));
            }
            Ok((false, doc.experiments.remove(idx)))
        })
    }

    /// Evaluate one real epoch result and ratchet the baseline atomically.
    pub fn record_epoch(
        &self,
        id: &str,
        input: EpochResult,
        now: DateTime<Utc>,
    ) -> Result<(Experiment, EpochRecord)> {
        self.mutate(now, |doc| {
            let global_enabled = doc.settings.enabled;
            let exp = doc
                .experiments
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or(ExperimentError::NotFound)?;
            check_revision(exp.revision, input.expected_revision)?;
            if !global_enabled {
                return Err(ExperimentError::Disabled("experiments_disabled"));
            }
            if !exp.enabled {
                return Err(ExperimentError::Disabled("experiment_disabled"));
            }
            if exp.history.len() >= exp.max_epochs as usize {
                return Err(ExperimentError::Conflict("max_epochs_reached"));
            }
            if exp.spent_usd > exp.budget_cap_usd {
                return Err(ExperimentError::Conflict("budget_exhausted"));
            }
            experiment_eval::validate_case_scores(&input.candidate_case_scores)?;
            validate_params(&input.candidate_params)?;
            if let Some(digest) = &input.eval_inputs_sha256 {
                validate_inputs_digest(digest)?;
            }
            if let Some(first) = exp.history.first() {
                if input.source != first.source {
                    return Err(ExperimentError::Conflict("source_mismatch"));
                }
                if !exp.case_ids.iter().eq(input.candidate_case_scores.keys()) {
                    return Err(EvalError::CaseSetMismatch.into());
                }
                if input.eval_inputs_sha256 != exp.eval_inputs_sha256 {
                    return Err(ExperimentError::Conflict("eval_inputs_mismatch"));
                }
            } else {
                exp.eval_inputs_sha256 = input.eval_inputs_sha256;
                exp.case_ids = input.candidate_case_scores.keys().cloned().collect();
            }
            let mut heldout = exp.heldout_cases.clone();
            if heldout.is_empty() {
                let ids = input.candidate_case_scores.keys().cloned().collect();
                heldout = experiment_eval::freeze_heldout(&ids, exp.search_split_ratio)?;
            }
            let candidate = experiment_eval::split_scores(&input.candidate_case_scores, &heldout)?;
            let baseline = match (&exp.baseline, &input.baseline_case_scores) {
                (Some(_), Some(_)) => {
                    return Err(ExperimentError::Invalid("baseline_already_measured"));
                }
                (None, None) => return Err(ExperimentError::Invalid("baseline_required")),
                (Some(b), None) => b.clone(),
                (None, Some(scores)) => {
                    experiment_eval::require_same_cases(scores, &input.candidate_case_scores)?;
                    let split = experiment_eval::split_scores(scores, &heldout)?;
                    Baseline {
                        search_score: split.search,
                        heldout_score: split.heldout,
                        params: exp.candidate_params.clone(),
                        epoch: None,
                    }
                }
            };
            let heldout_floor = match &exp.heldout_case_floor {
                Some(floor) => {
                    require_heldout_floor_case(floor, &heldout)?;
                    let score = input.candidate_case_scores.get(&floor.case_id);
                    Some(FloorCheck {
                        score: *score.ok_or(EvalError::MissingHeldoutCase)?,
                        min_score: floor.min_score,
                    })
                }
                None => None,
            };
            let policy = RatchetPolicy {
                heldout_floor,
                min_heldout_delta: exp.min_heldout_delta,
                budget_cap_usd: exp.budget_cap_usd,
            };
            let base_scores = SplitScores {
                search: baseline.search_score,
                heldout: baseline.heldout_score,
            };
            let outcome = experiment_eval::ratchet(
                base_scores,
                candidate,
                exp.spent_usd,
                input.cost_usd,
                policy,
            )?;
            let epoch = u32::try_from(exp.history.len())
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or(ExperimentError::Conflict("epoch_overflow"))?;
            let record = EpochRecord {
                epoch,
                baseline_search_score: baseline.search_score,
                baseline_heldout_score: baseline.heldout_score,
                candidate_search_score: candidate.search,
                candidate_heldout_score: candidate.heldout,
                cost_usd: input.cost_usd,
                cumulative_cost_usd: outcome.cumulative_cost_usd,
                budget_cap_usd: policy.budget_cap_usd,
                min_heldout_delta: policy.min_heldout_delta,
                heldout_floor_score: heldout_floor.map(|floor| floor.score),
                verdict: outcome.verdict,
                source: input.source,
                candidate_params: input.candidate_params,
                recorded_at: now,
            };
            exp.baseline = Some(if outcome.verdict == Verdict::Keep {
                Baseline {
                    search_score: candidate.search,
                    heldout_score: candidate.heldout,
                    params: record.candidate_params.clone(),
                    epoch: Some(epoch),
                }
            } else {
                baseline
            });
            exp.heldout_cases = heldout;
            exp.spent_usd = outcome.cumulative_cost_usd;
            exp.history.push(record.clone());
            doc.last_revision = bump(doc.last_revision)?;
            exp.revision = doc.last_revision;
            exp.updated_at = now;
            Ok((exp.clone(), record))
        })
    }

    fn mutate<T>(
        &self,
        now: DateTime<Utc>,
        apply: impl FnOnce(&mut Document) -> Result<T>,
    ) -> Result<T> {
        let _mutex = STORE_MUTEX.lock().map_err(unavailable)?;
        ensure_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let _sidecar =
            fw_core::storage::lock_sidecar(&self.lock_path, STORE_LOCK_WAIT, STORE_LOCK_POLL)
                .map_err(unavailable)?;
        let mut doc = self.load(now)?;
        let out = apply(&mut doc)?;
        let bytes = serde_json::to_vec(&doc).map_err(unavailable)?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err(ExperimentError::Conflict("experiment_store_full"));
        }
        atomic(&self.file_path, &bytes, None).map_err(unavailable)?;
        Ok(out)
    }

    /// Load the document. Missing → defaults; unknown schema or corrupt → fail closed.
    fn load(&self, now: DateTime<Utc>) -> Result<Document> {
        verify_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let doc = if regular_exists_no_follow(&self.file_path).map_err(unavailable)? {
            let bytes = read(&self.file_path, MAX_STORE_BYTES).map_err(unavailable)?;
            let value = parse_strict(
                &bytes,
                Limits {
                    max_bytes: MAX_STORE_BYTES,
                    ..Limits::default()
                },
            )
            .map_err(unavailable)?;
            let version = value.get("schema_version").and_then(Value::as_u64);
            if version != Some(u64::from(EXPERIMENTS_SCHEMA_VERSION)) {
                let seen = version
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(u32::MAX);
                return Err(ExperimentError::UnsupportedSchema(seen));
            }
            let doc: Document = serde_json::from_value(value).map_err(unavailable)?;
            let mut ids = BTreeSet::new();
            if doc.experiments.len() > MAX_EXPERIMENTS
                || doc.experiments.iter().filter(|e| e.builtin).count() != 1
            {
                return Err(unavailable("invalid experiment registry"));
            }
            for exp in &doc.experiments {
                if !ids.insert(&exp.id)
                    || exp.revision > doc.last_revision
                    || (!exp.builtin && exp.id == BUILTIN_THREAD_RAG_ID)
                {
                    return Err(unavailable("invalid experiment identity"));
                }
                validate(exp).map_err(|_| unavailable("invalid stored experiment"))?;
                validate_history(exp)?;
            }
            doc
        } else {
            Document {
                schema_version: EXPERIMENTS_SCHEMA_VERSION,
                last_revision: 0,
                settings: ExperimentSettings::default(),
                experiments: vec![builtin_thread_rag(now)],
            }
        };
        Ok(doc)
    }
}

#[cfg(test)]
#[path = "experiment_engine_tests.rs"]
mod tests;
