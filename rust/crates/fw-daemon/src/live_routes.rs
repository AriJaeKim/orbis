//! Native `/v1/live`, `/v1/providers/test`, and `/v1/rag/{contents,probe}` routes.
//!
//! Zero new dependencies, fail-closed on invalid input or missing backends, never reads or echoes
//! provider secret values or raw RAG chunk text.
#![forbid(unsafe_code)]

mod backlog_schedules;
mod coach_stores;
pub(crate) mod colab;
mod fleet_peers;
pub(crate) mod fleet_threads;
mod gate_queue;
mod hardware;
mod helpers;
mod live_cache;
mod live_handler;
mod live_payload;
mod probes;
mod provider_rag_handlers;
mod prs;
mod rag;
mod rag_vectors;
mod services;
pub(crate) mod workspace;

/// Canonical versioned live snapshot route (`GET`/`HEAD`).
pub const LIVE_PATH: &str = "/v1/live";
/// Canonical versioned fleet peers route (`GET`/`HEAD`).
pub const FLEET_PEERS_PATH: &str = "/v1/fleet/peers";
/// Canonical versioned provider connection test route (`POST`).
pub const PROVIDERS_TEST_PATH: &str = "/v1/providers/test";
/// Canonical versioned provider diagnostic script route (`POST`).
pub const PROVIDERS_SCRIPT_PATH: &str = "/v1/providers/script";
/// Canonical versioned RAG contents inspection route (`GET`/`HEAD`).
pub const RAG_CONTENTS_PATH: &str = "/v1/rag/contents";
/// Canonical versioned RAG probe route (`GET`/`HEAD`).
pub const RAG_PROBE_PATH: &str = "/v1/rag/probe";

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
#[allow(unused_imports)]
pub(crate) use hardware::hardware_ram_from_samples;
pub use hardware::{
    HardwareCpuReport, HardwareDiskReport, HardwareProbeBackend, HardwareRamReport, HardwareReport,
    LocalHardwareProber,
};
pub(crate) use helpers::{default_home_dir, system_time_to_rfc3339};
pub(crate) use live_handler::{respond_fleet_peers, respond_live};
pub(crate) use probes::find_on_path;
pub use probes::{
    ALLOWED_PROVIDERS, DEFAULT_BONSAI_PORT, DEFAULT_LOCAL_LLM_PORT, DEFAULT_OLLAMA_PORT,
    DEFAULT_T3_CODE_PORT, LOCAL_SERVICE_PORTS, LocalProviderTester, LocalServiceProber,
    LocalServiceStatus, MAX_PROVIDER_TEST_BODY_BYTES, ProviderTestBackend, ProviderTestResult,
    ServiceProbeBackend,
};
pub(crate) use provider_rag_handlers::{
    respond_provider_script, respond_provider_test, respond_rag_contents, respond_rag_probe,
};
pub(crate) use prs::cached_merged_prs;
pub use prs::{
    GhCliPrRunner, LocalPrSnapshotBackend, MAX_PR_CACHE_BYTES, MergedPrItem, MergedPrsSnapshot,
    OpenPrItem, OpenPrsSnapshot, PR_CACHE_TTL, PrCommandRunner, PrSnapshotBackend, PrSnapshots,
};
pub(crate) use rag::scrub_rag_probe_field;
pub use rag::{
    LocalRagBackend, MAX_RAG_CONTENT_FILES, MAX_RAG_QUERY_BYTES, MAX_RAG_TERMS,
    NativeSqliteRagProber, PythonSqliteRagProber, RAG_CACHE_TTL, RAG_PROBE_TOP_K, RagBackend,
    RagContentsReport, RagProbeHit, RagProbeReport, RagSqliteProbeRunner, RagSqliteStats,
    RawRagProbeHit, extract_rag_terms,
};
#[allow(unused_imports)]
pub(crate) use rag_vectors::scan_vector_collections;
pub(crate) use rag_vectors::vector_file_stats;
pub use services::{LIVE_SNAPSHOT_CACHE_TTL, LIVE_SNAPSHOT_CACHE_TTL_MS, LiveServices};
pub use workspace::{MAX_INSTALLED_SKILLS, MAX_SKILL_MD_BYTES, scan_installed_skills};

#[cfg(test)]
mod tests;
