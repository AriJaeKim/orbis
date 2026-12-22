//! The persisted drift document and its fail-closed validation.
//!
//! Every validation failure of loaded state (bad config, corrupt timestamps,
//! oversized maps) is [`DriftError::StoreUnavailable`]; `InvalidInput` is
//! reserved for incoming request payloads.

use super::{HistoryEvent, ModelEntry, TransitionCause, model_key};
use crate::model_drift::{
    DriftError,
    canary::{CanaryBudget, NONCE_HEX_LEN},
    catalog::{
        CatalogDriftEntry, MAX_CATALOG_DRIFT_ENTRIES, MAX_CATALOG_DRIFT_SEEN_IDS,
        MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS, is_valid_entry_id, is_valid_seen_overflow_hex,
        is_valid_snapshot_digest,
    },
    config::{DriftConfig, MAX_CANARY_COOLDOWN_SECS, MS_PER_DAY},
    routing::LiveSnapshot,
    state::Transition,
    telemetry::{MAX_TIMESTAMP_MS, valid_timestamp_ms},
};
use crate::provider_eval::{validate_model_id_format, validate_provider_id};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Tracked `(provider, model, task_kind)` keys; the least recently seen is evicted.
pub const MAX_TRACKED_MODELS: usize = 256;
/// Bounded state-transition history ring.
pub const MAX_HISTORY_EVENTS: usize = 128;
/// Tracked `(provider, model)` canary budgets. Never evicted with telemetry.
pub const MAX_CANARY_BUDGETS: usize = 1024;
const BUDGET_SEPARATOR: &str = "::";
const MS_PER_SEC_I64: i64 = 1000;

/// `provider::model`: the key of the shared canary budget.
#[must_use]
pub fn budget_key(provider: &str, model: &str) -> String {
    format!("{provider}{BUDGET_SEPARATOR}{model}")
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
    /// Canary cooldown and daily allowance per `(provider, model)`, independent
    /// of task kind and of telemetry eviction.
    #[serde(default)]
    pub canary_budgets: BTreeMap<String, CanaryBudget>,
    pub history: Vec<HistoryEvent>,
    /// Deduplicated live-catalog new-model and schema-drift notifications.
    #[serde(default)]
    pub catalog_drift: Vec<CatalogDriftEntry>,
    /// Bounded deduplication ledger of previously observed catalog drift entry IDs
    /// so replaying >256-model catalogs never re-triggers alerts after rotation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_drift_seen_ids: Vec<String>,
    /// Compact hex-encoded Bloom filter for drift entry IDs evicted beyond
    /// [`MAX_CATALOG_DRIFT_SEEN_IDS`], preventing false re-alerts on >4,096 catalogs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_drift_seen_overflow: Option<String>,
    /// Bounded ring of recent catalog observation snapshot SHA-256 digests so
    /// unchanged replays of >4,096-signature catalogs short-circuit cleanly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_drift_snapshot_digests: Vec<String>,
}

impl DriftFile {
    pub(super) fn validate(&self) -> Result<(), DriftError> {
        self.config
            .validate()
            .map_err(|_| DriftError::StoreUnavailable)?;
        if self.models.len() > MAX_TRACKED_MODELS
            || self.history.len() > MAX_HISTORY_EVENTS
            || self.canary_budgets.len() > MAX_CANARY_BUDGETS
            || self.catalog_drift.len() > MAX_CATALOG_DRIFT_ENTRIES
            || self.catalog_drift_seen_ids.len() > MAX_CATALOG_DRIFT_SEEN_IDS
            || self.catalog_drift_snapshot_digests.len() > MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS
            || !valid_timestamp_ms(self.updated_at_ms)
            || self.history.iter().any(|h| !valid_timestamp_ms(h.at_ms))
        {
            return Err(DriftError::StoreUnavailable);
        }
        for (key, e) in &self.models {
            if *key != model_key(&e.provider, &e.model, &e.task_kind)
                || !valid_timestamp_ms(e.last_seen_ms)
                || !valid_timestamp_ms(e.tracker.since_ms)
                || e.canary.canary_id.is_some() != e.canary.last_checked_at.is_some()
                || e.canary.last_checked_at.is_some_and(|t| !valid_timestamp_ms(t))
                || e.canary.canary_id.as_ref().is_some_and(|id| {
                    id.len() != NONCE_HEX_LEN || !id.bytes().all(|b| b.is_ascii_hexdigit())
                        || e.canary.last_result.is_none()
                })
            {
                return Err(DriftError::StoreUnavailable);
            }
            e.telemetry.validate()?;
        }
        for (key, b) in &self.canary_budgets {
            let named = key.split_once(BUDGET_SEPARATOR).is_some_and(|(p, m)| {
                validate_provider_id(p).is_ok() && validate_model_id_format(m).is_ok()
            });
            let day_ok = (0..=MAX_TIMESTAMP_MS / MS_PER_DAY).contains(&b.day_bucket);
            if !named || !day_ok || b.last_attempt_ms.is_some_and(|t| !valid_timestamp_ms(t)) {
                return Err(DriftError::StoreUnavailable);
            }
        }
        let mut seen_ids = HashSet::with_capacity(self.catalog_drift.len());
        let mut seen_sigs = HashSet::with_capacity(self.catalog_drift.len());
        for entry in &self.catalog_drift {
            entry.validate()?;
            if !seen_ids.insert(entry.id.as_str())
                || !seen_sigs.insert((
                    entry.provider.as_str(),
                    entry.model_id.as_str(),
                    entry.option_signature.as_str(),
                ))
            {
                return Err(DriftError::StoreUnavailable);
            }
        }
        let mut dedup_seen = HashSet::with_capacity(self.catalog_drift_seen_ids.len());
        for id in &self.catalog_drift_seen_ids {
            if !is_valid_entry_id(id) || !dedup_seen.insert(id.as_str()) {
                return Err(DriftError::StoreUnavailable);
            }
        }
        if let Some(ref overflow) = self.catalog_drift_seen_overflow
            && !is_valid_seen_overflow_hex(overflow)
        {
            return Err(DriftError::StoreUnavailable);
        }
        let mut snap_seen = HashSet::with_capacity(self.catalog_drift_snapshot_digests.len());
        for digest in &self.catalog_drift_snapshot_digests {
            if !is_valid_snapshot_digest(digest) || !snap_seen.insert(digest.as_str()) {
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

    /// Evict least-recently-seen telemetry only; canary budgets are kept.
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

    /// When the budget map is full, drop only budgets whose last attempt is
    /// older than any enforceable cooldown or day; they can no longer matter.
    pub(crate) fn prune_stale_budgets(&mut self, now_ms: i64) {
        if self.canary_budgets.len() < MAX_CANARY_BUDGETS {
            return;
        }
        let horizon = i64::try_from(MAX_CANARY_COOLDOWN_SECS)
            .unwrap_or(i64::MAX)
            .saturating_mul(MS_PER_SEC_I64)
            .max(MS_PER_DAY);
        self.canary_budgets.retain(|_, b| {
            b.last_attempt_ms
                .is_some_and(|last| now_ms.saturating_sub(last) < horizon)
        });
    }

    /// Live advisory view of `e`, using the `(provider, model)` canary clock.
    #[must_use]
    pub fn snapshot(&self, e: &ModelEntry, now_ms: i64) -> LiveSnapshot {
        let last = self
            .canary_budgets
            .get(&budget_key(&e.provider, &e.model))
            .and_then(|b| b.last_attempt_ms);
        e.live_snapshot(&self.config, last, now_ms)
    }
}
