//! Native `/v1/live`, `/v1/providers/test`, and `/v1/rag/{contents,probe}` routes
//! (with legacy `/api/*` aliases for `:8444` web-UI cutover parity).
//!
//! Zero new dependencies, fail-closed on invalid input or missing backends, never reads or echoes
//! provider secret values or raw RAG chunk text.
#![forbid(unsafe_code)]

use crate::{
    coach_lessons::{
        CoachLessonView, CoachLessonsSnapshot, load_snapshot_for_dirs, load_snapshot_from_path,
    },
    colab_keepwarm::read_colab_balance_for_dir,
    colab_pacing::{
        ColabPacingConfig, default_budget_paths_in, evaluate_colab_pacing, read_budget_files,
    },
    host::{
        CommitSnapshot, MemorySnapshot, sample_commit_memory, sample_cpu_pct, sample_disk,
        sample_memory, sample_uptime_s,
    },
    http::{Head, Response, SCHEMA_VERSION, Snapshot, error, json_response, tagged_json},
    schedules::{ScheduleAccess, ScheduleStatus},
    storage::{
        is_reparse_or_symlink, read as storage_read, regular_exists_no_follow,
        verify_dir_no_reparse, verify_parent_no_reparse,
    },
    toggles::{FleetCapability, FleetSharingConfig, ToggleStore},
    web_host_routes::read_hooks_status,
};
use chrono::{DateTime, Timelike, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    redact::scrub_for_export,
    secrets::redact_string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

const KIB_BYTES: usize = 1024;
const MIB_BYTES: usize = 1024 * KIB_BYTES;

/// Maximum request body size for `POST /v1/providers/test` (4 KiB).
pub const MAX_PROVIDER_TEST_BODY_BYTES: usize = 4 * KIB_BYTES;
/// Maximum raw query length accepted by `GET /v1/rag/probe?q=...`.
pub const MAX_RAG_QUERY_BYTES: usize = 256;
/// Maximum extracted search terms for `GET /v1/rag/probe`.
pub const MAX_RAG_TERMS: usize = 8;
/// Default top-K hit cap for `GET /v1/rag/probe`.
pub const RAG_PROBE_TOP_K: usize = 8;
/// Maximum byte size read for each Colab warm-server `last-result.json` (64 KiB).
pub const MAX_COLAB_PROFILE_FILE_BYTES: usize = 64 * KIB_BYTES;
/// Maximum byte size read for `<daemon_dir>/gates/queue.json` (8 MiB).
pub const MAX_GATE_QUEUE_FILE_BYTES: usize = 8 * MIB_BYTES;
/// Maximum byte size read for `<daemon_dir>/gates/slots/core.json` (64 KiB).
const MAX_GATE_SLOT_FILE_BYTES: usize = 64 * KIB_BYTES;
/// Maximum active `running` or `queued` entries included in the live `gate_queue` projection.
pub const MAX_GATE_QUEUE_ACTIVE_ENTRIES: usize = 64;
/// Maximum recent completed entries included in the live `gate_queue` projection.
pub const MAX_GATE_QUEUE_RECENT_COMPLETED: usize = 8;
/// Maximum byte size read for `<daemon_dir>/open_prs_cache.json` or `gh pr list` stdout (1 MiB).
pub const MAX_PR_CACHE_BYTES: usize = MIB_BYTES;
/// Cache TTL for live PR snapshots so `/v1/live` & `/api/live` stay <5ms on the hot path.
pub const PR_CACHE_TTL: Duration = Duration::from_secs(60);
/// Short TTL (milliseconds) for the bounded in-memory `/v1/live` & `/api/live` snapshot cache.
pub const LIVE_SNAPSHOT_CACHE_TTL_MS: u64 = 1_500;
/// Duration corresponding to [`LIVE_SNAPSHOT_CACHE_TTL_MS`].
pub const LIVE_SNAPSHOT_CACHE_TTL: Duration = Duration::from_millis(LIVE_SNAPSHOT_CACHE_TTL_MS);
/// Maximum serialized `/v1/live` body bytes retained in the in-memory snapshot cache (4 MiB).
const MAX_LIVE_SNAPSHOT_CACHE_BYTES: usize = 4 * MIB_BYTES;
/// Subprocess timeout for `gh pr list` background refresh.
const GH_PR_TIMEOUT: Duration = Duration::from_secs(8);
/// Maximum byte size read for `<skill_dir>/work-queue.md` or `active-queue.md` (128 KiB).
pub const MAX_BACKLOG_FILE_BYTES: usize = 128 * KIB_BYTES;
/// Maximum queued To-Do items returned in the live `backlog` projection.
pub const MAX_BACKLOG_ITEMS: usize = 200;
/// Cache TTL for `tailscale status --json` peer discovery (60 seconds).
pub const TAILSCALE_CACHE_TTL: Duration = Duration::from_secs(60);
const TAILSCALE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TAILSCALE_OUTPUT_BYTES: usize = 2 * MIB_BYTES;
const MAX_TAILSCALE_JSON_DEPTH: usize = 32;
/// Maximum byte size read for `<daemon_dir>/team_gate.json` (64 KiB).
pub const MAX_TEAM_GATE_FILE_BYTES: usize = 64 * KIB_BYTES;
/// Maximum byte size read for T3 Code's local schedules file (256 KiB).
pub const MAX_T3_SCHEDULES_FILE_BYTES: usize = 256 * KIB_BYTES;
const MAX_T3_SCHEDULE_ITEMS: usize = 128;
const MAX_COACH_TICK_FILE_BYTES: usize = 64 * KIB_BYTES;
const MAX_COACH_CONFIG_FILE_BYTES: usize = 256 * KIB_BYTES;
const MAX_COACH_LIVE_LESSONS: usize = 100;
const MAX_COACH_LIVE_PENDING_L2: usize = 20;
const MAX_VECTOR_COLLECTIONS: usize = 32;
/// Maximum number of individual file entries returned in `/v1/rag/contents` `files[]`.
pub const MAX_RAG_CONTENT_FILES: usize = 500;
const MAX_LIVE_WORKTREES: usize = 25;
const MAX_WORKTREE_SCAN_ENTRIES: usize = 256;
const MAX_WORKTREE_GITDIR_BYTES: usize = 4 * KIB_BYTES;
const MAX_LIVE_COLLAB_ENTRIES: usize = 20;
const MAX_COLLAB_TAIL_BYTES: usize = 128 * KIB_BYTES;
/// Cache TTL for live RAG SQLite stats probes (60 seconds).
pub const RAG_CACHE_TTL: Duration = Duration::from_secs(60);
/// Maximum size in bytes read for each installed `<dir>/*/SKILL.md` (16 KiB).
pub const MAX_SKILL_MD_BYTES: usize = 16 * KIB_BYTES;
/// Maximum number of deduplicated installed skills returned in `/v1/live` and `/api/live`.
pub const MAX_INSTALLED_SKILLS: usize = 100;
const MAX_SKILL_DIR_SCAN_ENTRIES: usize = 512;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GIB_BYTES: f64 = 1024.0 * 1024.0 * 1024.0;

const COLAB_PROFILE_DIRS: &[(&str, &[&str])] = &[
    ("a100-abliterated", &["qwen4-abliterated-colab-a100-warm"]),
    ("l4-abliterated", &["qwen4-abliterated-colab-l4-warm"]),
    ("h100-abliterated", &["qwen4-abliterated-colab-h100-warm"]),
    ("g4-abliterated", &["qwen4-abliterated-colab-g4-warm"]),
    ("t4-abliterated", &["qwen4-abliterated-colab-t4-warm"]),
    ("a100", &["qwen4-colab-a100-warm"]),
    ("l4", &["qwen4-colab-warm", "qwen4-colab-l4-warm"]),
    ("t4", &["qwen-colab-t4-warm", "qwen4-colab-t4-warm"]),
];

/// Allowlisted provider identifiers for `/v1/providers/test`.
pub const ALLOWED_PROVIDERS: &[&str] = &["claude", "codex", "codex_api", "gemini", "bonsai", "ollama"];

const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_millis(400);
const SERVICE_PROBE_TIMEOUT: Duration = Duration::from_millis(50);

/// Default loopback port for the local Bonsai inference server.
pub const DEFAULT_BONSAI_PORT: u16 = 8089;
/// Default loopback port for the local llama-server / Qwen inference server.
pub const DEFAULT_LOCAL_LLM_PORT: u16 = 8096;
/// Default loopback port for the local T3 Code server.
pub const DEFAULT_T3_CODE_PORT: u16 = 3773;
/// Default loopback port for Ollama.
pub const DEFAULT_OLLAMA_PORT: u16 = 11434;

/// Loopback service ports probed on `127.0.0.1` for `/v1/live` and `/api/live`.
pub const LOCAL_SERVICE_PORTS: &[(&str, u16)] = &[
    ("bonsai", DEFAULT_BONSAI_PORT),
    ("qwen4_local", DEFAULT_LOCAL_LLM_PORT),
    ("t3_code", DEFAULT_T3_CODE_PORT),
    ("ollama", DEFAULT_OLLAMA_PORT),
];

/// Loopback TCP probe status for one local service in `/v1/live` / `/api/live`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalServiceStatus {
    pub up: bool,
    pub port: u16,
    pub latency_ms: Option<f64>,
}

/// Pluggable local loopback service prober for `/v1/live` and `/api/live`.
pub trait ServiceProbeBackend: Send + Sync {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus>;
}

/// Default bounded TCP connect prober restricted strictly to `127.0.0.1`.
#[derive(Debug, Default, Clone)]
pub struct LocalServiceProber;

impl LocalServiceProber {
    /// Probe an explicit list of `(service_name, port)` targets on `127.0.0.1`
    /// with a bounded connect timeout.
    pub fn probe_ports(
        ports: &[(&str, u16)],
        timeout: Duration,
    ) -> BTreeMap<String, LocalServiceStatus> {
        let mut out = BTreeMap::new();
        for &(name, port) in ports {
            let started = Instant::now();
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            let up = TcpStream::connect_timeout(&addr, timeout).is_ok();
            out.insert(
                name.to_owned(),
                LocalServiceStatus {
                    up,
                    port,
                    latency_ms: up.then(|| elapsed_ms(started)),
                },
            );
        }
        out
    }
}

impl ServiceProbeBackend for LocalServiceProber {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
        Self::probe_ports(LOCAL_SERVICE_PORTS, SERVICE_PROBE_TIMEOUT)
    }
}

/// Result of a single provider connection probe (`POST /v1/providers/test`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub provider: String,
    pub status: String,
    pub latency_ms: f64,
    pub message: String,
}

/// Pluggable backend for `POST /v1/providers/test` and live provider auth summaries.
pub trait ProviderTestBackend: Send + Sync {
    fn test_provider(&self, provider: &str) -> ProviderTestResult;
}

/// Default zero-dependency local provider prober.
///
/// Checks allowlisted local TCP ports for `bonsai` (`127.0.0.1:8089`) and `ollama`
/// (`127.0.0.1:11434`). For `claude`, `codex`, and `gemini` it checks the CLI
/// executable, then CLI OAuth sign-in (the same rule `/v1/providers/auth` applies to
/// the provider registry in `skill_dir`), then API-key env-var presence (never values).
#[derive(Debug, Default, Clone)]
pub struct LocalProviderTester {
    skill_dir: Option<PathBuf>,
}

impl LocalProviderTester {
    /// Prober that reads CLI OAuth readiness from the provider registry in `skill_dir`.
    pub fn with_skill_dir(skill_dir: Option<PathBuf>) -> Self {
        Self { skill_dir }
    }

    fn probe_cli(
        &self,
        provider: &str,
        binaries: &[&str],
        env_var: &str,
        started: Instant,
    ) -> ProviderTestResult {
        let installed = binaries.iter().any(|bin| find_on_path(bin));
        let oauth_ready = installed
            && self
                .skill_dir
                .as_deref()
                .is_some_and(|dir| crate::http::provider_cli_oauth_ready(dir, provider));
        let env_set = std::env::var_os(env_var).is_some_and(|v| !v.is_empty());
        probe_cli_presence(
            provider,
            CliAuthEvidence {
                installed,
                oauth_ready,
                env_set,
            },
            started,
        )
    }
}

impl ProviderTestBackend for LocalProviderTester {
    fn test_provider(&self, provider: &str) -> ProviderTestResult {
        let started = Instant::now();
        match provider {
            "bonsai" => probe_loopback_port("bonsai", DEFAULT_BONSAI_PORT, started),
            "ollama" => probe_loopback_port("ollama", DEFAULT_OLLAMA_PORT, started),
            "claude" => self.probe_cli("claude", &["claude"], "ANTHROPIC_API_KEY", started),
            "codex" => self.probe_cli("codex", &["codex"], "OPENAI_API_KEY", started),
            id if fw_core::providers::codex_api_id(id).is_some() => {
                let view = self.skill_dir.as_deref()
                    .and_then(|dir| crate::codex_api::views(dir).ok())
                    .and_then(|mut views| views.remove(id)).unwrap_or_default();
                let status = view["status"].as_str().unwrap_or("unknown");
                ProviderTestResult {
                    ok: status == "connected",
                    provider: id.into(),
                    status: status.into(),
                    latency_ms: elapsed_ms(started),
                    message: match status {
                        "connected" => "Codex CLI and API key found locally. No API request was sent.",
                        "not_installed" => "Install the Codex CLI.",
                        "offline" => "Enable this API profile first.",
                        "auth_required" => "Configure an API key for this endpoint.",
                        _ => "API profile unavailable.",
                    }.into(),
                }
            }
            "gemini" => self.probe_cli("gemini", &["gemini", "agy"], "GEMINI_API_KEY", started),
            other => ProviderTestResult {
                ok: false,
                provider: other.to_owned(),
                status: "unknown".to_owned(),
                latency_ms: elapsed_ms(started),
                message: "Unknown provider.".to_owned(),
            },
        }
    }
}

fn elapsed_ms(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0
}

fn probe_loopback_port(provider: &str, port: u16, started: Instant) -> ProviderTestResult {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let connected = TcpStream::connect_timeout(&addr, LOCAL_PROBE_TIMEOUT).is_ok();
    ProviderTestResult {
        ok: connected,
        provider: provider.to_owned(),
        status: if connected { "connected" } else { "unavailable" }.to_owned(),
        latency_ms: elapsed_ms(started),
        message: if connected {
            "Local service responded."
        } else {
            "Local service is unavailable."
        }
        .to_owned(),
    }
}

/// What the local prober found for one CLI provider.
#[derive(Debug, Clone, Copy)]
struct CliAuthEvidence {
    installed: bool,
    oauth_ready: bool,
    env_set: bool,
}

fn probe_cli_presence(
    provider: &str,
    evidence: CliAuthEvidence,
    started: Instant,
) -> ProviderTestResult {
    let CliAuthEvidence {
        installed,
        oauth_ready,
        env_set,
    } = evidence;
    let (ok, status, message) = if installed && oauth_ready {
        (true, "connected", "CLI OAuth sign-in detected.")
    } else if installed && env_set {
        (true, "connected", "Local authentication setup detected.")
    } else if installed {
        (
            false,
            "auth_required",
            "Local authentication setup is required.",
        )
    } else {
        (false, "not_installed", "Provider CLI was not found.")
    };
    ProviderTestResult {
        ok,
        provider: provider.to_owned(),
        status: status.to_owned(),
        latency_ms: elapsed_ms(started),
        message: message.to_owned(),
    }
}

fn find_on_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        for ext in [".exe", ".cmd", ".bat"] {
            if dir.join(format!("{bin}{ext}")).is_file() {
                return true;
            }
        }
    }
    false
}

/// Summary of a RAG index returned by `GET /v1/rag/contents`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RagContentsReport {
    pub available: bool,
    pub index_path: Option<String>,
    pub size_bytes: Option<u64>,
    /// Main `symbols.sqlite3` bytes (lstat; `None` if missing or a symlink, never `0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_bytes: Option<u64>,
    /// `-wal` sidecar bytes (lstat; `None` if missing or a symlink, never `0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_bytes: Option<u64>,
    pub total_files: Option<u64>,
    pub total_chunks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vectors: Option<u64>,
    pub updated_at: Option<String>,
    pub sources: Vec<Value>,
    pub collections: Vec<Value>,
    #[serde(default)]
    pub files: Vec<Value>,
    #[serde(default)]
    pub files_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<BTreeMap<String, u64>>,
    pub backend: Option<String>,
}

impl RagContentsReport {
    pub fn unavailable() -> Self {
        Self {
            available: false,
            index_path: None,
            size_bytes: None,
            db_bytes: None,
            wal_bytes: None,
            total_files: None,
            total_chunks: None,
            vectors: None,
            updated_at: None,
            sources: Vec::new(),
            collections: Vec::new(),
            files: Vec::new(),
            files_truncated: false,
            languages: None,
            backend: None,
        }
    }
}

/// Single metadata-only hit returned by `GET /v1/rag/probe` (never raw chunk text).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RagProbeHit {
    pub path: String,
    pub source: String,
    pub kind: String,
    pub lines: u64,
    pub score: Option<f64>,
    pub tokens_est: u64,
}

/// Result returned by `GET /v1/rag/probe`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RagProbeReport {
    pub available: bool,
    pub terms: Vec<String>,
    pub k: usize,
    pub hits: Vec<RagProbeHit>,
    pub latency_ms: Option<f64>,
    pub topk_tokens_est: Option<u64>,
    pub full_file_tokens_est: Option<u64>,
    pub savings_pct_est: Option<f64>,
}

impl RagProbeReport {
    pub fn unavailable(terms: Vec<String>) -> Self {
        Self {
            available: false,
            terms,
            k: RAG_PROBE_TOP_K,
            hits: Vec::new(),
            latency_ms: None,
            topk_tokens_est: None,
            full_file_tokens_est: None,
            savings_pct_est: None,
        }
    }
}

/// Pluggable read-only RAG index backend for `/v1/rag/contents` and `/v1/rag/probe`.
pub trait RagBackend: Send + Sync {
    fn contents(&self, force_refresh: bool) -> RagContentsReport;
    fn probe(&self, terms: &[String]) -> RagProbeReport;

    /// Query indexed text without a cache update, provider call, or index write.
    fn search_local(&self, _terms: &[String], _project_id: Option<&str>, _limit: usize)
        -> Option<Vec<RawRagProbeHit>>
    {
        None
    }

    fn symbol_rebuild_path(&self) -> Option<&Path> {
        None
    }

    /// Probe only the primary symbol index (`symbols.sqlite3`) without scanning sibling
    /// documentation stores (`docs.sqlite3`). Defaults to [`RagBackend::probe`].
    fn probe_symbols_only(&self, terms: &[String]) -> RagProbeReport {
        self.probe(terms)
    }
}

/// Real SQLite metadata stats extracted from `symbols.sqlite3` via read-only probe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RagSqliteStats {
    pub files_indexed: Option<u64>,
    pub chunks: Option<u64>,
    pub vectors: Option<u64>,
    #[serde(default)]
    pub sources: Vec<Value>,
    #[serde(default)]
    pub files: Vec<Value>,
    #[serde(default)]
    pub files_truncated: bool,
    #[serde(default)]
    pub languages: BTreeMap<String, u64>,
}

/// Injectable read-only SQLite stats probe runner for [`LocalRagBackend`].
pub trait RagSqliteProbeRunner: Send + Sync {
    fn probe_sqlite(&self, db_path: &Path) -> Option<RagSqliteStats>;

    /// Execute a bounded read-only term search against `db_path` (and optional `docs_path`).
    /// Returns `None` when the DB cannot be queried or the runner does not support term search.
    fn query_terms(
        &self,
        _db_path: &Path,
        _docs_path: Option<&Path>,
        _terms: &[String],
        _top_k: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        None
    }
}

/// Raw hit returned by [`RagSqliteProbeRunner::query_terms`] before Rust-side scrubbing and ranking.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawRagProbeHit {
    pub path: String,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default = "default_hit_lines")]
    pub lines: u64,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub tokens_est: u64,
    #[serde(default)]
    pub file_tokens_est: Option<u64>,
}

fn default_hit_lines() -> u64 {
    1
}

pub use crate::rag_sqlite::NativeSqliteRagProber;

/// Backwards-compatible wrapper around [`NativeSqliteRagProber`]; executes read-only SQLite
/// queries in-process via `rusqlite` with zero Python subprocess overhead.
#[derive(Debug, Default, Clone, Copy)]
pub struct PythonSqliteRagProber;

impl RagSqliteProbeRunner for PythonSqliteRagProber {
    fn probe_sqlite(&self, db_path: &Path) -> Option<RagSqliteStats> {
        NativeSqliteRagProber.probe_sqlite(db_path)
    }

    fn query_terms(
        &self,
        db_path: &Path,
        docs_path: Option<&Path>,
        terms: &[String],
        top_k: usize,
    ) -> Option<Vec<RawRagProbeHit>> {
        NativeSqliteRagProber.query_terms(db_path, docs_path, terms, top_k)
    }
}

fn validate_sqlite_sidecars_no_reparse(db_path: &Path) -> bool {
    for suffix in ["-wal", "-shm"] {
        let mut sidecar_os = db_path.as_os_str().to_os_string();
        sidecar_os.push(suffix);
        let sidecar = PathBuf::from(sidecar_os);
        if regular_exists_no_follow(&sidecar).is_err() {
            return false;
        }
    }
    true
}

pub(crate) fn scrub_rag_probe_field(raw: &str, home: Option<&str>) -> String {
    let scrubbed = scrub_for_export(raw, home);
    redact_string(&scrubbed)
}

fn truncate_term_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[derive(Debug, Default)]
struct RagStatsCacheState {
    cached_at: Option<Instant>,
    in_flight: bool,
    stats: Option<RagSqliteStats>,
}

/// Local RAG backend with file-metadata inspection plus a 60s-cached, non-blocking,
/// single-flight background SQLite read-only probe. Fails closed if index is absent or invalid.
#[derive(Clone)]
pub struct LocalRagBackend {
    index_path: PathBuf,
    prober: Option<Arc<dyn RagSqliteProbeRunner>>,
    ttl: Duration,
    state: Arc<Mutex<RagStatsCacheState>>,
}

impl fmt::Debug for LocalRagBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalRagBackend")
            .field("index_path", &self.index_path)
            .field("has_prober", &self.prober.is_some())
            .field("ttl", &self.ttl)
            .finish()
    }
}

impl LocalRagBackend {
    pub fn new(index_path: impl Into<PathBuf>) -> Self {
        Self::with_prober_and_ttl(
            index_path,
            Some(Arc::new(NativeSqliteRagProber)),
            RAG_CACHE_TTL,
        )
    }

    #[must_use]
    pub fn with_prober_and_ttl(
        index_path: impl Into<PathBuf>,
        prober: Option<Arc<dyn RagSqliteProbeRunner>>,
        ttl: Duration,
    ) -> Self {
        Self {
            index_path: index_path.into(),
            prober,
            ttl,
            state: Arc::new(Mutex::new(RagStatsCacheState::default())),
        }
    }

    fn validated_path(&self) -> Option<&Path> {
        if self.index_path.as_os_str().is_empty() || has_parent_dir(&self.index_path) {
            return None;
        }
        verify_parent_no_reparse(&self.index_path).ok()?;
        match regular_exists_no_follow(&self.index_path) {
            Ok(true) => Some(self.index_path.as_path()),
            _ => None,
        }
    }

    fn cached_or_spawn_probe(&self, path: &Path, force_refresh: bool) -> Option<RagSqliteStats> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = force_refresh
            || guard
                .cached_at
                .is_none_or(|ts| ts.elapsed() >= self.ttl);
        if stale && !guard.in_flight && let Some(prober) = self.prober.clone() {
            guard.in_flight = true;
            let state = Arc::clone(&self.state);
            let owned_path = path.to_path_buf();
            if thread::Builder::new()
                .name("fw-rag-probe".into())
                .spawn(move || {
                    let probed = prober.probe_sqlite(&owned_path);
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.in_flight = false;
                    guard.cached_at = Some(Instant::now());
                    guard.stats = probed;
                })
                .is_err()
            {
                guard.in_flight = false;
            }
        }
        guard.stats.clone()
    }
    fn search_paths(&self, include_docs: bool) -> Option<(&Path, Option<PathBuf>)> {
        let path = self.validated_path()?;
        if !validate_sqlite_sidecars_no_reparse(path) {
            return None;
        }
        let docs_path = if !include_docs || path.file_name() == Some(OsStr::new("docs.sqlite3")) {
            None
        } else {
            match path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|parent| parent.join("docs.sqlite3"))
                .filter(|p| p != path)
            {
                Some(dp) => match regular_exists_no_follow(&dp) {
                    Ok(true) => {
                        if !validate_sqlite_sidecars_no_reparse(&dp) {
                            return None;
                        }
                        Some(dp)
                    }
                    Ok(false) => None,
                    Err(_) => return None,
                },
                None => None,
            }
        };
        Some((path, docs_path))
    }

    fn probe_with_docs(&self, terms: &[String], include_docs: bool) -> RagProbeReport {
        let started = Instant::now();
        let bounded_terms: Vec<String> = terms
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .take(crate::rag_sqlite::MAX_PROBE_TERMS)
            .map(|t| truncate_term_utf8(t, crate::rag_sqlite::MAX_PROBE_TERM_BYTES))
            .collect();
        if bounded_terms.is_empty() {
            return RagProbeReport::unavailable(terms.to_vec());
        }
        let Some(prober) = self.prober.as_deref() else {
            return RagProbeReport::unavailable(terms.to_vec());
        };
        let Some((path, docs_path)) = self.search_paths(include_docs) else {
            return RagProbeReport::unavailable(terms.to_vec());
        };
        let Some(raw_hits) =
            prober.query_terms(path, docs_path.as_deref(), &bounded_terms, RAG_PROBE_TOP_K)
        else {
            return RagProbeReport::unavailable(terms.to_vec());
        };

        let home = default_home_dir().map(|p| p.to_string_lossy().into_owned());
        let mut ranked: Vec<(RagProbeHit, Option<u64>)> = raw_hits
            .into_iter()
            .filter_map(|raw| {
                let clean_path = scrub_rag_probe_field(raw.path.trim(), home.as_deref());
                if clean_path.is_empty() {
                    return None;
                }
                let clean_source = scrub_rag_probe_field(raw.source.trim(), home.as_deref());
                let clean_kind = scrub_rag_probe_field(raw.kind.trim(), home.as_deref());
                let score = raw.score.filter(|s| s.is_finite()).and_then(|s| round_dp(s, 4));
                let hit = RagProbeHit {
                    path: clean_path,
                    source: if clean_source.is_empty() {
                        "symbols".to_owned()
                    } else {
                        clean_source
                    },
                    kind: if clean_kind.is_empty() {
                        "symbol".to_owned()
                    } else {
                        clean_kind
                    },
                    lines: raw.lines.max(1),
                    score,
                    tokens_est: raw.tokens_est.max(1),
                };
                Some((hit, raw.file_tokens_est.filter(|&v| v > 0)))
            })
            .collect();

        ranked.sort_by(|(a, _), (b, _)| {
            b.score
                .unwrap_or(0.0)
                .total_cmp(&a.score.unwrap_or(0.0))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        ranked.truncate(RAG_PROBE_TOP_K);

        let (topk_tokens_est, full_file_tokens_est, savings_pct_est) = if ranked.is_empty() {
            (None, None, None)
        } else {
            let topk = ranked
                .iter()
                .map(|(h, _)| h.tokens_est)
                .fold(0u64, u64::saturating_add);
            let mut per_file: BTreeMap<(String, String), (u64, Option<u64>)> = BTreeMap::new();
            let mut all_known = true;
            for (hit, file_tok) in &ranked {
                let entry = per_file
                    .entry((hit.source.clone(), hit.path.clone()))
                    .or_insert((0, *file_tok));
                entry.0 = entry.0.saturating_add(hit.tokens_est);
                if entry.1.is_none() {
                    entry.1 = *file_tok;
                }
            }
            for &(_, ft) in per_file.values() {
                if ft.is_none() {
                    all_known = false;
                    break;
                }
            }
            if all_known && !per_file.is_empty() {
                let full = per_file
                    .values()
                    .map(|&(hit_sum, ft)| ft.unwrap_or(0).max(hit_sum))
                    .fold(0u64, u64::saturating_add);
                let savings = if full > 0 {
                    let saved = full.saturating_sub(topk);
                    round_dp((saved as f64 / full as f64) * 100.0, 1)
                        .map(|v| v.clamp(0.0, 100.0))
                } else {
                    None
                };
                (Some(topk), (full > 0).then_some(full), savings)
            } else {
                (Some(topk), None, None)
            }
        };

        let hits = ranked.into_iter().map(|(h, _)| h).collect();
        RagProbeReport {
            available: true,
            terms: terms.to_vec(),
            k: RAG_PROBE_TOP_K,
            hits,
            latency_ms: Some(elapsed_ms(started)),
            topk_tokens_est,
            full_file_tokens_est,
            savings_pct_est,
        }
    }
}

impl RagBackend for LocalRagBackend {
    fn search_local(&self, terms: &[String], project_id: Option<&str>, limit: usize)
        -> Option<Vec<RawRagProbeHit>>
    {
        let (path, docs_path) = self.search_paths(true)?;
        crate::rag_sqlite::query_scoped_terms(path, docs_path.as_deref(), terms, limit, project_id, true)
    }

    fn symbol_rebuild_path(&self) -> Option<&Path> {
        self.validated_path()
            .filter(|p| p.ends_with("symbols.sqlite3"))
    }

    fn contents(&self, force_refresh: bool) -> RagContentsReport {
        let Some(path) = self.validated_path() else {
            return RagContentsReport::unavailable();
        };
        let Ok(meta) = std::fs::metadata(path) else {
            return RagContentsReport::unavailable();
        };
        let mut size_bytes = meta.len();
        let mut latest_mtime = meta.modified().ok();
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        if let Ok(wal_meta) = std::fs::metadata(&wal_path)
            && wal_meta.is_file()
            && wal_meta.len() > 0
        {
            size_bytes = size_bytes.saturating_add(wal_meta.len());
            if let Ok(wal_m) = wal_meta.modified()
                && latest_mtime.is_none_or(|cur| wal_m > cur)
            {
                latest_mtime = Some(wal_m);
            }
        }
        let updated_at = latest_mtime.and_then(system_time_to_rfc3339);
        let stats = self.cached_or_spawn_probe(path, force_refresh);
        let (total_files, total_chunks, vectors, sources, files, files_truncated, languages, backend) = match stats {
            Some(s) => (
                s.files_indexed,
                s.chunks,
                s.vectors,
                s.sources,
                s.files,
                s.files_truncated,
                (!s.languages.is_empty()).then_some(s.languages),
                Some("sqlite-ro".to_owned()),
            ),
            None => (
                None,
                None,
                None,
                Vec::new(),
                Vec::new(),
                false,
                None,
                Some("sqlite-file-meta".to_owned()),
            ),
        };
        let (db_bytes, wal_bytes) = crate::rag_sqlite::sqlite_db_and_wal_bytes(path);
        RagContentsReport {
            available: true,
            index_path: path.file_name().map(|n| n.to_string_lossy().into_owned()),
            size_bytes: Some(size_bytes),
            db_bytes,
            wal_bytes,
            total_files,
            total_chunks,
            vectors,
            updated_at,
            sources,
            collections: Vec::new(),
            files,
            files_truncated,
            languages,
            backend,
        }
    }

    fn probe(&self, terms: &[String]) -> RagProbeReport {
        self.probe_with_docs(terms, true)
    }

    fn probe_symbols_only(&self, terms: &[String]) -> RagProbeReport {
        self.probe_with_docs(terms, false)
    }
}

pub(crate) fn system_time_to_rfc3339(ts: SystemTime) -> Option<String> {
    let dur = ts.duration_since(UNIX_EPOCH).ok()?;
    let dt = DateTime::<Utc>::from_timestamp(dur.as_secs() as i64, dur.subsec_nanos())?;
    Some(dt.to_rfc3339())
}

fn epoch_f64_to_rfc3339(epoch: Option<f64>) -> Option<String> {
    let ts = epoch.filter(|v| v.is_finite() && *v >= 0.0)?;
    if ts > i64::MAX as f64 {
        return None;
    }
    let secs = ts.trunc() as i64;
    let nanos = ((ts.fract() * 1_000_000_000.0).round() as u32).min(999_999_999);
    DateTime::<Utc>::from_timestamp(secs, nanos).map(|dt| dt.to_rfc3339())
}

fn has_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::ParentDir))
}

pub(crate) fn default_home_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home))
}

fn default_fw_dir() -> Option<PathBuf> {
    Some(default_home_dir()?.join(".fleet-watch"))
}

fn round_dp(val: f64, decimals: i32) -> Option<f64> {
    if !val.is_finite() {
        return None;
    }
    let scale = 10_f64.powi(decimals);
    let rounded = (val * scale).round() / scale;
    Some(if rounded == 0.0 { 0.0 } else { rounded })
}

fn read_bounded_json_object(path: &Path, max_bytes: usize, max_depth: usize) -> Option<Value> {
    if path.as_os_str().is_empty() || has_parent_dir(path) {
        return None;
    }
    verify_parent_no_reparse(path).ok()?;
    if !regular_exists_no_follow(path).ok()? {
        return None;
    }
    let bytes = storage_read(path, max_bytes).ok()?;
    let val = parse_strict(
        &bytes,
        Limits {
            max_bytes,
            max_depth,
        },
    )
    .ok()?;
    val.is_object().then_some(val)
}

/// Live summary of one local `~/.fleet-watch/qwen4-*` Colab warm-server profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColabProfileSummary {
    pub status: Option<String>,
    pub model: Option<String>,
    pub settled_cu: Option<f64>,
    pub cap_cu: Option<f64>,
    pub idle_timeout_s: Option<u64>,
    pub reason: Option<String>,
    pub gpu_name: Option<String>,
    pub gen_tok_s: Option<f64>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
}

fn read_coach_lessons_sqlite(fw_dir: &Path) -> Option<CoachLessonsSnapshot> {
    crate::coach_lessons::load_sqlite_snapshot_in_dir(fw_dir, None)
        .ok()
        .flatten()
}

pub(crate) fn vector_file_stats(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    let mut size_bytes = meta.len();
    let mut latest_mtime = meta.modified().ok();
    let wal_path = PathBuf::from(format!("{}-wal", path.display()));
    if regular_exists_no_follow(&wal_path).unwrap_or(false)
        && let Ok(wal_meta) = std::fs::metadata(&wal_path)
        && wal_meta.len() > 0
    {
        size_bytes = size_bytes.saturating_add(wal_meta.len());
        if let Ok(wal_m) = wal_meta.modified()
            && latest_mtime.is_none_or(|cur| wal_m > cur)
        {
            latest_mtime = Some(wal_m);
        }
    }
    Some((size_bytes, latest_mtime))
}

fn populate_vector_stats(report: &mut RagContentsReport, fw_dir: Option<&Path>) {
    if report.collections.is_empty() {
        report.collections = fw_dir.map(scan_vector_collections).unwrap_or_default();
    }
    if report.vectors.is_none() {
        report.vectors = report.collections.iter()
            .filter_map(|col| col.get("vectors")?.as_u64())
            .reduce(u64::saturating_add);
    }
}

pub(crate) fn scan_vector_collections(fw_dir: &Path) -> Vec<Value> {
    if fw_dir.as_os_str().is_empty() || has_parent_dir(fw_dir) {
        return Vec::new();
    }
    if verify_dir_no_reparse(fw_dir).is_err() {
        return Vec::new();
    }
    let index_dir = fw_dir.join("index");
    if verify_dir_no_reparse(&index_dir).is_err() {
        return Vec::new();
    }
    let vectors_dir = index_dir.join("vectors");
    if verify_dir_no_reparse(&vectors_dir).is_err() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&vectors_dir) else {
        return Vec::new();
    };
    // Preserve producer-owned legacy files outside the managed catalog.
    let mut files = crate::rag_collections::shard_files(&vectors_dir);
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(stem) = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|s| s.strip_suffix(".vectors.sqlite3"))
        else {
            continue;
        };
        if !stem.is_empty()
            && !files.iter().any(|(p, _, _)| p == &path)
            && regular_exists_no_follow(&path).unwrap_or(false)
        {
            files.push((path.clone(), redact_string(stem), ""));
        }
    }
    let mut candidates = files
        .into_iter()
        .filter_map(|(path, name, domain)| {
            let (size, mtime) = vector_file_stats(&path)?;
            Some((redact_string(&name), path, domain, size, mtime))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.truncate(MAX_VECTOR_COLLECTIONS);
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates
        .into_iter()
        .map(|(name, path, domain, size, mtime)| {
            let stats = crate::rag_sqlite::vector_stats(&path).unwrap_or_default();
            json!({
                "domain": if domain.is_empty() { &name } else { domain },
                "name": name,
                "quantization": stats.quantization,
                "vectors": stats.rows,
                "model": stats.model,
                "dimensions": stats.dimensions,
                "on_disk_bytes": size,
                "updated_at": mtime.and_then(system_time_to_rfc3339),
            })
        })
        .collect()
}

fn extract_gitdir_repo_name(git_file: &Path) -> Option<String> {
    if !regular_exists_no_follow(git_file).ok()? {
        return None;
    }
    let bytes = storage_read(git_file, MAX_WORKTREE_GITDIR_BYTES).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let line = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?;
    let gitdir = Path::new(line.trim());
    let comps: Vec<String> = gitdir
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    for (idx, part) in comps.iter().enumerate() {
        if part == ".git" && idx > 0 {
            return Some(redact_string(&comps[idx - 1]));
        }
    }
    None
}

fn default_worktree_roots(fw_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = default_home_dir() {
        roots.push(home.join("neon-wt"));
    }
    if let Some(fdir) = fw_dir {
        roots.push(fdir.join("worktrees"));
    }
    roots
}

fn build_live_worktrees(roots: &[PathBuf]) -> Value {
    struct WtEntry {
        name: String,
        path: String,
        repo: Option<String>,
        modified_at: Option<String>,
        modified_secs: u64,
    }
    let mut collected = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    for root in roots {
        if root.as_os_str().is_empty() || has_parent_dir(root) {
            continue;
        }
        if verify_dir_no_reparse(root).is_err() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.take(MAX_WORKTREE_SCAN_ENTRIES).flatten() {
            let path = entry.path();
            let Some(name_str) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if name_str.is_empty() || name_str.starts_with('.') {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if verify_dir_no_reparse(&path).is_err() {
                continue;
            }
            let git_marker = path.join(".git");
            if std::fs::symlink_metadata(&git_marker).is_err() {
                continue;
            }
            let norm_key = path.to_string_lossy().into_owned();
            if !seen_paths.insert(norm_key.clone()) {
                continue;
            }
            let repo = extract_gitdir_repo_name(&git_marker);
            let mtime = meta.modified().ok();
            let modified_secs = mtime
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            collected.push(WtEntry {
                name: truncate_chars(&redact_string(name_str), 96),
                path: redact_string(&norm_key),
                repo,
                modified_at: mtime.and_then(system_time_to_rfc3339),
                modified_secs,
            });
        }
    }

    collected.sort_by(|a, b| {
        b.modified_secs
            .cmp(&a.modified_secs)
            .then_with(|| a.name.cmp(&b.name))
    });
    let total_count = collected.len();
    let items: Vec<Value> = collected
        .into_iter()
        .take(MAX_LIVE_WORKTREES)
        .map(|wt| {
            json!({
                "name": wt.name,
                "path": wt.path,
                "repo": wt.repo,
                "modified_at": wt.modified_at,
            })
        })
        .collect();

    json!({
        "total_count": total_count,
        "shown_count": items.len(),
        "items": items,
    })
}

fn resolve_collab_md_path(
    explicit: Option<&Path>,
    skill_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit {
        candidates.push(p.to_path_buf());
    } else {
        if let Some(sdir) = skill_dir {
            candidates.push(sdir.join("collab.md"));
            if let Some(p1) = sdir.parent() {
                candidates.push(p1.join("collab.md"));
                if let Some(p2) = p1.parent() {
                    candidates.push(p2.join("collab.md"));
                }
            }
        }
        if let Some(home) = default_home_dir() {
            candidates.push(home.join("Documents").join("collab.md"));
        }
    }
    for cand in candidates {
        if cand.as_os_str().is_empty() || has_parent_dir(&cand) {
            continue;
        }
        if verify_parent_no_reparse(&cand).is_err() {
            continue;
        }
        if regular_exists_no_follow(&cand).unwrap_or(false) {
            return Some(cand);
        }
    }
    None
}

fn parse_collab_header(line: &str) -> Option<(String, String, String, String)> {
    let rest = line.strip_prefix("### [")?;
    let close_idx = rest.find(']')?;
    let agent = rest[..close_idx].trim();
    if agent.is_empty() {
        return None;
    }
    let after_agent = rest[close_idx + 1..].trim();
    let (timestamp, meta_part) = if let Some((ts, r)) = after_agent.split_once(" \u{00b7} ") {
        (ts.trim(), r.trim())
    } else if let Some((ts, r)) = after_agent.split_once(" \u{00c2}\u{00b7} ") {
        (ts.trim(), r.trim())
    } else {
        (after_agent, "")
    };
    let (entry_type, summary) = if let Some((t, s)) = meta_part.split_once(" \u{2014} ") {
        (t.trim(), s.trim())
    } else if let Some((t, s)) = meta_part.split_once(" \u{00e2}\u{20ac}\u{201d} ") {
        (t.trim(), s.trim())
    } else if let Some((t, s)) = meta_part.split_once(" -- ") {
        (t.trim(), s.trim())
    } else if let Some((t, s)) = meta_part.split_once(" - ") {
        (t.trim(), s.trim())
    } else {
        (meta_part, "")
    };
    Some((
        truncate_chars(&redact_string(timestamp), 48),
        truncate_chars(&redact_string(agent), 32),
        truncate_chars(&redact_string(entry_type), 32),
        truncate_chars(&redact_string(summary), 240),
    ))
}

fn read_live_collab(
    explicit: Option<&Path>,
    skill_dir: Option<&Path>,
) -> Value {
    let Some(path) = resolve_collab_md_path(explicit, skill_dir) else {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    };
    let Ok(mut file) = std::fs::File::open(&path) else {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    };
    let Ok(meta) = file.metadata() else {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    };
    let len = meta.len();
    let seeked = len > MAX_COLLAB_TAIL_BYTES as u64;
    if seeked && file.seek(SeekFrom::End(-(MAX_COLLAB_TAIL_BYTES as i64))).is_err() {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    }
    let mut buf = Vec::new();
    if (&mut file)
        .take((MAX_COLLAB_TAIL_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if seeked {
        let _ = lines.next();
    }

    struct Entry {
        timestamp: String,
        agent: String,
        entry_type: String,
        summary: String,
    }
    let mut entries: Vec<Entry> = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if let Some((timestamp, agent, entry_type, summary)) = parse_collab_header(trimmed) {
            entries.push(Entry {
                timestamp,
                agent,
                entry_type,
                summary,
            });
        } else if !trimmed.is_empty()
            && !trimmed.starts_with("<!--")
            && let Some(last) = entries.last_mut()
            && last.summary.is_empty()
        {
            last.summary = truncate_chars(&redact_string(trimmed), 240);
        }
    }

    if entries.len() > MAX_LIVE_COLLAB_ENTRIES {
        let start = entries.len() - MAX_LIVE_COLLAB_ENTRIES;
        entries.drain(..start);
    }
    let items: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            json!({
                "timestamp": e.timestamp,
                "agent": e.agent,
                "type": e.entry_type,
                "summary": e.summary,
            })
        })
        .collect();

    json!({
        "available": true,
        "count": items.len(),
        "items": items,
    })
}

/// Scan local `~/.fleet-watch/qwen4-*` warm-server profile directories fail-closed
/// (no reparse/symlink traversal, bounded read) for `coach_loop.colab_profiles`.
#[must_use]
pub fn scan_colab_profiles(fw_dir: &Path) -> BTreeMap<String, ColabProfileSummary> {
    let mut out = BTreeMap::new();
    if fw_dir.as_os_str().is_empty()
        || has_parent_dir(fw_dir)
        || verify_dir_no_reparse(fw_dir).is_err()
    {
        return out;
    }
    for &(profile_name, candidates) in COLAB_PROFILE_DIRS {
        for &folder in candidates {
            let profile_dir = fw_dir.join(folder);
            if verify_dir_no_reparse(&profile_dir).is_err() {
                continue;
            }
            let result_path = profile_dir.join("last-result.json");
            let Some(val) = read_bounded_json_object(&result_path, MAX_COLAB_PROFILE_FILE_BYTES, 16)
            else {
                continue;
            };
            let gpu = val.get("gpu").and_then(Value::as_object);
            let settled_cu = val
                .get("settled_cu")
                .and_then(Value::as_f64)
                .and_then(|v| round_dp(v, 2));
            let cap_cu = val.get("cap_cu").and_then(Value::as_f64).filter(|v| v.is_finite());
            let idle_timeout_s = val.get("idle_timeout_s").and_then(Value::as_u64);
            let status = val
                .get("status")
                .and_then(Value::as_str)
                .map(redact_string);
            let model = val
                .get("model")
                .and_then(Value::as_str)
                .map(redact_string);
            let reason = val
                .get("reason")
                .and_then(Value::as_str)
                .map(redact_string);
            let gpu_name = gpu
                .and_then(|g| g.get("gpu"))
                .or_else(|| val.get("gpu_name"))
                .and_then(Value::as_str)
                .map(redact_string);
            let gen_tok_s = gpu
                .and_then(|g| g.get("warmup_gen_tok_s").or_else(|| g.get("gen_tok_s")))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
                .and_then(|v| round_dp(v, 1));
            let vram_used_mb = gpu.and_then(|g| g.get("vram_used_mb")).and_then(Value::as_u64);
            let vram_total_mb = gpu
                .and_then(|g| g.get("vram_total_mb"))
                .and_then(Value::as_u64);

            out.insert(
                profile_name.to_owned(),
                ColabProfileSummary {
                    status,
                    model,
                    settled_cu,
                    cap_cu,
                    idle_timeout_s,
                    reason,
                    gpu_name,
                    gen_tok_s,
                    vram_used_mb,
                    vram_total_mb,
                },
            );
            break;
        }
    }
    out
}

/// Counts of CORE gate entries by state in `<daemon_dir>/gates/queue.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateQueueCounts {
    pub running: usize,
    pub queued: usize,
    pub passed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub superseded: usize,
    pub removed: usize,
}

/// Active CORE gate runner metadata projected into `gate_queue.runner`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateQueueRunnerInfo {
    pub state: String,
    pub pid: Option<u64>,
    pub holder: Option<String>,
    pub since: Option<String>,
    pub core_workers: usize,
}

impl Default for GateQueueRunnerInfo {
    fn default() -> Self {
        Self {
            state: "idle".to_owned(),
            pid: None,
            holder: None,
            since: None,
            core_workers: 0,
        }
    }
}

/// Running entry projected into `gate_queue.running`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueRunningEntry {
    pub id: Option<u64>,
    pub pr: Option<u64>,
    pub head: String,
    pub head_short: Option<String>,
    pub slot: Option<String>,
    pub runner_pid: Option<u64>,
    pub runner_host: Option<String>,
    pub started_at: Option<String>,
    pub started_epoch: Option<f64>,
    pub elapsed_s: Option<u64>,
}

/// Queued entry projected into `gate_queue.queued`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueQueuedEntry {
    pub id: Option<u64>,
    pub pr: Option<u64>,
    pub head: String,
    pub head_short: Option<String>,
    pub slot: Option<String>,
    pub added_at: Option<String>,
    pub added_epoch: Option<f64>,
}

/// Completed (`passed` / `failed`) entry projected into `gate_queue.recent_completed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueCompletedEntry {
    pub id: Option<u64>,
    pub pr: Option<u64>,
    pub head_short: Option<String>,
    pub state: String,
    pub ran: Option<u64>,
    pub failed: Option<u64>,
    pub skipped: Option<u64>,
    pub reason: Option<String>,
    pub runner_host: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub started_epoch: Option<f64>,
    pub finished_epoch: Option<f64>,
    pub duration_s: Option<u64>,
}

/// Summary projection of `<daemon_dir>/gates/queue.json` for `/v1/live` and `/api/live`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueSummary {
    pub available: bool,
    pub core_workers: usize,
    pub runner: GateQueueRunnerInfo,
    pub running: Vec<GateQueueRunningEntry>,
    pub queued: Vec<GateQueueQueuedEntry>,
    pub recent_completed: Vec<GateQueueCompletedEntry>,
    pub counts: GateQueueCounts,
}

impl GateQueueSummary {
    /// Fail-closed unavailable summary when `queue.json` is missing, redirected, or corrupt.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            available: false,
            core_workers: 0,
            runner: GateQueueRunnerInfo::default(),
            running: Vec::new(),
            queued: Vec::new(),
            recent_completed: Vec::new(),
            counts: GateQueueCounts::default(),
        }
    }
}

fn short_head(head: &str) -> Option<String> {
    if head.is_empty() {
        None
    } else {
        Some(head.chars().take(10).collect())
    }
}

/// Read `<daemon_dir>/gates/queue.json` fail-closed and return a bounded summary projection.
#[must_use]
pub fn read_gate_queue_summary(daemon_dir: &Path, now: DateTime<Utc>) -> GateQueueSummary {
    if daemon_dir.as_os_str().is_empty()
        || has_parent_dir(daemon_dir)
        || verify_dir_no_reparse(daemon_dir).is_err()
    {
        return GateQueueSummary::unavailable();
    }
    let gates_dir = daemon_dir.join("gates");
    if verify_dir_no_reparse(&gates_dir).is_err() {
        return GateQueueSummary::unavailable();
    }
    let queue_path = gates_dir.join("queue.json");
    let Some(queue_val) = read_bounded_json_object(&queue_path, MAX_GATE_QUEUE_FILE_BYTES, 32)
    else {
        return GateQueueSummary::unavailable();
    };
    let entries = match queue_val.get("entries") {
        Some(Value::Array(items)) => items.as_slice(),
        None => &[],
        Some(_) => return GateQueueSummary::unavailable(),
    };

    let now_epoch =
        now.timestamp() as f64 + f64::from(now.timestamp_subsec_nanos()) / 1_000_000_000.0;
    let mut counts = GateQueueCounts::default();
    let mut running = Vec::new();
    let mut queued = Vec::new();
    let mut recent_completed = Vec::new();

    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let state = obj
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_ascii_lowercase();
        match state.as_str() {
            "running" => counts.running += 1,
            "queued" => counts.queued += 1,
            "passed" => counts.passed += 1,
            "failed" => counts.failed += 1,
            "cancelled" => counts.cancelled += 1,
            "superseded" => counts.superseded += 1,
            "removed" => counts.removed += 1,
            _ => {}
        }

        let head = obj
            .get("head")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let head_short = short_head(&head);

        match state.as_str() {
            "running" if running.len() < MAX_GATE_QUEUE_ACTIVE_ENTRIES => {
                let started_epoch = obj
                    .get("started_at")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let elapsed_s = started_epoch.map(|s| ((now_epoch - s).max(0.0)) as u64);
                running.push(GateQueueRunningEntry {
                    id: obj.get("id").and_then(Value::as_u64),
                    pr: obj.get("pr").and_then(Value::as_u64),
                    head,
                    head_short,
                    slot: obj
                        .get("slot")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    runner_pid: obj.get("runner_pid").and_then(Value::as_u64),
                    runner_host: obj
                        .get("runner_host")
                        .and_then(Value::as_str)
                        .map(redact_string),
                    started_at: epoch_f64_to_rfc3339(started_epoch),
                    started_epoch,
                    elapsed_s,
                });
            }
            "queued" if queued.len() < MAX_GATE_QUEUE_ACTIVE_ENTRIES => {
                let added_epoch = obj
                    .get("added_at")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                queued.push(GateQueueQueuedEntry {
                    id: obj.get("id").and_then(Value::as_u64),
                    pr: obj.get("pr").and_then(Value::as_u64),
                    head,
                    head_short,
                    slot: obj
                        .get("slot")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    added_at: epoch_f64_to_rfc3339(added_epoch),
                    added_epoch,
                });
            }
            "passed" | "failed" => {
                let started_epoch = obj
                    .get("started_at")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let finished_epoch = obj
                    .get("finished_at")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let duration_s = match (started_epoch, finished_epoch) {
                    (Some(s), Some(f)) => Some(((f - s).max(0.0)) as u64),
                    _ => None,
                };
                if recent_completed.len() == MAX_GATE_QUEUE_RECENT_COMPLETED {
                    recent_completed.remove(0);
                }
                recent_completed.push(GateQueueCompletedEntry {
                    id: obj.get("id").and_then(Value::as_u64),
                    pr: obj.get("pr").and_then(Value::as_u64),
                    head_short,
                    state,
                    ran: obj.get("ran").and_then(Value::as_u64),
                    failed: obj.get("failed").and_then(Value::as_u64),
                    skipped: obj.get("skipped").and_then(Value::as_u64),
                    reason: obj
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(redact_string),
                    runner_host: obj
                        .get("runner_host")
                        .and_then(Value::as_str)
                        .map(redact_string),
                    started_at: epoch_f64_to_rfc3339(started_epoch),
                    finished_at: epoch_f64_to_rfc3339(finished_epoch),
                    started_epoch,
                    finished_epoch,
                    duration_s,
                });
            }
            _ => {}
        }
    }

    let slot_path = gates_dir.join("slots").join("core.json");
    let holders: Vec<Value> = read_bounded_json_object(&slot_path, MAX_GATE_SLOT_FILE_BYTES, 16)
        .and_then(|v| v.get("holders").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let core_workers = if !holders.is_empty() {
        holders.len()
    } else {
        running.len()
    };
    let first_holder = holders.first().and_then(Value::as_object);
    let runner_state = if !holders.is_empty() || !running.is_empty() {
        "running"
    } else {
        "idle"
    };
    let runner = GateQueueRunnerInfo {
        state: runner_state.to_owned(),
        pid: first_holder
            .and_then(|h| h.get("pid").and_then(Value::as_u64))
            .or_else(|| running.first().and_then(|r| r.runner_pid)),
        holder: first_holder
            .and_then(|h| h.get("holder").and_then(Value::as_str))
            .map(redact_string),
        since: epoch_f64_to_rfc3339(
            first_holder
                .and_then(|h| h.get("since").and_then(Value::as_f64))
                .filter(|v| v.is_finite() && *v > 0.0),
        ),
        core_workers,
    };

    GateQueueSummary {
        available: true,
        core_workers,
        runner,
        running,
        queued,
        recent_completed,
        counts,
    }
}

/// Host RAM metrics projected into `hardware.ram` (`None` when unavailable; never fabricated `0`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareRamReport {
    pub used_gb: Option<f64>,
    pub avail_gb: Option<f64>,
    pub total_gb: Option<f64>,
    pub used_pct: Option<f64>,
    pub commit_used_gb: Option<f64>,
    pub commit_limit_gb: Option<f64>,
    pub commit_pct: Option<f64>,
}

/// Host primary disk metrics projected into `hardware.disk_c` (`None` when unavailable).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareDiskReport {
    pub free_gb: Option<f64>,
    pub used_gb: Option<f64>,
    pub total_gb: Option<f64>,
    pub used_pct: Option<f64>,
}

/// Host CPU metrics projected into `hardware.cpu` (`None` when unavailable; never fabricated `0`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareCpuReport {
    pub used_pct: Option<f64>,
    pub cores: Option<u64>,
}

/// Safe, bounded host hardware summary projected into `/v1/live` and `/api/live`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareReport {
    pub ram: HardwareRamReport,
    pub cpu: HardwareCpuReport,
    pub cpu_pct: Option<f64>,
    pub cpu_cores: Option<u64>,
    pub os_name: Option<String>,
    pub uptime_s: Option<u64>,
    pub disk_c: HardwareDiskReport,
}

/// Injectable host hardware prober for deterministic `/v1/live` & `/api/live` projections.
pub trait HardwareProbeBackend: Send + Sync {
    fn probe_hardware(&self) -> HardwareReport;
}

/// Default zero-subprocess host hardware prober using OS memory/disk/CPU APIs (`None` when unavailable).
#[derive(Debug, Default, Clone)]
pub struct LocalHardwareProber;

/// Build [`HardwareRamReport`] from optional physical and commit memory samples,
/// falling back `commit_pct` to `used_pct` if commit memory isn't separately reported.
pub(crate) fn hardware_ram_from_samples(
    mem: Option<MemorySnapshot>,
    commit: Option<CommitSnapshot>,
) -> HardwareRamReport {
    let Some(snap) = mem else {
        return HardwareRamReport::default();
    };
    let used_bytes = snap.total_bytes.saturating_sub(snap.available_bytes);
    let used_pct = round_dp(snap.used_percent, 1);
    let (commit_used_gb, commit_limit_gb, commit_pct) = match commit {
        Some(c) => (
            round_dp(c.used_bytes as f64 / GIB_BYTES, 2),
            round_dp(c.limit_bytes as f64 / GIB_BYTES, 2),
            round_dp(c.used_percent, 1).or(used_pct),
        ),
        None => (None, None, used_pct),
    };
    HardwareRamReport {
        used_gb: round_dp(used_bytes as f64 / GIB_BYTES, 2),
        avail_gb: round_dp(snap.available_bytes as f64 / GIB_BYTES, 2),
        total_gb: round_dp(snap.total_bytes as f64 / GIB_BYTES, 2),
        used_pct,
        commit_used_gb,
        commit_limit_gb,
        commit_pct,
    }
}

impl HardwareProbeBackend for LocalHardwareProber {
    fn probe_hardware(&self) -> HardwareReport {
        let ram = hardware_ram_from_samples(sample_memory(), sample_commit_memory());

        let disk_root = if cfg!(windows) {
            Path::new("C:\\")
        } else {
            Path::new("/")
        };
        let disk_c = match sample_disk(disk_root) {
            Some(snap) => HardwareDiskReport {
                free_gb: round_dp(snap.free_bytes as f64 / GIB_BYTES, 1),
                used_gb: round_dp(snap.used_bytes as f64 / GIB_BYTES, 1),
                total_gb: round_dp(snap.total_bytes as f64 / GIB_BYTES, 1),
                used_pct: round_dp(snap.used_pct, 1),
            },
            None => HardwareDiskReport::default(),
        };

        let cpu_cores = std::thread::available_parallelism()
            .ok()
            .and_then(|n| u64::try_from(n.get()).ok());
        let cpu_pct = sample_cpu_pct();

        HardwareReport {
            ram,
            cpu: HardwareCpuReport {
                used_pct: cpu_pct,
                cores: cpu_cores,
            },
            cpu_pct,
            cpu_cores,
            os_name: Some(std::env::consts::OS.to_owned()),
            uptime_s: sample_uptime_s(),
            disk_c,
        }
    }
}

/// Single open PR entry projected into `open_prs.items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrItem {
    pub number: u64,
    pub title: String,
    #[serde(rename = "headRefName", default, skip_serializing_if = "Option::is_none")]
    pub head_ref_name: Option<String>,
    #[serde(rename = "headRefOid", default)]
    pub head_ref_oid: String,
    #[serde(default)]
    pub head_short: Option<String>,
    #[serde(default)]
    pub mergeable: String,
    #[serde(rename = "isDraft", default)]
    pub is_draft: bool,
    #[serde(rename = "updatedAt", default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub url: String,
}

/// Open PR snapshot projected into `/v1/live` and `/api/live` (`open_prs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrsSnapshot {
    pub ok: bool,
    pub items: Vec<OpenPrItem>,
    pub count: Option<usize>,
    pub fetched_at: Option<String>,
}

impl OpenPrsSnapshot {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            ok: false,
            items: Vec::new(),
            count: None,
            fetched_at: None,
        }
    }
}

/// Single recently merged PR entry projected into `merged_prs.items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPrItem {
    pub number: u64,
    pub title: String,
    #[serde(rename = "mergedAt", default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(rename = "headRefName", default, skip_serializing_if = "Option::is_none")]
    pub head_ref_name: Option<String>,
    #[serde(rename = "headRefOid", default, skip_serializing_if = "Option::is_none")]
    pub head_ref_oid: Option<String>,
    #[serde(default)]
    pub head_short: Option<String>,
    #[serde(default)]
    pub url: String,
}

/// Merged PR snapshot projected into `/v1/live` and `/api/live` (`merged_prs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPrsSnapshot {
    pub count: Option<usize>,
    pub items: Vec<MergedPrItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

impl MergedPrsSnapshot {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            count: None,
            items: Vec::new(),
            status: Some("unavailable".to_owned()),
        }
    }
}

/// Combined open + merged PR snapshot returned by [`PrSnapshotBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSnapshots {
    pub open_prs: OpenPrsSnapshot,
    pub merged_prs: MergedPrsSnapshot,
}

impl PrSnapshots {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            open_prs: OpenPrsSnapshot::unavailable(),
            merged_prs: MergedPrsSnapshot::unavailable(),
        }
    }
}

/// Injectable backend providing `open_prs` and `merged_prs` snapshots for `/v1/live` & `/api/live`.
pub trait PrSnapshotBackend: Send + Sync {
    fn pr_snapshot(
        &self,
        daemon_dir: Option<&Path>,
        now: DateTime<Utc>,
        force_refresh: bool,
    ) -> PrSnapshots;
}

/// Injectable `gh` CLI output fetcher for [`LocalPrSnapshotBackend`].
pub trait PrCommandRunner: Send + Sync {
    fn fetch_open_prs_json(&self) -> Option<Vec<u8>>;
    fn fetch_merged_prs_json(&self) -> Option<Vec<u8>>;
}

/// Default bounded `gh pr list` subprocess runner with `CREATE_NO_WINDOW` on Windows.
#[derive(Debug, Default, Clone)]
pub struct GhCliPrRunner;

fn run_bounded_gh(args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new("gh");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout)
            .take((MAX_PR_CACHE_BYTES + 1) as u64)
            .read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + GH_PR_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let buf = reader.join().ok()?;
    if !status.success() || buf.len() > MAX_PR_CACHE_BYTES {
        return None;
    }
    Some(buf)
}

impl PrCommandRunner for GhCliPrRunner {
    fn fetch_open_prs_json(&self) -> Option<Vec<u8>> {
        run_bounded_gh(&[
            "pr",
            "list",
            "-R",
            "AriJaeKim/fleet-watch",
            "--state",
            "open",
            "--json",
            "number,title,headRefOid,mergeable,isDraft,updatedAt,url",
        ])
    }

    fn fetch_merged_prs_json(&self) -> Option<Vec<u8>> {
        run_bounded_gh(&[
            "pr",
            "list",
            "-R",
            "AriJaeKim/fleet-watch",
            "--state",
            "merged",
            "--limit",
            "15",
            "--json",
            "number,title,mergedAt,headRefName,headRefOid,url",
        ])
    }
}

#[derive(Debug, Default)]
struct PrCacheState {
    cached_at: Option<Instant>,
    in_flight: bool,
    snapshot: Option<PrSnapshots>,
}

/// Default bounded, non-blocking cached PR snapshot reader.
///
/// Reads optional `<daemon_dir>/open_prs_cache.json` (and `merged_prs_cache.json`) fail-closed;
/// when absent and a [`PrCommandRunner`] is configured, refreshes asynchronously in a single
/// background thread with a 60s TTL cache so `/v1/live` and `/api/live` stay <5ms on the hot path.
#[derive(Clone)]
pub struct LocalPrSnapshotBackend {
    runner: Option<Arc<dyn PrCommandRunner>>,
    ttl: Duration,
    state: Arc<Mutex<PrCacheState>>,
}

impl Default for LocalPrSnapshotBackend {
    fn default() -> Self {
        Self::with_gh()
    }
}

impl LocalPrSnapshotBackend {
    /// Construct a backend backed by [`GhCliPrRunner`] with the default 60s TTL.
    #[must_use]
    pub fn with_gh() -> Self {
        Self::with_runner_and_ttl(Some(Arc::new(GhCliPrRunner)), PR_CACHE_TTL)
    }

    /// Construct a cache-file-only backend that never spawns `gh` subprocesses.
    #[must_use]
    pub fn cache_only() -> Self {
        Self::with_runner_and_ttl(None, PR_CACHE_TTL)
    }

    /// Construct a backend with an explicit command runner and cache TTL (useful for tests).
    #[must_use]
    pub fn with_runner_and_ttl(
        runner: Option<Arc<dyn PrCommandRunner>>,
        ttl: Duration,
    ) -> Self {
        Self {
            runner,
            ttl,
            state: Arc::new(Mutex::new(PrCacheState::default())),
        }
    }
}

fn sanitize_pr_url(raw: Option<&str>, number: u64) -> String {
    let trimmed = raw.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        format!("https://github.com/AriJaeKim/fleet-watch/pull/{number}")
    } else {
        redact_string(trimmed)
    }
}

fn parse_open_pr_item(obj: &Map<String, Value>) -> Option<OpenPrItem> {
    let number = obj.get("number").and_then(Value::as_u64).filter(|n| *n > 0)?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)?;
    let head_ref_oid = obj
        .get("headRefOid")
        .or_else(|| obj.get("head_ref_oid"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let head_short = obj
        .get("head_short")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| short_head(&head_ref_oid));
    let head_ref_name = obj
        .get("headRefName")
        .or_else(|| obj.get("head_ref_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let mergeable = obj
        .get("mergeable")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("UNKNOWN")
        .to_owned();
    let is_draft = obj
        .get("isDraft")
        .or_else(|| obj.get("is_draft"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let updated_at = obj
        .get("updatedAt")
        .or_else(|| obj.get("updated_at"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let url = sanitize_pr_url(obj.get("url").and_then(Value::as_str), number);
    Some(OpenPrItem {
        number,
        title,
        head_ref_name,
        head_ref_oid,
        head_short,
        mergeable,
        is_draft,
        updated_at,
        url,
    })
}

fn parse_open_prs_items_array(arr: &[Value]) -> Option<Vec<OpenPrItem>> {
    let mut out = Vec::with_capacity(arr.len().min(64));
    for entry in arr.iter().take(64) {
        let obj = entry.as_object()?;
        out.push(parse_open_pr_item(obj)?);
    }
    Some(out)
}

fn parse_merged_pr_item(obj: &Map<String, Value>) -> Option<MergedPrItem> {
    let number = obj.get("number").and_then(Value::as_u64).filter(|n| *n > 0)?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)?;
    let head_ref_oid = obj
        .get("headRefOid")
        .or_else(|| obj.get("head_ref_oid"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let head_short = obj
        .get("head_short")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| head_ref_oid.as_deref().and_then(short_head));
    let head_ref_name = obj
        .get("headRefName")
        .or_else(|| obj.get("head_ref_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let merged_at = obj
        .get("mergedAt")
        .or_else(|| obj.get("merged_at"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let url = sanitize_pr_url(obj.get("url").and_then(Value::as_str), number);
    Some(MergedPrItem {
        number,
        title,
        merged_at,
        head_ref_name,
        head_ref_oid,
        head_short,
        url,
    })
}

fn parse_merged_prs_items_array(arr: &[Value]) -> Option<Vec<MergedPrItem>> {
    let mut out = Vec::with_capacity(arr.len().min(32));
    for entry in arr.iter().take(32) {
        let obj = entry.as_object()?;
        out.push(parse_merged_pr_item(obj)?);
    }
    Some(out)
}

fn parse_open_prs_json_bytes(bytes: &[u8], now: DateTime<Utc>) -> Option<OpenPrsSnapshot> {
    let val = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_PR_CACHE_BYTES,
            max_depth: 16,
        },
    )
    .ok()?;
    parse_open_prs_value(&val, now)
}

fn parse_open_prs_value(val: &Value, now: DateTime<Utc>) -> Option<OpenPrsSnapshot> {
    match val {
        Value::Array(arr) => {
            let items = parse_open_prs_items_array(arr)?;
            let count = items.len();
            Some(OpenPrsSnapshot {
                ok: true,
                items,
                count: Some(count),
                fetched_at: Some(now.to_rfc3339()),
            })
        }
        Value::Object(map) => {
            if let Some(inner) = map.get("open_prs") {
                return parse_open_prs_value(inner, now);
            }
            if map.get("ok").and_then(Value::as_bool) == Some(false) {
                return Some(OpenPrsSnapshot::unavailable());
            }
            let arr = map.get("items").and_then(Value::as_array)?;
            let items = parse_open_prs_items_array(arr)?;
            let count = items.len();
            let fetched_at = map
                .get("fetched_at")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_string)
                .or_else(|| Some(now.to_rfc3339()));
            Some(OpenPrsSnapshot {
                ok: true,
                items,
                count: Some(count),
                fetched_at,
            })
        }
        _ => None,
    }
}

fn parse_merged_prs_json_bytes(bytes: &[u8]) -> Option<MergedPrsSnapshot> {
    let val = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_PR_CACHE_BYTES,
            max_depth: 16,
        },
    )
    .ok()?;
    parse_merged_prs_value(&val)
}

fn parse_merged_prs_value(val: &Value) -> Option<MergedPrsSnapshot> {
    match val {
        Value::Array(arr) => {
            let items = parse_merged_prs_items_array(arr)?;
            let count = items.len();
            Some(MergedPrsSnapshot {
                count: Some(count),
                items,
                status: None,
            })
        }
        Value::Object(map) => {
            if map.get("status").and_then(Value::as_str) == Some("unavailable") {
                return Some(MergedPrsSnapshot::unavailable());
            }
            let arr = map.get("items").and_then(Value::as_array)?;
            let items = parse_merged_prs_items_array(arr)?;
            let count = items.len();
            Some(MergedPrsSnapshot {
                count: Some(count),
                items,
                status: None,
            })
        }
        _ => None,
    }
}

enum CachePresence {
    Missing,
    Present(PathBuf),
    Invalid,
}

fn inspect_daemon_cache_file(daemon_dir: &Path, file_name: &str) -> CachePresence {
    if daemon_dir.as_os_str().is_empty()
        || has_parent_dir(daemon_dir)
        || verify_dir_no_reparse(daemon_dir).is_err()
    {
        return CachePresence::Invalid;
    }
    let path = daemon_dir.join(file_name);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            if verify_parent_no_reparse(&path).is_ok()
                && regular_exists_no_follow(&path).unwrap_or(false)
            {
                CachePresence::Present(path)
            } else {
                CachePresence::Invalid
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => CachePresence::Missing,
        Err(_) => CachePresence::Invalid,
    }
}

fn read_pr_snapshots_from_cache_files(
    daemon_dir: &Path,
    now: DateTime<Utc>,
) -> Option<PrSnapshots> {
    match inspect_daemon_cache_file(daemon_dir, "open_prs_cache.json") {
        CachePresence::Missing => None,
        CachePresence::Invalid => Some(PrSnapshots::unavailable()),
        CachePresence::Present(open_path) => {
            let Ok(bytes) = storage_read(&open_path, MAX_PR_CACHE_BYTES) else {
                return Some(PrSnapshots::unavailable());
            };
            let Ok(val) = parse_strict(
                &bytes,
                Limits {
                    max_bytes: MAX_PR_CACHE_BYTES,
                    max_depth: 16,
                },
            ) else {
                return Some(PrSnapshots::unavailable());
            };
            let Some(open_prs) = parse_open_prs_value(&val, now) else {
                return Some(PrSnapshots::unavailable());
            };
            let embedded_merged = val
                .as_object()
                .and_then(|m| m.get("merged_prs"))
                .and_then(parse_merged_prs_value);
            let merged_prs = if let Some(merged) = embedded_merged {
                merged
            } else {
                match inspect_daemon_cache_file(daemon_dir, "merged_prs_cache.json") {
                    CachePresence::Present(merged_path) => storage_read(&merged_path, MAX_PR_CACHE_BYTES)
                        .ok()
                        .and_then(|b| parse_merged_prs_json_bytes(&b))
                        .unwrap_or_else(MergedPrsSnapshot::unavailable),
                    CachePresence::Missing | CachePresence::Invalid => {
                        MergedPrsSnapshot::unavailable()
                    }
                }
            };
            Some(PrSnapshots {
                open_prs,
                merged_prs,
            })
        }
    }
}

impl PrSnapshotBackend for LocalPrSnapshotBackend {
    fn pr_snapshot(
        &self,
        daemon_dir: Option<&Path>,
        now: DateTime<Utc>,
        force_refresh: bool,
    ) -> PrSnapshots {
        if let Some(dir) = daemon_dir
            && let Some(cached) = read_pr_snapshots_from_cache_files(dir, now)
        {
            return cached;
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fresh = guard
            .cached_at
            .is_some_and(|ts| ts.elapsed() < self.ttl);
        if (!fresh || force_refresh)
            && !guard.in_flight
            && let Some(runner) = self.runner.as_ref().map(Arc::clone)
        {
            guard.in_flight = true;
            guard.cached_at = Some(Instant::now());
            let state = Arc::clone(&self.state);
            let spawn_res = thread::Builder::new()
                .name("fw-pr-snapshot".into())
                .spawn(move || {
                    let fetched_at = Utc::now();
                    let open_prs = runner
                        .fetch_open_prs_json()
                        .and_then(|b| parse_open_prs_json_bytes(&b, fetched_at))
                        .unwrap_or_else(OpenPrsSnapshot::unavailable);
                    let merged_prs = runner
                        .fetch_merged_prs_json()
                        .and_then(|b| parse_merged_prs_json_bytes(&b))
                        .unwrap_or_else(MergedPrsSnapshot::unavailable);
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if open_prs.ok || guard.snapshot.is_none() {
                        guard.snapshot = Some(PrSnapshots {
                            open_prs,
                            merged_prs,
                        });
                    }
                    guard.cached_at = Some(Instant::now());
                    guard.in_flight = false;
                });
            if spawn_res.is_err() {
                guard.in_flight = false;
            }
        }
        guard
            .snapshot
            .clone()
            .unwrap_or_else(PrSnapshots::unavailable)
    }
}

/// Staged local git branch entry projected into `backlog.staged_branches`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogBranchItem {
    pub name: String,
    pub sha: String,
    pub ahead: u64,
    pub subject: String,
}

/// Queued To-Do item projected into `backlog.todo_items` and `backlog.queue_items`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogTodoItem {
    pub title: String,
    pub status: String,
    pub tag: String,
}

/// Backlog projection for `/v1/live` and `/api/live`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogReport {
    pub count: usize,
    pub staged_count: usize,
    pub queue_count: usize,
    pub staged_branches: Vec<BacklogBranchItem>,
    pub todo_items: Vec<BacklogTodoItem>,
    pub queue_items: Vec<BacklogTodoItem>,
}

fn extract_backlog_status(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let Some(idx) = lower.find("state:") else {
        return "To-Do".to_owned();
    };
    let after = &line[idx + "state:".len()..];
    let raw = after.split(['·', '\n', '\r']).next().unwrap_or_default().trim();
    let low = raw.to_ascii_lowercase();
    if low.starts_with("done") || low.get(..24).unwrap_or(&low).contains("merged") {
        return "Done".to_owned();
    }
    if low.starts_with("dropped") {
        return "Dropped".to_owned();
    }
    if low.starts_with("hold") {
        return "HOLD".to_owned();
    }
    if low.starts_with("needs review") {
        return "Needs Review".to_owned();
    }
    if low.starts_with("in progress") {
        return "In Progress".to_owned();
    }
    if low.starts_with("backlog") {
        return "Backlog".to_owned();
    }
    if low.starts_with("to-do") || low.starts_with("todo") {
        return "To-Do".to_owned();
    }
    if low.starts_with("reserved") {
        return "Reserved".to_owned();
    }
    let short = raw
        .split([';', '(', ','])
        .next()
        .unwrap_or_default()
        .trim();
    if short.is_empty() {
        "To-Do".to_owned()
    } else {
        short.chars().take(28).collect()
    }
}

fn parse_backlog_markdown(text: &str, is_active_queue: bool) -> Vec<BacklogTodoItem> {
    let has_h1 = text.lines().any(|l| l.trim_start().starts_with("# "));
    let mut in_todo = is_active_queue || !has_h1;
    let mut saw_todo_heading = false;
    let mut current_tag = "Queue".to_owned();
    let mut items = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("# ") {
            let heading = rest.trim().to_ascii_lowercase();
            if heading.starts_with("to-do") || heading.starts_with("todo") {
                in_todo = true;
                saw_todo_heading = true;
                current_tag = "Queue".to_owned();
                continue;
            } else if saw_todo_heading {
                break;
            }
            continue;
        }
        if !in_todo {
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            let tag = redact_string(rest.trim());
            let truncated: String = tag.chars().take(24).collect();
            current_tag = if truncated.is_empty() {
                "Queue".to_owned()
            } else {
                truncated
            };
            continue;
        }
        let Some(after_bullet) = line.strip_prefix("- ") else {
            continue;
        };
        let raw_title = if let Some(rest) = after_bullet.trim_start().strip_prefix("**")
            && let Some((bold, _)) = rest.split_once("**")
        {
            bold.trim()
        } else {
            after_bullet
                .split('·')
                .next()
                .unwrap_or_default()
                .trim()
        };
        if raw_title.chars().count() < 3 {
            continue;
        }
        let status = extract_backlog_status(line);
        if matches!(status.as_str(), "Done" | "Dropped") {
            continue;
        }
        let title: String = redact_string(raw_title).chars().take(120).collect();
        items.push(BacklogTodoItem {
            title,
            status,
            tag: current_tag.clone(),
        });
        if items.len() >= MAX_BACKLOG_ITEMS {
            break;
        }
    }
    items
}

/// Read optional `<skill_dir>/work-queue.md` or `active-queue.md` fail-closed
/// (no reparse/symlink, bounded 128 KiB) into a structured [`BacklogReport`].
#[must_use]
pub fn read_backlog_summary(skill_dir: Option<&Path>) -> BacklogReport {
    let Some(dir) = skill_dir else {
        return BacklogReport::default();
    };
    if dir.as_os_str().is_empty() || has_parent_dir(dir) || verify_dir_no_reparse(dir).is_err() {
        return BacklogReport::default();
    }
    for (file_name, is_active_queue) in [("active-queue.md", true), ("work-queue.md", false)] {
        match inspect_daemon_cache_file(dir, file_name) {
            CachePresence::Missing => continue,
            CachePresence::Invalid => return BacklogReport::default(),
            CachePresence::Present(path) => {
                let Ok(bytes) = storage_read(&path, MAX_BACKLOG_FILE_BYTES) else {
                    return BacklogReport::default();
                };
                let text = String::from_utf8_lossy(&bytes);
                let todo_items = parse_backlog_markdown(&text, is_active_queue);
                let queue_count = todo_items.len();
                return BacklogReport {
                    count: queue_count,
                    staged_count: 0,
                    queue_count,
                    staged_branches: Vec::new(),
                    todo_items: todo_items.clone(),
                    queue_items: todo_items,
                };
            }
        }
    }
    BacklogReport::default()
}

fn build_live_colab_pacing(
    fw_dir: Option<&Path>,
    daemon_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Value {
    let mut verified_paths = Vec::new();
    if let Some(dir) = fw_dir
        && !dir.as_os_str().is_empty()
        && !has_parent_dir(dir)
        && verify_dir_no_reparse(dir).is_ok()
    {
        for candidate in default_budget_paths_in(dir) {
            if verify_parent_no_reparse(&candidate).is_ok()
                && regular_exists_no_follow(&candidate).unwrap_or(false)
                && std::fs::symlink_metadata(&candidate)
                    .is_ok_and(|m| m.len() <= MAX_COLAB_PROFILE_FILE_BYTES as u64)
            {
                verified_paths.push(candidate);
            }
        }
    }
    let refs: Vec<&Path> = verified_paths.iter().map(PathBuf::as_path).collect();
    let (ledger_used_cu, active_runtimes) = if refs.is_empty() {
        (0.0, 0)
    } else {
        read_budget_files(&refs)
    };
    let verified_balance_cu = daemon_dir.and_then(read_colab_balance_for_dir);
    let mut config = ColabPacingConfig::default();
    let (effective_used_cu, balance_source) = if let Some(bal) = verified_balance_cu {
        if bal > config.monthly_banked_cu {
            config.monthly_banked_cu = bal;
        }
        ((config.monthly_banked_cu - bal).max(0.0), "colab_balance_json")
    } else {
        (ledger_used_cu, "local_budget_ledgers")
    };
    let report = evaluate_colab_pacing(effective_used_cu, active_runtimes, &config, now);
    let day_elapsed_pct =
        round_dp((f64::from(now.num_seconds_from_midnight()) / 86_400.0) * 100.0, 1)
            .unwrap_or(0.0);
    let daily_used_cu = if report.used_cu > 0.0 {
        round_dp(report.used_cu.min(report.daily_target_cu), 2).unwrap_or(0.0)
    } else {
        0.0
    };
    let daily_used_pct = if report.daily_target_cu > 0.0 {
        round_dp(((daily_used_cu / report.daily_target_cu) * 100.0).min(100.0), 1).unwrap_or(0.0)
    } else {
        0.0
    };
    let mut val = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("total_cu".into(), json!(report.remaining_cu));
        obj.insert("day_elapsed_pct".into(), json!(day_elapsed_pct));
        obj.insert("daily_used_cu".into(), json!(daily_used_cu));
        obj.insert("daily_used_pct".into(), json!(daily_used_pct));
        obj.insert("balance_source".into(), json!(balance_source));
        if let Some(bal) = verified_balance_cu {
            obj.insert("verified_provider_balance_cu".into(), json!(bal));
        }
    }
    val
}

/// Bounded TCP connect timeout per local-LLM port when probing online Tailscale peers.
pub const LOCAL_LLM_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Local-LLM service port specification probed on online Tailscale peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalLlmPortSpec {
    pub kind: &'static str,
    pub port: u16,
}

/// Default local-LLM services probed on online Tailscale peers (`ollama`, `bonsai`, `llama_server`).
pub const DEFAULT_LOCAL_LLM_PORTS: &[LocalLlmPortSpec] = &[
    LocalLlmPortSpec {
        kind: "ollama",
        port: DEFAULT_OLLAMA_PORT,
    },
    LocalLlmPortSpec {
        kind: "bonsai",
        port: DEFAULT_BONSAI_PORT,
    },
    LocalLlmPortSpec {
        kind: "llama_server",
        port: DEFAULT_LOCAL_LLM_PORT,
    },
];

/// Reachable local LLM endpoint discovered on an online Tailscale peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerLocalLlm {
    pub kind: String,
    pub port: u16,
    pub endpoint: String,
    pub reachable: bool,
}

/// Single Tailscale machine projected into `/v1/live` and `/api/live` under `fleet.nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPeer {
    pub host: String,
    pub hostname: String,
    pub dns: Option<String>,
    pub dns_name: Option<String>,
    pub os: String,
    pub online: bool,
    pub ip: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub last_seen: Option<String>,
    pub is_self: bool,
    #[serde(default)]
    pub local_llms: Vec<PeerLocalLlm>,
}

/// Return `true` when `ip` is a valid Tailscale CGNAT IPv4 address (`100.64.0.0/10`).
#[must_use]
pub fn is_tailscale_cgnat_ipv4(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|addr| (u32::from(addr) & 0xFFC0_0000) == 0x6440_0000)
}

fn first_tailscale_cgnat_ipv4(peer: &FleetPeer) -> Option<&str> {
    peer.tailscale_ips
        .iter()
        .map(String::as_str)
        .chain(peer.ip.as_deref())
        .find(|candidate| is_tailscale_cgnat_ipv4(candidate))
}

fn default_local_llm_tcp_probe(ip: &str, port: u16) -> bool {
    let Ok(addr) = ip.parse::<std::net::IpAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&SocketAddr::new(addr, port), LOCAL_LLM_PROBE_TIMEOUT).is_ok()
}

fn probe_peer_local_llms(
    peer: &FleetPeer,
    ports: &[LocalLlmPortSpec],
    tcp_probe: &dyn Fn(&str, u16) -> bool,
) -> Vec<PeerLocalLlm> {
    if !peer.online {
        return Vec::new();
    }
    let Some(ip) = first_tailscale_cgnat_ipv4(peer) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for spec in ports {
        if tcp_probe(ip, spec.port) {
            found.push(PeerLocalLlm {
                kind: spec.kind.to_owned(),
                port: spec.port,
                endpoint: format!("http://{ip}:{}", spec.port),
                reachable: true,
            });
        }
    }
    found
}

/// Pluggable backend projecting Tailscale mesh self + peer nodes.
pub trait FleetPeersBackend: Send + Sync {
    fn list_peers(&self) -> Vec<FleetPeer>;
}

fn clean_tailscale_node(node: &Map<String, Value>, is_self: bool) -> FleetPeer {
    let hostname = node
        .get("HostName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());

    let dns_name = node
        .get("DNSName")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
        .map(redact_string);

    let os = node
        .get("OS")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());

    let online = node.get("Online").and_then(Value::as_bool).unwrap_or(false);

    let tailscale_ips: Vec<String> = node
        .get("TailscaleIPs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(16)
                .map(redact_string)
                .collect()
        })
        .unwrap_or_default();

    let ip = tailscale_ips
        .iter()
        .find(|s| s.contains('.'))
        .or_else(|| tailscale_ips.first())
        .cloned();

    let last_seen = node
        .get("LastSeen")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0001-01-01T00:00:00Z")
        .map(redact_string);

    FleetPeer {
        host: hostname.clone(),
        hostname,
        dns: dns_name.clone(),
        dns_name,
        os,
        online,
        ip,
        tailscale_ips,
        last_seen,
        is_self,
        local_llms: Vec::new(),
    }
}

/// Parse `tailscale status --json` output into sorted [`FleetPeer`] entries, failing closed to `[]`.
#[must_use]
pub fn parse_tailscale_status_json(bytes: &[u8]) -> Vec<FleetPeer> {
    if bytes.is_empty() || bytes.len() > MAX_TAILSCALE_OUTPUT_BYTES {
        return Vec::new();
    }
    let Ok(Value::Object(root)) = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_TAILSCALE_OUTPUT_BYTES,
            max_depth: MAX_TAILSCALE_JSON_DEPTH,
        },
    ) else {
        return Vec::new();
    };
    let mut nodes = Vec::new();
    if let Some(Value::Object(self_node)) = root.get("Self") {
        nodes.push(clean_tailscale_node(self_node, true));
    }
    if let Some(Value::Object(peers)) = root.get("Peer") {
        for peer_val in peers.values() {
            if let Value::Object(peer_node) = peer_val {
                nodes.push(clean_tailscale_node(peer_node, false));
            }
        }
    }
    nodes.sort_by(|a, b| {
        (!a.is_self)
            .cmp(&(!b.is_self))
            .then_with(|| (!a.online).cmp(&(!b.online)))
            .then_with(|| a.hostname.to_ascii_lowercase().cmp(&b.hostname.to_ascii_lowercase()))
    });
    nodes
}

fn run_tailscale_status_command() -> Option<Vec<u8>> {
    let mut cmd = Command::new("tailscale");
    cmd.args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::Builder::new()
        .name("fw-tailscale-stdout".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut stdout)
                .take(MAX_TAILSCALE_OUTPUT_BYTES as u64 + 1)
                .read_to_end(&mut buf);
            buf
        })
        .ok()?;
    let deadline = Instant::now() + TAILSCALE_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = reader.join().ok()?;
                if !status.success() || bytes.len() > MAX_TAILSCALE_OUTPUT_BYTES {
                    return None;
                }
                return Some(bytes);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

fn peer_cache_key(peer: &FleetPeer) -> String {
    peer.dns_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&peer.hostname)
        .to_ascii_lowercase()
}

fn effective_peer_local_llms(sharing: &FleetSharingConfig, peer: &FleetPeer) -> bool {
    let mut keys: [&str; 4] = [""; 4];
    let mut len = 0;
    for candidate in [
        peer.dns_name.as_deref(),
        peer.dns.as_deref(),
        Some(peer.hostname.as_str()),
        Some(peer.host.as_str()),
    ] {
        if let Some(k) = candidate
            && !k.is_empty()
        {
            keys[len] = k;
            len += 1;
        }
    }
    sharing.effective(&keys[..len], FleetCapability::LocalLlms)
}

#[derive(Default)]
struct TailscaleCache {
    nodes: Vec<FleetPeer>,
    last_fetched: Option<Instant>,
    in_flight: bool,
    probed_peers: BTreeSet<String>,
}

type TailscaleProbeFn = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;
type FleetSharingFn = Arc<dyn Fn() -> FleetSharingConfig + Send + Sync>;
#[cfg(test)]
type ShareLocalLlmsFn = Arc<dyn Fn() -> bool + Send + Sync>;
type TcpProbeFn = Arc<dyn Fn(&str, u16) -> bool + Send + Sync>;

/// Non-blocking, 60s-cached, single-flight background-refreshing Tailscale peer prober.
#[derive(Clone)]
pub struct TailscalePeersBackend {
    cache: Arc<Mutex<TailscaleCache>>,
    ttl: Duration,
    probe: TailscaleProbeFn,
    fleet_sharing: FleetSharingFn,
    local_llm_ports: Vec<LocalLlmPortSpec>,
    tcp_probe: TcpProbeFn,
}

impl Default for TailscalePeersBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl TailscalePeersBackend {
    /// Create a new `TailscalePeersBackend` with the default 60s TTL and `tailscale status --json`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl: TAILSCALE_CACHE_TTL,
            probe: Arc::new(run_tailscale_status_command),
            fleet_sharing: Arc::new(FleetSharingConfig::default),
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
    }

    /// Create a `TailscalePeersBackend` backed by `toggle_store` for `fleet_sharing`.
    #[must_use]
    pub fn with_toggle_store(toggle_store: ToggleStore) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl: TAILSCALE_CACHE_TTL,
            probe: Arc::new(run_tailscale_status_command),
            fleet_sharing: Arc::new(move || {
                toggle_store
                    .load()
                    .map(|state| state.fleet_sharing)
                    .unwrap_or_default()
            }),
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
    }

    /// Create a `TailscalePeersBackend` and immediately trigger a non-blocking background warm-up.
    #[must_use]
    pub fn new_warmed() -> Self {
        let backend = Self::new();
        backend.trigger_refresh();
        backend
    }

    /// Create a `TailscalePeersBackend` wired to `toggle_store` and immediately warm it in the background.
    #[must_use]
    pub fn new_warmed_with_toggles(toggle_store: ToggleStore) -> Self {
        let backend = Self::with_toggle_store(toggle_store);
        backend.trigger_refresh();
        backend
    }

    #[cfg(test)]
    fn with_probe_and_ttl(ttl: Duration, probe: TailscaleProbeFn) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl,
            probe,
            fleet_sharing: Arc::new(|| FleetSharingConfig {
                local_llms: false,
                ..FleetSharingConfig::default()
            }),
            local_llm_ports: DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            tcp_probe: Arc::new(default_local_llm_tcp_probe),
        }
    }

    #[cfg(test)]
    fn with_full_probe_config(
        ttl: Duration,
        probe: TailscaleProbeFn,
        share_local_llms: ShareLocalLlmsFn,
        local_llm_ports: Vec<LocalLlmPortSpec>,
        tcp_probe: TcpProbeFn,
    ) -> Self {
        Self::with_fleet_sharing_probe_config(
            ttl,
            probe,
            Arc::new(move || FleetSharingConfig {
                local_llms: share_local_llms(),
                ..FleetSharingConfig::default()
            }),
            local_llm_ports,
            tcp_probe,
        )
    }

    #[cfg(test)]
    fn with_fleet_sharing_probe_config(
        ttl: Duration,
        probe: TailscaleProbeFn,
        fleet_sharing: FleetSharingFn,
        local_llm_ports: Vec<LocalLlmPortSpec>,
        tcp_probe: TcpProbeFn,
    ) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TailscaleCache::default())),
            ttl,
            probe,
            fleet_sharing,
            local_llm_ports,
            tcp_probe,
        }
    }

    fn spawn_refresh(&self) {
        let cache = Arc::clone(&self.cache);
        let probe = Arc::clone(&self.probe);
        let fleet_sharing = Arc::clone(&self.fleet_sharing);
        let local_llm_ports = self.local_llm_ports.clone();
        let tcp_probe = Arc::clone(&self.tcp_probe);
        if std::thread::Builder::new()
            .name("fw-tailscale-probe".into())
            .spawn(move || {
                let sharing = fleet_sharing();
                let mut nodes = probe()
                    .map(|bytes| parse_tailscale_status_json(&bytes))
                    .unwrap_or_default();
                let mut probed_peers = BTreeSet::new();
                for node in &mut nodes {
                    if effective_peer_local_llms(&sharing, node) {
                        probed_peers.insert(peer_cache_key(node));
                        node.local_llms =
                            probe_peer_local_llms(node, &local_llm_ports, tcp_probe.as_ref());
                    }
                }
                let mut guard = cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.nodes = nodes;
                guard.last_fetched = Some(Instant::now());
                guard.in_flight = false;
                guard.probed_peers = probed_peers;
            })
            .is_err()
        {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.in_flight = false;
        }
    }

    /// Trigger a single-flight background refresh if the cache is stale or empty.
    pub fn trigger_refresh(&self) {
        let sharing = (self.fleet_sharing)();
        let should_refresh = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stale = guard
                .last_fetched
                .is_none_or(|ts| ts.elapsed() >= self.ttl)
                || guard.nodes.iter().any(|node| {
                    effective_peer_local_llms(&sharing, node)
                        && !guard.probed_peers.contains(&peer_cache_key(node))
                });
            let trigger = stale && !guard.in_flight;
            if trigger {
                guard.in_flight = true;
            }
            trigger
        };
        if should_refresh {
            self.spawn_refresh();
        }
    }
}

impl FleetPeersBackend for TailscalePeersBackend {
    fn list_peers(&self) -> Vec<FleetPeer> {
        let sharing = (self.fleet_sharing)();
        let (mut cached, should_refresh) = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stale = guard
                .last_fetched
                .is_none_or(|ts| ts.elapsed() >= self.ttl)
                || guard.nodes.iter().any(|node| {
                    effective_peer_local_llms(&sharing, node)
                        && !guard.probed_peers.contains(&peer_cache_key(node))
                });
            let trigger = stale && !guard.in_flight;
            if trigger {
                guard.in_flight = true;
            }
            (guard.nodes.clone(), trigger)
        };
        if should_refresh {
            self.spawn_refresh();
        }
        for node in &mut cached {
            if !effective_peer_local_llms(&sharing, node) {
                node.local_llms.clear();
            }
        }
        cached
    }
}

/// Read `<daemon_dir>/team_gate.json` fail-closed (bounded 64 KiB, no reparse/symlink).
///
/// Returns `None` (`null` over JSON) when absent, redirected, oversized, or corrupt.
#[must_use]
pub fn read_team_gate(daemon_dir: &Path) -> Option<Value> {
    if daemon_dir.as_os_str().is_empty()
        || has_parent_dir(daemon_dir)
        || verify_dir_no_reparse(daemon_dir).is_err()
    {
        return None;
    }
    let path = daemon_dir.join("team_gate.json");
    let raw = read_bounded_json_object(&path, MAX_TEAM_GATE_FILE_BYTES, 16)?;
    let obj = raw.as_object()?;

    let mut toggles = Map::new();
    if let Some(toggles_raw) = obj.get("toggles").and_then(Value::as_object) {
        for key in [
            "enabled",
            "step_down",
            "pace_exemptions",
            "enforce",
            "throttle",
            "failover",
        ] {
            if let Some(v) = toggles_raw.get(key).and_then(Value::as_bool) {
                toggles.insert(key.into(), Value::Bool(v));
            }
        }
    }

    let settings_raw = obj.get("settings").and_then(Value::as_object);
    let settings = json!({
        "hold_at_pct": settings_raw.and_then(|s| s.get("hold_at_pct")).cloned().unwrap_or(Value::Null),
        "reopen_margin_pts": settings_raw.and_then(|s| s.get("reopen_margin_pts")).cloned().unwrap_or(Value::Null),
    });

    let mut pools = Vec::new();
    match obj.get("pools") {
        Some(Value::Object(map)) => {
            let keys: BTreeMap<&String, &Value> = map.iter().collect();
            for (name, p_val) in keys {
                let Some(p) = p_val.as_object() else {
                    continue;
                };
                pools.push(project_team_gate_pool(name, p));
            }
        }
        Some(Value::Array(items)) => {
            for p_val in items {
                let Some(p) = p_val.as_object() else {
                    continue;
                };
                let name = p.get("name").and_then(Value::as_str).unwrap_or("unknown");
                pools.push(project_team_gate_pool(name, p));
            }
        }
        _ => {}
    }

    let observed_at = obj
        .get("observed_at")
        .and_then(Value::as_str)
        .map(redact_string);

    Some(json!({
        "available": true,
        "enabled": obj.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        "observed_at": observed_at,
        "toggles": toggles,
        "settings": settings,
        "pools": pools,
    }))
}

fn project_team_gate_pool(name: &str, p: &Map<String, Value>) -> Value {
    let state = p
        .get("state")
        .and_then(Value::as_str)
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());
    let reason = p
        .get("reason")
        .and_then(Value::as_str)
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());
    json!({
        "name": redact_string(name),
        "state": state,
        "reason": reason,
        "meter": p.get("meter").cloned().unwrap_or(Value::Null),
        "gap_pts": p.get("gap_pts").cloned().unwrap_or(Value::Null),
        "usage_percent": p.get("usage_percent").cloned().unwrap_or(Value::Null),
        "latched": p.get("latched").and_then(Value::as_bool).unwrap_or(false),
        "failover": p.get("failover").cloned().unwrap_or(Value::Null),
    })
}

/// Redacted, bounded projection of one T3 Code scheduled task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledTaskSummary {
    pub task_id: String,
    pub title: String,
    pub enabled: bool,
    pub schedule: Value,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_run_status: Option<String>,
    pub run_count: Option<u64>,
    pub thread_mode: Option<String>,
    pub thread_id: Option<String>,
    pub output_thread: Option<String>,
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn default_t3_schedules_candidates(daemon_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
    {
        let t3 = PathBuf::from(home).join(".t3");
        out.push(t3.join("userdata").join("scheduled-tasks.json"));
        out.push(t3.join("userdata").join("schedules.json"));
        out.push(t3.join("schedules.json"));
    }
    if let Some(dir) = daemon_dir {
        out.push(dir.join("t3_schedules.json"));
    }
    out
}

/// Fail-closed reader for T3 Code's local schedules JSON file (bounded 256 KiB, no reparse/symlink).
///
/// Returns `[]` if absent, redirected, oversized, or unreadable/corrupt.
#[must_use]
pub fn read_scheduled_tasks(
    explicit_path: Option<&Path>,
    daemon_dir: Option<&Path>,
) -> Vec<ScheduledTaskSummary> {
    let candidates: Vec<PathBuf> = match explicit_path {
        Some(p) => vec![p.to_path_buf()],
        None => default_t3_schedules_candidates(daemon_dir),
    };

    let mut parsed: Option<Value> = None;
    for path in candidates {
        if path.as_os_str().is_empty() || has_parent_dir(&path) {
            return Vec::new();
        }
        if verify_parent_no_reparse(&path).is_err() {
            return Vec::new();
        }
        match regular_exists_no_follow(&path) {
            Ok(true) => {
                let Ok(bytes) = storage_read(&path, MAX_T3_SCHEDULES_FILE_BYTES) else {
                    return Vec::new();
                };
                let Ok(val) = parse_strict(
                    &bytes,
                    Limits {
                        max_bytes: MAX_T3_SCHEDULES_FILE_BYTES,
                        max_depth: 16,
                    },
                ) else {
                    return Vec::new();
                };
                parsed = Some(val);
                break;
            }
            Ok(false) => continue,
            Err(_) => return Vec::new(),
        }
    }

    let Some(val) = parsed else {
        return Vec::new();
    };
    let items: &[Value] = match &val {
        Value::Array(arr) => arr.as_slice(),
        Value::Object(map) => match map
            .get("items")
            .or_else(|| map.get("tasks"))
            .or_else(|| map.get("schedules"))
        {
            Some(Value::Array(arr)) => arr.as_slice(),
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    let mut out = Vec::with_capacity(items.len().min(MAX_T3_SCHEDULE_ITEMS));
    for item in items.iter().take(MAX_T3_SCHEDULE_ITEMS) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let task_id = obj
            .get("task_id")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s.trim()), 160))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("task-{}", out.len() + 1));
        let title = obj
            .get("title")
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s.trim()), 120))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| task_id.clone());
        let enabled = obj
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                obj.get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("active"))
            });
        let schedule = obj
            .get("schedule")
            .or_else(|| obj.get("cadence"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let next_run_at = obj
            .get("next_run_at")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 64));
        let last_run_at = obj
            .get("last_run_at")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 64));
        let last_run_status = obj
            .get("last_run_status")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 32));
        let run_count = obj.get("run_count").and_then(Value::as_u64);
        let thread_mode = obj
            .get("thread_mode")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 32));
        let thread_id = obj
            .get("thread_id")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 128));
        let output_thread = obj
            .get("output_thread")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&redact_string(s), 120));

        out.push(ScheduledTaskSummary {
            task_id,
            title,
            enabled,
            schedule,
            next_run_at,
            last_run_at,
            last_run_status,
            run_count,
            thread_mode,
            thread_id,
            output_thread,
        });
    }
    out
}

fn project_coach_lesson_live(view: &CoachLessonView) -> Value {
    let label = if view.category.is_empty() {
        "general".to_owned()
    } else {
        view.category.clone()
    };
    json!({
        "id": view.id,
        "title": view.title,
        "claim": view.claim,
        "category": label,
        "tier": view.tier,
        "state": view.state,
        "nodes": view.nodes,
        "note": view.note,
        "file": format!("{} · {}", view.id, label),
    })
}

// Three missed five-minute Coach intervals mean we no longer have evidence of activity.
const COACH_TICK_STALE_SECS: f64 = 900.0;
const COACH_TICK_VERSION: u8 = 1;
const COACH_TICK_JSON_DEPTH: usize = 16;

fn read_coach_tick(dir: &Path) -> Value {
    read_bounded_json_object(
        &dir.join("coach_tick.json"),
        MAX_COACH_TICK_FILE_BYTES,
        COACH_TICK_JSON_DEPTH,
    )
    .unwrap_or_default()
}

pub(crate) fn run_coach_tick(
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let (Some(dir), Some(fw)) = (daemon_dir, fw_dir) else {
        return error(503, "coach_unavailable");
    };
    if verify_dir_no_reparse(dir).is_err() {
        return error(503, "coach_unavailable");
    }
    let _guard = match crate::storage::lock(&dir.join(".coach-tick.lock")) {
        Ok(Some(file)) => file,
        Ok(None) => return error(409, "coach_busy"),
        Err(_) => return error(503, "coach_unavailable"),
    };
    let attempt = now.timestamp();
    let previous = read_coach_tick(dir)["last_success_at"]
        .as_f64()
        .filter(|t| *t > 0.0 && *t <= attempt as f64);
    let snapshot = read_coach_lessons_sqlite(fw);
    let pending = snapshot.and_then(|s| s.pending_l2_count);
    let ok = pending.is_some();
    let tick = json!({
        "version": COACH_TICK_VERSION,
        "source": "manual",
        "attempt_at": attempt,
        "last_success_at": if ok { Some(attempt as f64) } else { previous },
        "outcome": if ok { "success" } else { "error" },
        "pending_l2_count": pending,
    });
    let path = dir.join("coach_tick.json");
    if crate::storage::atomic(&path, tick.to_string().as_bytes(), None).is_err() {
        return error(503, "coach_tick_write_failed");
    }
    json_response(if ok { 200 } else { 503 }, &tick)
}

fn coach_tick_state(tick: &Value, now: DateTime<Utc>, configured: bool) -> &'static str {
    if tick["outcome"] == "off" {
        return "off";
    }
    let fresh = |timestamp: &Value| {
        timestamp.as_f64().is_some_and(|t| {
            t > 0.0 && (0.0..COACH_TICK_STALE_SECS).contains(&(now.timestamp() as f64 - t))
        })
    };
    if tick["outcome"] != "success" {
        return "idle";
    }
    if !fresh(&tick["attempt_at"]) || !fresh(&tick["last_success_at"]) {
        return "stale";
    }
    if tick["source"] == "manual" {
        return "manual";
    }
    if configured { "active" } else { "idle" }
}

fn build_coach_loop_projection(
    now: DateTime<Utc>,
    daemon_dir: Option<&Path>,
    skill_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    explicit_lessons_path: Option<&Path>,
    colab_profiles: BTreeMap<String, ColabProfileSummary>,
) -> Value {
    let mut mode = "off".to_owned();
    let mut tick_enabled = false;
    let mut refresh_enabled = false;
    let mut lessons_enabled = false;

    let effective_skill_dir = skill_dir
        .map(Path::to_path_buf)
        .or_else(|| daemon_dir.and_then(Path::parent).map(Path::to_path_buf))
        .or_else(|| fw_dir.map(Path::to_path_buf));

    if let Some(sdir) = effective_skill_dir.as_deref()
        && verify_dir_no_reparse(sdir).is_ok()
        && let Some(cfg) =
            read_bounded_json_object(&sdir.join("config.json"), MAX_COACH_CONFIG_FILE_BYTES, 16)
        && let Some(wr) = cfg.get("workflow_rules").and_then(Value::as_object)
    {
        if let Some(coach) = wr.get("coach").and_then(Value::as_object) {
            if let Some(m) = coach.get("mode").and_then(Value::as_str) {
                let cleaned = m.trim().to_ascii_lowercase();
                if !cleaned.is_empty() {
                    mode = truncate_chars(&redact_string(&cleaned), 32);
                }
            }
            if let Some(loop_obj) = coach.get("loop").and_then(Value::as_object) {
                tick_enabled = loop_obj
                    .get("tick_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                refresh_enabled = loop_obj
                    .get("refresh_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            }
        }
        lessons_enabled = wr
            .get("local_embeddings")
            .and_then(Value::as_object)
            .and_then(|le| le.get("lessons"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }

    let tick = daemon_dir
        .filter(|dir| verify_dir_no_reparse(dir).is_ok())
        .map(read_coach_tick)
        .unwrap_or_default();
    let last_outcome = truncate_chars(
        &redact_string(tick["outcome"].as_str().unwrap_or("unknown")),
        64,
    );
    let tick_state = coach_tick_state(&tick, now, mode != "off" && tick_enabled && refresh_enabled);

    let lessons_snap = if let Some(path) = explicit_lessons_path {
        load_snapshot_from_path(path, None).unwrap_or_else(|_| CoachLessonsSnapshot::unavailable())
    } else if let Some(snap) = fw_dir.and_then(read_coach_lessons_sqlite) {
        snap
    } else if let (Some(ddir), Some(sdir)) = (daemon_dir, effective_skill_dir.as_deref()) {
        load_snapshot_for_dirs(ddir, sdir, None)
            .unwrap_or_else(|_| CoachLessonsSnapshot::unavailable())
    } else {
        CoachLessonsSnapshot::unavailable()
    };

    if lessons_snap.available && !lessons_enabled {
        lessons_enabled = true;
    }
    let enabled = mode != "off";
    let lessons: Vec<Value> = lessons_snap
        .lessons
        .iter()
        .filter(|l| matches!(l.state.as_str(), "active" | "approved"))
        .take(MAX_COACH_LIVE_LESSONS)
        .map(project_coach_lesson_live)
        .collect();
    let pending_l2: Vec<Value> = lessons_snap
        .pending_l2
        .iter()
        .take(MAX_COACH_LIVE_PENDING_L2)
        .map(project_coach_lesson_live)
        .collect();

    json!({
        "enabled": enabled,
        "mode": mode,
        "closed_loop": tick_state == "active",
        "tick_state": tick_state,
        "last_success_at": tick["last_success_at"].as_f64(),
        "lessons_enabled": lessons_enabled,
        "tick_enabled": tick_enabled,
        "refresh_enabled": refresh_enabled,
        "last_outcome": last_outcome,
        "lessons_available": lessons_snap.available,
        "active_count": lessons_snap.active_count,
        "approved_count": lessons_snap.approved_count,
        "pending_l2_count": lessons_snap.pending_l2_count,
        "lessons": lessons,
        "pending_l2": pending_l2,
        "colab_profiles": colab_profiles,
    })
}

fn read_local_stores(
    daemon_dir: Option<&Path>,
    fw_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Vec<Value> {
    let mut targets: Vec<(&str, &str, PathBuf)> = Vec::new();
    if let Some(ddir) = daemon_dir {
        targets.push((
            "status.json",
            "Usage Ledger Daemon Snapshot",
            ddir.join("status.json"),
        ));
        targets.push((
            "team_gate.json",
            "Team Gate Pools & Toggles",
            ddir.join("team_gate.json"),
        ));
        targets.push((
            "gates/queue.json",
            "CORE Verification Queue",
            ddir.join("gates").join("queue.json"),
        ));
    }
    if let Some(fdir) = fw_dir {
        targets.push((
            "hooks-config.json",
            "Coordinator Hook Policy",
            fdir.join("hooks-config.json"),
        ));
        targets.push((
            "run-log.jsonl",
            "Gate & Breaker Audit Stream",
            fdir.join("run-log.jsonl"),
        ));
    }

    let now_epoch = now.timestamp();
    let mut out = Vec::with_capacity(targets.len());
    for (name, desc, path) in targets {
        let entry = if !has_parent_dir(&path)
            && verify_parent_no_reparse(&path).is_ok()
            && matches!(regular_exists_no_follow(&path), Ok(true))
            && let Ok(meta) = std::fs::metadata(&path)
        {
            let modified = meta.modified().ok();
            let age_s = modified
                .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
                .map(|dur| now_epoch.saturating_sub(dur.as_secs() as i64).max(0));
            let updated_at = modified.and_then(system_time_to_rfc3339);
            json!({
                "name": name,
                "desc": desc,
                "available": true,
                "bytes": meta.len(),
                "age_s": age_s,
                "updated_at": updated_at,
            })
        } else {
            json!({
                "name": name,
                "desc": desc,
                "available": false,
                "bytes": Value::Null,
                "age_s": Value::Null,
                "updated_at": Value::Null,
            })
        };
        out.push(entry);
    }
    out
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn parse_skill_md_frontmatter(text: &str, folder_name: &str) -> Option<(String, String)> {
    let cleaned = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = cleaned.lines().collect();

    let mut fm_name: Option<String> = None;
    let mut fm_desc: Option<String> = None;
    let mut body_start = 0usize;

    if lines.first().is_some_and(|l| l.trim() == "---")
        && let Some(end_rel) = lines[1..]
            .iter()
            .position(|l| matches!(l.trim(), "---" | "..."))
    {
        let end_idx = 1 + end_rel;
        body_start = end_idx + 1;
        let mut collecting_desc = false;
        let mut desc_parts: Vec<String> = Vec::new();
        for &line in &lines[1..end_idx] {
            let trimmed = line.trim();
            if collecting_desc {
                if line.starts_with(' ') || line.starts_with('\t') {
                    if !trimmed.is_empty() {
                        desc_parts.push(trimmed.to_owned());
                    }
                    continue;
                }
                collecting_desc = false;
                if !desc_parts.is_empty() {
                    fm_desc = Some(desc_parts.join(" "));
                }
                desc_parts.clear();
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("name:") {
                let val = unquote_yaml_scalar(rest);
                if !val.is_empty() {
                    fm_name = Some(val.to_owned());
                }
            } else if let Some(rest) = trimmed.strip_prefix("description:") {
                let val = rest.trim();
                if val.is_empty() || val == "|" || val == ">" || val == "|-" || val == ">-" {
                    collecting_desc = true;
                } else {
                    let unquoted = unquote_yaml_scalar(val);
                    if !unquoted.is_empty() {
                        fm_desc = Some(unquoted.to_owned());
                    }
                }
            }
        }
        if collecting_desc && !desc_parts.is_empty() && fm_desc.is_none() {
            fm_desc = Some(desc_parts.join(" "));
        }
    }

    let raw_name = fm_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let f = folder_name.trim();
            (!f.is_empty()).then_some(f)
        })?;

    let body_fallback = lines[body_start..]
        .iter()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .unwrap_or_default();

    let raw_desc = fm_desc
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(body_fallback);

    let name = truncate_chars(&redact_string(raw_name), 120);
    if name.is_empty() {
        return None;
    }
    let desc = truncate_chars(&redact_string(raw_desc), 500);
    Some((name, desc))
}

/// Fail-closed scanner for installed `<dir>/*/SKILL.md` entries across `dirs`:
/// rejects symlinks/reparse points, caps each `SKILL.md` read at 16 KiB, caps total
/// results at 100 deduplicated entries sorted by skill `name`, and returns `{ name, desc }`.
#[must_use]
pub fn scan_installed_skills(dirs: &[PathBuf]) -> Vec<Value> {
    let mut skills: BTreeMap<String, String> = BTreeMap::new();
    for dir in dirs {
        if dir.as_os_str().is_empty()
            || has_parent_dir(dir)
            || verify_dir_no_reparse(dir).is_err()
        {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for entry in entries.take(MAX_SKILL_DIR_SCAN_ENTRIES) {
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            subdirs.push(entry.path());
        }
        subdirs.sort();
        for sub_dir in subdirs {
            if let Ok(meta) = std::fs::symlink_metadata(&sub_dir)
                && (is_reparse_or_symlink(&meta) || !meta.is_dir())
            {
                continue;
            }
            if verify_dir_no_reparse(&sub_dir).is_err() {
                continue;
            }
            let skill_md = sub_dir.join("SKILL.md");
            if !matches!(regular_exists_no_follow(&skill_md), Ok(true)) {
                continue;
            }
            let Ok(bytes) = storage_read(&skill_md, MAX_SKILL_MD_BYTES) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let folder_name = sub_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if let Some((name, desc)) = parse_skill_md_frontmatter(&text, folder_name) {
                skills.entry(name).or_insert(desc);
            }
        }
    }
    skills
        .into_iter()
        .take(MAX_INSTALLED_SKILLS)
        .map(|(name, desc)| json!({ "name": name, "desc": desc }))
        .collect()
}

type FileStatStamp = Option<(u64, Option<SystemTime>)>;

fn file_stat_stamp(path: &Path) -> FileStatStamp {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveSnapshotFingerprint {
    daemon_dir: Option<PathBuf>,
    skill_dir: Option<PathBuf>,
    fw_dir: Option<PathBuf>,
    lessons_path: Option<PathBuf>,
    has_schedules: bool,
    toggles_stamp: FileStatStamp,
    team_gate_stamp: FileStatStamp,
    gate_queue_stamp: FileStatStamp,
    hooks_toggles_stamp: FileStatStamp,
    t3_schedules_stamp: FileStatStamp,
    rag_index_stamp: FileStatStamp,
    lessons_stamp: FileStatStamp,
}

fn build_live_snapshot_fingerprint(
    effective_daemon_dir: Option<&Path>,
    effective_skill_dir: Option<&Path>,
    effective_fw_dir: Option<&Path>,
    effective_lessons_path: Option<&Path>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
    schedules: Option<&ScheduleAccess>,
) -> LiveSnapshotFingerprint {
    let toggles_stamp = toggles.map(|store| file_stat_stamp(&store.path())).unwrap_or(None);
    let team_gate_stamp = effective_daemon_dir
        .map(|dir| file_stat_stamp(&dir.join("team_gate.json")))
        .unwrap_or(None);
    let gate_queue_stamp = effective_daemon_dir
        .map(|dir| file_stat_stamp(&dir.join("gates").join("queue.json")))
        .unwrap_or(None);
    let hooks_toggles_stamp = effective_daemon_dir
        .map(|dir| file_stat_stamp(&dir.join(crate::web_host_routes::HOOKS_TOGGLES_FILE_NAME)))
        .unwrap_or(None);
    let t3_schedules_stamp = live
        .and_then(|s| s.t3_schedules_path.as_deref())
        .map(file_stat_stamp)
        .or_else(|| {
            effective_daemon_dir.map(|dir| file_stat_stamp(&dir.join("t3_schedules.json")))
        })
        .unwrap_or(None);
    let rag_index_stamp = effective_fw_dir
        .map(|dir| file_stat_stamp(&dir.join("index").join("symbols.sqlite3")))
        .unwrap_or(None);
    let lessons_stamp = effective_lessons_path.map(file_stat_stamp).unwrap_or(None);
    LiveSnapshotFingerprint {
        daemon_dir: effective_daemon_dir.map(Path::to_path_buf),
        skill_dir: effective_skill_dir.map(Path::to_path_buf),
        fw_dir: effective_fw_dir.map(Path::to_path_buf),
        lessons_path: effective_lessons_path.map(Path::to_path_buf),
        has_schedules: matches!(schedules, Some(ScheduleAccess::Ready(_) | ScheduleAccess::EditOnly(_))),
        toggles_stamp,
        team_gate_stamp,
        gate_queue_stamp,
        hooks_toggles_stamp,
        t3_schedules_stamp,
        rag_index_stamp,
        lessons_stamp,
    }
}

#[derive(Debug, Clone)]
struct CachedLiveSnapshot {
    cached_at: Instant,
    generation: u64,
    fingerprint: LiveSnapshotFingerprint,
    snap_status: Value,
    snap_providers: Value,
    body: Arc<[u8]>,
}

#[derive(Debug, Default)]
struct LiveSnapshotCacheState {
    generation: u64,
    entry: Option<CachedLiveSnapshot>,
    hits: u64,
    misses: u64,
}

/// Optional live/RAG/provider-test/export-import/service-probe/hardware/pr-snapshot/fleet backends wired into HTTP.
#[derive(Clone)]
pub struct LiveServices {
    pub(crate) bridge_userdata: Option<PathBuf>,
    pub provider_tester: Option<Arc<dyn ProviderTestBackend>>,
    pub rag: Option<Arc<dyn RagBackend>>,
    pub export_import: Option<Arc<crate::export_import_routes::ExportImportConfig>>,
    pub service_prober: Option<Arc<dyn ServiceProbeBackend>>,
    pub hardware_prober: Option<Arc<dyn HardwareProbeBackend>>,
    pub pr_snapshot: Option<Arc<dyn PrSnapshotBackend>>,
    pub fleet_peers: Option<Arc<dyn FleetPeersBackend>>,
    pub daemon_dir: Option<PathBuf>,
    pub skill_dir: Option<PathBuf>,
    pub fw_dir: Option<PathBuf>,
    pub t3_schedules_path: Option<PathBuf>,
    pub coach_lessons_path: Option<PathBuf>,
    pub skills_dirs: Vec<PathBuf>,
    pub worktree_roots: Vec<PathBuf>,
    pub collab_md_path: Option<PathBuf>,
    pub(crate) sync: Arc<crate::rag_indexer::SyncJob>,
    pub(crate) rebuild: Arc<crate::rag_rebuild::Rebuild>,
    snapshot_cache: Arc<Mutex<LiveSnapshotCacheState>>,
    snapshot_cache_ttl: Duration,
}

impl Default for LiveServices {
    fn default() -> Self {
        Self {
            provider_tester: None,
            rag: None,
            export_import: None,
            bridge_userdata: None,
            service_prober: None,
            hardware_prober: None,
            pr_snapshot: None,
            fleet_peers: None,
            daemon_dir: None,
            skill_dir: None,
            fw_dir: None,
            t3_schedules_path: None,
            coach_lessons_path: None,
            skills_dirs: Vec::new(),
            worktree_roots: Vec::new(),
            collab_md_path: None,
            sync: Arc::default(),
            rebuild: Arc::default(),
            snapshot_cache: Arc::new(Mutex::new(LiveSnapshotCacheState::default())),
            snapshot_cache_ttl: LIVE_SNAPSHOT_CACHE_TTL,
        }
    }
}

impl LiveServices {
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidate any cached `/v1/live` or `/api/live` snapshot so the next poll
    /// recomputes fresh state immediately (e.g. after a mutating route succeeds).
    pub fn invalidate_live_cache(&self) {
        let mut guard = self
            .snapshot_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.generation = guard.generation.wrapping_add(1);
        guard.entry = None;
    }

    #[cfg(test)]
    pub(crate) fn with_snapshot_cache_ttl(mut self, ttl: Duration) -> Self {
        self.snapshot_cache_ttl = ttl;
        self
    }

    #[cfg(test)]
    pub(crate) fn snapshot_cache_stats(&self) -> (u64, u64) {
        let guard = self
            .snapshot_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.hits, guard.misses)
    }

    pub fn with_provider_tester(mut self, tester: Arc<dyn ProviderTestBackend>) -> Self {
        self.provider_tester = Some(tester);
        self
    }

    pub fn with_rag(mut self, rag: Arc<dyn RagBackend>) -> Self {
        self.rag = Some(rag);
        self
    }

    pub fn with_export_import(
        mut self,
        export_import: Arc<crate::export_import_routes::ExportImportConfig>,
    ) -> Self {
        self.export_import = Some(export_import);
        self
    }

    pub fn with_service_prober(mut self, prober: Arc<dyn ServiceProbeBackend>) -> Self {
        self.service_prober = Some(prober);
        self
    }

    pub fn with_hardware_prober(mut self, prober: Arc<dyn HardwareProbeBackend>) -> Self {
        self.hardware_prober = Some(prober);
        self
    }

    pub fn with_pr_snapshot(mut self, backend: Arc<dyn PrSnapshotBackend>) -> Self {
        self.pr_snapshot = Some(backend);
        self
    }

    pub fn with_fleet_peers(mut self, fleet_peers: Arc<dyn FleetPeersBackend>) -> Self {
        self.fleet_peers = Some(fleet_peers);
        self
    }

    pub fn with_daemon_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.daemon_dir = Some(path.into());
        self
    }

    pub fn with_skill_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.skill_dir = Some(path.into());
        self
    }

    pub fn with_fw_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.fw_dir = Some(path.into());
        self
    }

    pub fn with_t3_schedules_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.t3_schedules_path = Some(path.into());
        self
    }

    pub fn with_coach_lessons_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.coach_lessons_path = Some(path.into());
        self
    }

    pub fn with_skills_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.skills_dirs = dirs;
        self
    }

    pub fn with_worktree_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.worktree_roots = roots;
        self
    }

    pub fn with_collab_md_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.collab_md_path = Some(path.into());
        self
    }
}

/// Handle `GET/HEAD /v1/fleet/peers` and `/api/fleet/peers`.
pub(crate) fn respond_fleet_peers(
    head: &Head<'_>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let fleet_sharing = toggles
        .and_then(|store| store.load().ok())
        .map(|state| state.fleet_sharing)
        .unwrap_or_default();
    let share_tailscale_local_llms = fleet_sharing.local_llms;
    let mut nodes = live
        .and_then(|s| s.fleet_peers.as_ref())
        .map(|backend| backend.list_peers())
        .unwrap_or_default();
    for node in &mut nodes {
        if !effective_peer_local_llms(&fleet_sharing, node) {
            node.local_llms.clear();
        }
    }
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": !nodes.is_empty(),
            "share_tailscale_local_llms": share_tailscale_local_llms,
            "fleet_sharing": fleet_sharing,
            "nodes": nodes,
            "peers": nodes,
        }),
    )
}

/// Handle `GET/HEAD /v1/live` and `/api/live`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn respond_live(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
    daemon_dir: Option<&Path>,
    skill_dir: Option<&Path>,
    coach_lessons_path: Option<&Path>,
    schedules: Option<&ScheduleAccess>,
    now: DateTime<Utc>,
) -> Response {
    // The snapshot cache is shared across connections. Attach the group only
    // to the outgoing JSON object, including on cache hits.
    let respond = |mut body: Vec<u8>| {
        let end = body.pop();
        debug_assert_eq!(end, Some(b'}'));
        body.extend_from_slice(format!(r#","tls_group":"{}"}}"#, head.tls_group).as_bytes());
        tagged_json(head, body, "no-store")
    };
    let refresh = match parse_refresh_query(head.query) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let effective_daemon_dir = daemon_dir.or_else(|| live.and_then(|s| s.daemon_dir.as_deref()));
    let effective_skill_dir = skill_dir
        .or_else(|| live.and_then(|s| s.skill_dir.as_deref()))
        .or_else(|| effective_daemon_dir.and_then(Path::parent));
    let default_fw = default_fw_dir();
    let effective_fw_dir = live
        .and_then(|s| s.fw_dir.as_deref())
        .or(default_fw.as_deref());
    let effective_lessons_path =
        coach_lessons_path.or_else(|| live.and_then(|s| s.coach_lessons_path.as_deref()));

    let cache_fingerprint = live.map(|_| {
        build_live_snapshot_fingerprint(
            effective_daemon_dir,
            effective_skill_dir,
            effective_fw_dir,
            effective_lessons_path,
            toggles,
            live,
            schedules,
        )
    });
    let cache_generation = if let Some(services) = live {
        if refresh {
            let mut guard = services
                .snapshot_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.generation = guard.generation.wrapping_add(1);
            guard.entry = None;
            guard.misses = guard.misses.saturating_add(1);
            Some(guard.generation)
        } else if let Some(ref fp) = cache_fingerprint {
            let mut guard = services
                .snapshot_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = guard.entry.as_ref()
                && cached.generation == guard.generation
                && cached.cached_at.elapsed() < services.snapshot_cache_ttl
                && cached.fingerprint == *fp
                && cached.snap_status == *snap.status
                && cached.snap_providers == *snap.providers
            {
                let body = cached.body.to_vec();
                guard.hits = guard.hits.saturating_add(1);
                return respond(body);
            }
            guard.misses = guard.misses.saturating_add(1);
            Some(guard.generation)
        } else {
            None
        }
    } else {
        None
    };

    let toggle_state = toggles.map(ToggleStore::load).transpose();
    let pre_reset_burn = toggle_state.as_ref().ok().map(|state| {
        let mut status = snap.status.clone();
        if let Some(state) = state {
            crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut status, state);
            crate::runtime::overlay_persisted_pacing_modes(&mut status, &Value::Null, Some(state));
        }
        crate::dispatch_eval::pre_reset_burn_status(&status, snap.providers, now)
    });
    let toggles_val = toggle_state
        .ok()
        .flatten()
        .map(|state| serde_json::to_value(state).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);

    let rag_report = if let Some(rag) = live.and_then(|s| s.rag.as_ref()) {
        Some(rag.contents(refresh))
    } else if let Some(fdir) = effective_fw_dir {
        let candidate = fdir.join("index").join("symbols.sqlite3");
        let report = LocalRagBackend::new(candidate).contents(refresh);
        report.available.then_some(report)
    } else {
        None
    };

    let vector_fw_dir = if live.and_then(|s| s.rag.as_ref()).is_some() {
        live.and_then(|s| s.fw_dir.as_deref())
    } else {
        effective_fw_dir
    };
    let (rag, rag_contents, rag_server) = match rag_report {
        Some(mut report) if report.available => {
            populate_vector_stats(&mut report, vector_fw_dir);
            let sources_val = if report.sources.is_empty() && report.total_files.is_none() {
                Value::Null
            } else {
                Value::Array(report.sources.clone())
            };
            let rag_val = json!({
                "healthy": true,
                "on_disk_bytes": report.size_bytes,
                "files_indexed": report.total_files,
                "chunks": report.total_chunks,
                "vectors": report.vectors,
                "vector_collections": report.collections,
                "sources": sources_val,
                "languages": report.languages,
                "updated_at": report.updated_at,
                "backend": report.backend,
            });
            let server_val = json!({
                "status": "idle",
                "endpoint": Value::Null,
                "port": Value::Null,
                "indexed_docs": report.total_files,
                "indexed_chunks": report.total_chunks,
                "corpus_updated_at": report.updated_at,
                "last_query_ms": Value::Null,
                "backend": report.backend,
                "mode": "in_process",
            });
            let contents_val = serde_json::to_value(report).unwrap_or(Value::Null);
            (rag_val, contents_val, server_val)
        }
        _ => (Value::Null, Value::Null, Value::Null),
    };

    let services_map = match live.and_then(|s| s.service_prober.as_ref()) {
        Some(prober) => prober.probe_services(),
        None => LocalServiceProber.probe_services(),
    };
    let mut services_obj = match serde_json::to_value(services_map) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    services_obj.insert(
        "usage_daemon".into(),
        json!({
            "up": true,
            "pid": std::process::id(),
            "age_s": 0,
        }),
    );

    let fleet_nodes = live
        .and_then(|s| s.fleet_peers.as_ref())
        .map(|backend| backend.list_peers())
        .unwrap_or_default();
    let fleet = json!({
        "ok": !fleet_nodes.is_empty(),
        "nodes": fleet_nodes,
    });

    let colab_profiles = effective_fw_dir
        .map(scan_colab_profiles)
        .unwrap_or_default();
    let colab_pacing = build_live_colab_pacing(effective_fw_dir, effective_daemon_dir, now);
    let mut providers_val = snap.providers.clone();
    if let Some(map) = providers_val.as_object_mut()
        && (!map.contains_key("colab") || map.get("colab").is_some_and(Value::is_null))
    {
        map.insert("colab".into(), colab_pacing.clone());
    }
    let pr_snapshots = match live.and_then(|s| s.pr_snapshot.as_ref()) {
        Some(backend) => backend.pr_snapshot(effective_daemon_dir, now, refresh),
        None => effective_daemon_dir
            .and_then(|dir| read_pr_snapshots_from_cache_files(dir, now))
            .unwrap_or_else(PrSnapshots::unavailable),
    };
    let backlog = read_backlog_summary(effective_skill_dir);
    let coach_loop = build_coach_loop_projection(
        now,
        effective_daemon_dir,
        effective_skill_dir,
        effective_fw_dir,
        effective_lessons_path,
        colab_profiles,
    );
    let gate_queue = effective_daemon_dir
        .map(|dir| read_gate_queue_summary(dir, now))
        .unwrap_or_else(GateQueueSummary::unavailable);
    let team_gate = effective_daemon_dir
        .and_then(read_team_gate)
        .unwrap_or(Value::Null);
    let scheduled_tasks_items = read_scheduled_tasks(
        live.and_then(|s| s.t3_schedules_path.as_deref()),
        effective_daemon_dir,
    );
    let scheduled_tasks_enabled = scheduled_tasks_items.iter().filter(|t| t.enabled).count();
    let scheduled_tasks = json!({
        "source": if scheduled_tasks_items.is_empty() { Value::Null } else { json!("t3_schedules_file") },
        "count": scheduled_tasks_items.len(),
        "enabled_count": scheduled_tasks_enabled,
        "items": scheduled_tasks_items,
    });
    let hardware = match live.and_then(|s| s.hardware_prober.as_ref()) {
        Some(prober) => prober.probe_hardware(),
        None => LocalHardwareProber.probe_hardware(),
    };
    let hooks = read_hooks_status(effective_daemon_dir, effective_fw_dir);
    let local_stores = read_local_stores(effective_daemon_dir, effective_fw_dir, now);
    let skills = if let Some(dirs) =
        live.and_then(|s| (!s.skills_dirs.is_empty()).then_some(s.skills_dirs.as_slice()))
    {
        scan_installed_skills(dirs)
    } else if let Some(sdir) = effective_skill_dir {
        scan_installed_skills(&[sdir.join(".agents").join("skills")])
    } else {
        Vec::new()
    };
    let fw_schedules = match schedules {
        Some(ScheduleAccess::Ready(service) | ScheduleAccess::EditOnly(service)) => match service.store().list() {
            Ok(items) => {
                let with_status = |status| items.iter().filter(|s| s.status == status).count();
                json!({
                    "available": true,
                    "items": items,
                    "counts": {
                        "total": items.len(),
                        "active": with_status(ScheduleStatus::Active),
                        "paused": with_status(ScheduleStatus::Paused),
                        "completed": with_status(ScheduleStatus::Completed),
                    },
                })
            }
            Err(_) => json!({ "available": false, "items": [] }),
        },
        _ => json!({ "available": false, "items": [] }),
    };

    let mut payload = Map::new();
    payload.insert("schema_version".into(), json!(SCHEMA_VERSION));
    payload.insert("mode".into(), json!("NATIVE_RUST"));
    payload.insert("generated_at".into(), json!(now.to_rfc3339()));
    payload.insert("refresh".into(), json!(refresh));
    payload.insert("status".into(), snap.status.clone());
    payload.insert("providers".into(), providers_val);
    payload.insert("colab".into(), colab_pacing);
    payload.insert("toggles".into(), toggles_val);
    payload.insert(
        "pre_reset_burn".into(),
        pre_reset_burn.unwrap_or(Value::Null),
    );
    payload.insert("rag".into(), rag);
    payload.insert("rag_contents".into(), rag_contents);
    payload.insert("rag_server".into(), rag_server);
    payload.insert("services".into(), Value::Object(services_obj));
    payload.insert("fleet".into(), fleet);
    payload.insert("coach_loop".into(), coach_loop);
    payload.insert(
        "gate_queue".into(),
        serde_json::to_value(gate_queue).unwrap_or(Value::Null),
    );
    payload.insert("team_gate".into(), team_gate);
    payload.insert("scheduled_tasks".into(), scheduled_tasks);
    payload.insert("fw_schedules".into(), fw_schedules);
    payload.insert(
        "open_prs".into(),
        serde_json::to_value(&pr_snapshots.open_prs).unwrap_or(Value::Null),
    );
    payload.insert(
        "merged_prs".into(),
        serde_json::to_value(&pr_snapshots.merged_prs).unwrap_or(Value::Null),
    );
    payload.insert(
        "backlog".into(),
        serde_json::to_value(backlog).unwrap_or(Value::Null),
    );
    payload.insert(
        "hardware".into(),
        serde_json::to_value(hardware).unwrap_or(Value::Null),
    );
    payload.insert(
        "hooks".into(),
        serde_json::to_value(hooks).unwrap_or(Value::Null),
    );
    let worktree_roots = live
        .and_then(|s| (!s.worktree_roots.is_empty()).then_some(s.worktree_roots.clone()))
        .unwrap_or_else(|| default_worktree_roots(effective_fw_dir));
    let worktrees = build_live_worktrees(&worktree_roots);
    let explicit_collab_path = live
        .and_then(|s| s.collab_md_path.as_deref())
        .or_else(|| {
            live.and_then(|s| s.export_import.as_ref())
                .and_then(|cfg| cfg.collab_md_path.as_deref())
        });
    let collab = read_live_collab(explicit_collab_path, effective_skill_dir);

    payload.insert("local_stores".into(), Value::Array(local_stores));
    payload.insert("skills".into(), Value::Array(skills));
    payload.insert("worktrees".into(), worktrees);
    payload.insert("collab".into(), collab);
    let body = serde_json::to_vec(&Value::Object(payload)).expect("serializable JSON response");
    if !refresh
        && body.len() <= MAX_LIVE_SNAPSHOT_CACHE_BYTES
        && let (Some(services), Some(fingerprint), Some(observed_gen)) =
            (live, cache_fingerprint, cache_generation)
    {
        let mut guard = services
            .snapshot_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.generation == observed_gen {
            guard.entry = Some(CachedLiveSnapshot {
                cached_at: Instant::now(),
                generation: observed_gen,
                fingerprint,
                snap_status: snap.status.clone(),
                snap_providers: snap.providers.clone(),
                body: Arc::from(body.as_slice()),
            });
        }
    }
    respond(body)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderTestRequest {
    provider: String,
}

/// Handle `POST /v1/providers/test` and `/api/providers/test`.
pub(crate) fn respond_provider_test(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    skill_dir: Option<&Path>,
    t3_quota: &crate::t3_quota::T3QuotaConfig,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_PROVIDER_TEST_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ProviderTestRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    let provider = req.provider.trim().to_ascii_lowercase();
    let api_id = t3_quota.codex_api_id(&provider);
    if !ALLOWED_PROVIDERS.contains(&provider.as_str()) && api_id.is_none() {
        return json_response(
            400,
            &json!({
                "ok": false,
                "error": "unknown_provider",
                "allowed": ALLOWED_PROVIDERS,
            }),
        );
    }
    let provider = api_id.unwrap_or(&provider).to_owned();
    let result = match live.and_then(|s| s.provider_tester.as_ref()) {
        Some(tester) => tester.test_provider(&provider),
        None => LocalProviderTester::with_skill_dir(skill_dir.map(Path::to_path_buf))
            .test_provider(&provider),
    };
    json_response(200, &json!(result))
}

fn provider_script_command(provider: &str) -> &'static str {
    match provider {
        "bonsai" => "TCP 127.0.0.1:8089",
        "ollama" => "TCP 127.0.0.1:11434",
        "claude" => "Check claude CLI / ANTHROPIC_API_KEY",
        "codex" => "Check codex CLI / OPENAI_API_KEY",
        "gemini" => "Check gemini/agy CLI / GEMINI_API_KEY",
        _ => "Probe provider",
    }
}

fn provider_script_next_hint(provider: &str, status: &str) -> Option<&'static str> {
    if status == "connected" {
        return None;
    }
    match provider {
        "bonsai" => Some("Start Bonsai on http://127.0.0.1:8089, then run this again."),
        "ollama" => Some("Start Ollama on http://127.0.0.1:11434, then run this again."),
        "claude" => Some(
            "Update or install the Claude CLI (claude update when installed), sign in, or set ANTHROPIC_API_KEY.",
        ),
        "codex" => Some(
            "Update or install the Codex CLI (npm install -g @openai/codex@latest), sign in, or set OPENAI_API_KEY.",
        ),
        "gemini" => Some(
            "Update or install the Gemini/Antigravity CLI (npm install -g @google/gemini-cli@latest), sign in, or set GEMINI_API_KEY.",
        ),
        _ => None,
    }
}

/// Handle `POST /v1/providers/script` and `/api/providers/script`.
pub(crate) fn respond_provider_script(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    skill_dir: Option<&Path>,
    t3_quota: &crate::t3_quota::T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_PROVIDER_TEST_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ProviderTestRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    let provider = req.provider.trim().to_ascii_lowercase();
    let api_id = t3_quota.codex_api_id(&provider);
    if !ALLOWED_PROVIDERS.contains(&provider.as_str()) && api_id.is_none() {
        return json_response(
            400,
            &json!({
                "ok": false,
                "error": "unknown_provider",
                "allowed": ALLOWED_PROVIDERS,
            }),
        );
    }
    let provider = api_id.unwrap_or(&provider).to_owned();
    let result = match live.and_then(|s| s.provider_tester.as_ref()) {
        Some(tester) => tester.test_provider(&provider),
        None => LocalProviderTester::with_skill_dir(skill_dir.map(Path::to_path_buf))
            .test_provider(&provider),
    };
    let step = json!({
        "name": "Probe provider",
        "command": provider_script_command(&provider),
        "ok": result.ok,
        "output": result.message,
        "duration_ms": result.latency_ms,
    });
    let next = provider_script_next_hint(&provider, &result.status);
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": result.ok,
            "provider": result.provider,
            "status": result.status,
            "steps": [step],
            "next": next,
            "duration_ms": result.latency_ms,
            "ran_at": now.to_rfc3339(),
        }),
    )
}

/// Handle `GET/HEAD /v1/rag/contents` and `/api/rag/contents`.
pub(crate) fn respond_rag_contents(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    policy_dir: Option<&Path>,
) -> Response {
    let refresh = match parse_refresh_query(head.query) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    let mut report = match live.and_then(|s| s.rag.as_ref()) {
        Some(rag) => rag.contents(refresh),
        None => RagContentsReport::unavailable(),
    };
    if report.available {
        populate_vector_stats(&mut report, live.and_then(|s| s.fw_dir.as_deref()));
    }
    if crate::file_policy::active(&policy) {
        // Aggregate labels and the index name can contain hidden paths.
        report.index_path = None;
        report.sources.clear();
        report.collections.clear();
        report.files.retain(|file| {
            file["path"]
                .as_str()
                .is_some_and(|path| crate::file_policy::visible_hit(path, &policy))
        });
    }
    json_response(200, &json!(report))
}

/// Handle `GET/HEAD /v1/rag/probe?q=...` and `/api/rag/probe?q=...`.
pub(crate) fn respond_rag_probe(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    policy_dir: Option<&Path>,
) -> Response {
    let raw_query = match parse_rag_probe_query(head.query) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if raw_query.len() > MAX_RAG_QUERY_BYTES {
        return error(400, "query_too_long");
    }
    let terms = extract_rag_terms(&raw_query);
    if terms.is_empty() {
        return json_response(200, &json!(RagProbeReport::unavailable(terms)));
    }
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    let mut report = match live.and_then(|s| s.rag.as_ref()) {
        Some(rag) => rag.probe(&terms),
        None => RagProbeReport::unavailable(terms),
    };
    let count = report.hits.len();
    report
        .hits
        .retain(|hit| crate::file_policy::visible_hit(&hit.path, &policy));
    if count != report.hits.len() {
        report.topk_tokens_est = None;
        report.full_file_tokens_est = None;
        report.savings_pct_est = None;
    }
    json_response(200, &json!(report))
}

fn parse_refresh_query(query: Option<&str>) -> Result<bool, Response> {
    let Some(q) = query else {
        return Ok(false);
    };
    if q.is_empty() {
        return Ok(false);
    }
    let mut refresh = false;
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((k, v)) = pair.split_once('=') else {
            return Err(error(400, "invalid_query"));
        };
        if k != "refresh" {
            return Err(error(400, "unknown_query_param"));
        }
        refresh = match v {
            "1" | "true" | "yes" => true,
            "0" | "false" | "no" => false,
            _ => return Err(error(400, "invalid_refresh")),
        };
    }
    Ok(refresh)
}

fn parse_rag_probe_query(query: Option<&str>) -> Result<String, Response> {
    let Some(q) = query else {
        return Ok(String::new());
    };
    if q.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((k, v)) = pair.split_once('=') else {
            return Err(error(400, "invalid_query"));
        };
        if k != "q" {
            return Err(error(400, "unknown_query_param"));
        }
        out = percent_decode(v).ok_or_else(|| error(400, "invalid_query_encoding"))?;
    }
    Ok(out)
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = hex_nibble(bytes[i + 1])?;
                let lo = hex_nibble(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Extract bounded ASCII alphanumeric / `_` / `-` terms (length >= 2) from a probe query.
pub fn extract_rag_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            if current.len() < 48 {
                current.push(ch);
            }
        } else if !current.is_empty() {
            if current.len() >= 2 && !terms.contains(&current) {
                terms.push(std::mem::take(&mut current));
                if terms.len() >= MAX_RAG_TERMS {
                    return terms;
                }
            } else {
                current.clear();
            }
        }
    }
    if current.len() >= 2 && !terms.contains(&current) && terms.len() < MAX_RAG_TERMS {
        terms.push(current);
    }
    terms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, route_with_live_services};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn http_get(target: &str, extra_hdrs: &str) -> Vec<u8> {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra_hdrs}\r\n").into_bytes()
    }

    fn http_post(target: &str, body: &[u8], extra_hdrs: &str) -> Vec<u8> {
        format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_hdrs}\r\n",
            body.len()
        )
        .into_bytes()
        .into_iter()
        .chain(body.iter().copied())
        .collect()
    }

    struct StubTester;
    impl ProviderTestBackend for StubTester {
        fn test_provider(&self, provider: &str) -> ProviderTestResult {
            ProviderTestResult {
                ok: provider == "claude",
                provider: provider.to_owned(),
                status: if provider == "claude" {
                    "connected"
                } else {
                    "unavailable"
                }
                .to_owned(),
                latency_ms: 4.2,
                message: "stubbed".to_owned(),
            }
        }
    }

    #[test]
    fn probe_cli_presence_reports_cli_oauth_as_connected_without_api_key() {
        let evidence = |installed, oauth_ready, env_set| CliAuthEvidence {
            installed,
            oauth_ready,
            env_set,
        };
        let oauth = probe_cli_presence("claude", evidence(true, true, false), Instant::now());
        assert!(oauth.ok);
        assert_eq!(oauth.status, "connected");
        assert_eq!(oauth.message, "CLI OAuth sign-in detected.");

        let key = probe_cli_presence("codex", evidence(true, false, true), Instant::now());
        assert!(key.ok, "API key env var stays a fallback");
        assert_eq!(key.status, "connected");

        let neither = probe_cli_presence("gemini", evidence(true, false, false), Instant::now());
        assert!(!neither.ok);
        assert_eq!(neither.status, "auth_required");

        let missing = probe_cli_presence("claude", evidence(false, false, true), Instant::now());
        assert!(!missing.ok);
        assert_eq!(missing.status, "not_installed");
    }

    struct StubRag;
    impl RagBackend for StubRag {
        fn contents(&self, _force_refresh: bool) -> RagContentsReport {
            RagContentsReport {
                available: true,
                index_path: Some("symbols.sqlite3".to_owned()),
                size_bytes: Some(1024),
                db_bytes: None,
                wal_bytes: None,
                total_files: Some(12),
                total_chunks: Some(140),
                vectors: Some(90),
                updated_at: Some("2026-12-08T19:00:00Z".to_owned()),
                sources: vec![json!({"name": "fw/rust", "files": 12, "chunks": 140})],
                collections: vec![],
                files: vec![
                    json!({"path": std::env::temp_dir().join("secret.env")}),
                    json!({"path": std::env::temp_dir().join("visible.txt")}),
                ],
                files_truncated: false,
                languages: Some(BTreeMap::from([("rust".to_owned(), 12)])),
                backend: Some("fts5".to_owned()),
            }
        }

        fn probe(&self, terms: &[String]) -> RagProbeReport {
            RagProbeReport {
                available: true,
                terms: terms.to_vec(),
                k: RAG_PROBE_TOP_K,
                hits: vec![RagProbeHit {
                    path: "fw/rust/crates/fw-daemon/src/http.rs".to_owned(),
                    source: "fw/rust".to_owned(),
                    kind: "fn".to_owned(),
                    lines: 24,
                    score: Some(1.0),
                    tokens_est: 180,
                }],
                latency_ms: Some(1.5),
                topk_tokens_est: Some(180),
                full_file_tokens_est: Some(1800),
                savings_pct_est: Some(90.0),
            }
        }
    }

    #[test]
    fn live_gzip_revalidates_only_after_authentication() {
        let status = json!({"padding": "x".repeat(4096)});
        let providers = json!({});
        let snap = Snapshot { status: &status, providers: &providers };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_rag(Arc::new(StubRag));
        let now = Utc::now();
        let poll = |headers: &str| {
            route_with_live_services(
                &http_get(LEGACY_LIVE_PATH, headers), &snap, Some(&services), Some(&token), now,
            )
        };
        let gzip = format!("{}Accept-Encoding: gzip\r\n", auth_hdr());
        let first = poll(&gzip);
        assert_eq!(first.status, 200);
        assert_eq!(first.header("Content-Encoding"), Some("gzip"));
        let tag = first.header("ETag").unwrap();
        assert_eq!(tag, crate::http::etag(&first.body));
        let condition = format!("If-None-Match: {tag}\r\n");
        assert_eq!(poll(&condition).status, 401);
        let hit = poll(&format!("{gzip}{condition}"));
        assert_eq!(hit.status, 304);
        assert!(hit.body.is_empty());
        assert_eq!(hit.header("ETag"), Some(tag));
        assert_eq!(hit.header("Cache-Control"), Some("no-store"));
        assert_eq!(hit.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(hit.header("Content-Encoding"), None);
        let plain = poll(&format!("{}{condition}Accept-Encoding: gzip;q=0\r\n", auth_hdr()));
        assert_eq!(plain.status, 200);
        assert_eq!(plain.header("Content-Encoding"), None);
        assert_ne!(plain.header("ETag"), Some(tag));
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::GzDecoder::new(first.body.as_slice()), &mut decoded,
        ).unwrap();
        assert_eq!(decoded, plain.body);
    }

    #[test]
    fn live_route_serves_v1_and_legacy_alias_and_validates_refresh_query() {
        let status = json!({"ok": true});
        let providers = json!({"claude": {"weekly_pct": 50}});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_rag(Arc::new(StubRag));

        // Unauthenticated -> 401
        let unauth = route_with_live_services(
            &http_get(LIVE_PATH, ""),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unauth.status, 401);

        // Canonical + legacy alias
        for path in ["/v1/live", "/api/live?refresh=1"] {
            let resp = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200, "path={path}");
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["mode"], "NATIVE_RUST");
            assert_eq!(body["status"]["ok"], true);
            assert_eq!(body["rag_contents"]["available"], true);
            assert_eq!(body["rag_contents"]["total_files"], 12);
        }

        // Invalid query rejected with 400
        let bad = route_with_live_services(
            &http_get("/v1/live?refresh=maybe", &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad.status, 400);
    }

    #[test]
    fn providers_test_enforces_allowlist_and_body_bounds() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_provider_tester(Arc::new(StubTester));

        // Allowed provider on both canonical and legacy paths
        for path in [PROVIDERS_TEST_PATH, LEGACY_PROVIDERS_TEST_PATH] {
            let resp = route_with_live_services(
                &http_post(path, br#"{"provider":"claude"}"#, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["ok"], true);
            assert_eq!(body["provider"], "claude");
            assert_eq!(body["status"], "connected");
        }

        // Unknown provider rejected
        let unknown = route_with_live_services(
            &http_post(
                PROVIDERS_TEST_PATH,
                br#"{"provider":"evil-shell"}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unknown.status, 400);
        let unknown_body: Value = serde_json::from_slice(&unknown.body).unwrap();
        assert_eq!(unknown_body["error"], "unknown_provider");

        // Extra unknown field rejected by deny_unknown_fields
        let extra = route_with_live_services(
            &http_post(
                PROVIDERS_TEST_PATH,
                br#"{"provider":"claude","cmd":"whoami"}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(extra.status, 400);
    }

    #[test]
    fn file_policy_filters_rag_contents() {
        let dir = crate::storage::tests::temp_root("rag-contents-policy");
        let policy = json!({"allowed_roots":[],"blocked_paths":[],"blocked_globs":["*.env"]});
        std::fs::write(dir.join("file-policy.json"), policy.to_string()).unwrap();
        let services = LiveServices::new().with_rag(Arc::new(StubRag));
        let raw = http_get(RAG_CONTENTS_PATH, &auth_hdr());
        let head = crate::http::parse_head(&raw).unwrap_or_else(|_| panic!("invalid request"));
        let response = respond_rag_contents(&head, Some(&services), Some(&dir));
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["files"], json!([{"path": std::env::temp_dir().join("visible.txt")}]));
        assert_eq!(body["sources"], json!([]));
        let probe = http_get("/v1/rag/probe?q=rust", &auth_hdr());
        let probe = crate::http::parse_head(&probe).unwrap_or_else(|_| panic!("invalid probe"));
        for (mode, files, hits) in [("specific", 0, 0), ("exclusions", 1, 0), ("full_access", 2, 1)] {
            let mut saved = policy.clone();
            saved["mode"] = json!(mode);
            std::fs::write(dir.join("file-policy.json"), saved.to_string()).unwrap();
            let response = respond_rag_contents(&head, Some(&services), Some(&dir));
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["files"].as_array().unwrap().len(), files);
            let response = respond_rag_probe(&probe, Some(&services), Some(&dir));
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["hits"].as_array().unwrap().len(), hits);
        }
    }

    #[test]
    fn rag_contents_and_probe_routes_bound_queries_and_fail_closed() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_rag(Arc::new(StubRag));

        // Contents
        let contents = route_with_live_services(
            &http_get(LEGACY_RAG_CONTENTS_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(contents.status, 200);
        let cbody: Value = serde_json::from_slice(&contents.body).unwrap();
        assert_eq!(cbody["available"], true);
        assert_eq!(cbody["total_chunks"], 140);

        // Probe with percent-encoded query
        let probe = route_with_live_services(
            &http_get("/api/rag/probe?q=http+routing%20fw_daemon", &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(probe.status, 200);
        let pbody: Value = serde_json::from_slice(&probe.body).unwrap();
        assert_eq!(pbody["available"], true);
        assert_eq!(pbody["terms"], json!(["http", "routing", "fw_daemon"]));
        assert_eq!(pbody["hits"].as_array().unwrap().len(), 1);
        assert_eq!(pbody["savings_pct_est"], 90.0);

        // Oversized query -> 400
        let long_q = format!("/v1/rag/probe?q={}", "a".repeat(MAX_RAG_QUERY_BYTES + 10));
        let too_long = route_with_live_services(
            &http_get(&long_q, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(too_long.status, 400);

        // Fail closed when no RAG backend is configured
        let unconfigured = route_with_live_services(
            &http_get(RAG_CONTENTS_PATH, &auth_hdr()),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unconfigured.status, 200);
        let ubody: Value = serde_json::from_slice(&unconfigured.body).unwrap();
        assert_eq!(ubody["available"], false);
    }

    #[test]
    fn local_rag_backend_rejects_traversal_and_reads_file_metadata() {
        let trav = LocalRagBackend::new("../escape/symbols.sqlite3");
        assert!(!trav.contents(false).available);

        let dir = std::env::temp_dir().join(format!(
            "fw-live-rag-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("symbols.sqlite3");
        std::fs::write(&db, b"sqlite-fake-bytes").unwrap();
        let backend = LocalRagBackend::new(&db);
        let report = backend.contents(false);
        assert!(report.available);
        assert_eq!(report.size_bytes, Some(17));
        assert_eq!(report.db_bytes, Some(17));
        assert_eq!(report.wal_bytes, None, "missing -wal is unknown, not 0");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["db_bytes"], 17);
        assert!(json.get("wal_bytes").is_none());
        assert_eq!(report.index_path.as_deref(), Some("symbols.sqlite3"));
        assert!(!backend.probe(&["foo".to_owned()]).available);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_script_next_hint_offers_update_or_install_for_cli_providers() {
        for provider in ["claude", "codex", "gemini"] {
            assert!(provider_script_next_hint(provider, "connected").is_none());
            let hint = provider_script_next_hint(provider, "not_installed").unwrap();
            assert!(hint.starts_with("Update or install"), "{provider}: {hint}");
        }
        assert!(
            provider_script_next_hint("claude", "auth_required")
                .unwrap()
                .contains("claude update")
        );
    }

    #[test]
    fn provider_script_route_returns_steps_and_validates_provider() {
        let token = BearerToken::new(TOKEN).unwrap();
        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let live = LiveServices {
            provider_tester: Some(Arc::new(StubTester)),
            ..LiveServices::default()
        };

        // Connected provider via /api/providers/script -> next is null.
        let ok_resp = route_with_live_services(
            &http_post(
                LEGACY_PROVIDERS_SCRIPT_PATH,
                br#"{"provider":"claude"}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&live),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(ok_resp.status, 200);
        let ok_body: Value = serde_json::from_slice(&ok_resp.body).unwrap();
        assert_eq!(ok_body["ok"], true);
        assert_eq!(ok_body["provider"], "claude");
        assert_eq!(ok_body["steps"].as_array().unwrap().len(), 1);
        assert!(ok_body["next"].is_null());

        // Unavailable provider via /v1/providers/script -> returns actionable next hint.
        let down_resp = route_with_live_services(
            &http_post(
                PROVIDERS_SCRIPT_PATH,
                br#"{"provider":"bonsai"}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&live),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(down_resp.status, 200);
        let down_body: Value = serde_json::from_slice(&down_resp.body).unwrap();
        assert_eq!(down_body["ok"], false);
        assert!(
            down_body["next"]
                .as_str()
                .unwrap()
                .contains(&DEFAULT_BONSAI_PORT.to_string())
        );

        // Unknown provider -> 400.
        let bad = route_with_live_services(
            &http_post(
                PROVIDERS_SCRIPT_PATH,
                br#"{"provider":"evil"}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&live),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad.status, 400);

        // Unauthorized -> 401.
        let unauth = route_with_live_services(
            &http_post(PROVIDERS_SCRIPT_PATH, br#"{"provider":"claude"}"#, ""),
            &snap,
            Some(&live),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unauth.status, 401);
    }

    struct StubServiceProber;
    impl ServiceProbeBackend for StubServiceProber {
        fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
            let mut map = BTreeMap::new();
            map.insert(
                "bonsai".to_owned(),
                LocalServiceStatus {
                    up: true,
                    port: DEFAULT_BONSAI_PORT,
                    latency_ms: Some(1.4),
                },
            );
            map.insert(
                "qwen4_local".to_owned(),
                LocalServiceStatus {
                    up: false,
                    port: DEFAULT_LOCAL_LLM_PORT,
                    latency_ms: None,
                },
            );
            map.insert(
                "t3_code".to_owned(),
                LocalServiceStatus {
                    up: true,
                    port: DEFAULT_T3_CODE_PORT,
                    latency_ms: Some(2.1),
                },
            );
            map.insert(
                "ollama".to_owned(),
                LocalServiceStatus {
                    up: false,
                    port: DEFAULT_OLLAMA_PORT,
                    latency_ms: None,
                },
            );
            map
        }
    }

    #[test]
    fn api_live_returns_injected_service_probes_for_up_and_down_states() {
        let status = json!({"ok": true});
        let providers = json!({"claude": {"weekly_pct": 12}});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_service_prober(Arc::new(StubServiceProber));

        for path in [LEGACY_LIVE_PATH, LIVE_PATH] {
            let resp = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["services"]["bonsai"]["up"], true);
            assert_eq!(body["services"]["bonsai"]["port"], DEFAULT_BONSAI_PORT);
            assert_eq!(body["services"]["bonsai"]["latency_ms"], 1.4);
            assert_eq!(body["services"]["qwen4_local"]["up"], false);
            assert_eq!(body["services"]["qwen4_local"]["port"], DEFAULT_LOCAL_LLM_PORT);
            assert!(body["services"]["qwen4_local"]["latency_ms"].is_null());
            assert_eq!(body["services"]["t3_code"]["up"], true);
            assert_eq!(body["services"]["t3_code"]["port"], DEFAULT_T3_CODE_PORT);
            assert_eq!(body["services"]["t3_code"]["latency_ms"], 2.1);
            assert_eq!(body["services"]["ollama"]["up"], false);
            assert_eq!(body["services"]["ollama"]["port"], DEFAULT_OLLAMA_PORT);
            assert!(body["services"]["ollama"]["latency_ms"].is_null());
        }
    }

    #[test]
    fn local_service_prober_probes_real_loopback_up_and_down_ports() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let up_port = listener.local_addr().unwrap().port();
        let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let down_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let probed = LocalServiceProber::probe_ports(
            &[("open_svc", up_port), ("closed_svc", down_port)],
            Duration::from_millis(80),
        );
        assert!(probed["open_svc"].up);
        assert_eq!(probed["open_svc"].port, up_port);
        assert!(probed["open_svc"].latency_ms.is_some());

        assert!(!probed["closed_svc"].up);
        assert_eq!(probed["closed_svc"].port, down_port);
        assert_eq!(probed["closed_svc"].latency_ms, None);
    }

    struct StubHardwareProber {
        report: HardwareReport,
    }

    impl HardwareProbeBackend for StubHardwareProber {
        fn probe_hardware(&self) -> HardwareReport {
            self.report.clone()
        }
    }

    #[test]
    fn colab_profiles_scan_handles_valid_missing_corrupt_and_redirected() {
        let root = crate::storage::tests::temp_root("fw-live-colab-profiles");
        let l4_dir = root.join("qwen4-abliterated-colab-l4-warm");
        std::fs::create_dir_all(&l4_dir).unwrap();
        std::fs::write(
            l4_dir.join("last-result.json"),
            r#"{
                "status": "ready",
                "model": "qwen4-35b-abliterated-ud-iq4-xs",
                "settled_cu": 12.3456,
                "cap_cu": 200.0,
                "idle_timeout_s": 3600,
                "reason": null,
                "gpu": {
                    "gpu": "NVIDIA L4",
                    "vram_used_mb": 19350,
                    "vram_total_mb": 23034,
                    "warmup_gen_tok_s": 52.27
                }
            }"#,
        )
        .unwrap();

        let t4_dir = root.join("qwen-colab-t4-warm");
        std::fs::create_dir_all(&t4_dir).unwrap();
        std::fs::write(
            t4_dir.join("last-result.json"),
            r#"{"status":"stopped","model":"qwen2.5-coder-7b-q4km","cap_cu":200.0,"settled_cu":1.011,"idle_timeout_s":1800,"reason":"Idle timeout"}"#,
        )
        .unwrap();

        // Corrupt JSON profile must fail closed (omitted, not crashing).
        let a100_dir = root.join("qwen4-abliterated-colab-a100-warm");
        std::fs::create_dir_all(&a100_dir).unwrap();
        std::fs::write(a100_dir.join("last-result.json"), b"{corrupt json").unwrap();

        // Redirected (junction/symlink) profile dir must be skipped fail-closed.
        let outside_dir = crate::storage::tests::temp_root("fw-live-colab-outside");
        std::fs::write(
            outside_dir.join("last-result.json"),
            r#"{"status":"ready","model":"should-not-leak","settled_cu":99.0}"#,
        )
        .unwrap();
        let h100_dir = root.join("qwen4-abliterated-colab-h100-warm");
        let redirect_created = crate::storage::tests::create_dir_redirect(&h100_dir, &outside_dir).is_ok();

        let scanned = scan_colab_profiles(&root);
        assert_eq!(scanned.len(), 2);

        let l4 = &scanned["l4-abliterated"];
        assert_eq!(l4.status.as_deref(), Some("ready"));
        assert_eq!(l4.model.as_deref(), Some("qwen4-35b-abliterated-ud-iq4-xs"));
        assert_eq!(l4.settled_cu, Some(12.35));
        assert_eq!(l4.cap_cu, Some(200.0));
        assert_eq!(l4.idle_timeout_s, Some(3600));
        assert_eq!(l4.reason, None);
        assert_eq!(l4.gpu_name.as_deref(), Some("NVIDIA L4"));
        assert_eq!(l4.gen_tok_s, Some(52.3));
        assert_eq!(l4.vram_used_mb, Some(19350));
        assert_eq!(l4.vram_total_mb, Some(23034));

        let t4 = &scanned["t4"];
        assert_eq!(t4.status.as_deref(), Some("stopped"));
        assert_eq!(t4.settled_cu, Some(1.01));
        assert_eq!(t4.reason.as_deref(), Some("Idle timeout"));
        assert_eq!(t4.gpu_name, None);
        assert_eq!(t4.gen_tok_s, None);

        assert!(!scanned.contains_key("a100-abliterated"));
        assert!(!scanned.contains_key("g4-abliterated"));
        if redirect_created {
            assert!(!scanned.contains_key("h100-abliterated"));
            crate::storage::tests::remove_dir_redirect(&h100_dir);
        }

        // Route integration check on /api/live and /v1/live.
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new()
            .with_fw_dir(&root)
            .with_service_prober(Arc::new(StubServiceProber));
        for path in [LIVE_PATH, LEGACY_LIVE_PATH] {
            let resp = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(
                body["coach_loop"]["colab_profiles"]["l4-abliterated"]["status"],
                "ready"
            );
            assert_eq!(
                body["coach_loop"]["colab_profiles"]["l4-abliterated"]["gen_tok_s"],
                52.3
            );
            assert_eq!(body["coach_loop"]["colab_profiles"]["t4"]["settled_cu"], 1.01);
        }

        let _ = std::fs::remove_dir_all(&outside_dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gate_queue_summary_projection_handles_valid_missing_and_corrupt() {
        use chrono::TimeZone;
        let now = Utc.with_ymd_and_hms(2026, 12, 8, 20, 0, 0).unwrap();
        let now_epoch = now.timestamp() as f64;

        let daemon_dir = crate::storage::tests::temp_root("fw-live-gate-queue");
        // Missing queue.json -> available=false, zero counts, empty entries.
        let missing = read_gate_queue_summary(&daemon_dir, now);
        assert!(!missing.available);
        assert_eq!(missing.counts, GateQueueCounts::default());
        assert!(missing.running.is_empty());
        assert!(missing.queued.is_empty());

        // Corrupt queue.json -> fail closed available=false.
        let gates_dir = daemon_dir.join("gates");
        std::fs::create_dir_all(gates_dir.join("slots")).unwrap();
        std::fs::write(gates_dir.join("queue.json"), b"not-json").unwrap();
        let corrupt = read_gate_queue_summary(&daemon_dir, now);
        assert!(!corrupt.available);

        // Valid queue.json + core.json slot holder.
        std::fs::write(
            gates_dir.join("queue.json"),
            serde_json::to_vec(&json!({
                "seq": 10,
                "entries": [
                    {
                        "id": 1,
                        "pr": 1370,
                        "head": "1111111111abcdef",
                        "slot": "core",
                        "state": "passed",
                        "ran": 100,
                        "failed": 0,
                        "skipped": 2,
                        "started_at": now_epoch - 400.0,
                        "finished_at": now_epoch - 300.0
                    },
                    {
                        "id": 2,
                        "pr": 1371,
                        "head": "2222222222abcdef",
                        "slot": "core",
                        "state": "failed",
                        "ran": 99,
                        "failed": 1,
                        "skipped": 0,
                        "reason": "1 failed",
                        "started_at": now_epoch - 250.0,
                        "finished_at": now_epoch - 200.0
                    },
                    {
                        "id": 3,
                        "pr": 1379,
                        "head": "133add7deadbeef1234",
                        "slot": "core",
                        "state": "running",
                        "runner_pid": 4242,
                        "runner_host": "local-host",
                        "started_at": now_epoch - 45.0
                    },
                    {
                        "id": 4,
                        "pr": 1380,
                        "head": "abcdef1234567890",
                        "slot": "core",
                        "state": "queued",
                        "added_at": now_epoch - 12.0
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            gates_dir.join("slots").join("core.json"),
            serde_json::to_vec(&json!({
                "holders": [{
                    "pid": 4242,
                    "holder": "pr-1379",
                    "since": now_epoch - 45.0
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        let token = BearerToken::new(TOKEN).unwrap();
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let services = LiveServices::new()
            .with_daemon_dir(&daemon_dir)
            .with_fw_dir(&daemon_dir)
            .with_service_prober(Arc::new(StubServiceProber));

        let resp = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        let gq = &body["gate_queue"];
        assert_eq!(gq["available"], true);
        assert_eq!(gq["core_workers"], 1);
        assert_eq!(gq["runner"]["state"], "running");
        assert_eq!(gq["runner"]["pid"], 4242);
        assert_eq!(gq["counts"]["queued"], 1);
        assert_eq!(gq["counts"]["running"], 1);
        assert_eq!(gq["counts"]["passed"], 1);
        assert_eq!(gq["counts"]["failed"], 1);
        assert_eq!(gq["running"].as_array().unwrap().len(), 1);
        assert_eq!(gq["running"][0]["pr"], 1379);
        assert_eq!(gq["running"][0]["head_short"], "133add7dea");
        assert_eq!(gq["running"][0]["elapsed_s"], 45);
        assert_eq!(gq["queued"].as_array().unwrap().len(), 1);
        assert_eq!(gq["queued"][0]["pr"], 1380);
        assert_eq!(gq["recent_completed"].as_array().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&daemon_dir);
    }

    #[test]
    fn hardware_probe_backend_projects_explicit_metrics_and_null_when_unavailable() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let stub = StubHardwareProber {
            report: HardwareReport {
                ram: HardwareRamReport {
                    used_gb: Some(24.5),
                    avail_gb: Some(39.5),
                    total_gb: Some(64.0),
                    used_pct: Some(38.3),
                    commit_used_gb: None,
                    commit_limit_gb: None,
                    commit_pct: None,
                },
                cpu: HardwareCpuReport {
                    used_pct: None,
                    cores: Some(16),
                },
                cpu_pct: None,
                cpu_cores: Some(16),
                os_name: Some("windows".to_owned()),
                uptime_s: Some(1234),
                disk_c: HardwareDiskReport {
                    free_gb: Some(412.7),
                    used_gb: None,
                    total_gb: None,
                    used_pct: None,
                },
            },
        };
        let services = LiveServices::new()
            .with_hardware_prober(Arc::new(stub))
            .with_service_prober(Arc::new(StubServiceProber));

        let resp = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["hardware"]["ram"]["used_gb"], 24.5);
        assert_eq!(body["hardware"]["ram"]["total_gb"], 64.0);
        assert_eq!(body["hardware"]["ram"]["used_pct"], 38.3);
        assert!(body["hardware"]["ram"]["commit_pct"].is_null());
        assert!(body["hardware"]["cpu_pct"].is_null());
        assert_eq!(body["hardware"]["cpu_cores"], 16);
        assert_eq!(body["hardware"]["disk_c"]["free_gb"], 412.7);
        assert!(body["hardware"]["disk_c"]["total_gb"].is_null());

        // Default local hardware prober runs safely and never fabricates zero total RAM or disk.
        let local = LocalHardwareProber.probe_hardware();
        if let Some(total_gb) = local.disk_c.total_gb {
            assert!(total_gb > 0.0);
            assert!(local.disk_c.free_gb.is_some());
            assert!(local.disk_c.used_gb.is_some());
            assert!(local.disk_c.used_pct.is_some());
        }
        if let Some(total) = local.ram.total_gb {
            assert!(total > 0.0);
            assert!(local.ram.commit_pct.is_some());
        }
        assert_eq!(local.cpu.used_pct, local.cpu_pct);
        assert_eq!(local.cpu.cores, local.cpu_cores);
    }

    struct StubFleetPeers(Vec<FleetPeer>);
    impl FleetPeersBackend for StubFleetPeers {
        fn list_peers(&self) -> Vec<FleetPeer> {
            self.0.clone()
        }
    }

    #[test]
    fn tailscale_status_parser_and_cached_single_flight_backend_work_fail_closed() {
        let sample = br#"{
            "Self": {
                "HostName": "local-host",
                "DNSName": "local-host.tailnet-demo.ts.net.",
                "OS": "windows",
                "Online": true,
                "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"],
                "LastSeen": "0001-01-01T00:00:00Z"
            },
            "Peer": {
                "k2": {
                    "HostName": "laptop-offline",
                    "DNSName": "laptop-offline.tailnet-demo.ts.net.",
                    "OS": "linux",
                    "Online": false,
                    "TailscaleIPs": ["100.64.0.22"],
                    "LastSeen": "2026-12-08T10:00:00Z"
                },
                "k1": {
                    "HostName": "peer-node",
                    "DNSName": "peer-node.tailnet-demo.ts.net.",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.11"]
                }
            }
        }"#;
        let nodes = parse_tailscale_status_json(sample);
        assert_eq!(nodes.len(), 3);
        assert!(nodes[0].is_self);
        assert_eq!(nodes[0].hostname, "local-host");
        assert_eq!(
            nodes[0].dns_name.as_deref(),
            Some("local-host.tailnet-demo.ts.net")
        );
        assert_eq!(
            nodes[0].tailscale_ips,
            vec!["100.64.0.10", "fd7a:115c:a1e0::10"]
        );
        assert_eq!(nodes[0].last_seen, None);
        assert_eq!(nodes[1].hostname, "peer-node");
        assert!(nodes[1].online);
        assert_eq!(nodes[2].hostname, "laptop-offline");
        assert!(!nodes[2].online);

        // Corrupt JSON fails closed to [].
        assert!(parse_tailscale_status_json(b"{bad json").is_empty());

        // Non-blocking, single-flight, 60s cached TailscalePeersBackend.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let payload = sample.to_vec();
        let backend = TailscalePeersBackend::with_probe_and_ttl(
            TAILSCALE_CACHE_TTL,
            Arc::new(move || {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                Some(payload.clone())
            }),
        );

        let started = Instant::now();
        let first = backend.list_peers();
        assert!(
            started.elapsed() < Duration::from_millis(60),
            "list_peers must be non-blocking"
        );
        assert!(first.is_empty(), "cold cache returns [] immediately");
        // Rapid burst while in-flight must still only trigger 1 probe.
        assert!(backend.list_peers().is_empty());
        assert!(backend.list_peers().is_empty());

        // Wait for background thread completion, then verify cached reads reuse result.
        let deadline = Instant::now() + Duration::from_secs(2);
        let populated = loop {
            let cur = backend.list_peers();
            if !cur.is_empty() || Instant::now() >= deadline {
                break cur;
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(populated.len(), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.list_peers().len(), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Unavailable tailscale fails closed to [].
        let down_backend =
            TailscalePeersBackend::with_probe_and_ttl(TAILSCALE_CACHE_TTL, Arc::new(|| None));
        assert!(down_backend.list_peers().is_empty());
        std::thread::sleep(Duration::from_millis(30));
        assert!(down_backend.list_peers().is_empty());
    }

    #[test]
    fn live_route_projects_fleet_usage_daemon_team_gate_coach_loop_rag_and_scheduled_tasks() {
        let skill_dir = crate::storage::tests::temp_root("fw-live-parity-skill");
        let daemon_dir = skill_dir.join("daemon");
        let fw_dir = crate::storage::tests::temp_root("fw-live-parity-fw");
        std::fs::create_dir_all(&daemon_dir).unwrap();
        std::fs::create_dir_all(fw_dir.join("index")).unwrap();

        std::fs::write(
            skill_dir.join("config.json"),
            r#"{
                "workflow_rules": {
                    "coach": {
                        "mode": "shadow",
                        "loop": { "tick_enabled": true, "refresh_enabled": true }
                    },
                    "local_embeddings": { "lessons": true }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            daemon_dir.join("coach_tick.json"),
            r#"{"outcome":"ready","ts":"2026-12-08T19:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(
            daemon_dir.join("coach-lessons.json"),
            r#"{
                "schema_version": 1,
                "available": true,
                "lessons": [
                    {"id":"les-1","state":"active","claim":"Always run cargo clippy","category":"rust","tier":"L1"},
                    {"id":"les-2","state":"l2_pending","claim":"Pin dependency versions","category":"security","tier":"L2"}
                ]
            }"#,
        )
        .unwrap();
        std::fs::write(
            daemon_dir.join("team_gate.json"),
            r#"{
                "enabled": true,
                "observed_at": "2026-12-08T19:00:00Z",
                "toggles": { "enabled": true, "enforce": true },
                "settings": { "hold_at_pct": 95, "reopen_margin_pts": 5 },
                "pools": {
                    "claude": { "state": "open", "reason": "under_cap", "usage_percent": 42.5, "latched": false }
                }
            }"#,
        )
        .unwrap();
        let t3_sched_file = daemon_dir.join("t3_schedules.json");
        std::fs::write(
            &t3_sched_file,
            r#"[
                {
                    "task_id": "t3-task-1",
                    "title": "Daily triage",
                    "enabled": true,
                    "schedule": {"type": "interval", "everyMs": 3600000},
                    "run_count": 4
                }
            ]"#,
        )
        .unwrap();
        std::fs::write(fw_dir.join("index").join("symbols.sqlite3"), b"sqlite-stub").unwrap();

        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let peer = FleetPeer {
            host: "local-host".into(),
            hostname: "local-host".into(),
            dns: Some("local-host.ts.net".into()),
            dns_name: Some("local-host.ts.net".into()),
            os: "windows".into(),
            online: true,
            ip: Some("100.64.0.10".into()),
            tailscale_ips: vec!["100.64.0.10".into()],
            last_seen: None,
            is_self: true,
            local_llms: Vec::new(),
        };
        let services = LiveServices::new()
            .with_daemon_dir(&daemon_dir)
            .with_fw_dir(&fw_dir)
            .with_t3_schedules_path(&t3_sched_file)
            .with_fleet_peers(Arc::new(StubFleetPeers(vec![peer])))
            .with_service_prober(Arc::new(StubServiceProber));

        for path in [LIVE_PATH, LEGACY_LIVE_PATH] {
            let resp = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();

            assert_eq!(body["fleet"]["ok"], true);
            assert_eq!(body["fleet"]["nodes"][0]["hostname"], "local-host");
            assert_eq!(body["fleet"]["nodes"][0]["tailscale_ips"][0], "100.64.0.10");
            assert_eq!(body["fleet"]["nodes"][0]["is_self"], true);

            assert_eq!(body["services"]["usage_daemon"]["up"], true);
            assert_eq!(body["services"]["usage_daemon"]["pid"], std::process::id());
            assert_eq!(body["services"]["usage_daemon"]["age_s"], 0);

            assert_eq!(body["team_gate"]["available"], true);
            assert_eq!(body["team_gate"]["enabled"], true);
            assert_eq!(body["team_gate"]["pools"][0]["name"], "claude");
            assert_eq!(body["team_gate"]["pools"][0]["state"], "open");

            assert_eq!(body["coach_loop"]["enabled"], true);
            assert_eq!(body["coach_loop"]["closed_loop"], false);
            assert_eq!(body["coach_loop"]["last_outcome"], "ready");
            assert_eq!(body["coach_loop"]["lessons_available"], true);
            assert_eq!(body["coach_loop"]["active_count"], 1);
            assert_eq!(body["coach_loop"]["pending_l2_count"], 1);
            assert_eq!(body["coach_loop"]["lessons"].as_array().unwrap().len(), 1);
            assert_eq!(body["coach_loop"]["pending_l2"].as_array().unwrap().len(), 1);

            assert_eq!(body["scheduled_tasks"]["count"], 1);
            assert_eq!(body["scheduled_tasks"]["enabled_count"], 1);
            assert_eq!(body["scheduled_tasks"]["items"][0]["task_id"], "t3-task-1");

            assert_eq!(body["rag_contents"]["available"], true);
            assert_eq!(body["rag_server"]["status"], "idle");
        }

        // Missing/corrupt/oversized team_gate, scheduled_tasks, and missing RAG fail closed cleanly.
        std::fs::write(daemon_dir.join("team_gate.json"), b"{corrupt").unwrap();
        std::fs::write(&t3_sched_file, b"{corrupt").unwrap();
        std::fs::remove_file(fw_dir.join("index").join("symbols.sqlite3")).unwrap();
        let fail_resp = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(fail_resp.status, 200);
        let fail_body: Value = serde_json::from_slice(&fail_resp.body).unwrap();
        assert!(fail_body["team_gate"].is_null());
        assert_eq!(fail_body["scheduled_tasks"]["items"], json!([]));
        assert!(fail_body["rag_contents"].is_null());
        assert!(fail_body["rag_server"].is_null());

        // Oversized (> 64 KiB team_gate / > 256 KiB scheduled_tasks) also fail closed.
        std::fs::write(
            daemon_dir.join("team_gate.json"),
            vec![b' '; MAX_TEAM_GATE_FILE_BYTES + 1],
        )
        .unwrap();
        std::fs::write(
            &t3_sched_file,
            vec![b' '; MAX_T3_SCHEDULES_FILE_BYTES + 1],
        )
        .unwrap();
        assert!(read_team_gate(&daemon_dir).is_none());
        assert!(read_scheduled_tasks(Some(&t3_sched_file), None).is_empty());

        let _ = std::fs::remove_dir_all(&fw_dir);
        let _ = std::fs::remove_dir_all(&skill_dir);
    }

    #[test]
    fn hardware_ram_commit_pct_populates_and_falls_back_to_used_pct() {
        const GIB_U64: u64 = 1024 * 1024 * 1024;
        let mem = crate::host::snapshot_from_bytes(64 * GIB_U64, 32 * GIB_U64);
        let commit = crate::host::commit_snapshot_from_bytes(80 * GIB_U64, 48 * GIB_U64);

        let with_commit = hardware_ram_from_samples(mem, commit);
        assert_eq!(with_commit.used_pct, Some(50.0));
        assert_eq!(with_commit.commit_used_gb, Some(48.0));
        assert_eq!(with_commit.commit_limit_gb, Some(80.0));
        assert_eq!(with_commit.commit_pct, Some(60.0));

        // When commit memory isn't separately reported, commit_pct falls back to used_pct.
        let fallback = hardware_ram_from_samples(mem, None);
        assert_eq!(fallback.used_pct, Some(50.0));
        assert_eq!(fallback.commit_used_gb, None);
        assert_eq!(fallback.commit_limit_gb, None);
        assert_eq!(fallback.commit_pct, Some(50.0));

        // When physical memory itself is unavailable, commit_pct remains None (never 0).
        let unavailable = hardware_ram_from_samples(None, None);
        assert_eq!(unavailable.commit_pct, None);
    }

    #[test]
    fn live_route_includes_colab_pacing_under_providers_and_top_level() {
        use chrono::TimeZone;
        let now = Utc.with_ymd_and_hms(2026, 12, 8, 18, 0, 0).unwrap();
        let fw_dir = crate::storage::tests::temp_root("fw-live-colab-pacing");
        let warm_dir = fw_dir.join("qwen4-colab-l4-warm");
        // Note: `default_budget_paths_in` checks `qwen4-colab-warm`, `qwen4-abliterated-colab-l4-warm`, etc.
        let warm_dir_alt = fw_dir.join("qwen4-abliterated-colab-l4-warm");
        std::fs::create_dir_all(&warm_dir).unwrap();
        std::fs::create_dir_all(&warm_dir_alt).unwrap();
        std::fs::write(
            warm_dir_alt.join("budget.json"),
            r#"{"spent": 24.5, "active": {"id": "l4", "committed_cu": 5.0}}"#,
        )
        .unwrap();

        let status = json!({"ok": true});
        let providers = json!({"claude": {"ok": true, "weekly_pct": 12.0}});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new()
            .with_fw_dir(&fw_dir)
            .with_service_prober(Arc::new(StubServiceProber));

        for path in [LEGACY_LIVE_PATH, LIVE_PATH] {
            let resp = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                now,
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            let p_colab = &body["providers"]["colab"];
            assert_eq!(p_colab["ok"], true);
            assert_eq!(p_colab["provider"], "colab");
            assert_eq!(p_colab["used_cu"], 24.5);
            assert_eq!(p_colab["active_runtimes"], 1);
            assert_eq!(p_colab["total_cu"], p_colab["remaining_cu"]);
            assert!(p_colab["used_pct"].as_f64().is_some());
            assert!(p_colab["daily_target_cu"].as_f64().is_some());
            assert!(p_colab["day_elapsed_pct"].as_f64().is_some());
            assert_eq!(body["colab"], *p_colab);
            // Existing provider entries remain untouched.
            assert_eq!(body["providers"]["claude"]["weekly_pct"], 12.0);
        }

        let _ = std::fs::remove_dir_all(&fw_dir);
    }

    #[test]
    fn live_colab_pacing_prefers_verified_colab_balance_json_over_stale_budgets() {
        use chrono::TimeZone;

        let now = Utc.with_ymd_and_hms(2026, 12, 9, 12, 30, 0).unwrap();
        let fw_dir = crate::storage::tests::temp_root("fw-live-colab-verified-bal-fw");
        let daemon_dir = crate::storage::tests::temp_root("fw-live-colab-verified-bal-daemon");
        let warm_dir = fw_dir.join("qwen4-abliterated-colab-l4-warm");
        std::fs::create_dir_all(&warm_dir).unwrap();
        // Inflated/stale cap-hit local ledger would otherwise report 2974 - 472.25 = 2501.75.
        std::fs::write(
            warm_dir.join("budget.json"),
            r#"{"spent": 472.25, "active": null}"#,
        )
        .unwrap();
        std::fs::write(
            daemon_dir.join("colab_balance.json"),
            r#"{"balance_cu": 2895.99, "as_of_utc": "2026-12-09T12:25:46Z"}"#,
        )
        .unwrap();

        let status = json!({"ok": true});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new()
            .with_fw_dir(&fw_dir)
            .with_daemon_dir(&daemon_dir)
            .with_service_prober(Arc::new(StubServiceProber));

        let resp = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        let p_colab = &body["providers"]["colab"];
        assert_eq!(p_colab["ok"], true);
        assert_eq!(p_colab["total_cu"], 2895.99);
        assert_eq!(p_colab["remaining_cu"], 2895.99);
        assert_eq!(p_colab["verified_provider_balance_cu"], 2895.99);
        assert_eq!(p_colab["balance_source"], "colab_balance_json");
        assert_eq!(p_colab["used_cu"], 78.01);

        let _ = std::fs::remove_dir_all(&fw_dir);
        let _ = std::fs::remove_dir_all(&daemon_dir);
    }

    struct StubPrBackend {
        snapshots: PrSnapshots,
    }

    impl PrSnapshotBackend for StubPrBackend {
        fn pr_snapshot(
            &self,
            _daemon_dir: Option<&Path>,
            _now: DateTime<Utc>,
            _force_refresh: bool,
        ) -> PrSnapshots {
            self.snapshots.clone()
        }
    }

    struct MockPrRunner {
        calls: std::sync::atomic::AtomicUsize,
        open_bytes: Option<Vec<u8>>,
        merged_bytes: Option<Vec<u8>>,
    }

    impl PrCommandRunner for MockPrRunner {
        fn fetch_open_prs_json(&self) -> Option<Vec<u8>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.open_bytes.clone()
        }

        fn fetch_merged_prs_json(&self) -> Option<Vec<u8>> {
            self.merged_bytes.clone()
        }
    }

    #[test]
    fn pr_snapshot_backend_handles_injected_cache_file_ttl_and_unavailable() {
        use chrono::TimeZone;
        let now = Utc.with_ymd_and_hms(2026, 12, 8, 20, 0, 0).unwrap();
        let token = BearerToken::new(TOKEN).unwrap();
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. Injected PrSnapshotBackend (valid + unavailable).
        let stub_valid = StubPrBackend {
            snapshots: PrSnapshots {
                open_prs: OpenPrsSnapshot {
                    ok: true,
                    items: vec![OpenPrItem {
                        number: 1381,
                        title: "feat(fw-daemon): native live completeness".to_owned(),
                        head_ref_name: Some("feat/fw-daemon-live-completeness".to_owned()),
                        head_ref_oid: "abcdef1234567890".to_owned(),
                        head_short: Some("abcdef1234".to_owned()),
                        mergeable: "MERGEABLE".to_owned(),
                        is_draft: true,
                        updated_at: Some("2026-12-08T20:00:00Z".to_owned()),
                        url: "https://github.com/AriJaeKim/fleet-watch/pull/1381".to_owned(),
                    }],
                    count: Some(1),
                    fetched_at: Some(now.to_rfc3339()),
                },
                merged_prs: MergedPrsSnapshot {
                    count: Some(1),
                    items: vec![MergedPrItem {
                        number: 1378,
                        title: "feat(fw-daemon): cookie auth".to_owned(),
                        merged_at: Some("2026-12-08T18:00:00Z".to_owned()),
                        head_ref_name: Some("feat/cookie-auth".to_owned()),
                        head_ref_oid: Some("4566302deadbeef".to_owned()),
                        head_short: Some("4566302dea".to_owned()),
                        url: "https://github.com/AriJaeKim/fleet-watch/pull/1378".to_owned(),
                    }],
                    status: None,
                },
            },
        };
        let services = LiveServices::new()
            .with_pr_snapshot(Arc::new(stub_valid))
            .with_service_prober(Arc::new(StubServiceProber));
        let resp = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["open_prs"]["ok"], true);
        assert_eq!(body["open_prs"]["count"], 1);
        assert_eq!(body["open_prs"]["items"][0]["number"], 1381);
        assert_eq!(body["open_prs"]["items"][0]["head_short"], "abcdef1234");
        assert_eq!(body["merged_prs"]["count"], 1);
        assert_eq!(body["merged_prs"]["items"][0]["number"], 1378);

        let stub_unavail = StubPrBackend {
            snapshots: PrSnapshots::unavailable(),
        };
        let services_unavail = LiveServices::new()
            .with_pr_snapshot(Arc::new(stub_unavail))
            .with_service_prober(Arc::new(StubServiceProber));
        let resp_unavail = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services_unavail),
            Some(&token),
            now,
        );
        assert_eq!(resp_unavail.status, 200);
        let body_unavail: Value = serde_json::from_slice(&resp_unavail.body).unwrap();
        assert_eq!(body_unavail["open_prs"]["ok"], false);
        assert_eq!(body_unavail["open_prs"]["items"], json!([]));
        assert!(body_unavail["open_prs"]["count"].is_null());
        assert!(body_unavail["open_prs"]["fetched_at"].is_null());
        assert_eq!(body_unavail["merged_prs"]["items"], json!([]));
        assert!(body_unavail["merged_prs"]["count"].is_null());

        // 2. LocalPrSnapshotBackend reading <daemon_dir>/open_prs_cache.json (+ redaction & corrupt fail-closed).
        let daemon_dir = crate::storage::tests::temp_root("fw-live-pr-cache");
        let secret = ["sk", "-ant-", "secretvalue123456"].concat();
        std::fs::write(
            daemon_dir.join("open_prs_cache.json"),
            serde_json::to_vec(&json!([
                {
                    "number": 1390,
                    "title": format!("fix leak {secret}"),
                    "headRefOid": "deadbeef00112233",
                    "mergeable": "CONFLICTING",
                    "isDraft": false,
                    "updatedAt": "2026-12-08T19:00:00Z",
                    "url": "https://github.com/AriJaeKim/fleet-watch/pull/1390"
                }
            ]))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            daemon_dir.join("merged_prs_cache.json"),
            serde_json::to_vec(&json!([
                {
                    "number": 1375,
                    "title": "chore: earlier merge",
                    "mergedAt": "2026-12-08T15:00:00Z",
                    "headRefName": "chore/earlier",
                    "headRefOid": "112233445566",
                    "url": "https://github.com/AriJaeKim/fleet-watch/pull/1375"
                }
            ]))
            .unwrap(),
        )
        .unwrap();

        let file_backend = LocalPrSnapshotBackend::cache_only();
        let cached = file_backend.pr_snapshot(Some(&daemon_dir), now, false);
        assert!(cached.open_prs.ok);
        assert_eq!(cached.open_prs.items.len(), 1);
        assert_eq!(cached.open_prs.items[0].number, 1390);
        assert_eq!(cached.open_prs.items[0].head_short.as_deref(), Some("deadbeef00"));
        assert!(!cached.open_prs.items[0].title.contains(&secret));
        assert_eq!(cached.merged_prs.count, Some(1));

        // Corrupt open_prs_cache.json fails closed.
        std::fs::write(daemon_dir.join("open_prs_cache.json"), b"{bad json").unwrap();
        let corrupt = file_backend.pr_snapshot(Some(&daemon_dir), now, false);
        assert!(!corrupt.open_prs.ok);
        assert!(corrupt.open_prs.items.is_empty());
        assert_eq!(corrupt.open_prs.count, None);

        // 3. Non-blocking 60s TTL cache with mock runner.
        let runner = Arc::new(MockPrRunner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            open_bytes: Some(
                serde_json::to_vec(&json!([
                    {
                        "number": 1400,
                        "title": "feat: cached live pr",
                        "headRefOid": "998877665544",
                        "mergeable": "MERGEABLE",
                        "isDraft": false,
                        "updatedAt": "2026-12-08T20:00:00Z",
                        "url": "https://github.com/AriJaeKim/fleet-watch/pull/1400"
                    }
                ]))
                .unwrap(),
            ),
            merged_bytes: None,
        });
        let ttl_backend = LocalPrSnapshotBackend::with_runner_and_ttl(
            Some(runner.clone()),
            Duration::from_secs(60),
        );
        // First call returns immediately (<5ms) while spawning background refresh.
        let started = Instant::now();
        let first = ttl_backend.pr_snapshot(None, now, false);
        assert!(started.elapsed() < Duration::from_millis(200));
        // Wait briefly for the in-process mock background thread to publish.
        let wait_until = Instant::now() + Duration::from_secs(2);
        let mut populated = first;
        while !populated.open_prs.ok && Instant::now() < wait_until {
            std::thread::sleep(Duration::from_millis(10));
            populated = ttl_backend.pr_snapshot(None, now, false);
        }
        assert!(populated.open_prs.ok);
        assert_eq!(populated.open_prs.items[0].number, 1400);
        // Repeated hot-path calls within 60s TTL reuse cache without re-invoking runner.
        let _ = ttl_backend.pr_snapshot(None, now, false);
        let _ = ttl_backend.pr_snapshot(None, now, false);
        assert_eq!(runner.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Failing runner fails closed with empty items and null count.
        let failing_runner = Arc::new(MockPrRunner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            open_bytes: None,
            merged_bytes: None,
        });
        let failing_backend = LocalPrSnapshotBackend::with_runner_and_ttl(
            Some(failing_runner),
            Duration::from_secs(60),
        );
        let fail_res = failing_backend.pr_snapshot(None, now, false);
        assert!(!fail_res.open_prs.ok);
        assert!(fail_res.open_prs.items.is_empty());
        assert_eq!(fail_res.open_prs.count, None);

        let _ = std::fs::remove_dir_all(&daemon_dir);
    }

    #[test]
    fn backlog_projection_reads_markdown_fail_closed_and_bounds_size() {
        let skill_dir = crate::storage::tests::temp_root("fw-live-backlog");
        let daemon_dir = skill_dir.join("daemon");
        std::fs::create_dir_all(&daemon_dir).unwrap();

        // Missing files -> structured empty projection.
        let empty = read_backlog_summary(Some(&skill_dir));
        assert_eq!(empty.count, 0);
        assert!(empty.staged_branches.is_empty());
        assert!(empty.todo_items.is_empty());

        // Valid work-queue.md -> parses To-Do section, skips Done/Dropped, tracks tags.
        std::fs::write(
            skill_dir.join("work-queue.md"),
            "# To-Do\n\
             ## Fleet Watch\n\
             - **Native Live Parity** · state: In Progress · owner: N\n\
             - **Old Completed Task** · state: Done\n\
             - Plain queued item · state: Needs Review\n\
             # Done\n\
             - **Should Not Appear** · state: To-Do\n",
        )
        .unwrap();

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new()
            .with_daemon_dir(&daemon_dir)
            .with_skill_dir(&skill_dir)
            .with_service_prober(Arc::new(StubServiceProber));

        let resp = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        let bl = &body["backlog"];
        assert_eq!(bl["staged_branches"], json!([]));
        assert_eq!(bl["count"], 2);
        assert_eq!(bl["todo_items"].as_array().unwrap().len(), 2);
        assert_eq!(bl["queue_items"], bl["todo_items"]);
        assert_eq!(bl["todo_items"][0]["title"], "Native Live Parity");
        assert_eq!(bl["todo_items"][0]["status"], "In Progress");
        assert_eq!(bl["todo_items"][0]["tag"], "Fleet Watch");
        assert_eq!(bl["todo_items"][1]["title"], "Plain queued item");
        assert_eq!(bl["todo_items"][1]["status"], "Needs Review");

        // Oversized (>128 KiB) work-queue.md fails closed to empty.
        let oversized = format!("# To-Do\n- **Big** · {}\n", "x".repeat(MAX_BACKLOG_FILE_BYTES + 64));
        std::fs::write(skill_dir.join("work-queue.md"), oversized).unwrap();
        let over_res = read_backlog_summary(Some(&skill_dir));
        assert_eq!(over_res.count, 0);
        assert!(over_res.todo_items.is_empty());

        // Redirected/symlinked directory fails closed.
        let outside = crate::storage::tests::temp_root("fw-live-backlog-outside");
        std::fs::write(outside.join("active-queue.md"), "- **Leaked** · state: To-Do\n").unwrap();
        let link_dir = skill_dir.join("linked-skill");
        if crate::storage::tests::create_dir_redirect(&link_dir, &outside).is_ok() {
            let redir = read_backlog_summary(Some(&link_dir));
            assert_eq!(redir.count, 0);
            assert!(redir.todo_items.is_empty());
            crate::storage::tests::remove_dir_redirect(&link_dir);
        }

        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&skill_dir);
    }

    #[test]
    fn scan_installed_skills_extracts_frontmatter_deduplicates_sorts_and_fails_closed() {
        let root = crate::storage::tests::temp_root("fw-live-skills");
        let dir1 = root.join("dir1");
        let dir2 = root.join("dir2");
        let outside = crate::storage::tests::temp_root("fw-live-skills-outside");
        std::fs::create_dir_all(dir1.join("zebra-skill")).unwrap();
        std::fs::create_dir_all(dir1.join("alpha-skill")).unwrap();
        std::fs::create_dir_all(dir1.join("oversized-skill")).unwrap();
        std::fs::create_dir_all(dir2.join("alpha-skill")).unwrap();
        std::fs::create_dir_all(dir2.join("beta-fallback")).unwrap();
        std::fs::create_dir_all(outside.join("linked")).unwrap();

        std::fs::write(
            dir1.join("zebra-skill").join("SKILL.md"),
            "---\nname: zebra\ndescription: \"Last alphabetically\"\n---\nBody\n",
        )
        .unwrap();
        std::fs::write(
            dir1.join("alpha-skill").join("SKILL.md"),
            "---\nname: alpha\ndescription: First dir wins on dedup\n---\nBody\n",
        )
        .unwrap();
        std::fs::write(
            dir2.join("alpha-skill").join("SKILL.md"),
            "---\nname: alpha\ndescription: Duplicate should be ignored\n---\nBody\n",
        )
        .unwrap();
        std::fs::write(
            dir2.join("beta-fallback").join("SKILL.md"),
            "# Beta Heading\nFirst body line fallback.\n",
        )
        .unwrap();
        // > 16 KiB SKILL.md must be rejected fail-closed.
        std::fs::write(
            dir1.join("oversized-skill").join("SKILL.md"),
            format!("---\nname: oversized\ndescription: {}\n---\n", "x".repeat(MAX_SKILL_MD_BYTES + 64)),
        )
        .unwrap();
        std::fs::write(
            outside.join("linked").join("SKILL.md"),
            "---\nname: escaped\ndescription: Must not follow junction\n---\n",
        )
        .unwrap();
        let link_dir = dir1.join("linked-skill");
        let redirected = crate::storage::tests::create_dir_redirect(&link_dir, &outside.join("linked")).is_ok();

        let items = scan_installed_skills(&[dir1.clone(), dir2.clone(), root.join("missing")]);
        assert_eq!(items.len(), 3, "items={items:?}");
        assert_eq!(items[0], json!({"name": "alpha", "desc": "First dir wins on dedup"}));
        assert_eq!(items[1], json!({"name": "beta-fallback", "desc": "Beta Heading"}));
        assert_eq!(items[2], json!({"name": "zebra", "desc": "Last alphabetically"}));

        // Live endpoint projects skills from LiveServices.skills_dirs.
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new()
            .with_skills_dirs(vec![dir1.clone(), dir2.clone()])
            .with_service_prober(Arc::new(StubServiceProber));
        let resp = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["skills"], Value::Array(items));

        if redirected {
            crate::storage::tests::remove_dir_redirect(&link_dir);
        }
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&root);
    }

    struct StubRagProbe(Option<RagSqliteStats>);

    impl RagSqliteProbeRunner for StubRagProbe {
        fn probe_sqlite(&self, _db_path: &Path) -> Option<RagSqliteStats> {
            self.0.clone()
        }
    }

    #[test]
    fn local_rag_backend_caches_sqlite_stats_non_blocking_and_fails_closed() {
        let dir = crate::storage::tests::temp_root("fw-live-rag-stats");
        let db = dir.join("symbols.sqlite3");
        std::fs::write(&db, b"sqlite-placeholder-bytes").unwrap();

        let stub = StubRagProbe(Some(RagSqliteStats {
            files_indexed: Some(42),
            chunks: Some(310),
            vectors: Some(128),
            sources: vec![json!({"name": "fleet-watch", "files": 42, "chunks": 310})],
            files: vec![json!({"path": "rust/crates/fw-daemon/src/live_routes.rs", "source": "fleet-watch", "language": "rust", "chunks": 18})],
            files_truncated: false,
            languages: BTreeMap::from([("rust".to_owned(), 30), ("python".to_owned(), 12)]),
        }));
        let backend = LocalRagBackend::with_prober_and_ttl(
            &db,
            Some(Arc::new(stub)),
            Duration::from_secs(60),
        );

        // First call triggers background probe non-blockingly; wait briefly for cached result.
        let mut report = backend.contents(false);
        for _ in 0..40 {
            if report.total_files.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
            report = backend.contents(false);
        }
        assert!(report.available);
        assert_eq!(report.total_files, Some(42));
        assert_eq!(report.total_chunks, Some(310));
        assert_eq!(report.vectors, Some(128));
        assert_eq!(report.languages.as_ref().and_then(|m| m.get("rust")), Some(&30));

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new()
            .with_rag(Arc::new(backend))
            .with_service_prober(Arc::new(StubServiceProber));
        let resp = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["rag"]["healthy"], true);
        assert_eq!(body["rag"]["on_disk_bytes"], 24);
        assert_eq!(body["rag"]["files_indexed"], 42);
        assert_eq!(body["rag"]["chunks"], 310);
        assert_eq!(body["rag"]["vectors"], 128);
        assert_eq!(body["rag"]["languages"]["rust"], 30);
        assert_eq!(body["rag"]["sources"][0]["name"], "fleet-watch");

        // When NativeSqliteRagProber runs on a non-SQLite file, it fails closed without panicking.
        assert!(NativeSqliteRagProber.probe_sqlite(&db).is_none());
        assert!(PythonSqliteRagProber.probe_sqlite(&db).is_none());

        // Real SQLite database via native in-process rusqlite read-only probe returns accurate counts.
        let real_db = dir.join("real_symbols.sqlite3");
        {
            let conn = rusqlite::Connection::open(&real_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE files(repo TEXT, file TEXT, language TEXT);
                 CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT);
                 INSERT INTO files VALUES ('fw', 'a.rs', 'rust'), ('fw', 'b.py', 'python');
                 INSERT INTO symbols VALUES (1, 'fw', 'a.rs', 'main'), (2, 'fw', 'a.rs', 'run'), (3, 'fw', 'b.py', 'cli');",
            )
            .unwrap();
        }
        let real_stats = NativeSqliteRagProber
            .probe_sqlite(&real_db)
            .expect("native rusqlite read-only probe must succeed on valid symbols db");
        assert_eq!(real_stats.files_indexed, Some(2));
        assert_eq!(real_stats.chunks, Some(3));
        assert_eq!(real_stats.vectors, None);
        assert_eq!(real_stats.languages.get("rust"), Some(&1));
        assert_eq!(real_stats.languages.get("python"), Some(&1));
        assert_eq!(
            real_stats.sources,
            vec![json!({"name": "fw", "files": 2, "chunks": 3})]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tailscale_peer_local_llms_probing_respects_toggle_online_and_cgnat_filters() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        // Bind an ephemeral loopback listener to simulate a reachable local LLM port,
        // and reserve + drop a second port to simulate an unreachable port.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral listener");
        let open_port = listener.local_addr().unwrap().port();
        let closed_port = {
            let tmp = TcpListener::bind("127.0.0.1:0").expect("bind temp listener");
            tmp.local_addr().unwrap().port()
        };

        let sample = br#"{
            "Self": {
                "HostName": "self-node",
                "OS": "windows",
                "Online": true,
                "TailscaleIPs": ["100.64.0.10"]
            },
            "Peer": {
                "peer-online": {
                    "HostName": "peer-online",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["100.100.1.25"]
                },
                "peer-offline": {
                    "HostName": "peer-offline",
                    "OS": "linux",
                    "Online": false,
                    "TailscaleIPs": ["100.64.0.99"]
                },
                "peer-non-tailscale": {
                    "HostName": "peer-non-tailscale",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["192.168.1.50", "127.0.0.1"]
                }
            }
        }"#;

        let share_flag = Arc::new(AtomicBool::new(true));
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let ports = vec![
            LocalLlmPortSpec {
                kind: "ollama",
                port: open_port,
            },
            LocalLlmPortSpec {
                kind: "bonsai",
                port: closed_port,
            },
        ];

        let backend = TailscalePeersBackend::with_full_probe_config(
            TAILSCALE_CACHE_TTL,
            Arc::new({
                let payload = sample.to_vec();
                move || Some(payload.clone())
            }),
            Arc::new({
                let flag = Arc::clone(&share_flag);
                move || flag.load(Ordering::SeqCst)
            }),
            ports,
            Arc::new({
                let calls = Arc::clone(&probe_calls);
                move |ip, port| {
                    // Only valid CGNAT IPs should ever reach the probe.
                    assert!(is_tailscale_cgnat_ipv4(ip), "unexpected non-CGNAT ip {ip}");
                    calls.fetch_add(1, Ordering::SeqCst);
                    default_local_llm_tcp_probe("127.0.0.1", port)
                }
            }),
        );

        assert!(backend.list_peers().is_empty());
        let deadline = Instant::now() + Duration::from_secs(2);
        let nodes = loop {
            let cur = backend.list_peers();
            if !cur.is_empty() || Instant::now() >= deadline {
                break cur;
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(nodes.len(), 4);
        // Only the 2 online CGNAT nodes (self-node + peer-online) * 2 ports = 4 probe calls.
        assert_eq!(probe_calls.load(Ordering::SeqCst), 4);

        let peer_online = nodes.iter().find(|n| n.hostname == "peer-online").unwrap();
        assert_eq!(peer_online.local_llms.len(), 1);
        assert_eq!(peer_online.local_llms[0].kind, "ollama");
        assert_eq!(peer_online.local_llms[0].port, open_port);
        assert_eq!(
            peer_online.local_llms[0].endpoint,
            format!("http://{}:{open_port}", "100.100.1.25")
        );
        assert!(peer_online.local_llms[0].reachable);

        let peer_offline = nodes.iter().find(|n| n.hostname == "peer-offline").unwrap();
        assert!(peer_offline.local_llms.is_empty());
        let peer_non_ts = nodes
            .iter()
            .find(|n| n.hostname == "peer-non-tailscale")
            .unwrap();
        assert!(peer_non_ts.local_llms.is_empty());

        // Flipping share_tailscale_local_llms to false immediately strips local_llms
        // and a fresh backend with false skips TCP probing entirely.
        share_flag.store(false, Ordering::SeqCst);
        let stripped = backend.list_peers();
        assert!(stripped.iter().all(|n| n.local_llms.is_empty()));

        let disabled_calls = Arc::new(AtomicUsize::new(0));
        let disabled_backend = TailscalePeersBackend::with_full_probe_config(
            TAILSCALE_CACHE_TTL,
            Arc::new({
                let payload = sample.to_vec();
                move || Some(payload.clone())
            }),
            Arc::new(|| false),
            DEFAULT_LOCAL_LLM_PORTS.to_vec(),
            Arc::new({
                let calls = Arc::clone(&disabled_calls);
                move |_, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    true
                }
            }),
        );
        let _ = disabled_backend.list_peers();
        let deadline = Instant::now() + Duration::from_secs(2);
        let disabled_nodes = loop {
            let cur = disabled_backend.list_peers();
            if !cur.is_empty() || Instant::now() >= deadline {
                break cur;
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(disabled_nodes.len(), 4);
        assert_eq!(disabled_calls.load(Ordering::SeqCst), 0);
        assert!(disabled_nodes.iter().all(|n| n.local_llms.is_empty()));
        drop(listener);
    }

    #[test]
    fn fleet_peers_route_exposes_share_toggle_and_enforces_auth_and_methods() {
        let root = crate::storage::tests::temp_root("fw-fleet-peers-route");
        let store = ToggleStore::new(&root);
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let peer = FleetPeer {
            host: "peer-a".into(),
            hostname: "peer-a".into(),
            dns: None,
            dns_name: None,
            os: "linux".into(),
            online: true,
            ip: Some("100.64.0.20".into()),
            tailscale_ips: vec!["100.64.0.20".into()],
            last_seen: None,
            is_self: false,
            local_llms: vec![PeerLocalLlm {
                kind: "ollama".into(),
                port: 11434,
                endpoint: format!("http://{}:11434", "100.64.0.20"),
                reachable: true,
            }],
        };
        let services = LiveServices::new().with_fleet_peers(Arc::new(StubFleetPeers(vec![peer])));

        for path in [FLEET_PEERS_PATH, LEGACY_FLEET_PEERS_PATH] {
            let unauth = crate::http::route_with_toggles_and_live(
                &http_get(path, ""),
                &snap,
                Some(&store),
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(unauth.status, 401);

            let ok_get = crate::http::route_with_toggles_and_live(
                &http_get(path, &auth_hdr()),
                &snap,
                Some(&store),
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(ok_get.status, 200);
            let body: Value = serde_json::from_slice(&ok_get.body).unwrap();
            assert_eq!(body["ok"], true);
            assert_eq!(body["share_tailscale_local_llms"], true);
            assert_eq!(body["nodes"][0]["local_llms"][0]["kind"], "ollama");
            assert_eq!(body["peers"][0]["local_llms"][0]["port"], 11434);
        }

        store
            .apply_patch(
                &crate::toggles::TogglePatch {
                    share_tailscale_local_llms: Some(false),
                    ..Default::default()
                },
                100,
            )
            .unwrap();
        let disabled_get = crate::http::route_with_toggles_and_live(
            &http_get(FLEET_PEERS_PATH, &auth_hdr()),
            &snap,
            Some(&store),
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(disabled_get.status, 200);
        let disabled_body: Value = serde_json::from_slice(&disabled_get.body).unwrap();
        assert_eq!(disabled_body["share_tailscale_local_llms"], false);
        assert_eq!(disabled_body["fleet_sharing"]["local_llms"], false);
        assert_eq!(disabled_body["nodes"][0]["local_llms"], json!([]));
        assert_eq!(disabled_body["peers"][0]["local_llms"], json!([]));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn per_peer_local_llms_override_disables_probing_for_single_peer_only() {
        use crate::toggles::PeerSharingOverrides;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let sample = br#"{
            "Self": {
                "HostName": "self-node",
                "DNSName": "self-node.tailnet.ts.net.",
                "OS": "windows",
                "Online": true,
                "TailscaleIPs": ["100.64.0.1"]
            },
            "Peer": {
                "nodekey:1": {
                    "HostName": "peer-enabled",
                    "DNSName": "peer-enabled.tailnet.ts.net.",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["100.100.1.25"]
                },
                "nodekey:2": {
                    "HostName": "peer-disabled",
                    "DNSName": "peer-disabled.tailnet.ts.net.",
                    "OS": "macos",
                    "Online": true,
                    "TailscaleIPs": ["100.100.1.26"]
                }
            }
        }"#;

        let mut sharing = FleetSharingConfig::default();
        sharing.peers.insert(
            "peer-disabled.tailnet.ts.net".into(),
            PeerSharingOverrides {
                local_llms: Some(false),
                ..Default::default()
            },
        );
        let probed_ips: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let backend = TailscalePeersBackend::with_fleet_sharing_probe_config(
            TAILSCALE_CACHE_TTL,
            Arc::new(move || Some(sample.to_vec())),
            Arc::new(move || sharing.clone()),
            vec![LocalLlmPortSpec {
                kind: "ollama",
                port: 11434,
            }],
            Arc::new({
                let ips = Arc::clone(&probed_ips);
                let calls = Arc::clone(&probe_calls);
                move |ip, _port| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    ips.lock().unwrap().push(ip.to_owned());
                    true
                }
            }),
        );

        let _ = backend.list_peers();
        let deadline = Instant::now() + Duration::from_secs(2);
        let nodes = loop {
            let cur = backend.list_peers();
            if !cur.is_empty() || Instant::now() >= deadline {
                break cur;
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(nodes.len(), 3);
        // Only self-node (100.64.0.1) and peer-enabled (100.100.1.25) are probed;
        // peer-disabled (100.100.1.26) is skipped completely.
        assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
        let ips = probed_ips.lock().unwrap().clone();
        assert!(ips.contains(&"100.64.0.1".to_owned()));
        assert!(ips.contains(&"100.100.1.25".to_owned()));
        assert!(!ips.contains(&"100.100.1.26".to_owned()));

        let enabled_node = nodes.iter().find(|n| n.hostname == "peer-enabled").unwrap();
        assert_eq!(enabled_node.local_llms.len(), 1);
        let disabled_node = nodes.iter().find(|n| n.hostname == "peer-disabled").unwrap();
        assert!(disabled_node.local_llms.is_empty());

        // Also verify GET /api/fleet/peers projects fleet_sharing and filters per-peer local_llms.
        let root = crate::storage::tests::temp_root("fw-fleet-peers-per-peer");
        let store = ToggleStore::new(&root);
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let peer_a = FleetPeer {
            host: "peer-enabled".into(),
            hostname: "peer-enabled".into(),
            dns: Some("peer-enabled.tailnet.ts.net".into()),
            dns_name: Some("peer-enabled.tailnet.ts.net".into()),
            os: "linux".into(),
            online: true,
            ip: Some("100.100.1.25".into()),
            tailscale_ips: vec!["100.100.1.25".into()],
            last_seen: None,
            is_self: false,
            local_llms: vec![PeerLocalLlm {
                kind: "ollama".into(),
                port: 11434,
                endpoint: format!("http://{}:11434", "100.100.1.25"),
                reachable: true,
            }],
        };
        let peer_b = FleetPeer {
            host: "peer-disabled".into(),
            hostname: "peer-disabled".into(),
            dns: Some("peer-disabled.tailnet.ts.net".into()),
            dns_name: Some("peer-disabled.tailnet.ts.net".into()),
            os: "macos".into(),
            online: true,
            ip: Some("100.100.1.26".into()),
            tailscale_ips: vec!["100.100.1.26".into()],
            last_seen: None,
            is_self: false,
            local_llms: vec![PeerLocalLlm {
                kind: "ollama".into(),
                port: 11434,
                endpoint: format!("http://{}:11434", "100.100.1.26"),
                reachable: true,
            }],
        };
        let services =
            LiveServices::new().with_fleet_peers(Arc::new(StubFleetPeers(vec![peer_a, peer_b])));

        let patch_req = crate::toggles::TogglePatch {
            fleet_sharing: Some(crate::toggles::FleetSharingPatch {
                peers: Some(BTreeMap::from([(
                    "peer-disabled.tailnet.ts.net".into(),
                    Some(crate::toggles::PeerSharingOverridesPatch {
                        local_llms: Some(Some(false)),
                        ..Default::default()
                    }),
                )])),
                ..Default::default()
            }),
            ..Default::default()
        };
        store.apply_patch(&patch_req, 200).unwrap();

        let resp = crate::http::route_with_toggles_and_live(
            &http_get(LEGACY_FLEET_PEERS_PATH, &auth_hdr()),
            &snap,
            Some(&store),
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(
            body["fleet_sharing"]["peers"]["peer-disabled.tailnet.ts.net"]["local_llms"],
            false
        );
        assert_eq!(body["nodes"][0]["local_llms"].as_array().unwrap().len(), 1);
        assert_eq!(body["nodes"][1]["local_llms"], json!([]));

        let _ = std::fs::remove_dir_all(&root);
    }

    fn create_sqlite_fixture(db_path: &Path, sql: &str) -> bool {
        let exe = if cfg!(windows) { "python" } else { "python3" };
        let script = r#"import sqlite3, sys
from pathlib import Path
p = Path(sys.argv[1])
p.parent.mkdir(parents=True, exist_ok=True)
con = sqlite3.connect(str(p))
try:
    con.executescript(sys.argv[2])
    con.commit()
finally:
    con.close()"#;
        let Ok(out) = Command::new(exe)
            .args(["-I", "-X", "utf8", "-c", script])
            .arg(db_path.as_os_str())
            .arg(sql)
            .output()
        else {
            return false;
        };
        out.status.success()
    }

    #[test]
    fn coach_activity_requires_recent_success_and_configuration() {
        let now = Utc::now();
        let ts = now.timestamp();
        let mut tick = json!({"outcome":"success","attempt_at":ts,"last_success_at":ts});
        assert_eq!(coach_tick_state(&tick, now, true), "active");
        assert_eq!(coach_tick_state(&tick, now, false), "idle");
        tick["attempt_at"] = json!(ts as f64 - COACH_TICK_STALE_SECS);
        assert_eq!(coach_tick_state(&tick, now, true), "stale");
        tick["attempt_at"] = json!(ts);
        tick["last_success_at"] = Value::Null;
        assert_eq!(coach_tick_state(&tick, now, true), "stale");
        tick["outcome"] = json!("off");
        assert_eq!(coach_tick_state(&tick, now, true), "off");
    }

    #[test]
    fn manual_tick_requires_auth_and_never_promotes_pending_lessons() {
        let root = crate::storage::tests::temp_root("coach-tick");
        let db_path = root.join("lessons.sqlite3");
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute_batch(r#"CREATE TABLE events(id INTEGER PRIMARY KEY, lesson_id, seq, kind, actor, payload, created_at);
            INSERT INTO events VALUES
            (1,'L000001',1,'proposed','N','{"category":"build","claim":"Review changes"}',1.0),
            (2,'L000001',2,'verified','TC','{}',2.0),
            (3,'L000001',3,'l2_pending','coach','{}',3.0);"#).unwrap();
        let services = LiveServices::new()
            .with_fw_dir(&root)
            .with_daemon_dir(&root);
        let token = BearerToken::new(TOKEN).unwrap();
        let now = Utc::now();
        let send = |req: Vec<u8>| {
            crate::http::route_with_toggles_and_live(
                &req,
                &Snapshot {
                    status: &json!({}),
                    providers: &json!({}),
                },
                None,
                Some(&services),
                Some(&token),
                now,
            )
        };
        let path = "/api/coach/tick";
        let file = root.join("coach_tick.json");
        assert_eq!(send(http_post(path, b"{}", "")).status, 401);
        assert_eq!(send(http_get(path, &auth_hdr())).status, 405);
        assert_eq!(
            send(http_post(path, br#"{"approve":true}"#, &auth_hdr())).status,
            400
        );
        assert!(!file.exists());
        assert_eq!(send(http_post(path, b"{}", &auth_hdr())).status, 200);
        let tick = read_coach_tick(&root);
        assert_eq!(tick["pending_l2_count"], 1);
        assert_eq!(tick["attempt_at"], now.timestamp());
        assert_eq!(coach_tick_state(&tick, now, true), "manual");
        assert_eq!(
            db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        db.execute_batch("ALTER TABLE events RENAME TO unavailable")
            .unwrap();
        assert_eq!(
            send(http_post("/v1/coach/tick", b"{}", &auth_hdr())).status,
            503
        );
        let failed = read_coach_tick(&root);
        assert_eq!(failed["outcome"], "error");
        assert!(failed["pending_l2_count"].is_null());
        assert_eq!(failed["last_success_at"], tick["last_success_at"]);
    }

    #[test]
    fn live_route_projects_coach_loop_from_sqlite_store_and_fails_closed() {
        let fw_dir = crate::storage::tests::temp_root("fw-live-coach-sqlite");
        let db_path = fw_dir.join("lessons").join("lessons.sqlite3");
        let sql = r#"
CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    lesson_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at REAL NOT NULL,
    UNIQUE (lesson_id, seq)
);
INSERT INTO events (lesson_id, seq, kind, actor, payload, created_at) VALUES
('L000001', 1, 'proposed', 'N', '{"category":"tool-op","claim":"Keep active lesson claim concise","nodes":["n1"]}', 1.0),
('L000001', 2, 'verified', 'TC', '{"verdict":{"note":"verified"}}', 2.0),
('L000001', 3, 'active', 'coach', '{"pruned":[]}', 3.0),
('L000002', 1, 'proposed', 'N', '{"category":"safety","claim":"Require operator signoff for L2"}', 4.0),
('L000002', 2, 'verified', 'TC', '{"verdict":{"note":"l2"}}', 5.0),
('L000002', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 6.0),
('L000003', 1, 'proposed', 'N', '{"category":"build","claim":"Use locked cargo builds"}', 7.0),
('L000003', 2, 'verified', 'TC', '{"verdict":{"note":"ok"}}', 8.0),
('L000003', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 9.0),
('L000003', 4, 'approved', 'operator', '{}', 10.0);
"#;
        if create_sqlite_fixture(&db_path, sql) {
            let (status, providers) = (json!({"ok": true}), json!({}));
            let snap = Snapshot {
                status: &status,
                providers: &providers,
            };
            let tok = BearerToken::new(TOKEN).unwrap();
            let services = LiveServices::new().with_fw_dir(&fw_dir);
            let resp = crate::http::route_with_toggles_and_live(
                &http_get(LIVE_PATH, &auth_hdr()),
                &snap,
                None,
                Some(&services),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["coach_loop"]["lessons_available"], true);
            assert_eq!(body["coach_loop"]["active_count"], 1);
            assert_eq!(body["coach_loop"]["approved_count"], 1);
            assert_eq!(body["coach_loop"]["pending_l2_count"], 1);
            assert_eq!(body["coach_loop"]["lessons"].as_array().unwrap().len(), 2);
            assert_eq!(body["coach_loop"]["pending_l2"].as_array().unwrap().len(), 1);
            assert_eq!(body["coach_loop"]["pending_l2"][0]["id"], "L000002");
        }

        // Missing lessons.sqlite3 fails closed cleanly (never fake zeros).
        let empty_fw = crate::storage::tests::temp_root("fw-live-coach-missing");
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap_missing = Snapshot {
            status: &status,
            providers: &providers,
        };
        let tok_missing = BearerToken::new(TOKEN).unwrap();
        let resp_missing = crate::http::route_with_toggles_and_live(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap_missing,
            None,
            Some(&LiveServices::new().with_fw_dir(&empty_fw)),
            Some(&tok_missing),
            Utc::now(),
        );
        assert_eq!(resp_missing.status, 200);
        let missing_body: Value = serde_json::from_slice(&resp_missing.body).unwrap();
        assert_eq!(missing_body["coach_loop"]["lessons_available"], false);
        assert!(missing_body["coach_loop"]["active_count"].is_null());
        assert!(missing_body["coach_loop"]["pending_l2_count"].is_null());

        let _ = std::fs::remove_dir_all(&fw_dir);
        let _ = std::fs::remove_dir_all(&empty_fw);
    }

    #[test]
    fn live_route_includes_33_plus_live_lessons_without_truncation() {
        assert_eq!(MAX_COACH_LIVE_LESSONS, 100);
        let fw_dir = crate::storage::tests::temp_root("fw-live-coach-cap");
        let db_path = fw_dir.join("lessons").join("lessons.sqlite3");
        let mut sql = String::from(
            "CREATE TABLE events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                lesson_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                kind TEXT NOT NULL,
                actor TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_at REAL NOT NULL,
                UNIQUE (lesson_id, seq)
            );\n",
        );
        for i in 1..=5 {
            let lid = format!("L{i:06}");
            sql.push_str(&format!(
                "INSERT INTO events (lesson_id, seq, kind, actor, payload, created_at) VALUES
                ('{lid}', 1, 'proposed', 'N', '{{\"category\":\"tool-op\",\"claim\":\"Active L3 lesson {i}\"}}', {i}.0),
                ('{lid}', 2, 'verified', 'TC', '{{}}', {i}.1),
                ('{lid}', 3, 'active', 'coach', '{{}}', {i}.2);\n"
            ));
        }
        for i in 6..=33 {
            let lid = format!("L{i:06}");
            sql.push_str(&format!(
                "INSERT INTO events (lesson_id, seq, kind, actor, payload, created_at) VALUES
                ('{lid}', 1, 'proposed', 'N', '{{\"category\":\"safety\",\"claim\":\"Approved L2 lesson {i}\"}}', {i}.0),
                ('{lid}', 2, 'verified', 'TC', '{{}}', {i}.1),
                ('{lid}', 3, 'l2_pending', 'coach', '{{}}', {i}.2),
                ('{lid}', 4, 'approved', 'operator', '{{}}', {i}.3);\n"
            ));
        }
        if create_sqlite_fixture(&db_path, &sql) {
            let (status, providers) = (json!({"ok": true}), json!({}));
            let snap = Snapshot {
                status: &status,
                providers: &providers,
            };
            let tok = BearerToken::new(TOKEN).unwrap();
            let services = LiveServices::new().with_fw_dir(&fw_dir);
            let resp = crate::http::route_with_toggles_and_live(
                &http_get(LIVE_PATH, &auth_hdr()),
                &snap,
                None,
                Some(&services),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["coach_loop"]["lessons_available"], true);
            assert_eq!(body["coach_loop"]["active_count"], 5);
            assert_eq!(body["coach_loop"]["approved_count"], 28);
            assert_eq!(
                body["coach_loop"]["lessons"].as_array().unwrap().len(),
                33,
                "all 5 L3 + 28 L2 live lessons must be returned without truncation at 30"
            );
        }
        let _ = std::fs::remove_dir_all(&fw_dir);
    }

    #[test]
    fn rag_rebuild_authenticates_and_replaces_only_search_rows() {
        const URL: &str = "/v1/rag/rebuild";
        const TEST_TIMEOUT: Duration = Duration::from_secs(5);
        const POLL_INTERVAL: Duration = Duration::from_millis(10);
        let root = crate::storage::tests::temp_root("rag-rebuild");
        let path = root.join("symbols.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE symbols(id INTEGER PRIMARY KEY,name_words,alias_words,signature,decorators,doc_summary,file);
            INSERT INTO symbols VALUES(42,'needle','alias','fn','attr','summary','example.rs');
            CREATE VIRTUAL TABLE symbols_fts USING fts5(name,signature,doc_summary,path);
            INSERT INTO symbols_fts(name) VALUES('obsolete');").unwrap();
        let services = LiveServices::new().with_rag(Arc::new(LocalRagBackend::new(&path)));
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let route = |raw: Vec<u8>| {
            route_with_live_services(&raw, &snap, Some(&services), Some(&token), Utc::now())
        };
        assert_eq!(route(http_post(URL, b"{}", "")).status, 401);
        assert_eq!(
            route(http_post(URL, br#"{"path":"other"}"#, &auth_hdr())).status,
            400
        );
        let status = || {
            let resp = route(http_get("/api/rag/rebuild", &auth_hdr()));
            assert_eq!(resp.status, 200);
            serde_json::from_slice::<Value>(&resp.body).unwrap()
        };
        assert_eq!(status()["state"], "idle");
        let run = || {
            let resp = route(http_post(URL, b"{}", &auth_hdr()));
            assert_eq!(resp.status, 200);
            assert_eq!(
                serde_json::from_slice::<Value>(&resp.body).unwrap()["state"],
                "running"
            );
            let start = Instant::now();
            loop {
                let current = status();
                if current["state"] != "running" {
                    break current;
                }
                assert!(start.elapsed() < TEST_TIMEOUT);
                std::thread::sleep(POLL_INTERVAL);
            }
        };
        let result = run();
        assert_eq!(result["state"], "complete", "{result}");
        assert_eq!(result["symbols"], 1);
        let hits = || {
            db.query_row(
                "SELECT rowid FROM symbols_fts WHERE symbols_fts MATCH 'alias'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(hits(), 42);
        db.execute("DELETE FROM symbols", []).unwrap();
        assert_eq!(run()["error"], "empty_symbol_inventory");
        assert_eq!(hits(), 42, "failed rebuild rolls back");
    }

    #[test]
    fn rag_collections_authenticates_and_persists_project_settings() {
        let fw_dir = crate::storage::tests::temp_root("fw-vector-route");
        let services = LiveServices::new().with_fw_dir(&fw_dir);
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };
        let token = BearerToken::new(TOKEN).unwrap();
        let route = |raw: Vec<u8>| {
            route_with_live_services(&raw, &snap, Some(&services), Some(&token), Utc::now())
        };
        let path = "/v1/rag/collections";
        let body = br#"{"action":"configure","collection":{"key":{"domain":"docs","project_id":"demo","id":"adr"},"name":"Design","enabled":true}}"#;
        assert_eq!(route(http_post(path, body, "")).status, 401);
        assert_eq!(route(http_post(path, body, &auth_hdr())).status, 200);
        let response = route(http_get("/api/rag/collections", &auth_hdr()));
        assert_eq!(response.status, 200);
        let data: Value = serde_json::from_slice(&response.body).unwrap();
        assert!(data["collections"].as_array().unwrap().iter().any(|row| {
            row["project_id"] == "demo" && row["id"] == "adr" && row["name"] == "Design"
                && row["enabled"] == true && row["vectors"].is_null()
        }));
    }

    #[test]
    fn live_route_projects_rag_vector_collections_from_sqlite_files() {
        struct NoVecStubRag;
        impl RagBackend for NoVecStubRag {
            fn contents(&self, _force_refresh: bool) -> RagContentsReport {
                RagContentsReport {
                    available: true,
                    index_path: Some("symbols.sqlite3".into()),
                    size_bytes: Some(128),
                    db_bytes: None,
                    wal_bytes: None,
                    total_files: Some(10),
                    total_chunks: Some(50),
                    vectors: None,
                    updated_at: Some("2026-01-01T00:00:00Z".into()),
                    sources: Vec::new(),
                    collections: Vec::new(),
                    files: Vec::new(),
                    files_truncated: false,
                    languages: None,
                    backend: Some("stub".into()),
                }
            }
            fn probe(&self, terms: &[String]) -> RagProbeReport {
                RagProbeReport::unavailable(terms.to_vec())
            }
        }

        let fw_dir = crate::storage::tests::temp_root("fw-live-rag-vectors");
        let lessons_vec = fw_dir.join("index").join("vectors").join("lessons.vectors.sqlite3");
        let symbols_vec = fw_dir.join("index").join("vectors").join("symbols.vectors.sqlite3");
        let sql_lessons = r#"
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO meta VALUES ('model_id','org/test-model'),('dimensions','384');
CREATE TABLE vectors(scope TEXT NOT NULL, digest TEXT NOT NULL, vec BLOB NOT NULL, PRIMARY KEY(scope, digest));
INSERT INTO vectors VALUES ('a', '1', X'00'), ('a', '2', X'01');
"#;
        let sql_symbols = r#"
CREATE TABLE vectors(scope TEXT NOT NULL, digest TEXT NOT NULL, vec BLOB NOT NULL, PRIMARY KEY(scope, digest));
INSERT INTO vectors VALUES ('s', '1', X'00'), ('s', '2', X'01'), ('s', '3', X'02');
"#;
        if create_sqlite_fixture(&lessons_vec, sql_lessons)
            && create_sqlite_fixture(&symbols_vec, sql_symbols)
        {
            let (status, providers) = (json!({"ok": true}), json!({}));
            let snap = Snapshot {
                status: &status,
                providers: &providers,
            };
            let tok = BearerToken::new(TOKEN).unwrap();
            let services = LiveServices::new()
                .with_fw_dir(&fw_dir)
                .with_rag(Arc::new(NoVecStubRag));
            let resp = crate::http::route_with_toggles_and_live(
                &http_get(LIVE_PATH, &auth_hdr()),
                &snap,
                None,
                Some(&services),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["rag"]["vectors"], 5);
            let cols = body["rag"]["vector_collections"].as_array().unwrap();
            assert_eq!(cols.len(), 2);
            assert_eq!(cols[0]["name"], "lessons");
            assert_eq!(cols[0]["vectors"], 2);
            assert_eq!(cols[0]["model"], "org/test-model");
            assert_eq!(cols[0]["dimensions"], 384);
            assert!(cols[1]["model"].is_null() && cols[1]["dimensions"].is_null());
            assert!(cols[0]["on_disk_bytes"].as_u64().unwrap() > 0);
            assert!(cols[0]["updated_at"].is_string());
            assert_eq!(cols[1]["name"], "symbols");
            assert_eq!(cols[1]["vectors"], 3);

            let refresh = crate::http::route_with_toggles_and_live(
                &http_get("/api/rag/contents?refresh=1", &auth_hdr()),
                &snap,
                None,
                Some(&services),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(refresh.status, 200);
            let contents: Value = serde_json::from_slice(&refresh.body).unwrap();
            assert_eq!(contents["vectors"], 5);
            assert_eq!(contents["collections"], body["rag"]["vector_collections"]);
        }

        let _ = std::fs::remove_dir_all(&fw_dir);
    }

    #[test]
    fn live_route_projects_worktrees_and_redacted_collab_tail() {
        let root = crate::storage::tests::temp_root("fw-live-wt-collab");
        let wt_root = root.join("wt");
        std::fs::create_dir_all(&wt_root).unwrap();
        for i in 0..27 {
            let wt = wt_root.join(format!("feature-{i:02}"));
            std::fs::create_dir_all(&wt).unwrap();
            std::fs::write(
                wt.join(".git"),
                format!("gitdir: /tmp/demo-repo/.git/worktrees/feature-{i:02}\n"),
            )
            .unwrap();
        }
        // Hidden and non-git directories are skipped.
        std::fs::create_dir_all(wt_root.join(".hidden-wt")).unwrap();
        std::fs::write(wt_root.join(".hidden-wt").join(".git"), "gitdir: /tmp/x\n").unwrap();
        std::fs::create_dir_all(wt_root.join("plain-dir")).unwrap();

        let collab_path = root.join("collab.md");
        let mut collab_text = String::new();
        for i in 0..24 {
            collab_text.push_str(&format!(
                "### [N] 2026-12-09 01:{i:02} -0800 \u{00b7} NOTE \u{2014} Entry {i}\n\nBody {i}\n\n"
            ));
        }
        let fake_secret = format!("sk-ant-{}", "A".repeat(40));
        collab_text.push_str(&format!(
            "### [TC] 2026-12-09 02:00 -0800 \u{00b7} HANDOFF \u{2014} Check token {fake_secret}\n"
        ));
        std::fs::write(&collab_path, collab_text).unwrap();

        let services = LiveServices::new()
            .with_worktree_roots(vec![wt_root.clone()])
            .with_collab_md_path(&collab_path);
        let (status, providers) = (json!({"ok": true}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let tok = BearerToken::new(TOKEN).unwrap();

        for path in [LIVE_PATH, LEGACY_LIVE_PATH] {
            let resp = crate::http::route_with_toggles_and_live(
                &http_get(path, &auth_hdr()),
                &snap,
                None,
                Some(&services),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 200);
            let body: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(body["worktrees"]["total_count"], 27);
            assert_eq!(body["worktrees"]["shown_count"], 25);
            let wt_items = body["worktrees"]["items"].as_array().unwrap();
            assert_eq!(wt_items.len(), 25);
            assert_eq!(wt_items[0]["repo"], "demo-repo");

            assert_eq!(body["collab"]["available"], true);
            assert_eq!(body["collab"]["count"], 20);
            let collab_items = body["collab"]["items"].as_array().unwrap();
            assert_eq!(collab_items.len(), 20);
            let last = collab_items.last().unwrap();
            assert_eq!(last["agent"], "TC");
            assert_eq!(last["type"], "HANDOFF");
            let summary = last["summary"].as_str().unwrap();
            assert!(!summary.contains("sk-ant-api03-"));
        }

        // Missing worktree root and missing collab.md fail cleanly.
        let missing_services = LiveServices::new()
            .with_worktree_roots(vec![root.join("missing-wt")])
            .with_collab_md_path(root.join("missing-collab.md"));
        let resp_missing = crate::http::route_with_toggles_and_live(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            None,
            Some(&missing_services),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_missing.status, 200);
        let missing_body: Value = serde_json::from_slice(&resp_missing.body).unwrap();
        assert_eq!(missing_body["worktrees"]["total_count"], 0);
        assert_eq!(missing_body["worktrees"]["items"], json!([]));
        assert_eq!(missing_body["collab"]["available"], false);
        assert_eq!(missing_body["collab"]["count"], 0);
        assert_eq!(missing_body["collab"]["items"], json!([]));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_snapshot_cache_hits_within_ttl_and_bypasses_on_refresh() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        assert_eq!(LIVE_SNAPSHOT_CACHE_TTL_MS, 1_500);
        assert_eq!(LIVE_SNAPSHOT_CACHE_TTL, Duration::from_millis(1_500));

        struct CountingServiceProber {
            calls: Arc<AtomicUsize>,
        }
        impl ServiceProbeBackend for CountingServiceProber {
            fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let mut out = BTreeMap::new();
                out.insert(
                    "bonsai".into(),
                    LocalServiceStatus {
                        up: true,
                        port: DEFAULT_BONSAI_PORT,
                        latency_ms: Some(1.0),
                    },
                );
                out
            }
        }

        struct CountingRag {
            calls: Arc<AtomicUsize>,
        }
        impl RagBackend for CountingRag {
            fn contents(&self, _force_refresh: bool) -> RagContentsReport {
                self.calls.fetch_add(1, Ordering::SeqCst);
                StubRag.contents(false)
            }
            fn probe(&self, terms: &[String]) -> RagProbeReport {
                StubRag.probe(terms)
            }
        }

        let probe_calls = Arc::new(AtomicUsize::new(0));
        let rag_calls = Arc::new(AtomicUsize::new(0));
        let services = LiveServices::new()
            .with_service_prober(Arc::new(CountingServiceProber {
                calls: Arc::clone(&probe_calls),
            }))
            .with_rag(Arc::new(CountingRag {
                calls: Arc::clone(&rag_calls),
            }));

        let status = json!({"ok": true});
        let providers = json!({"claude": {"weekly_pct": 25}});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let now = Utc::now();

        // 1. First poll misses cache and executes probes once.
        let r1 = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(r1.status, 200);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(rag_calls.load(Ordering::SeqCst), 1);
        assert_eq!(services.snapshot_cache_stats(), (0, 1));
        let b1: Value = serde_json::from_slice(&r1.body).unwrap();
        assert_eq!(b1["refresh"], false);

        // 2. Rapid follow-up polls on both /api/live and /v1/live hit cache with zero re-probing.
        for path in [LEGACY_LIVE_PATH, LIVE_PATH] {
            let r_hit = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                now,
            );
            assert_eq!(r_hit.status, 200);
            assert_eq!(r_hit.body, r1.body);
        }
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(rag_calls.load(Ordering::SeqCst), 1);
        assert_eq!(services.snapshot_cache_stats(), (2, 1));

        // Reuse the same cached snapshot over different transports.
        let raw = http_get(LIVE_PATH, &auth_hdr());
        let mut head = crate::http::parse_head(&raw).unwrap();
        for group in ["X25519MLKEM768", "X25519", "unknown"] {
            head.tls_group = group;
            let response = respond_live(&head, &snap, None, Some(&services), None, None, None, None, now);
            let mut expected = b1.clone();
            expected["tls_group"] = json!(group);
            assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap(), expected);
        }
        assert_eq!(services.snapshot_cache_stats(), (5, 1));

        // 3. `?refresh=1` always bypasses and invalidates cache.
        let r_refresh = route_with_live_services(
            &http_get("/api/live?refresh=1", &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(r_refresh.status, 200);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
        assert_eq!(rag_calls.load(Ordering::SeqCst), 2);
        assert_eq!(services.snapshot_cache_stats(), (5, 2));
        let b_refresh: Value = serde_json::from_slice(&r_refresh.body).unwrap();
        assert_eq!(b_refresh["refresh"], true);

        // 4. Next non-refresh poll rebuilds a fresh cached non-refresh snapshot, then caches it.
        let r_after_refresh = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(r_after_refresh.status, 200);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
        let b_after: Value = serde_json::from_slice(&r_after_refresh.body).unwrap();
        assert_eq!(b_after["refresh"], false);

        let r_hit2 = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(r_hit2.status, 200);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
        assert_eq!(services.snapshot_cache_stats(), (6, 3));

        // 5. Explicit dirty invalidation forces immediate recomputation.
        services.invalidate_live_cache();
        let r_dirty = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(r_dirty.status, 200);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 4);

        // 6. Short TTL expiry recomputes after elapsed duration.
        let short_ttl_calls = Arc::new(AtomicUsize::new(0));
        let short_services = LiveServices::new()
            .with_service_prober(Arc::new(CountingServiceProber {
                calls: Arc::clone(&short_ttl_calls),
            }))
            .with_snapshot_cache_ttl(Duration::from_millis(15));
        let _ = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&short_services),
            Some(&token),
            now,
        );
        assert_eq!(short_ttl_calls.load(Ordering::SeqCst), 1);
        thread::sleep(Duration::from_millis(25));
        let _ = route_with_live_services(
            &http_get(LEGACY_LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&short_services),
            Some(&token),
            now,
        );
        assert_eq!(short_ttl_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn local_rag_backend_probe_queries_fts5_and_like_fallback_and_fails_closed() {
        let dir = crate::storage::tests::temp_root("fw-live-rag-probe-real");
        let py = if cfg!(windows) { "python" } else { "python3" };

        // 1. Missing DB fails closed with available=false.
        let missing = dir.join("missing_symbols.sqlite3");
        let missing_report = LocalRagBackend::new(&missing).probe(&["LocalRagBackend".to_owned()]);
        assert!(!missing_report.available);
        assert!(missing_report.hits.is_empty());

        // 2. Corrupt DB fails closed with available=false.
        let corrupt = dir.join("corrupt_symbols.sqlite3");
        std::fs::write(&corrupt, b"not-a-valid-sqlite-database").unwrap();
        let corrupt_report = LocalRagBackend::new(&corrupt).probe(&["LocalRagBackend".to_owned()]);
        assert!(!corrupt_report.available);
        assert!(corrupt_report.hits.is_empty());

        // 3. Build temporary FTS5 symbols.sqlite3 + docs.sqlite3 fixtures.
        let symbols_db = dir.join("symbols.sqlite3");
        let docs_db = dir.join("docs.sqlite3");
        let setup_fts = Command::new(py)
            .args([
                "-I",
                "-X",
                "utf8",
                "-c",
                r#"
import sqlite3, sys
sym_p, doc_p = sys.argv[1], sys.argv[2]

c = sqlite3.connect(sym_p)
c.execute("CREATE TABLE files(repo TEXT, file TEXT, language TEXT, size INTEGER)")
c.execute("CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT, kind TEXT, start_line INTEGER, end_line INTEGER, signature TEXT, doc_summary TEXT)")
c.execute("CREATE VIRTUAL TABLE symbols_fts USING fts5(name, signature, doc_summary, path)")
c.execute("INSERT INTO files VALUES ('fleet-watch', 'rust/crates/fw-daemon/src/live_routes.rs', 'rust', 16000)")
c.execute("INSERT INTO files VALUES ('fleet-watch', 'C:\\Users\\example\\secret_repo\\env_dump.rs', 'rust', 4000)")
c.execute("INSERT INTO symbols VALUES (1, 'fleet-watch', 'rust/crates/fw-daemon/src/live_routes.rs', 'LocalRagBackend', 'struct', 670, 710, 'pub struct LocalRagBackend', 'Read-only SQLite RAG probe backend')")
c.execute("INSERT INTO symbols VALUES (2, 'fleet-watch', 'C:\\Users\\example\\secret_repo\\env_dump.rs', 'example_home_helper', 'fn', 10, 20, 'fn example_home_helper()', 'Scrubbed path fixture')")
c.execute("INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) VALUES (1, 'LocalRagBackend', 'pub struct LocalRagBackend', 'Read-only SQLite RAG probe backend', 'rust/crates/fw-daemon/src/live_routes.rs')")
c.execute("INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) VALUES (2, 'example_home_helper', 'fn example_home_helper()', 'Scrubbed path fixture', 'C:\\Users\\example\\secret_repo\\env_dump.rs')")
c.commit()
c.close()

d = sqlite3.connect(doc_p)
d.execute("CREATE TABLE files(root TEXT, file TEXT, size INTEGER)")
d.execute("CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER, end_line INTEGER, text TEXT, token_estimate INTEGER)")
d.execute("CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path)")
d.execute("INSERT INTO files VALUES ('docs', 'docs/rag-architecture.md', 12000)")
d.execute("INSERT INTO chunks VALUES (1, 'docs', 'docs/rag-architecture.md', 1, 25, 'LocalRagBackend queries symbols and docs read-only', 120)")
d.execute("INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (1, 'RAG Architecture', 'LocalRagBackend queries symbols and docs read-only', 'docs/rag-architecture.md')")
d.commit()
d.close()
"#,
            ])
            .arg(symbols_db.as_os_str())
            .arg(docs_db.as_os_str())
            .status()
            .expect("spawn python fixture builder");
        assert!(setup_fts.success(), "python FTS5 fixture setup failed");

        let backend = LocalRagBackend::new(&symbols_db);
        let hit_report = backend.probe(&["LocalRagBackend".to_owned()]);
        assert!(hit_report.available);
        assert_eq!(hit_report.k, RAG_PROBE_TOP_K);
        assert!(hit_report.latency_ms.is_some());
        assert!(
            hit_report.hits.len() >= 2,
            "expected hits from symbols.sqlite3 and docs.sqlite3, got {:?}",
            hit_report.hits
        );
        assert!(
            hit_report
                .hits
                .iter()
                .any(|h| h.path == "rust/crates/fw-daemon/src/live_routes.rs" && h.source == "fleet-watch" && h.kind == "struct" && h.lines == 41)
        );
        assert!(
            hit_report
                .hits
                .iter()
                .any(|h| h.path == "docs/rag-architecture.md" && h.source == "docs" && h.kind == "doc")
        );
        assert!(hit_report.topk_tokens_est.is_some_and(|v| v > 0));
        assert!(hit_report.full_file_tokens_est.is_some_and(|v| v > 0));
        assert!(hit_report.savings_pct_est.is_some_and(|v| v > 0.0));

        // Raw absolute user home paths are scrubbed and never leaked.
        let home_report = backend.probe(&["example_home_helper".to_owned()]);
        assert!(home_report.available);
        assert_eq!(home_report.hits.len(), 1);
        assert!(!home_report.hits[0].path.contains("example"));
        assert!(!home_report.hits[0].path.contains("C:\\Users\\"));

        // Non-matching terms succeed with available=true and empty hits.
        let miss_report = backend.probe(&["zzzz_nonexistent_symbol_xyz".to_owned()]);
        assert!(miss_report.available);
        assert!(miss_report.hits.is_empty());
        assert!(miss_report.topk_tokens_est.is_none());

        // HTTP route /v1/rag/probe wired to LocalRagBackend returns real hits.
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();
        let services = LiveServices::new().with_rag(Arc::new(LocalRagBackend::new(&symbols_db)));
        let resp = route_with_live_services(
            &http_get("/v1/rag/probe?q=LocalRagBackend", &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["available"], true);
        assert!(body["hits"].as_array().is_some_and(|a| !a.is_empty()));

        // 4. Non-regular -wal sidecar fails closed (simulates reparse/non-regular link guard).
        let wal_dir = dir.join("symbols.sqlite3-wal");
        std::fs::create_dir(&wal_dir).unwrap();
        let wal_blocked = backend.probe(&["LocalRagBackend".to_owned()]);
        assert!(!wal_blocked.available);
        std::fs::remove_dir(&wal_dir).unwrap();

        // 5. Schema without FTS5 falls back cleanly to parameterized LIKE matching.
        let like_dir = dir.join("like_only");
        std::fs::create_dir_all(&like_dir).unwrap();
        let like_db = like_dir.join("symbols.sqlite3");
        let setup_like = Command::new(py)
            .args([
                "-I",
                "-X",
                "utf8",
                "-c",
                r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.execute("CREATE TABLE files(repo TEXT, file TEXT, language TEXT)")
c.execute("CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT)")
c.execute("INSERT INTO files VALUES ('fw', 'src/token_meter.rs', 'rust'), ('fw', 'src/unrelated.rs', 'rust')")
c.execute("INSERT INTO symbols VALUES (1, 'fw', 'src/token_meter.rs', 'compute_token_meter'), (2, 'fw', 'src/unrelated.rs', 'other_fn')")
c.commit()
c.close()
"#,
            ])
            .arg(like_db.as_os_str())
            .status()
            .expect("spawn python like fixture builder");
        assert!(setup_like.success(), "python LIKE fixture setup failed");

        let like_backend = LocalRagBackend::new(&like_db);
        let like_hit = like_backend.probe(&["token_meter".to_owned()]);
        assert!(like_hit.available);
        assert_eq!(like_hit.hits.len(), 1);
        assert_eq!(like_hit.hits[0].path, "src/token_meter.rs");
        assert_eq!(like_hit.hits[0].source, "fw");

        // SQL LIKE metacharacters (% and _) are escaped cleanly.
        let meta_miss = like_backend.probe(&["%other%".to_owned()]);
        assert!(meta_miss.available);
        assert!(meta_miss.hits.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
