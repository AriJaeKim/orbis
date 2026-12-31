//! Shared contracts and stateless helpers. Service adapters stay with their owners.
pub(crate) mod cadence;
pub(crate) mod cleanup;
pub(crate) mod delivery;
pub(crate) mod diff_redaction;
pub(crate) mod maintenance;
pub(crate) mod memory_profile;
pub(crate) mod merged;
pub(crate) mod models;
pub(crate) mod paths;
pub(crate) mod projects;
pub(crate) mod provider;
pub(crate) mod query;
pub(crate) mod ranking;
pub(crate) mod redaction;
pub(crate) mod retrieval;
pub(crate) mod review;
pub(crate) mod review_diff;
pub(crate) mod schedules;
pub(crate) mod scorecard;
// Keep the persisted wire types at their audited source location.
#[path = "toggles/sharing.rs"]
pub(crate) mod sharing;
pub(crate) mod shutdown;
pub(crate) mod stream;
pub(crate) mod summary;
pub(crate) mod tuf_trust;
