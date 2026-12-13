//! Native `/v1/live`, `/v1/providers/test`, and `/v1/rag/{contents,probe}` routes
//! (with legacy `/api/*` aliases for `:8444` web-UI cutover parity).
//!
//! Zero new dependencies, fail-closed on invalid input or missing backends, never reads or echoes
//! provider secret values or raw RAG chunk text.
#![forbid(unsafe_code)]

mod backlog_schedules;
mod coach_stores;
mod colab;
mod fleet_peers;
mod gate_queue;
mod hardware;
mod helpers;
mod live_handler;
mod probes;
mod provider_rag_handlers;
mod prs;
mod rag;
mod rag_vectors;
mod services;
mod workspace;

/// Canonical versioned live snapshot route (`GET`/`HEAD`).
pub const LIVE_PATH: &str = "/v1/live";
/// Legacy web-UI alias for `/v1/live`.
pub const LEGACY_LIVE_PATH: &str = "/api/live";
/// Canonical versioned fleet peers route (`GET`/`HEAD`).
pub const FLEET_PEERS_PATH: &str = "/v1/fleet/peers";
/// Legacy web-UI alias for `/v1/fleet/peers`.
pub const LEGACY_FLEET_PEERS_PATH: &str = "/api/fleet/peers";
/// Canonical versioned provider connection test route (`POST`).
pub const PROVIDERS_TEST_PATH: &str = "/v1/providers/test";
/// Legacy web-UI alias for `/v1/providers/test`.
pub const LEGACY_PROVIDERS_TEST_PATH: &str = "/api/providers/test";
/// Canonical versioned provider diagnostic script route (`POST`).
pub const PROVIDERS_SCRIPT_PATH: &str = "/v1/providers/script";
/// Legacy web-UI alias for `/v1/providers/script`.
pub const LEGACY_PROVIDERS_SCRIPT_PATH: &str = "/api/providers/script";
/// Canonical versioned RAG contents inspection route (`GET`/`HEAD`).
pub const RAG_CONTENTS_PATH: &str = "/v1/rag/contents";
/// Legacy web-UI alias for `/v1/rag/contents`.
pub const LEGACY_RAG_CONTENTS_PATH: &str = "/api/rag/contents";
/// Canonical versioned RAG probe route (`GET`/`HEAD`).
pub const RAG_PROBE_PATH: &str = "/v1/rag/probe";
/// Legacy web-UI alias for `/v1/rag/probe`.
pub const LEGACY_RAG_PROBE_PATH: &str = "/api/rag/probe";

pub use backlog_schedules::{
    BacklogBranchItem, BacklogReport, BacklogTodoItem, MAX_BACKLOG_FILE_BYTES, MAX_BACKLOG_ITEMS,
    MAX_T3_SCHEDULES_FILE_BYTES, ScheduledTaskSummary, read_backlog_summary, read_scheduled_tasks,
};
pub(crate) use coach_stores::run_coach_tick;
pub use colab::{ColabProfileSummary, MAX_COLAB_PROFILE_FILE_BYTES, scan_colab_profiles};
pub use fleet_peers::{
    DEFAULT_LOCAL_LLM_PORTS, FleetPeer, FleetPeersBackend, LOCAL_LLM_PROBE_TIMEOUT,
    LocalLlmPortSpec, PeerLocalLlm, TAILSCALE_CACHE_TTL, TailscalePeersBackend,
    is_tailscale_cgnat_ipv4, parse_tailscale_status_json,
};
pub use gate_queue::{
    GateQueueCompletedEntry, GateQueueCounts, GateQueueQueuedEntry, GateQueueRunnerInfo,
    GateQueueRunningEntry, GateQueueSummary, MAX_GATE_QUEUE_ACTIVE_ENTRIES,
    MAX_GATE_QUEUE_FILE_BYTES, MAX_GATE_QUEUE_RECENT_COMPLETED, MAX_TEAM_GATE_FILE_BYTES,
    read_gate_queue_summary, read_team_gate,
};
pub use hardware::{
    HardwareCpuReport, HardwareDiskReport, HardwareProbeBackend, HardwareRamReport, HardwareReport,
    LocalHardwareProber,
};
#[allow(unused_imports)]
pub(crate) use hardware::hardware_ram_from_samples;
pub(crate) use helpers::{read_bounded_json_object, default_home_dir, system_time_to_rfc3339};
pub(crate) use live_handler::{respond_fleet_peers, respond_live};
pub use probes::{
    ALLOWED_PROVIDERS, DEFAULT_BONSAI_PORT, DEFAULT_LOCAL_LLM_PORT, DEFAULT_OLLAMA_PORT,
    DEFAULT_T3_CODE_PORT, LOCAL_SERVICE_PORTS, LocalProviderTester, LocalServiceProber,
    LocalServiceStatus, MAX_PROVIDER_TEST_BODY_BYTES, ProviderTestBackend, ProviderTestResult,
    ServiceProbeBackend,
};
pub(crate) use provider_rag_handlers::{
    respond_provider_script, respond_provider_test, respond_rag_contents, respond_rag_probe,
};
pub use prs::{
    GhCliPrRunner, LocalPrSnapshotBackend, MAX_PR_CACHE_BYTES, MergedPrItem, MergedPrsSnapshot,
    OpenPrItem, OpenPrsSnapshot, PR_CACHE_TTL, PrCommandRunner, PrSnapshotBackend, PrSnapshots,
};
pub use rag::{
    LocalRagBackend, MAX_RAG_CONTENT_FILES, MAX_RAG_QUERY_BYTES, MAX_RAG_TERMS,
    NativeSqliteRagProber, PythonSqliteRagProber, RAG_CACHE_TTL, RAG_PROBE_TOP_K, RagBackend,
    RagContentsReport, RagProbeHit, RagProbeReport, RagSqliteProbeRunner, RagSqliteStats,
    RawRagProbeHit, extract_rag_terms,
};
pub(crate) use rag::scrub_rag_probe_field;
#[allow(unused_imports)]
pub(crate) use rag_vectors::scan_vector_collections;
pub(crate) use rag_vectors::vector_file_stats;
pub use services::{LIVE_SNAPSHOT_CACHE_TTL, LIVE_SNAPSHOT_CACHE_TTL_MS, LiveServices};
pub use workspace::{MAX_INSTALLED_SKILLS, MAX_SKILL_MD_BYTES, scan_installed_skills};

#[cfg(test)]
mod tests;
