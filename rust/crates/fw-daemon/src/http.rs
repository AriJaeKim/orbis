//! Loopback-only HTTP/1.1 v1 read API for Tauri and headless clients.
//!
//! [`route_at`] is a pure function from raw request bytes, a [`Snapshot`] and the
//! current time to a [`Response`]. It opens no sockets and performs no I/O, so every
//! rule can be tested offline; [`route`] and [`route_with_auth`] only add the wall clock. [`LoopbackServer`] is a thin adapter that only ever binds
//! IPv4 `127.0.0.1` and hands each bounded request to [`route_with_auth`].
//!
//! With a [`BearerToken`] configured, `/v1/status`, `/v1/pacing`, `/v1/providers`,
//! `/v1/dashboard/snapshot`, `/v1/ready`, `/v1/integrations/t3/quota-source`, `/v1/colab/pacing`,
//! `/v1/colab/status`, `/v1/colab/start`, `/v1/colab/stop`, `/v1/colab/clear-lock`, `/v1/colab/settings`,
//! `/v1/token-economics`, `/v1/telemetry/resources`, `/v1/dispatch/evaluate`, `/v1/coach/lessons`, `/v1/license*`, and
//! `/v1/events/stream` require `Authorization: Bearer <token>`.
//! Token economics, resource telemetry, license import, and Colab control mutations always require a configured token.
//! `/v1/health` stays unauthenticated and reveals only liveness, daemon version, and runtime environment (`"production"` or `"staging"`). The runtime starts this server only
//! when `daemon_http.enabled` is `true` in config.json, always with the private
//! `local-api.json` token (see [`crate::runtime::HttpConfig`]).
//!
//! `POST /v1/harness/prompt` is served only when a [`HarnessService`] is attached
//! (`native_harness.enabled`) and a token is configured. The socket adapter checks
//! authorization and the body cap before reading the request body, then runs inference
//! on a worker thread so the poll loop remains responsive.
#![forbid(unsafe_code)]

mod api_sunset;
mod approval_routes;
mod auth;
mod delegate_schema;
mod dispatch_pool;
mod peer_identity_routes;
mod peer_source;
pub(crate) mod peer_verify;
pub(crate) mod peers;
pub(crate) mod project_counts;
pub(crate) mod projects;
mod thread_ownership;
mod token_efficiency;
pub(crate) use thread_ownership::{delete_native, t3_thread_available, visit_saved_uploads};

use crate::{bearer, worktree_activity};
mod bodies;
mod connection;
mod binary_diagnostics;
mod doctor_route;
mod head;
mod hook_timer_routes;
mod interaction_routes;
mod live_rag_routes;
mod pairing_routes;
pub(crate) mod peer_export;
mod prompt_routes;
mod schedule_incident_routes;
mod schedule_notepad_routes;
pub(crate) use prompt_routes::{PromptDelegation, confirm_restore};
mod list_queries;
mod local_media;
mod method_policy;
mod misc_routes;
pub(crate) mod onboarding;
mod onboarding_routes;
mod push_routes;
mod preflight;
mod preflighted_data;
mod preflighted_dispatch;
mod readiness_views;
mod representation;
mod request_policy;
mod resource;
mod resource_lookup;
mod route_builders;
mod route_pipeline;
mod rw_options;
mod server;
mod service_routes;
mod session_helpers;
mod session_routes;
mod settings_io;
mod status_cache;
mod stream_io;
mod sync_stream;
mod t3_attachments;
mod trace_history_routes;
mod blackboard_routes;
mod transport;
mod verify_routes;
mod web_delivery;
mod workspace_routes;
pub(crate) use auth::peer_renewal::{DENIED as PEER_RENEWAL_DENIED, SCOPE as PEER_RENEWAL_SCOPE};
pub use bearer::BearerToken;
#[cfg(test)]
use bearer::ct_eq_32;
pub(crate) use bodies::*;
pub use fw_http_proto::*;
pub use head::parse_head;
use head::*;
use hook_timer_routes::*;
use list_queries::*;
use method_policy::method_allowed;
use misc_routes::*;
use preflight::*;
use preflighted_dispatch::respond_preflighted;
use readiness_views::*;
use representation::*;
use request_policy::*;
use resource::Resource;
use resource_lookup::resource;
pub use route_builders::*;
use route_pipeline::route_full;
pub(crate) use rw_options::*;
use server::{ActiveSlotGuard, try_acquire_slot};
use service_routes::*;
pub(crate) use session_helpers::map_service_error;
use session_routes::*;
use settings_io::*;
use stream_io::*;
use verify_routes::*;

fn write_json_object(path: &std::path::Path, object: &Map<String, Value>) -> io::Result<()> {
    if crate::storage::regular_exists_no_follow(path)? {
        crate::storage::verify_file_no_reparse(path)?;
    }
    let bytes = serde_json::to_vec_pretty(object)?;
    crate::storage::atomic(path, &bytes, None)
}

const AUTH_STATUS: &str = "/v1/auth/status";
const AUTH_PAIRING: &str = "/v1/peers/pairing-code";
const AUTH_INIT: &str = "/v1/auth/init";
const AUTH_LOGIN: &str = "/v1/auth/login";
const AUTH_LOGOUT: &str = "/v1/auth/logout";
const AUTH_RESET: &str = "/v1/auth/reset";

use crate::{
    ad_hoc::{
        ADHOC_THREAD_ITEM_PREFIX, ADHOC_THREADS_PATH, AdHocStore, MAX_ADHOC_BODY_BYTES,
        respond_adhoc_collection, respond_adhoc_item,
    },
    auto_policy::{
        AUTO_CLASSIFY_PATH, AUTO_POLICY_PATH, AutoPolicyStore, MAX_AUTO_CLASSIFY_BODY_BYTES,
        MAX_AUTO_POLICY_BODY_BYTES, respond_auto_classify, respond_auto_policy,
    },
    coach_lessons::{
        COACH_LESSONS_PATH, COACH_LESSONS_PROPOSE_PATH, COACH_LESSONS_VERIFY_PATH,
        MAX_COACH_WRITE_BODY_BYTES,
    },
    colab_routes::{
        COLAB_CLEAR_LOCK_PATH, COLAB_SETTINGS_PATH, COLAB_START_PATH, COLAB_STATUS_PATH,
        COLAB_STOP_PATH, ColabController, MAX_COLAB_BODY_BYTES, respond_colab_settings,
        respond_colab_start, respond_colab_status, respond_colab_stop,
    },
    context_policy::ContextPolicy,
    custom_scripts::{
        CUSTOM_SCRIPTS_CONFIG_PATH, CUSTOM_SCRIPTS_ITEM_PREFIX, CUSTOM_SCRIPTS_PATH,
        CUSTOM_SCRIPTS_RUN_SUFFIX, CustomScriptsStore, MAX_SCRIPT_BODY_BYTES,
        MAX_SCRIPT_RUN_BODY_BYTES, respond_script_item, respond_script_run,
        respond_scripts_collection, respond_scripts_config,
    },
    design_docs::{
        DESIGN_DOC_ALLOW, DesignDocStore, MAX_DESIGN_DOC_BODY_BYTES, respond_design_doc,
    },
    device_routes::{
        DEVICE_ACTION_SUFFIX, DEVICE_SCREENSHOT_SUFFIX, DEVICES_ITEM_PREFIX, DEVICES_PATH,
        MAX_CONCURRENT_DEVICE_OPS, MAX_DEVICE_BODY_BYTES,
    },
    dispatch_eval::{DispatchEvalRequest, MAX_DISPATCH_EVAL_BODY_BYTES},
    dispatch_ledger::{
        DISPATCH_LEDGER_ALLOW, DISPATCH_LEDGER_PATH, DispatchLedgerStore,
        MAX_DISPATCH_LEDGER_BODY_BYTES, respond_dispatch_ledger,
    },
    dynamic_rag::{
        DYNAMIC_RAG_POLICY_PATH, MAX_RAG_POLICY_BODY_BYTES, RagPolicyStore, respond_rag_policy,
    },
    experiment_routes::{
        EXPERIMENTS_ITEM_PREFIX, EXPERIMENTS_PATH, EXPERIMENTS_SETTINGS_PATH,
        Route as ExperimentRoute,
    },
    feature_requests::{
        CreateFeatureRequest, FeatureRequestDispatcher, FeatureRequestError, FeatureRequestPatch,
        FeatureRequestStatus, FeatureRequestStore, MAX_FEATURE_REQUEST_BODY_BYTES,
        validate_id as validate_feature_request_id, validate_project_id,
    },
    harness_api::{HARNESS_PROMPT_PATH, HarnessService, MAX_HARNESS_BODY_BYTES, PreparedPrompt},
    hook_timers::{
        CreateHookTimerRequest, HOOK_TIMER_ITEM_PREFIX, HOOK_TIMER_LOGS_SUFFIX,
        HOOK_TIMER_RUN_SUFFIX, HOOK_TIMERS_PATH, HookTimerAccess, HookTimerError, HookTimerStatus,
        MAX_HOOK_TIMER_RUN_BODY_BYTES, MAX_HOOK_TIMER_RUN_LOGS, MAX_HOOK_TIMER_WRITE_BODY_BYTES,
        UpdateHookTimerRequest,
    },
    host::{MemorySnapshot, sample_memory},
    license::{ImportError, LicenseConfig},
    memory_files::{
        MAX_MEMORY_FILE_BODY_BYTES, MEMORY_LIST_ALLOW, MEMORY_SLOT_ALLOW, MemoryFileStore,
        respond_memory_list, respond_memory_slot,
    },
    merge_train::routes::TrainRoute,
    modular_choices::{
        LOOPS_CATALOG_PATH, LOOPS_TOGGLE_PATH, MAX_LOOPS_TOGGLE_BODY_BYTES,
        MAX_RAG_ENGINE_BODY_BYTES, ModularChoicesStore, RAG_ENGINE_PATH, respond_loops_catalog,
        respond_loops_toggle, respond_rag_engine,
    },
    preview_routes::{
        MAX_CONCURRENT_PREVIEW_OPS, MAX_PREVIEW_BODY_BYTES, PREVIEW_FETCH_PATH,
        PREVIEW_HTML_VALIDATE_PATH, PREVIEW_OPEN_PATH, PREVIEW_SCREENSHOT_PATH,
        PREVIEW_SNAPSHOT_PATH, PREVIEW_STATUS_PATH, PreviewSessionStore,
    },
    provider_eval::{
        MAX_EVAL_BODY_BYTES, MAX_OUTCOME_BODY_BYTES, PROVIDER_CAPABILITIES_PATH,
        PROVIDER_EVAL_PATH, PROVIDER_OUTCOME_PATH, ProviderEvalStore,
        respond_provider_capabilities, respond_provider_eval, respond_provider_outcome,
    },
    provider_ingest::{
        CUSTOM_PROVIDER_ITEM_PREFIX, CUSTOM_PROVIDERS_PATH, CustomProviderStore,
        MAX_CUSTOM_PROVIDER_BODY_BYTES, MAX_PROVIDER_INGEST_BODY_BYTES, PROVIDER_INGEST_PATH,
        ProviderIngestTransport, SecretLookup, respond_custom_providers, respond_provider_ingest,
    },
    repo_updater::{
        MAX_UPDATER_BODY_BYTES, RepoUpdater, UPDATER_CHECK_PATH, UPDATER_REMOVE_PATH,
        UPDATER_RESTORE_PATH, UPDATER_STATUS_PATH, UpdaterRoute, respond_updater,
    },
    runner::{ServiceError, SessionService, StartDelegateRequest},
    schedules::{
        MAX_SCHEDULE_PREVIEW_BODY_BYTES, MAX_SCHEDULE_RUN_BODY_BYTES,
        MAX_SCHEDULE_WRITE_BODY_BYTES, ScheduleAccess, ScheduleCategory, ScheduleError,
        SchedulePreviewRequest, ScheduleStatus, UpdateScheduleRequest,
        preview_schedule_local_times,
    },
    secrets_prompt::{
        MAX_CONCURRENT_SECRET_WAITS, MAX_SECRET_ACTION_BODY_BYTES, MAX_SECRET_REQUEST_BODY_BYTES,
        MAX_SECRET_SUBMIT_BODY_BYTES, SECRETS_CANCEL_SUFFIX, SECRETS_CONSUME_SUFFIX,
        SECRETS_ITEM_PREFIX, SECRETS_PENDING_PATH, SECRETS_REQUEST_PATH, SECRETS_SUBMIT_SUFFIX,
        SecretPromptStore, RequestContext as SecretRequestContext, authorize_requester,
        respond_cancel_guarded as respond_secret_cancel,
        respond_consume as respond_secret_consume, respond_pending as respond_secret_pending,
        respond_request_guarded as respond_secret_request, respond_submit_guarded as respond_secret_submit,
    },
    t3_quota::{T3QuotaConfig, project_quota},
    threads::{
        NewMessage, NewThread, ThreadPatch, validate_id,
        validate_project_id as validate_thread_project_id,
    },
    toggles::{MAX_TOGGLES_BODY_BYTES, TOGGLES_PATH, ToggleStore, respond_toggles},
    web_host_routes::{
        API_HOOKS_CONFIG_PATH, API_HOOKS_CUSTOM_PATH, API_HOOKS_HEALTH_PATH, API_HOOKS_REPAIR_PATH,
        API_HOOKS_WRITE_SCAN_PATH, APK_DOWNLOAD_PATH, APK_DOWNLOAD_PREFIX, APK_MANIFEST_PATH,
        DesktopRoute, HEALTHZ_PATH, MAX_HOOKS_EDIT_BODY_BYTES, MAX_HOOKS_TOGGLE_BODY_BYTES,
        MAX_HOOKS_WRITE_SCAN_BODY_BYTES, MAX_PROMPT_BODY_BYTES, MAX_PROMPT_STEER_BODY_BYTES,
        MAX_PROMPT_WITH_IMAGES_BODY_BYTES, PromptExecutor, ThreadOutputReader,
        V1_HOOK_MODULES_TOGGLE_PATH, V1_PROMPT_HISTORY_PATH, V1_PROMPT_PATH, V1_PROMPT_STEER_PATH,
        V1_PROMPT_TRACE_PATH, V1_THREAD_OUTPUT_PATH, V1_TURNS_EVENTS_PATH,
        V1_TURNS_SETTLEMENT_PATH, WEB_UI_ASSETS_PREFIX, WEB_UI_INDEX_PATH,
        WEB_UI_VENDOR_THREE_PREFIX, WebHostConfig,
        durable_turn::{respond_turn_events, respond_turn_settlement},
        is_spa_fallback_path, parse_prompt_trace_query, respond_apk_download,
        respond_apk_download_for_filename, respond_apk_manifest, respond_healthz,
        respond_hooks_config, respond_hooks_custom, respond_hooks_toggle, respond_hooks_write_scan,
        respond_prompt_history, respond_prompt_steer, respond_prompt_trace, respond_thread_output,
        respond_vendor_three, respond_web_ui_asset_conditional, respond_web_ui_index_with_token,
        respond_web_ui_spa_fallback_with_token, respond_with_delegation,
    },
    worktrees::{
        MAX_DIFF_MAX_BYTES, MAX_WORKTREE_BODY_BYTES, VerifyBackend, VerifyReceipt, WorktreeError,
        WorktreeService, validate_worktree_id,
    },
};
use chrono::{DateTime, Utc};
use fw_core::license::MAX_LICENSE_BYTES;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Collection route for stored schedules; items live under [`SCHEDULE_ITEM_PREFIX`].
const SCHEDULES_PATH: &str = "/v1/schedules";
const SCHEDULE_ITEM_PREFIX: &str = "/v1/schedules/";
const SCHEDULE_PREVIEW_PATH: &str = "/v1/schedules/preview";
const SCHEDULE_RUN_SUFFIX: &str = "/run";
const SCHEDULE_NOTEPAD_SUFFIX: &str = "/notepad";
const PROJECTS_PREFIX: &str = "/v1/projects/";
const DESIGN_DOC_SUFFIX: &str = "/design-doc";

#[path = "worktree_routes.rs"]
mod worktree_routes;
use worktree_routes::respond_worktree;

mod dispatch_evaluate;
use dispatch_evaluate::respond_dispatch_evaluate;
mod panels;

/// Stored-schedule CRUD and run-now. Preflight has already enforced the bearer
/// token, the method allow-list, and the per-route body cap. A run is recorded
/// here and handed to the scheduler thread; nothing is dispatched on this thread.
#[path = "schedule_dispatch.rs"]
pub(crate) mod schedule_dispatch;
use schedule_dispatch::respond_schedules;

#[derive(Default)]
struct BalanceContext<'a> {
    refill_peer: Option<&'a str>,
    portable: Option<crate::toggles::FleetCapability>,
    // Trusted scheduler metadata only. HTTP input cannot opt out of admission.
    inherited_auto: bool,
    scheduled_selection: Option<&'a std::cell::RefCell<Option<String>>>,
    prepared_project: Option<Option<&'a str>>,
    scheduled_request_bytes: Option<usize>,
    // Supplied only by an admitted interactive prompt. Never serialize thread history to a text target.
    prompt_fingerprint: Option<&'a str>,
    recorded: prompt_routes::RecordedPrompt<'a>,
    review: Option<crate::auto_policy::RecordReview<'a>>,
    schedule_loopback: Option<crate::web_host_routes::HarnessPromptExecutor>,
    schedule_effort: Option<crate::dispatch_eval::EffortLevel>,
    balancer: Option<&'a crate::workload_balancer::WorkloadBalancer>,
    live: Option<&'a crate::live_routes::LiveServices>,
    authenticated: bool,
    telemetry: Option<&'a crate::resource_telemetry::ResourceTelemetry>,
    /// `X-FW-Run-Id` of the calling delegated run, if it sent one.
    caller_run_id: Option<&'a str>,
}

enum DelegatePlacement {
    Local(Response),
    Remote {
        endpoint: crate::workload_balancer::PeerEndpoint,
        id: String,
        input: Box<CreateDelegateBody>,
        pending: Box<PendingPeer>,
    },
}

include!("delegate_placement.rs");
pub(crate) mod delegate_guards;
mod delegate_lineage;
mod peer_dispatch;
pub(crate) mod portable;

/// Listener bound to IPv4 loopback. There is no way to choose another address.
pub struct LoopbackServer {
    listener: TcpListener,
    pub(crate) tls: Option<crate::tls::Listener>,
    token: Option<BearerToken>,
    environment: RuntimeEnvironment,
    events: crate::sse::EventBus,
    sse_config: crate::sse::StreamConfig,
    t3_quota: T3QuotaConfig,
    token_economics: Arc<crate::token_economics::TokenEconomicsCache>,
    resource_telemetry: Option<Arc<crate::resource_telemetry::ResourceTelemetry>>,
    workload_balancer: Option<Arc<crate::workload_balancer::WorkloadBalancer>>,
    colab_budget_paths: Option<Vec<PathBuf>>,
    coach_lessons_path: Option<PathBuf>,
    license: Option<LicenseConfig>,
    rw_options: Option<RwOptions>,
    toggles: Option<ToggleStore>,
    modular_choices: Option<ModularChoicesStore>,
    rag_policy: Option<RagPolicyStore>,
    auto_policy: Option<AutoPolicyStore>,
    ad_hoc: Option<AdHocStore>,
    custom_scripts: Option<CustomScriptsStore>,
    harness: Option<Arc<HarnessService>>,
    colab: Option<Arc<dyn ColabController>>,
    web_host: WebHostConfig,
    feature_requests: Option<Arc<FeatureRequestStore>>,
    feature_request_dispatcher: Option<Arc<FeatureRequestDispatcher>>,
    design_docs: Option<DesignDocStore>,
    workspace_roots: Option<crate::workspace_routes::WorkspaceRoots>,
    live_services: Option<crate::live_routes::LiveServices>,
    custom_providers: Option<CustomProviderStore>,
    provider_eval: Option<ProviderEvalStore>,
    provider_ingest_transport: Option<Arc<dyn ProviderIngestTransport>>,
    provider_secret_lookup: Option<Arc<dyn SecretLookup>>,
    schedules: ScheduleAccess,
    wake_router: Option<Arc<crate::wake_router::WakeRouter>>,
    hook_timers: HookTimerAccess,
    repo_updater: Option<Arc<RepoUpdater>>,
    dispatch_ledger: Option<DispatchLedgerStore>,
    secrets_prompt: Arc<SecretPromptStore>,
    owner_gate: Arc<crate::auth_store::owner::LocalOwnerGate>,
    t3_pending: Arc<crate::t3_pending::T3Pending>,
    /// Built on the first event stream, after every builder method has run.
    open_requests: std::sync::OnceLock<Arc<crate::sse::OpenRequestHub>>,
    preview_sessions: PreviewSessionStore,
    shutdown: Arc<AtomicBool>,
    #[cfg(test)]
    dispatch_test: dispatch_pool::TestConfig,
    pub(crate) worktree_activity: Arc<worktree_activity::Activity>,
    active_connections: Arc<AtomicUsize>,
    max_active_connections: usize,
    active_estops: Arc<AtomicUsize>,
    active_web_prompts: Arc<AtomicUsize>,
    active_local_llm: Arc<AtomicUsize>,
    active_peer_dispatches: Arc<AtomicUsize>,
    active_peer_polls: Arc<AtomicUsize>,
    active_backlog_claims: Arc<AtomicUsize>,
    active_script_runs: Arc<AtomicUsize>,
    active_trace_sse: Arc<AtomicUsize>,
    active_secret_waits: Arc<AtomicUsize>,
    active_device_ops: Arc<AtomicUsize>,
    active_prunes: Arc<AtomicUsize>,
    active_preview_ops: Arc<AtomicUsize>,
}

#[cfg(test)]
mod tests;
