#![forbid(unsafe_code)]
//! Core operations of the authenticated daemon API. Audience describes the
//! intended consumer, not an access control decision.

pub mod backlog_claims;
pub mod binary_diagnostics;
pub mod capabilities;
pub mod delegation_contract;
pub mod delivery;
pub mod dispatch;
pub mod hook_health;
pub mod mailbox;
pub mod merge_train;
pub mod obp;
pub mod onboarding;
pub mod operations;
pub mod pairing;
pub mod payload;
pub mod peer_identity;
pub mod media;
pub mod preview;
pub mod project_memory;
pub mod schedule_incidents;
pub mod schedule_state;
pub mod settings;
pub mod slot_refill;
pub mod thread_api;
pub mod thread_bookmark;
pub mod thread_lifecycle;
pub mod thread_profile;
pub mod token_efficiency;
pub mod tool_profile;
pub mod trace_history;
pub mod turn_events;
pub mod turn_settlement;
pub mod work;

/// Missing fields use serde's default. A supplied field must decode as T,
/// including explicit reset values when T is itself Option<U>.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Audience {
    Ui,
    Operator,
    Internal,
}

#[derive(Debug)]
pub struct Route {
    pub method: &'static str,
    pub path: &'static str,
    pub audience: Audience,
    pub summary: &'static str,
    pub requires_auth: bool,
    pub alias_of: Option<&'static str>,
}

use Audience::*;

const GET: &str = "GET";
const POST: &str = "POST";
pub const AUTH_STATUS: &str = "/v1/auth/status";
pub const AUTH_INIT: &str = "/v1/auth/init";
pub const APPROVAL_RESPOND: &str = "/v1/approvals/{id}/respond";
pub const APPROVAL_CHECK: &str = "/v1/approvals/{id}/check";
pub const AUTH_LOGIN: &str = "/v1/auth/login";
pub const AUTH_LOGOUT: &str = "/v1/auth/logout";
pub use pairing::{DOCTOR, PAIRING_APPROVE, PAIRING_BEGIN, PAIRING_DEVICE, PAIRING_DISCONNECT, PAIRING_SESSIONS};
const RAG_QUERY: &str = "/v1/rag/query";
const CUSTOM_SCRIPTS: &str = "/v1/custom-scripts";
const HOOK_TIMERS: &str = "/v1/hook-timers";
const T3_STATUS: &str = "/v1/integrations/t3";
/// One T3 message image, served from T3 userdata by attachment ID.
pub const T3_ATTACHMENT: &str = "/v1/integrations/t3/attachments/{id}";
pub const ROUTE_MEDIA_LOCAL: &str = "/v1/media/local";
pub const ROUTE_WORKSPACE_FILE: &str = "/v1/workspace/file";
const FILE_POLICY: &str = "/v1/file-policy";
const MEMORY_FILES: &str = "/v1/memory-files";
const FEATURE_REQUESTS: &str = "/v1/feature-requests";
pub const HYGIENE_RUN: &str = "/v1/hygiene/run";
const WORKTREES_PRUNE: &str = "/v1/worktrees/prune";
const COACH_TICK: &str = "/v1/coach/tick";
const COACH_LESSONS: &str = "/v1/coach/lessons";
const DISPATCH_EVALUATE: &str = "/v1/dispatch/evaluate";
const DISPATCH_T3: &str = "/v1/dispatch/t3";
const CUTOVER_READINESS: &str = "/v1/cutover/readiness";
const STANDALONE_CUTOVER: &str = "/v1/standalone/cutover";

const fn route(
    method: &'static str,
    path: &'static str,
    audience: Audience,
    summary: &'static str,
    requires_auth: bool,
) -> Route {
    Route {
        method,
        path,
        audience,
        summary,
        requires_auth,
        alias_of: None,
    }
}

/// Canonical static paths only. Legacy web aliases and implicit HEAD are omitted.
#[rustfmt::skip]
pub const CANONICAL_V1_ROUTES: &[Route] = &[
    route(GET, "/v1/hygiene/status", Operator, "Read build cleanup policy, disk space and last sweep", true),
    route(POST, HYGIENE_RUN, Operator, "Preview or run build cleanup", true),
    route("PATCH", "/v1/hygiene/config", Operator, "Update build cleanup roots and thresholds", true),
    route("POST", "/v1/push/register", Operator, "Register or replace a private push endpoint", true),
    route("POST", "/v1/push/unregister", Operator, "Cancel push deliveries and remove a registration", true),
    route("GET", "/v1/estop", Operator, "Read the global emergency stop", true),
    route("POST", "/v1/estop", Operator, "Pause new work without interrupting existing runs", true),
    route("DELETE", "/v1/estop", Operator, "Resume admission of new work", true),
    route("GET", "/v1/health", Operator, "Check daemon liveness, version and environment", false),
    route("GET", "/v1/ready", Operator, "Check snapshot readiness", true),
    route("GET", "/v1/status", Ui, "Read daemon status", true),
    route("GET", "/v1/live", Ui, "Read live fleet state", true),
    route("GET", "/v1/fleet/threads", Ui, "Read live threads grouped by computer", true),
    route("GET", "/v1/fleet/peers", Ui, "Read fleet peers", true),
    route("GET", "/v1/peers", Ui, "Read linked computers, workers, roles and config sync status", true),
    route("POST", "/v1/peers/estop", Internal, "Engage the local emergency stop from a signed linked peer", true),
    route("GET", "/v1/peers/identity", Ui, "Read this computer's public signing identity and pinned peers", true),
    route("POST", "/v1/peers/identity/host", Ui, "Create or rotate this computer's signing key", true),
    route("POST", "/v1/peers/identity/pin", Ui, "Pin a linked computer's public key", true),
    route("POST", "/v1/peers/identity/rotate", Ui, "Rotate a pinned key with a bounded overlap", true),
    route("POST", "/v1/peers/identity/revoke", Ui, "Revoke a pinned computer or one of its keys", true),
    route("POST", "/v1/peers/pairing-code", Ui, "Generate a one-time peer pairing code", true),
    route("GET", onboarding::ONBOARDING_DISCOVER, Ui, "Read what this computer can run and share", true),
    route("POST", onboarding::ONBOARDING_PLAN, Ui, "Review a computer setup without changing it", true),
    route("POST", onboarding::ONBOARDING_APPLY, Ui, "Apply a reviewed computer setup", true),
    route("POST", onboarding::ONBOARDING_VERIFY, Ui, "Check a linked computer can accept a handoff without starting work", true),
    route("POST", "/v1/peers", Ui, "Manage peer links, roles and config sync, and submit scoped work", true),
    route("GET", "/v1/delegation/balance", Ui, "Read node capacity and balance policy", true),
    route("GET", "/v1/slot-refill/pools", Ui, "Read live worker budgets for each project", true),
    route("PUT", "/v1/delegation/balance/policy", Ui, "Update the balance policy", true),
    route("POST", "/v1/attachments", Ui, "Upload a prompt attachment", true),
    route("POST", "/v1/transcribe", Ui, "Transcribe prompt audio", true),
    route("POST", "/v1/clarify", Ui, "Generate clarifying questions for a prompt", true),
    route("GET", "/v1/capabilities", Ui, "Discover daemon capabilities", true),
    route("POST", "/v1/cores/verify", Ui, "Verify a local core endpoint without executing it", true),
    route("GET", "/v1/rag/probe", Ui, "Probe indexed sources", true),
    route("GET", "/v1/rag/rebuild", Ui, "Read search rebuild status", true),
    route("POST", "/v1/rag/rebuild", Ui, "Rebuild search from stored symbols", true),
    route("GET", "/v1/pacing", Ui, "Read usage pacing", true),
    route("GET", "/v1/providers", Ui, "List configured providers", true),
    route("GET", "/v1/providers/auth", Ui, "Read provider authentication readiness", true),
    route("GET", "/v1/dashboard/snapshot", Ui, "Read the dashboard snapshot", true),
    route("GET", "/v1/skills", Ui, "Read saved agent skills", true),
    route("PUT", "/v1/skills", Ui, "Replace agent skill settings", true),
    route("GET", "/v1/toggles", Ui, "Read feature toggles", true),
    route("PATCH", "/v1/toggles", Ui, "Update feature toggles", true),
    route("POST", "/v1/toggles", Ui, "Apply feature toggle changes", true),
    route(GET, AUTH_STATUS, Ui, "Check browser session and lockout status", false),
    route(POST, AUTH_INIT, Ui, "Initialize first-time owner login credentials on loopback", true),
    route(POST, AUTH_LOGIN, Ui, "Start a browser session", false),
    route(POST, AUTH_LOGOUT, Ui, "Clear the browser session cookie and revoke its session if present", false),
    route(POST, PAIRING_BEGIN, Ui, "Ask to pair one browser origin with this daemon", false),
    route(POST, PAIRING_APPROVE, Ui, "Approve a pending pairing request and issue its origin-bound token", true),
    route(POST, PAIRING_DISCONNECT, Ui, "Revoke a paired browser token immediately", true),
    route(GET, PAIRING_SESSIONS, Ui, "List paired browser origins, owner devices and pending requests without tokens", true),
    route(POST, PAIRING_DEVICE, Ui, "Exchange the daemon bearer token for a revocable device key that survives restarts", true),
    route(GET, DOCTOR, Ui, "Check provider CLIs, memory, disk and daemon readiness on this computer", true),
    route(GET, RAG_QUERY, Ui, "Search the retrieval index using query parameters", true),
    route(POST, RAG_QUERY, Ui, "Search the retrieval index using a JSON request", true),
    route(GET, CUSTOM_SCRIPTS, Ui, "List registered scripts", true),
    route(POST, CUSTOM_SCRIPTS, Ui, "Register a custom script", true),
    route(GET, HOOK_TIMERS, Ui, "List hook timers", true),
    route(POST, HOOK_TIMERS, Ui, "Create a hook timer", true),
    route(GET, T3_STATUS, Ui, "Read T3 bridge status", true),
    route(GET, thread_api::T3_THREADS, Ui, "List T3 threads and recent outputs", true),
    route(POST, thread_api::T3_THREADS, Ui, "Start a T3 thread with a message or a thread handoff", true),
    route(GET, thread_api::T3_THREAD, Ui, "Read T3 messages, subagents and traces", true),
    route(POST, thread_api::T3_SEND, Ui, "Send a message to a T3 thread", true),
    route(GET, thread_api::T3_MESSAGE, Ui, "Expand one T3 message", true),
    route(GET, thread_api::T3_OUTPUTS, Ui, "Page through recent T3 outputs", true),
    route(GET, T3_ATTACHMENT, Ui, "Read one T3 message image attachment", true),
    route(GET, media::ROUTE_MEDIA_PROBE, Ui, "Inspect local media metadata from up to 8 KiB", true),
    route(GET, ROUTE_MEDIA_LOCAL, Ui, "Read verified local media by path", true),
    route(GET, ROUTE_WORKSPACE_FILE, Ui, "Read a bounded, redacted workspace file preview", true),
    route(GET, FILE_POLICY, Ui, "Read the file access policy", true),
    route(POST, FILE_POLICY, Ui, "Update the file access policy", true),
    route(GET, MEMORY_FILES, Ui, "List memory files", true),
    route(GET, FEATURE_REQUESTS, Ui, "List feature requests", true),
    route(POST, FEATURE_REQUESTS, Ui, "Submit a feature request", true),
    route(POST, WORKTREES_PRUNE, Operator, "Prune worktrees", true),
    route(POST, COACH_TICK, Operator, "Run a Coach tick", true),
    route(GET, COACH_LESSONS, Ui, "List Coach lessons", true),
    route(POST, DISPATCH_EVALUATE, Operator, "Evaluate a dispatch request", true),
    route(POST, DISPATCH_T3, Operator, "Prepare or record a T3 worker dispatch", true),
    route(GET, CUTOVER_READINESS, Operator, "Check cutover readiness", true),
    route(GET, STANDALONE_CUTOVER, Operator, "Read standalone cutover status", true),
    route("GET", "/v1/custom-scripts/config", Operator, "Read custom script directory policy", true),
    route("GET", "/v1/rag/contents", Ui, "Read RAG index metadata and files", true),
    route("GET", "/v1/approvals", Ui, "List pending approvals", true),
    route("POST", "/v1/approvals/{id}/decide", Operator, "Decide a pending approval", true),
    route("POST", APPROVAL_RESPOND, Ui, "Answer one T3 request as the signed-in owner", true),
    route("POST", APPROVAL_CHECK, Ui, "Check what happened to one earlier T3 reply without sending it again", true),
    route("GET", "/v1/runtime-requests", Ui, "List runtime requests waiting for input", true),
    route("POST", "/v1/runtime-requests", Operator, "Create a durable runtime request", true),
    route("POST", "/v1/runtime-requests/{id}/cancel", Operator, "Cancel a runtime request", true),
    route("POST", "/v1/runtime-requests/{id}/consume", Operator, "Consume an approved action-bound request once", true),
    route("GET", "/v1/secrets/pending", Ui, "List pending secret prompts", true),
    route("POST", "/v1/secrets/{id}/submit", Ui, "Submit a requested secret", true),
    route("POST", "/v1/secrets/{id}/cancel", Ui, "Cancel a pending secret prompt", true),
    route("GET", "/v1/backlog/bookmarks", Ui, "Read saved bookmarks", true),
    route("PUT", "/v1/backlog/bookmarks", Operator, "Replace saved bookmarks", true),
    route("GET", "/v1/rag/telemetry", Ui, "Read recent local retrieval statistics", true),
    route("GET", "/v1/team/roster", Ui, "Read the team roster", true),
    route("POST", "/v1/team/invite", Operator, "Create a team invitation", true),
    route("POST", "/v1/team/role", Operator, "Change a teammate role", true),
    route("GET", "/v1/glasses/hud", Ui, "Read glasses HUD telemetry", true),
    route("GET", "/v1/backlog", Ui, "List backlog items", true),
    route("POST", "/v1/backlog", Ui, "Submit a backlog item", true),
    route("GET", "/v1/backlog/status-summary", Ui, "Summarize backlog items by status", true),
    route("GET", "/v1/schedules", Ui, "List stored schedules", true),
    route("POST", "/v1/schedules", Ui, "Create a schedule", true),
    route("GET", "/v1/loops/catalog", Ui, "List available automation loops", true),
    route("GET", "/v1/models/catalog", Ui, "List available models", true),
    route("POST", "/v1/models/refresh", Operator, "Refresh discovered provider model catalogs", true),
    route("GET", "/v1/models/registry", Operator, "Read the model registry", true),
    route("POST", "/v1/models/probe", Operator, "Probe a registered model", true),
    route("GET", "/v1/models/drift", Operator, "Read model drift telemetry", true),
    route("PATCH", "/v1/models/drift/config", Operator, "Update drift thresholds", true),
    route("POST", "/v1/models/drift/outcome", Operator, "Record an observed turn", true),
    route("GET", "/v1/models/drift/catalog", Operator, "Read catalog new-model and schema drift alerts", true),
    route("POST", "/v1/models/drift/catalog/ack", Operator, "Acknowledge catalog drift alerts", true),
    route("GET", "/v1/colab/status", Ui, "Read Colab status", true),
    route("GET", "/v1/colab/pacing", Operator, "Read Colab usage pacing", true),
    route("GET", "/v1/threads", Ui, "List threads", true),
    route("POST", "/v1/threads", Ui, "Create a thread", true),
    route("GET", "/v1/delegates", Internal, "List delegated tasks", true),
    route("POST", "/v1/delegates", Internal, "Start a delegated task", true),
    route("GET", "/v1/delegates/{id}", Internal, "Read one delegated task", true),
    route("GET", "/v1/sync/stream", Internal, "Upgrade to a binary OBP/1 WebSocket (subprotocol obp.v1)", true),
    route("GET", "/v1/events/stream", Internal, "Stream daemon events over SSE", true),
    route("GET", "/v1/wake/inbox", Internal, "Read wake events", true),
    route("GET", "/v1/blackboard", Internal, "Read a page of blackboard topic posts", true),
    route("POST", "/v1/blackboard", Internal, "Publish a blackboard topic post", true),
    route("POST", "/v1/blackboard/ack", Internal, "Save a reader's blackboard cursor", true),
    route("GET", mailbox::MESSAGES, Internal, "Poll mailbox message envelopes for a recipient", true),
    route("POST", mailbox::MESSAGES, Internal, "Send a mailbox message envelope", true),
    route("POST", mailbox::MESSAGE_ACK, Internal, "Acknowledge a mailbox message envelope", true),
    route("GET", delivery::DELIVERIES, Operator, "List mailbox delivery obligations", true),
    route("POST", delivery::DELIVERY_REPLAY, Operator, "Send an unconfirmed or failed delivery again", true),
    route("POST", delivery::DELIVERY_DISCARD, Operator, "Stop retrying a delivery", true),
    route("GET", delivery::DEAD_TARGETS, Operator, "List archived or deleted delivery targets", true),
    route("POST", delivery::DEAD_TARGETS_CLEAR, Operator, "Clear dead targets and retry waiting deliveries", true),
    route("GET", delivery::LOOP_GUARD, Operator, "Read mailbox loop limits and active holds", true),
    route("PUT", delivery::LOOP_GUARD, Operator, "Replace mailbox loop limits", true),
    route("GET", "/v1/telemetry/resources", Operator, "Read resource telemetry", true),
    route("GET", "/v1/analytics/fleet-scorecard", Operator, "Read the local fleet scorecard", true),
    route("GET", "/v1/analytics/export", Operator, "Export the fleet scorecard as JSON or CSV", true),
    route("GET", "/v1/analytics/digest/weekly", Operator, "Read the weekly fleet digest in Markdown", true),
    route("GET", "/v1/token-economics", Operator, "Read token economics", true),
    route("GET", "/v1/prs", Operator, "List watched pull requests", true),
    route("PUT", "/v1/prs/settings", Operator, "Enable or disable PR polling", true),
    route("POST", "/v1/prs/watch", Operator, "Watch a pull request", true),
    route("DELETE", "/v1/prs/watch/{id}", Operator, "Stop watching a pull request", true),
    route("POST", "/v1/prs/links", Operator, "Link a pull request to a thread", true),
    route("DELETE", "/v1/prs/links/{id}", Operator, "Remove a thread pull request link", true),
    route("GET", "/v1/prs/{id}/ci-logs", Operator, "Read failed check logs", true),
    route("POST", "/v1/prs/{id}/ci-rerun", Operator, "Rerun failed jobs", true),
    route("POST", "/v1/prs/{id}/ci-heal/verify", Operator, "Verify a candidate CI repair against MR1-MR3 and LTL3 gates", true),
    route("POST", "/v1/prs/{id}/ci-heal/record-failure", Operator, "Record a failed CI repair diff into the LTL3 oscillation monitor", true),
    route("POST", "/v1/merge-train/plan", Operator, "Plan a conflict-free merge train", true),
    route("POST", "/v1/merge-train/build", Operator, "Build and check a merge train without merging it", true),
    route("GET", "/v1/license", Ui, "Read daemon license status", true),
    route("POST", "/v1/license/import", Operator, "Import a signed license file", true),
    route("GET", "/v1/updater/status", Ui, "Read updater status", true),
    route("POST", "/v1/updater/check", Operator, "Check for an updater release", true),
    route("POST", "/v1/updater/remove", Operator, "Disable and remove auto-updater", true),
    route("POST", "/v1/updater/restore", Operator, "Restore auto-updater", true),
    route("POST", "/v1/updater/restart-when-idle", Operator, "Restart the daemon after running work finishes", true),
    route("POST", "/v1/updater/restart-cancel", Operator, "Cancel a pending daemon restart", true),
    route("POST", "/v1/updater/restart-force", Operator, "Restart the daemon without waiting for running work", true),
    route("GET", "/v1/tailscale/status", Ui, "Read Tailscale mesh status", true),
    route("GET", "/v1/rag/policy", Ui, "Read RAG policy configuration", true),
    route("PUT", "/v1/rag/policy", Operator, "Replace RAG policy configuration", true),
    route("POST", "/v1/rag/policy", Operator, "Update a RAG source entry", true),
    route("POST", "/v1/rag/document", Ui, "Read a versioned RAG document slice", true),
    route("POST", "/v1/loops/toggle", Operator, "Toggle or edit a curated automation loop", true),
    route("GET", "/v1/harnesses", Ui, "List registered custom harnesses", true),
    route("POST", "/v1/harnesses", Operator, "Register a custom harness", true),
    route("GET", "/v1/mcp", Ui, "Read MCP server inventory", true),
    route("POST", "/v1/mcp/servers", Operator, "Upsert an MCP server entry", true),
    route("PATCH", "/v1/mcp/servers/{id}", Operator, "Enable or disable an MCP server entry", true),
    route("DELETE", "/v1/mcp/servers/{id}", Operator, "Remove an MCP server entry", true),
    route("GET", "/v1/grants", Ui, "Read standing grants verification status", true),
    route("GET", "/v1/agent-rules", Ui, "Read shared agent rules and harness sync status", true),
    route("PUT", "/v1/agent-rules", Operator, "Save shared agent rules and sync harness files", true),
    route("GET", "/v1/x-watch", Ui, "Read account watch status and sanctioned feed sources", true),
    route("PATCH", "/v1/x-watch", Operator, "Edit account watch feed URLs, interval and enablement", true),
    route("GET", "/v1/projects", Ui, "List registered projects", true),
    route("GET", "/v1/projects/{project_id}/memory", Ui, "List or search project memories", true),
    route("POST", "/v1/projects/{project_id}/memory", Ui, "Create a project memory", true),
    route("PATCH", "/v1/projects/{project_id}/memory/{id}", Ui, "Edit a project memory", true),
    route("DELETE", "/v1/projects/{project_id}/memory/{id}", Ui, "Delete a project memory", true),
    route("POST", "/v1/providers/pacing-mode", Operator, "Set provider pacing mode", true),
    route("POST", "/v1/providers/test", Operator, "Run a provider readiness probe", true),
    route(GET, "/v1/diagnostics/binaries", Operator, "Inspect installed binary hashes and build identities", true),
    route("POST", "/v1/diagnostics/export", Operator, "Export a redacted diagnostics archive", true),
    route("POST", "/v1/hook-modules/toggle", Operator, "Toggle a hook guard module", true),
    route("GET", "/v1/token-efficiency/status", Operator, "Inspect provider token settings", true),
    route("POST", "/v1/token-efficiency/apply", Operator, "Preview or apply token settings", true),
    route("POST", "/v1/token-efficiency/rollback", Operator, "Restore provider settings", true),
    route("GET", "/v1/hooks/write-scan", Ui, "Read write scan rules and waivers", true),
    route("PUT", "/v1/hooks/write-scan", Ui, "Replace write scan waivers", true),
    route("PUT", "/v1/packs/{id}/waivers", Ui, "Replace a pack's scan waivers", true),
    route("GET", "/v1/pack-removals", Ui, "List removed packs", true),
    route("POST", "/v1/pack-removals", Ui, "Mark a pack as removed", true),
    route("DELETE", "/v1/pack-removals/{id}", Ui, "Allow a locally removed pack again", true),
    route("GET", "/v1/hooks/health", Operator, "Report per-client hook target health", true),
    route("POST", "/v1/hooks/repair", Operator, "Preview or apply hook target repair from a local session", true),
    route("GET", "/v1/local-llm/status", Ui, "Read local LLM runtime status", true),
    route("POST", "/v1/local-llm/start", Operator, "Start the local LLM runtime", true),
    route("POST", "/v1/local-llm/stop", Operator, "Stop the local LLM runtime", true),
    route("PUT", "/v1/local-llm/config", Operator, "Update local LLM runtime configuration", true),
    route("GET", "/v1/rag/threads/search", Ui, "Search thread messages and delegates by q or query", true),
    route("POST", "/v1/rag/threads/search", Ui, "Search thread messages and delegates", true),
    route("GET", "/v1/rag/engine", Ui, "Read the active search engine and choices", true),
    route("POST", "/v1/rag/engine", Operator, "Select the search engine", true),
    route("POST", "/v1/prompt", Ui, "Send a prompt", true),
    route("GET", thread_profile::PROFILE, Ui, "Read thread settings, effective policy and runtime", true),
    route("PATCH", thread_profile::PROFILE, Ui, "Merge thread settings. Null restores inheritance", true),
    route("GET", thread_profile::HEALTH, Ui, "Read thread lifecycle health", true),
    route("GET", thread_bookmark::BOOKMARK, Ui, "Read the latest verified thread bookmark, markdown mirror and restore state", true),
    route("POST", thread_bookmark::BOOKMARK, Ui, "Save and verify a dual JSON and Markdown thread bookmark", true),
    route("POST", thread_lifecycle::EVALUATE, Ui, "Evaluate a thread lifecycle observation without committing an action", true),
    route("POST", thread_bookmark::RESTORE, Ui, "Return a verified bookmark restore bundle and record restore state", true),
    route(POST, thread_api::CONTEXT, Ui, "Start a fresh native or T3 context with or without a handoff", true),
    route(POST, thread_api::CLEAR, Ui, "Clear a native thread with a handoff summary", true),
    route("GET", "/v1/threads/{id}", Ui, "Read a thread page, preview one message or export the full thread", true),
    route(POST, thread_api::INTERRUPT, Ui, "Request interruption of the current or specified active prompt", true),
    route(POST, thread_api::MESSAGES, Ui, "Append a message and return the thread or a receipt", true),
    route("PATCH", "/v1/threads/{id}", Ui, "Update thread metadata", true),
    route("DELETE", "/v1/threads/{id}", Ui, "Delete a thread", true),
    route("POST", "/v1/backlog/propose", Operator, "Submit a backlog proposal for review", true),
    route("POST", "/v1/backlog/{id}/promote", Operator, "Promote a proposal to runnable work", true),
    route("POST", "/v1/backlog/{id}/dismiss", Operator, "Dismiss a proposal with a reason", true),
    route("POST", "/v1/backlog/{id}/close", Operator, "Close a backlog item with a terminal receipt", true),
    route("POST", "/v1/backlog/split-slice", Operator, "Split a slice into child tasks", true),
    route("POST", "/v1/backlog/claim-next", Operator, "Lease the next open backlog task", true),
    route("POST", "/v1/backlog/{id}/claim", Operator, "Lease a backlog task for one worker", true),
    route("POST", "/v1/backlog/{id}/heartbeat", Operator, "Extend a backlog task lease", true),
    route("POST", "/v1/backlog/{id}/release", Operator, "Release a backlog task lease", true),
    route("POST", "/v1/backlog/{id}/complete", Operator, "Complete a leased backlog task", true),
    route("POST", "/v1/schedules/{id}/run", Operator, "Queue a manual schedule run", true),
    route("GET", schedule_state::NOTEPAD, Ui, "Read the notes a schedule keeps between runs", true),
    route("PUT", schedule_state::NOTEPAD, Ui, "Insert or replace one schedule note", true),
    route("DELETE", schedule_state::NOTEPAD, Ui, "Remove one schedule note, or all with all=true", true),
    route("GET", "/v1/thread-output", Ui, "Read bounded redacted thread output", true),
    route(GET, turn_events::TURN_EVENTS, Ui, "Read durable turn lifecycle events after a sequence cursor", true),
    route(GET, turn_settlement::TURN_SETTLEMENT, Ui, "Read whether a thread or turn may settle and what it waits on", true),
    route("GET", "/v1/ui/theme", Ui, "Read UI theme and sidebar row preferences", true),
    route("PATCH", "/v1/ui/theme", Ui, "Update UI theme and sidebar row preferences", true),
    route("GET", "/v1/traces", Ui, "List stored tool-call and subagent traces without output", true),
    route("DELETE", "/v1/traces", Operator, "Delete stored trace history, for one thread or all", true),
    route("GET", "/v1/traces/{id}", Ui, "Read one stored trace with a page of its output", true),
    route("GET", "/v1/traces/policy", Ui, "Read the trace retention policy", true),
    route("PUT", "/v1/traces/policy", Operator, "Save the trace retention policy and apply it", true),
    route("GET", "/v1/cores", Ui, "List Core instructions", true),
    route("GET", "/v1/cores/template", Ui, "Read the Core template", true),
    route("POST", "/v1/cores", Ui, "Create a Core", true),
    route("PATCH", "/v1/cores/{id}", Ui, "Edit a Core", true),
    route("DELETE", "/v1/cores/{id}", Ui, "Delete a Core", true),
    route("POST", "/v1/cores/{id}/duplicate", Ui, "Duplicate a Core", true),
    route("GET", "/v1/schedules/{id}", Ui, "Read a schedule", true),
    route("PATCH", "/v1/schedules/{id}", Ui, "Edit a schedule", true),
    route("DELETE", "/v1/schedules/{id}", Ui, "Delete a schedule", true),
    route("GET", "/v1/schedules/{id}/runs/{run}/artifact", Ui, "Download a schedule run artifact", true),
    route("GET", schedule_incidents::INCIDENTS, Ui, "List schedule incidents, unresolved first", true),
    route("PATCH", schedule_incidents::INCIDENT, Ui, "Acknowledge or resolve one schedule incident", true),
    route("GET", "/v1/schedules/blueprints", Ui, "List automation blueprints", true),
    route("POST", "/v1/schedules/blueprints", Ui, "Create a custom blueprint", true),
    route("PUT", "/v1/schedules/blueprints/{id}", Ui, "Replace a custom blueprint", true),
    route("DELETE", "/v1/schedules/blueprints/{id}", Ui, "Delete a custom blueprint", true),
    route("POST", "/v1/schedules/blueprints/{id}/instantiate", Ui, "Create a schedule from a blueprint", true),
    route("POST", preview::PREVIEW_SNAPSHOT, Operator, "Extract readable DOM text from a public URL in an isolated headless browser", true),
    route("POST", media::ROUTE_PREVIEW_HTML_PREPARE, Ui, "Prepare inline, workspace or artifact HTML for a sandboxed srcdoc frame", true),
    route("POST", preview::PREVIEW_FETCH, Operator, "Fetch and extract readable text from a public HTTP or HTTPS URL", true),
    route("GET", "/v1/prompt/budget", Ui, "Read the size of daemon-added prompt parts", true),
    route("GET", "/v1/prompt/history", Ui, "Read recent prompt history", true),
    route("GET", "/v1/prompt/steer", Ui, "Read pending prompt steering", true),
    route("POST", "/v1/prompt/steer", Ui, "Steer a running prompt", true),
    route("GET", "/v1/prompt/trace", Ui, "Read prompt trace events", true),
];

#[test]
fn canonical_operations_are_unique_and_auth_is_explicit() {
    let mut seen = std::collections::BTreeSet::new();
    for route in CANONICAL_V1_ROUTES {
        assert!(seen.insert((route.method, route.path)), "{route:?}");
        assert!(route.path.starts_with("/v1/") && route.alias_of.is_none());
        assert!(!route.summary.trim().is_empty());
        let optional = matches!(
            (route.method, route.path),
            (GET, "/v1/health" | AUTH_STATUS) | (POST, AUTH_LOGIN | AUTH_LOGOUT | PAIRING_BEGIN)
        );
        assert_eq!(route.requires_auth, !optional);
    }
    assert!(seen.contains(&(GET, "/v1/health")));
    assert!(seen.contains(&(POST, AUTH_LOGOUT)));
}

pub mod environment;
pub mod permission;
