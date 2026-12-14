//! Layer 4: atomic, locked, fail-closed persistence and the engine driver.
//!
//! State lives in `<state_dir>/model_drift_state.json`, written with
//! [`crate::storage::atomic`] behind the same no-reparse/no-follow guards as
//! the provider capability store. A corrupt or redirected file fails closed
//! (`StoreUnavailable`) and is never overwritten.

use super::{
    DriftError,
    canary::{
        CanaryLedger, CanaryResult, CanaryRunner, CanarySkip, UnconfiguredCanaryRunner,
        effective_cooldown_ms,
    },
    config::{DriftConfig, DriftConfigPatch},
    routing::{Candidate, LiveSnapshot, RankedCandidate, rank_eligible_candidates},
    state::{LoadState, LoadTracker, Transition},
    telemetry::{Assessment, DriftReason, ModelTelemetry, TurnOutcome},
};
use crate::{
    provider_eval::{validate_model_id, validate_provider_id},
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

#[path = "store_canary.rs"]
mod canary_exec;
use canary_exec::plan_canary;

/// File name of the persisted drift state inside `<state_dir>`.
pub const MODEL_DRIFT_FILE_NAME: &str = "model_drift_state.json";
/// Current persisted schema version.
pub const MODEL_DRIFT_SCHEMA_VERSION: u8 = 1;
/// Upper bound on the persisted file (1 MiB).
pub const MAX_DRIFT_FILE_BYTES: usize = 1024 * 1024;
/// Tracked `(provider, model, task_kind)` keys; the least recently seen is evicted.
pub const MAX_TRACKED_MODELS: usize = 256;
/// Bounded state-transition history ring.
pub const MAX_HISTORY_EVENTS: usize = 128;
/// Task kind used when none (or an unusable one) is supplied.
pub const DEFAULT_TASK_KIND: &str = "general";
/// Longest accepted task kind identifier.
pub const MAX_TASK_KIND_LEN: usize = 32;
const KEY_SEPARATOR: &str = "::";

/// What caused a recorded transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionCause {
    Passive,
    Canary,
}

/// One entry of the bounded transition history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEvent {
    pub at_ms: i64,
    pub key: String,
    pub from: LoadState,
    pub to: LoadState,
    pub cause: TransitionCause,
}

/// Drift state of one `(provider, model, task_kind)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    pub provider: String,
    pub model: String,
    pub task_kind: String,
    pub telemetry: ModelTelemetry,
    pub tracker: LoadTracker,
    pub canary: CanaryLedger,
    pub canary_failed: bool,
    pub health: Option<f64>,
    pub reasons: Vec<DriftReason>,
    pub last_seen_ms: i64,
}

impl ModelEntry {
    fn refresh(&mut self, a: &Assessment) {
        self.health = a.health;
        self.reasons.clone_from(&a.reasons);
        if self.canary_failed {
            self.reasons.push(DriftReason::CanaryFailed);
        }
    }

    /// Live view used by advisory routing.
    #[must_use]
    pub fn live_snapshot(&self, cfg: &DriftConfig, now_ms: i64) -> LiveSnapshot {
        let since = self
            .canary
            .last_attempt_ms
            .map_or(self.tracker.since_ms, |last| {
                last.max(self.tracker.since_ms)
            });
        LiveSnapshot {
            state: self.tracker.state,
            health: self.health,
            canary_failed: self.canary_failed,
            recovery_probe_eligible: self.tracker.state.is_unhealthy()
                && now_ms.saturating_sub(since) >= effective_cooldown_ms(cfg),
        }
    }
}

/// Whole persisted document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriftFile {
    pub schema_version: u8,
    pub updated_at_ms: i64,
    pub config: DriftConfig,
    pub canary_tokens_spent_total: u64,
    pub models: BTreeMap<String, ModelEntry>,
    pub history: Vec<HistoryEvent>,
}

impl DriftFile {
    fn validate(&self) -> Result<(), DriftError> {
        self.config.validate()?;
        if self.models.len() > MAX_TRACKED_MODELS || self.history.len() > MAX_HISTORY_EVENTS {
            return Err(DriftError::StoreUnavailable);
        }
        for (key, e) in &self.models {
            if *key != model_key(&e.provider, &e.model, &e.task_kind) {
                return Err(DriftError::StoreUnavailable);
            }
        }
        Ok(())
    }

    pub(crate) fn push_history(
        &mut self,
        at_ms: i64,
        key: &str,
        t: Transition,
        cause: TransitionCause,
    ) {
        self.history.push(HistoryEvent {
            at_ms,
            key: key.to_owned(),
            from: t.from,
            to: t.to,
            cause,
        });
        let overflow = self.history.len().saturating_sub(MAX_HISTORY_EVENTS);
        self.history.drain(..overflow);
    }

    pub(crate) fn make_room(&mut self, key: &str) {
        while !self.models.contains_key(key) && self.models.len() >= MAX_TRACKED_MODELS {
            let Some(oldest) = self
                .models
                .iter()
                .min_by_key(|(_, e)| e.last_seen_ms)
                .map(|(k, _)| k.clone())
            else {
                return;
            };
            self.models.remove(&oldest);
        }
    }
}

/// Canary part of an [`OutcomeReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CanaryReport {
    pub ran: bool,
    pub skipped: Option<CanarySkip>,
    pub result: Option<CanaryResult>,
    pub fail_code: Option<String>,
    pub tokens_used: u32,
}

/// Result of recording one passive outcome.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OutcomeReport {
    pub recorded: bool,
    pub key: String,
    pub load_state: LoadState,
    pub health: Option<f64>,
    pub reasons: Vec<DriftReason>,
    pub canary: CanaryReport,
}

/// `provider::model::task_kind`.
#[must_use]
pub fn model_key(provider: &str, model: &str, task_kind: &str) -> String {
    format!("{provider}{KEY_SEPARATOR}{model}{KEY_SEPARATOR}{task_kind}")
}

/// Validate a task kind: lowercase ASCII alnum plus `_`/`-`, 1..=32 bytes.
pub fn validate_task_kind(kind: &str) -> Result<(), DriftError> {
    let ok = (1..=MAX_TASK_KIND_LEN).contains(&kind.len())
        && kind.as_bytes()[0].is_ascii_alphanumeric()
        && kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(DriftError::InvalidInput("invalid_task_kind"))
    }
}

/// Map a free-text provider-outcome category to a task kind, if it is usable.
#[must_use]
pub fn task_kind_from_category(category: Option<&str>) -> Option<String> {
    let kind = category?.trim().to_ascii_lowercase();
    validate_task_kind(&kind).is_ok().then_some(kind)
}

/// Atomic, fail-closed drift store.
#[derive(Clone)]
pub struct ModelDriftStore {
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
    runner: Arc<dyn CanaryRunner>,
}

impl fmt::Debug for ModelDriftStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelDriftStore")
            .field("state_dir", &self.state_dir)
            .finish_non_exhaustive()
    }
}

impl ModelDriftStore {
    /// Store with the fail-closed [`UnconfiguredCanaryRunner`].
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self::with_runner(state_dir, Arc::new(UnconfiguredCanaryRunner))
    }

    /// Store with an injected [`CanaryRunner`].
    #[must_use]
    pub fn with_runner(state_dir: impl Into<PathBuf>, runner: Arc<dyn CanaryRunner>) -> Self {
        Self {
            state_dir: state_dir.into(),
            lock: Arc::new(Mutex::new(())),
            runner,
        }
    }

    /// `<state_dir>/model_drift_state.json`.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(MODEL_DRIFT_FILE_NAME)
    }

    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn load_unlocked(&self) -> Result<DriftFile, DriftError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|_| DriftError::StoreUnavailable)?;
        let path = self.path();
        if !regular_exists_no_follow(&path).map_err(|_| DriftError::StoreUnavailable)? {
            return Ok(DriftFile {
                schema_version: MODEL_DRIFT_SCHEMA_VERSION,
                ..DriftFile::default()
            });
        }
        let bytes = read(&path, MAX_DRIFT_FILE_BYTES).map_err(|_| DriftError::StoreUnavailable)?;
        let limits = Limits {
            max_bytes: MAX_DRIFT_FILE_BYTES,
            ..Limits::default()
        };
        let value = parse_strict(&bytes, limits).map_err(|_| DriftError::StoreUnavailable)?;
        let file: DriftFile =
            serde_json::from_value(value).map_err(|_| DriftError::StoreUnavailable)?;
        if file.schema_version != MODEL_DRIFT_SCHEMA_VERSION {
            return Err(DriftError::StoreUnavailable);
        }
        file.validate()?;
        Ok(file)
    }

    fn save_unlocked(&self, file: &mut DriftFile, now_ms: i64) -> Result<(), DriftError> {
        file.schema_version = MODEL_DRIFT_SCHEMA_VERSION;
        file.updated_at_ms = now_ms;
        file.validate()?;
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| DriftError::StoreUnavailable)?;
        let path = self.path();
        let _ = regular_exists_no_follow(&path).map_err(|_| DriftError::StoreUnavailable)?;
        let bytes = serde_json::to_vec(file).map_err(|_| DriftError::StoreUnavailable)?;
        if bytes.len() > MAX_DRIFT_FILE_BYTES {
            return Err(DriftError::InvalidInput("store_capacity_exceeded"));
        }
        atomic(&path, &bytes, None).map_err(|_| DriftError::StoreUnavailable)
    }

    /// Load the whole persisted state (defaults when absent).
    pub fn load(&self) -> Result<DriftFile, DriftError> {
        let _g = self.guard();
        self.load_unlocked()
    }

    /// Validate and apply a partial config update atomically.
    pub fn patch_config(
        &self,
        patch: &DriftConfigPatch,
        now_ms: i64,
    ) -> Result<DriftConfig, DriftError> {
        let _g = self.guard();
        let mut file = self.load_unlocked()?;
        file.config = file.config.patched(patch)?;
        self.save_unlocked(&mut file, now_ms)?;
        Ok(file.config)
    }

    /// Record one passive turn outcome (zero tokens). Runs at most one
    /// micro-canary, outside the lock, when the gate allows it.
    pub fn record_outcome(
        &self,
        o: &TurnOutcome,
        now_ms: i64,
    ) -> Result<OutcomeReport, DriftError> {
        validate_provider_id(&o.provider)
            .map_err(|_| DriftError::InvalidInput("invalid_provider_id"))?;
        validate_model_id(&o.model).map_err(|_| DriftError::InvalidInput("invalid_model_id"))?;
        let task_kind = o
            .task_kind
            .clone()
            .unwrap_or_else(|| DEFAULT_TASK_KIND.to_owned());
        validate_task_kind(&task_kind)?;
        o.validate_signals()?;
        let key = model_key(&o.provider, &o.model, &task_kind);

        let (mut report, probe) = {
            let _g = self.guard();
            let mut file = self.load_unlocked()?;
            if !file.config.enabled {
                return Ok(OutcomeReport {
                    recorded: false,
                    key,
                    load_state: LoadState::Unknown,
                    health: None,
                    reasons: Vec::new(),
                    canary: CanaryReport {
                        skipped: Some(CanarySkip::Disabled),
                        ..CanaryReport::default()
                    },
                });
            }
            file.make_room(&key);
            let cfg = file.config.clone();
            let entry = file
                .models
                .entry(key.clone())
                .or_insert_with(|| ModelEntry {
                    provider: o.provider.clone(),
                    model: o.model.clone(),
                    task_kind: task_kind.clone(),
                    telemetry: ModelTelemetry::default(),
                    tracker: LoadTracker {
                        since_ms: now_ms,
                        ..LoadTracker::default()
                    },
                    canary: CanaryLedger::default(),
                    canary_failed: false,
                    health: None,
                    reasons: Vec::new(),
                    last_seen_ms: now_ms,
                });
            let freeze = entry.tracker.state.is_unhealthy();
            entry.telemetry.observe(o, now_ms, freeze);
            entry.last_seen_ms = now_ms;
            let assessment = entry.telemetry.assess();
            let transition = entry
                .tracker
                .step(&assessment, entry.telemetry.samples, &cfg, now_ms);
            if entry.tracker.state == LoadState::Optimal {
                entry.canary_failed = false;
            }
            entry.refresh(&assessment);
            let plan = plan_canary(entry, &cfg, &key, now_ms);
            let report = OutcomeReport {
                recorded: true,
                key: key.clone(),
                load_state: entry.tracker.state,
                health: entry.health,
                reasons: entry.reasons.clone(),
                canary: CanaryReport {
                    skipped: plan.as_ref().err().copied(),
                    ..CanaryReport::default()
                },
            };
            if let Some(t) = transition {
                file.push_history(now_ms, &key, t, TransitionCause::Passive);
            }
            self.save_unlocked(&mut file, now_ms)?;
            (report, plan.ok())
        };
        if let Some(probe) = probe {
            self.run_canary(&key, &probe, now_ms, &mut report)?;
        }
        Ok(report)
    }

    /// Live snapshot for one key, or `None` when disabled or untracked.
    pub fn live_snapshot(
        &self,
        provider: &str,
        model: &str,
        task_kind: &str,
        now_ms: i64,
    ) -> Result<Option<LiveSnapshot>, DriftError> {
        let file = self.load()?;
        Ok(file
            .config
            .enabled
            .then(|| {
                file.models
                    .get(&model_key(provider, model, task_kind))
                    .map(|e| e.live_snapshot(&file.config, now_ms))
            })
            .flatten())
    }

    /// Advisory ranking of `candidates` for `task_kind`; see
    /// [`rank_eligible_candidates`].
    pub fn rank_eligible_candidates(
        &self,
        candidates: &[Candidate],
        task_kind: &str,
        allowed_providers: Option<&[String]>,
        now_ms: i64,
    ) -> Result<Vec<RankedCandidate>, DriftError> {
        let file = self.load()?;
        let live = |c: &Candidate| {
            file.config.enabled.then(|| {
                file.models
                    .get(&model_key(&c.provider, &c.model, task_kind))
                    .map(|e| e.live_snapshot(&file.config, now_ms))
            })?
        };
        Ok(rank_eligible_candidates(
            candidates,
            allowed_providers,
            &live,
        ))
    }
}
