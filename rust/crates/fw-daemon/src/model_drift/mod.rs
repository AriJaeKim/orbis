//! Zero-/low-token dynamic model capability and server-load drift engine.
//!
//! - Layer 1 ([`telemetry`]): passive EWMAs per `(provider, model, task_kind)`
//!   built only from signals the daemon already has. Zero extra tokens.
//! - Layer 2 ([`canary`]): a single token-capped micro-canary, only when passive
//!   telemetry already shows drift or a recovery probe is due after cooldown.
//!   Fails closed when no [`canary::CanaryRunner`] is configured.
//! - Layer 3 ([`state`], [`routing`]): a hysteresis load-state machine and an
//!   advisory capability score that shifts Auto traffic smoothly. It never
//!   overrides a user pin, a project provider restriction or a deterministic
//!   safety/RAM/quota guard.
//! - Layer 4 ([`store`], [`catalog_store`], [`routes`], [`catalog`]): atomic
//!   locked persistence in `<state_dir>/model_drift_state.json` and
//!   `<state_dir>/catalog_drift_state.json`, automated live-catalog drift
//!   detection, and the HTTP surface: `GET /v1/models/drift`,
//!   `POST /v1/models/drift/outcome`, `PATCH /v1/models/drift/config`,
//!   `GET /v1/models/drift/catalog`, and `POST /v1/models/drift/catalog/ack`.
#![forbid(unsafe_code)]

pub mod canary;
pub mod catalog;
pub mod catalog_store;
pub mod config;
pub mod routes;
pub mod routing;
pub mod state;
pub mod store;
pub mod telemetry;

#[cfg(test)]
mod catalog_compat_tests;
#[cfg(test)]
mod catalog_retention_tests;
#[cfg(test)]
mod catalog_tests;
#[cfg(test)]
mod tests_engine;
#[cfg(test)]
mod tests_hardening;
#[cfg(test)]
mod tests_http;
#[cfg(test)]
mod tests_routing;

use std::fmt;

pub use catalog::{
    CatalogDriftAckRequest, CatalogDriftAckResult, CatalogDriftEntry, CatalogDriftHook,
    CatalogDriftKind, CatalogObservation,
};
pub use routes::{
    MODEL_DRIFT_CATALOG_ACK_PATH, MODEL_DRIFT_CATALOG_PATH, MODEL_DRIFT_CONFIG_PATH,
    MODEL_DRIFT_OUTCOME_PATH, MODEL_DRIFT_PATH,
};
pub use store::ModelDriftStore;

/// Errors produced by the drift engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriftError {
    InvalidInput(&'static str),
    StoreUnavailable,
}

impl fmt::Display for DriftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid input: {code}"),
            Self::StoreUnavailable => write!(f, "model drift store unavailable"),
        }
    }
}

impl std::error::Error for DriftError {}
