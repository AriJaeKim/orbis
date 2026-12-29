//! Scoped acknowledgment handling for catalog drift alerts.
#![forbid(unsafe_code)]

use super::{
    MAX_CATALOG_DRIFT_ENTRIES, SeenOverflowRing, fit_catalog_drift_within_budget, is_valid_actor,
    is_valid_entry_id, is_valid_option_signature, is_valid_provider_token,
};
use crate::{
    model_drift::{DriftError, store::ModelDriftStore, telemetry::valid_timestamp_ms},
    provider_ingest::validate_model_id,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Request payload for `POST /v1/models/drift/catalog/ack`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogDriftAckRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub ids: Option<Vec<String>>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub option_signature: Option<String>,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub max_detected_at_ms: Option<i64>,
    #[serde(default)]
    pub actor: Option<String>,
}

/// Result of `POST /v1/models/drift/catalog/ack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CatalogDriftAckResult {
    pub acknowledged_count: usize,
    pub unacknowledged_count: usize,
}

impl ModelDriftStore {
    /// Mark matching catalog drift entries as acknowledged atomically.
    ///
    /// Enforces mutually exclusive selector modes (`all` with optional
    /// `max_detected_at_ms` watermark, single `id`, explicit bulk `ids`, or
    /// `(provider, model_id)` with optional `option_signature`) so callers
    /// cannot accidentally acknowledge unseen or mismatched alerts.
    pub fn acknowledge_catalog_drift(
        &self,
        req: &CatalogDriftAckRequest,
        now: DateTime<Utc>,
    ) -> Result<CatalogDriftAckResult, DriftError> {
        let now_ms = now.timestamp_millis();
        if !valid_timestamp_ms(now_ms) {
            return Err(DriftError::InvalidInput("invalid_timestamp"));
        }
        if let Some(ref actor) = req.actor
            && !is_valid_actor(actor)
        {
            return Err(DriftError::InvalidInput("invalid_actor"));
        }
        if let Some(ref id) = req.id
            && !is_valid_entry_id(id.trim())
        {
            return Err(DriftError::InvalidInput("invalid_drift_id"));
        }
        let id_set: Option<HashSet<&str>> = if let Some(ref ids) = req.ids {
            if ids.is_empty() {
                return Err(DriftError::InvalidInput("empty_drift_ids"));
            }
            if ids.len() > MAX_CATALOG_DRIFT_ENTRIES {
                return Err(DriftError::InvalidInput("too_many_drift_ids"));
            }
            let mut set = HashSet::with_capacity(ids.len());
            for raw in ids {
                let trimmed = raw.trim();
                if !is_valid_entry_id(trimmed) {
                    return Err(DriftError::InvalidInput("invalid_drift_id"));
                }
                set.insert(trimmed);
            }
            Some(set)
        } else {
            None
        };
        if let Some(ref sig) = req.option_signature
            && !is_valid_option_signature(sig.trim())
        {
            return Err(DriftError::InvalidInput("invalid_option_signature"));
        }
        if let Some(cutoff) = req.max_detected_at_ms
            && !valid_timestamp_ms(cutoff)
        {
            return Err(DriftError::InvalidInput("invalid_max_detected_at_ms"));
        }

        let has_id = req.id.is_some();
        let has_ids = id_set.is_some();
        let has_pair = req.provider.is_some() || req.model_id.is_some();
        let selector_modes = usize::from(req.all)
            + usize::from(has_id)
            + usize::from(has_ids)
            + usize::from(has_pair);
        if selector_modes == 0 {
            return Err(DriftError::InvalidInput("missing_ack_selector"));
        }
        if selector_modes > 1
            || (req.option_signature.is_some() && !has_pair)
            || (req.max_detected_at_ms.is_some() && !req.all)
        {
            return Err(DriftError::InvalidInput("conflicting_ack_selector"));
        }
        if has_pair && (req.provider.is_none() || req.model_id.is_none()) {
            return Err(DriftError::InvalidInput("incomplete_model_selector"));
        }
        if let Some(ref provider) = req.provider
            && !is_valid_provider_token(provider)
        {
            return Err(DriftError::InvalidInput("invalid_provider_id"));
        }
        if let Some(ref model_id) = req.model_id
            && validate_model_id(model_id).is_err()
        {
            return Err(DriftError::InvalidInput("invalid_model_id"));
        }

        let _g = self.catalog_guard()?;
        let mut file = self.load_catalog_unlocked()?;
        let ack_ts = now.to_rfc3339();
        let actor = req.actor.as_deref().map(|a| a.trim().to_owned());
        let mut acknowledged_count = 0usize;

        for entry in &mut file.catalog_drift {
            if entry.acknowledged {
                continue;
            }
            let matched = if req.all {
                req.max_detected_at_ms
                    .is_none_or(|cutoff| entry.detected_at_ms <= cutoff)
            } else if let Some(id) = req.id.as_deref() {
                entry.id == id.trim()
            } else if let Some(ref set) = id_set {
                set.contains(entry.id.as_str())
            } else {
                req.provider.as_deref() == Some(entry.provider.as_str())
                    && req.model_id.as_deref().map(str::trim) == Some(entry.model_id.as_str())
                    && req
                        .option_signature
                        .as_deref()
                        .is_none_or(|sig| entry.option_signature == sig.trim())
            };
            if matched {
                entry.acknowledged = true;
                entry.acknowledged_at = Some(ack_ts.clone());
                entry.acknowledged_by = actor.clone();
                acknowledged_count += 1;
            }
        }

        if acknowledged_count > 0 {
            let mut overflow =
                SeenOverflowRing::from_hex(file.catalog_drift_seen_overflow.as_deref())?;
            fit_catalog_drift_within_budget(&mut file, now_ms, &mut overflow);
            self.save_catalog_unlocked(&mut file, now_ms)?;
        }
        let unacknowledged_count = file
            .catalog_drift
            .iter()
            .filter(|e| !e.acknowledged)
            .count();
        Ok(CatalogDriftAckResult {
            acknowledged_count,
            unacknowledged_count,
        })
    }
}
