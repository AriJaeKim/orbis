//! Universal custom provider onboarding and bounded model capability ingestion.
//!
//! Persists operator-configured custom providers in `<state_dir>/custom-providers.json`
//! using [`crate::storage`] atomic writes and no-reparse / no-follow guards.
//!
//! Routes:
//! - `GET /v1/providers/custom`
//! - `POST /v1/providers/custom`
//! - `DELETE /v1/providers/custom/:id`
//! - `POST /v1/providers/ingest`
//!
//! Security invariants:
//! - `#![forbid(unsafe_code)]`, zero new crates.
//! - Raw API keys are NEVER persisted or echoed; only validated environment variable
//!   names (`api_key_env`) and redacted presence status (`redacted | missing | none`)
//!   are stored or returned.
//! - Strict URL scheme validation: only `http://` (strictly canonical loopback
//!   `127.0.0.1`, `localhost`, `[::1]`) and `https://` (non-unspecified, non-link-local,
//!   non-multicast, no embedded credentials, no query/fragment, no path traversal).
//! - Model denylist is enforced on defaults and ingestion.
//! - Ingestion is strictly bounded (`sample_models <= 5`, capped response bytes,
//!   bounded timeouts).
#![forbid(unsafe_code)]
use std::time::Duration;

mod discovery;
pub(crate) use discovery::catalog_capabilities;
mod ingest;
mod routes;
pub(crate) mod runtime;
mod store;
mod transport;
mod types;
mod validation;

pub use ingest::ingest_provider_models;
pub(crate) use routes::{respond_custom_providers, respond_provider_ingest};
pub use store::CustomProviderStore;
pub use transport::{
    HttpMethod, IngestTransportError, LoopbackIngestTransport, ProviderIngestTransport,
    TransportRequest, TransportResponse,
};
pub use types::{
    ApiKeyStatus, CustomProviderKind, CustomProviderRecord, CustomProviderView, EnvSecretLookup,
    IngestedModelProfile, ProviderIngestError, ProviderIngestReport, ProviderIngestRequest,
    SampleModelsSpec, SecretLookup, UpsertCustomProviderRequest,
};
use validation::reject_forbidden_secret_keys;
pub use validation::{
    validate_api_key_env, validate_custom_provider_id, validate_display_name, validate_model_id,
    validate_provider_base_url,
};

/// Collection route for listing and upserting custom providers.
pub const CUSTOM_PROVIDERS_PATH: &str = "/v1/providers/custom";
/// Prefix for deleting a custom provider by ID (`DELETE /v1/providers/custom/:id`).
pub const CUSTOM_PROVIDER_ITEM_PREFIX: &str = "/v1/providers/custom/";
/// Route for bounded model capability/speed ingestion.
pub const PROVIDER_INGEST_PATH: &str = "/v1/providers/ingest";

/// Filename inside `<state_dir>` where custom providers are persisted.
pub const CUSTOM_PROVIDERS_FILE_NAME: &str = "custom-providers.json";
/// On-disk schema version for `custom-providers.json`.
pub const CUSTOM_PROVIDERS_SCHEMA_VERSION: u8 = 1;
/// Filename inside `<state_dir>` where rollback-safe custom provider model extensions are persisted.
pub const CUSTOM_PROVIDERS_EXTENSIONS_FILE_NAME: &str = "custom-providers-extensions.json";
/// On-disk schema version for `custom-providers-extensions.json`.
pub const CUSTOM_PROVIDERS_EXTENSIONS_SCHEMA_VERSION: u8 = 1;

/// Maximum request body size for `POST /v1/providers/custom` (16 KiB).
pub const MAX_CUSTOM_PROVIDER_BODY_BYTES: usize = 16 * 1024;
/// Maximum request body size for `POST /v1/providers/ingest` (8 KiB).
pub const MAX_PROVIDER_INGEST_BODY_BYTES: usize = 8 * 1024;
/// Maximum persisted `custom-providers.json` size (1 MiB).
pub const MAX_CUSTOM_PROVIDERS_FILE_BYTES: usize = 1024 * 1024;
/// Maximum number of custom providers stored in `custom-providers.json`.
pub const MAX_CUSTOM_PROVIDERS: usize = 64;
/// Hard upper bound on `sample_models` per `POST /v1/providers/ingest` request.
pub const MAX_INGEST_SAMPLE_MODELS: usize = 5;
/// Maximum persisted ingested model profiles per custom provider.
pub const MAX_INGESTED_MODELS_PER_PROVIDER: usize = 64;
/// Hard upper bound on HTTP response bytes read by [`LoopbackIngestTransport`] (512 KiB).
pub const MAX_TRANSPORT_RESPONSE_BYTES: usize = 512 * 1024;

/// Default timeout for each bounded HTTP probe call.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Canonical Fleet Watch effort scale mapped per model.
pub const CANONICAL_EFFORT_LEVELS: [&str; 8] = [
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
    "ultrathink",
];

const MAX_PROBE_ERROR_LEN: usize = 256;

fn round_2(value: f64) -> f64 {
    if !value.is_finite() || value < 0.0 {
        return 0.0;
    }
    (value * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests;
