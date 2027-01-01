#![forbid(unsafe_code)]
//! Run cargo run --manifest-path rust/Cargo.toml -p fw-contract --example openapi
//! to regenerate docs/openapi.v1.json. Pass -- --stdout for drift checks.

use fw_contract::{
    APPROVAL_CHECK, APPROVAL_RESPOND, AUTH_INIT, AUTH_LOGIN, AUTH_LOGOUT, AUTH_STATUS, CANONICAL_V1_ROUTES, ROUTE_MEDIA_LOCAL, ROUTE_WORKSPACE_FILE, Route,
    backlog_claims::*, delivery::*, hook_health::*, mailbox::*, media::*, onboarding::*, operations::*, pairing::*, payload::*, preview::*, project_memory::*,
    schedule_incidents::{self, ScheduleIncidentResponse, ScheduleIncidentsResponse, UpdateScheduleIncident},
    schedule_state::{self, ScheduleNotepadResponse, SetScheduleNote}, settings::*, slot_refill::*, turn_events::*, turn_settlement::*,
    token_efficiency::*, trace_history::*, work::*,
};
use schemars::{JsonSchema, SchemaGenerator, generate::SchemaSettings};
use serde_json::json;
use serde_json::{Value, to_value};
use std::collections::BTreeMap;
use std::path::Path;

// Serialize sorted entries even if another crate enables serde_json/preserve_order.
fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    to_value(BTreeMap::from(entries)).unwrap()
}

const SESSION: &str = "sessionCookie";
const EVENT_STREAM: &str = "/v1/events/stream";
const STAGING_SESSION: &str = "stagingSessionCookie";

fn cookie(name: &str) -> Value {
    object([
        ("type", "apiKey".into()),
        ("in", "cookie".into()),
        ("name", name.into()),
    ])
}

fn content<T: JsonSchema>(schemas: &mut SchemaGenerator) -> Value {
    json!({"application/json": {"schema": schemas.subschema_for::<T>()}})
}

// Generate the operation references and their transitive definitions together.
fn bodies(route: &Route, schemas: &mut SchemaGenerator) -> (Option<Value>, Option<Value>) {
    let read = |response| (None, Some(response));
    let write = |request, response| (Some(request), Some(response));
    if route.path.starts_with("/v1/hygiene/") {
        let media = |schema: Value| json!({"application/json":{"schema":schema}});
        let minutes = json!({"type":"integer","minimum":10,"maximum":525600});
        let config = json!({"type":"object","additionalProperties":false,"properties":{
            "enabled":{"type":"boolean"},"roots":{"type":"array","maxItems":64,"items":{"type":"string"}},
            "excluded_dirs":{"type":"array","maxItems":64,"items":{"type":"string"}},
            "interval_minutes":{"type":"integer","minimum":1,"maximum":525600},
            "worktree_min_age_minutes":minutes,"target_min_age_minutes":minutes,
            "low_disk_target_min_age_minutes":minutes,"min_free_gb":{"type":"integer","minimum":0}
        }});
        let paths = json!({"type":"array","items":{"type":"string"}});
        let bytes = json!({"type":["integer","null"],"minimum":0});
        let issues = json!({"type":"array","items":{"type":"object","properties":{
            "path":{"type":"string"},"reason":{"type":"string"}}}});
        let report = json!({"type":"object","properties":{"run_id":{"type":"string"},"dry_run":{"type":"boolean"},
            "budget_exhausted":{"type":"boolean"},"reason":{"type":"string"},"before_free_bytes":bytes,
            "after_free_bytes":bytes,"reclaimed_bytes":{"type":"integer"},"removed_worktrees":paths,
            "removed_targets":paths,"candidates":paths,"skipped":issues,"partially_removed":issues,
            "finished_at":{"type":"integer"},"last_full_sweep":{"type":["integer","null"]},
            "last_attempt":{"type":["integer","null"]},"next_root":{"type":["integer","null"],"minimum":0},
            "child_cursors":{"type":"object","additionalProperties":{"type":"string"}},
            "error":{"type":["object","null"],"additionalProperties":true}}});
        let receipt = json!({"type":"object","additionalProperties":false,
            "required":["accepted","run_id","reason","dry_run","status_url"],"properties":{
            "accepted":{"type":"boolean","const":true},"run_id":{"type":"string"},"reason":{"type":"string"},
            "dry_run":{"type":"boolean"},"status_url":{"type":"string"}}});
        return match route.method {
            "GET" => read(media(json!({"type":"object","properties":{
                "config":config,"root_errors":issues,"last_report":{"anyOf":[report,{"type":"null"}]},
                "disk_free_gb":{"type":["number","null"]},"estop":{"type":"boolean"},
                "next_scheduled_sweep":{"type":["integer","null"]}
            }}))),
            "PATCH" => write(media(config.clone()),media(config)),
            "POST" => write(media(json!({"type":"object","additionalProperties":false,
                "required":["dry_run","scope","reason"],"properties":{
                "dry_run":{"type":"boolean"},"scope":{"enum":["all","worktrees","targets"]},
                "reason":{"type":"string","minLength":1,"maxLength":128}
            }})),media(receipt)),
            _ => unreachable!(),
        };
    }
    match (route.method, route.path) {
        ("GET", "/v1/analytics/fleet-scorecard") => read(content::<FleetScorecardResponse>(schemas)),
        ("GET", "/v1/analytics/export") => {
            let mut media = content::<FleetScorecardResponse>(schemas);
            media["text/csv"] = json!({"schema": {"type": "string"}});
            read(media)
        }
        ("GET", "/v1/analytics/digest/weekly") => read(json!({"text/markdown": {"schema": {"type": "string"}}})),
        ("GET", "/v1/traces") => read(content::<TraceListResponse>(schemas)),
        ("DELETE", "/v1/traces") => read(content::<TraceDeletedResponse>(schemas)),
        ("GET", "/v1/traces/{id}") => read(content::<TraceDetailResponse>(schemas)),
        ("GET", "/v1/traces/policy") => read(content::<TracePolicyResponse>(schemas)),
        ("PUT", "/v1/traces/policy") => write(
            content::<TraceRetentionPolicy>(schemas),
            content::<TracePolicyResponse>(schemas),
        ),
        ("GET", "/v1/token-efficiency/status") => read(content::<EfficiencyStatus>(schemas)),
        ("POST", "/v1/token-efficiency/apply") => write(
            content::<EfficiencyApply>(schemas), content::<EfficiencyReport>(schemas),
        ),
        ("POST", "/v1/token-efficiency/rollback") => write(
            content::<EfficiencyRollback>(schemas), content::<EfficiencyRestored>(schemas),
        ),
        ("GET", "/v1/slot-refill/pools") => read(content::<ProjectPoolsResponse>(schemas)),
        ("GET", "/v1/hooks/health") => read(content::<HealthReport>(schemas)),
        ("POST", "/v1/hooks/repair") => write(
            content::<HookRepairRequest>(schemas),
            content::<RepairReport>(schemas),
        ),
        ("GET", "/v1/rag/threads/search") => read(content::<ThreadRagSearchResult>(schemas)),
        ("POST", "/v1/rag/threads/search") => write(
            content::<ThreadRagQuery>(schemas),
            content::<ThreadRagSearchResult>(schemas),
        ),
        ("GET", "/v1/rag/engine") => read(content::<RagEngineResponse>(schemas)),
        ("POST", "/v1/rag/engine") => write(
            content::<RagEngineUpdate>(schemas),
            content::<RagEngineUpdated>(schemas),
        ),
        ("POST", "/v1/prompt") => write(
            content::<PromptRequest>(schemas),
            content::<PromptResponse>(schemas),
        ),
        ("GET", "/v1/threads/{id}") => read(content::<ThreadResponse>(schemas)),
        ("PATCH", "/v1/threads/{id}") => write(
            content::<ThreadPatch>(schemas),
            content::<ThreadPatched>(schemas),
        ),
        ("DELETE", "/v1/threads/{id}") => read(content::<ThreadDeleted>(schemas)),
        ("POST", "/v1/backlog/propose") => write(
            content::<BacklogProposal>(schemas),
            content::<BacklogProposalResponse>(schemas),
        ),
        ("POST", "/v1/backlog/{id}/promote") => write(
            content::<BacklogPromotion>(schemas),
            content::<BacklogReviewResponse>(schemas),
        ),
        ("POST", "/v1/backlog/{id}/dismiss") => write(
            content::<BacklogDismissal>(schemas),
            content::<BacklogReviewResponse>(schemas),
        ),
        ("POST", "/v1/backlog/{id}/close") => write(
            content::<CloseBacklogRequest>(schemas),
            content::<BacklogClosed>(schemas),
        ),
        ("POST", "/v1/backlog/split-slice") => write(
            content::<SplitSliceRequest>(schemas),
            content::<SplitSliceResponse>(schemas),
        ),
        ("POST", "/v1/backlog/claim-next") => write(
            content::<ClaimNextBacklogRequest>(schemas),
            content::<BacklogLeaseResponse>(schemas),
        ),
        ("POST", "/v1/backlog/{id}/claim") => write(
            content::<ClaimBacklogRequest>(schemas),
            content::<BacklogLeaseResponse>(schemas),
        ),
        ("POST", "/v1/backlog/{id}/heartbeat") => write(
            content::<HeartbeatBacklogRequest>(schemas),
            content::<BacklogHeartbeatResponse>(schemas),
        ),
        ("POST", "/v1/backlog/{id}/release") => write(
            content::<ReleaseBacklogRequest>(schemas),
            content::<BacklogLeaseEnded>(schemas),
        ),
        ("POST", "/v1/backlog/{id}/complete") => write(
            content::<CompleteBacklogRequest>(schemas),
            content::<BacklogLeaseEnded>(schemas),
        ),
        ("POST", "/v1/schedules/{id}/run") => write(
            content::<RunScheduleRequest>(schemas),
            content::<ScheduleQueued>(schemas),
        ),
        ("GET" | "DELETE", schedule_state::NOTEPAD) => {
            read(content::<ScheduleNotepadResponse>(schemas))
        }
        ("PUT", schedule_state::NOTEPAD) => write(
            content::<SetScheduleNote>(schemas),
            content::<ScheduleNotepadResponse>(schemas),
        ),
        ("GET", schedule_incidents::INCIDENTS) => read(content::<ScheduleIncidentsResponse>(schemas)),
        ("PATCH", schedule_incidents::INCIDENT) => write(
            content::<UpdateScheduleIncident>(schemas),
            content::<ScheduleIncidentResponse>(schemas),
        ),
        ("GET", "/v1/projects/{project_id}/memory") => read(content::<ProjectMemoryList>(schemas)),
        ("POST", "/v1/projects/{project_id}/memory") => write(
            content::<CreateProjectMemory>(schemas),
            content::<ProjectMemoryResponse>(schemas),
        ),
        ("PATCH", "/v1/projects/{project_id}/memory/{id}") => write(
            content::<PatchProjectMemory>(schemas),
            content::<ProjectMemoryResponse>(schemas),
        ),
        ("DELETE", "/v1/projects/{project_id}/memory/{id}") => {
            read(content::<ProjectMemoryDeleted>(schemas))
        }
        ("GET", TURN_EVENTS) => read(content::<TurnEventsResponse>(schemas)),
        ("GET", TURN_SETTLEMENT) => read(content::<TurnSettlementResponse>(schemas)),
        ("POST", "/v1/push/register") => write(content::<PushRegister>(schemas), content::<PushResponse>(schemas)),
        ("POST", "/v1/push/unregister") => write(content::<PushUnregister>(schemas), content::<PushResponse>(schemas)),
        ("GET" | "DELETE", "/v1/estop") => read(content::<EstopStatus>(schemas)),
        ("GET", "/v1/peers") => read(json!({"application/json": {"schema": {"anyOf": [
            schemas.subschema_for::<PeerReadinessView>(), {"type": "object", "additionalProperties": true}
        ]}}})),
        ("GET", ONBOARDING_DISCOVER) => read(content::<OnboardingDiscovery>(schemas)),
        ("POST", ONBOARDING_PLAN) => write(content::<OnboardingDesired>(schemas), content::<OnboardingPlan>(schemas)),
        ("POST", ONBOARDING_APPLY) => write(content::<OnboardingApply>(schemas), content::<OnboardingReceipt>(schemas)),
        ("POST", ONBOARDING_VERIFY) => write(content::<OnboardingVerifyRequest>(schemas), content::<OnboardingVerifyResponse>(schemas)),
        ("POST", "/v1/estop" | "/v1/peers/estop") => write(content::<EstopRequest>(schemas), content::<EstopStatus>(schemas)),
        ("GET", "/v1/health") => read(content::<HealthResponse>(schemas)),
        ("GET", "/v1/ready") => read(content::<ReadyResponse>(schemas)),
        ("GET", "/v1/status") => read(content::<StatusResponse>(schemas)),
        ("GET", AUTH_STATUS) => read(content::<AuthStatus>(schemas)),
        ("POST", AUTH_INIT) => write(
            content::<AuthInitRequest>(schemas),
            content::<AuthInitResponse>(schemas),
        ),
        ("POST", AUTH_LOGIN) => write(
            content::<LoginRequest>(schemas),
            content::<SessionResponse>(schemas),
        ),
        ("POST", AUTH_LOGOUT) => read(content::<SessionResponse>(schemas)),
        ("POST", PAIRING_BEGIN) => write(
            content::<PairingBeginRequest>(schemas),
            content::<PairingGrant>(schemas),
        ),
        ("POST", PAIRING_APPROVE) => write(
            content::<PairingApproveRequest>(schemas),
            content::<PairingApproved>(schemas),
        ),
        ("POST", PAIRING_DISCONNECT) => write(
            content::<PairingDisconnectRequest>(schemas),
            content::<PairingDisconnected>(schemas),
        ),
        ("GET", PAIRING_SESSIONS) => read(content::<PairingSessions>(schemas)),
        ("POST", PAIRING_DEVICE) => write(
            content::<PairingDeviceRequest>(schemas),
            content::<PairingDeviceIssued>(schemas),
        ),
        ("GET", DOCTOR) => read(content::<DoctorResponse>(schemas)),
        ("GET", "/v1/providers") => read(content::<ProvidersResponse>(schemas)),
        ("GET", "/v1/providers/auth") => read(content::<ProviderAuthResponse>(schemas)),
        ("POST", "/v1/providers/pacing-mode") => write(
            content::<ProviderPacingRequest>(schemas),
            content::<ProviderPacingResponse>(schemas),
        ),
        ("GET", "/v1/toggles") => read(content::<TogglesResponse>(schemas)),
        ("POST" | "PATCH", "/v1/toggles") => write(
            content::<TogglePatch>(schemas),
            content::<TogglesResponse>(schemas),
        ),
        ("GET", "/v1/schedules") => read(content::<SchedulesResponse>(schemas)),
        ("POST", "/v1/schedules") => write(
            content::<CreateScheduleRequest>(schemas),
            content::<ScheduleResponse>(schemas),
        ),
        ("GET", "/v1/loops/catalog") => read(content::<LoopCatalogResponse>(schemas)),
        ("POST", "/v1/loops/toggle") => write(
            content::<LoopRequest>(schemas),
            content::<LoopResponse>(schemas),
        ),
        ("GET", "/v1/backlog") => read(content::<BacklogResponse>(schemas)),
        ("POST", "/v1/backlog") => write(
            content::<BacklogRequest>(schemas),
            content::<BacklogMutationResponse>(schemas),
        ),
        ("GET", "/v1/delegates") => read(content::<DelegatesResponse>(schemas)),
        ("POST", "/v1/delegates") => write(
            content::<DelegateRequest>(schemas),
            content::<DelegateResponse>(schemas),
        ),
        ("GET", "/v1/approvals") => read(content::<ApprovalsResponse>(schemas)),
        ("POST", "/v1/approvals/{id}/decide") => write(
            content::<DecisionInput>(schemas),
            content::<DecisionResponse>(schemas),
        ),
        ("POST", APPROVAL_RESPOND) => write(
            content::<ApprovalRespondInput>(schemas),
            content::<ApprovalReceipt>(schemas),
        ),
        ("POST", APPROVAL_CHECK) => write(
            content::<ApprovalCheckInput>(schemas),
            content::<ApprovalReceipt>(schemas),
        ),
        ("GET", "/v1/secrets/pending") => read(content::<ApprovalSecretsResponse>(schemas)),
        ("POST", "/v1/secrets/{id}/submit") => write(
            content::<ApprovalSecretSubmit>(schemas),
            content::<ApprovalSecretReceipt>(schemas),
        ),
        ("POST", "/v1/secrets/{id}/cancel") => write(
            content::<ApprovalSecretCancel>(schemas),
            content::<ApprovalSecretReceipt>(schemas),
        ),
        ("GET", "/v1/runtime-requests") => read(content::<RuntimeRequestsResponse>(schemas)),
        ("POST", "/v1/runtime-requests") => write(
            content::<RuntimeRequestInput>(schemas),
            content::<RuntimeRequestResponse>(schemas),
        ),
        ("POST", "/v1/runtime-requests/{id}/cancel") => write(
            content::<RuntimeRequestCancel>(schemas),
            content::<RuntimeRequestResponse>(schemas),
        ),
        ("POST", "/v1/runtime-requests/{id}/consume") => write(
            content::<RuntimeRequestConsume>(schemas),
            content::<RuntimeRequestResponse>(schemas),
        ),
        ("GET", MESSAGES) => read(content::<PollMessagesResponse>(schemas)),
        ("POST", MESSAGES) => write(
            content::<SendMessageRequest>(schemas),
            content::<SendMessageResponse>(schemas),
        ),
        ("POST", MESSAGE_ACK) => write(
            content::<AckMessageRequest>(schemas),
            content::<AckMessageResponse>(schemas),
        ),
        ("GET", DELIVERIES) => read(content::<DeliveriesResponse>(schemas)),
        ("POST", DELIVERY_REPLAY) => write(
            content::<DeliveryReplayRequest>(schemas),
            content::<DeliveryActionResponse>(schemas),
        ),
        ("POST", DELIVERY_DISCARD) => write(
            content::<DeliveryDiscardRequest>(schemas),
            content::<DeliveryActionResponse>(schemas),
        ),
        ("GET", DEAD_TARGETS) => read(content::<DeadTargetsResponse>(schemas)),
        ("POST", DEAD_TARGETS_CLEAR) => write(
            content::<DeadTargetsClearRequest>(schemas),
            content::<DeadTargetsClearResponse>(schemas),
        ),
        ("POST", PREVIEW_SNAPSHOT) => write(
            content::<PreviewSnapshotRequest>(schemas),
            content::<PreviewSnapshotResponse>(schemas),
        ),
        ("GET", ROUTE_WORKSPACE_FILE) => read(content::<WorkspaceFileResponse>(schemas)),
        ("GET", ROUTE_MEDIA_PROBE) => read(content::<MediaProbeResponse>(schemas)),
        ("POST", ROUTE_PREVIEW_HTML_PREPARE) => write(
            content::<HtmlPreviewPrepareRequest>(schemas),
            content::<HtmlPreviewPrepareResponse>(schemas),
        ),
        ("POST", PREVIEW_FETCH) => write(
            content::<PreviewFetchRequest>(schemas),
            content::<PreviewFetchResponse>(schemas),
        ),
        ("GET", LOOP_GUARD) => read(content::<LoopGuardResponse>(schemas)),
        ("PUT", LOOP_GUARD) => write(
            content::<LoopGuardSettings>(schemas),
            content::<LoopGuardResponse>(schemas),
        ),
        _ => (None, None),
    }
}

// Keep each path and schema on its own line for stable, local diffs.
fn render(value: &Value, indent: &str) -> String {
    let entries = value.as_object().expect("OpenAPI section");
    let nested = format!("{indent}  ");
    let lines = entries.iter().map(|(key, entry)| {
        let name = serde_json::to_string(key).unwrap();
        let body = match key.as_str() {
            "components" | "schemas" | "paths" => render(entry, &nested),
            _ => entry.to_string(),
        };
        format!("{nested}{name}: {body}")
    }).collect::<Vec<_>>();
    format!("{{\n{}\n{indent}}}", lines.join(",\n"))
}

fn owner_note(route: &Route) -> Option<&'static str> {
    Some(match (route.method, route.path) {
        ("POST", AUTH_INIT) => concat!(
            "Local browser on the host computer only, with a matching Origin. confirmation_code comes from ",
            "fleet-watch auth confirm-init on that computer, works once and expires after two minutes. ",
            "A bearer token is always refused, with or without a code."
        ),
        ("GET", "/v1/approvals") => concat!(
            "A bearer token reads native approvals only. A signed-in browser session also gets t3. ",
            "Any t3 status other than ok means the T3 requests are unknown, not absent."
        ),
        ("POST", APPROVAL_RESPOND) => concat!(
            "Requires a browser session whose owner was confirmed on the host computer, and a matching Origin. ",
            "Bearer, paired and linked-computer credentials are refused. A 202 means the outcome is unconfirmed. ",
            "Use check, never a second reply."
        ),
        ("POST", APPROVAL_CHECK) => {
            "Same access as respond. Reads the saved receipt for one attempt and sends nothing to T3."
        }
        _ => return None,
    })
}

/// These accept the owner's browser session. A bearer is refused.
fn is_owner_only(route: &Route) -> bool {
    matches!(
        route.path,
        "/v1/peers/pairing-code"
            | APPROVAL_RESPOND
            | APPROVAL_CHECK
            | "/v1/secrets/pending"
            | "/v1/secrets/{id}/submit"
            | "/v1/secrets/{id}/cancel"
    )
}

fn main() {
    let mut settings = SchemaSettings::draft2020_12();
    settings.definitions_path = "/components/schemas".into();
    let mut schemas = settings.into_generator();
    let error = content::<ErrorEnvelope>(&mut schemas);
    let mut paths = BTreeMap::new();
    for route in CANONICAL_V1_ROUTES {
        let security = if route.path == AUTH_LOGOUT {
            // Logout also clears a stale or missing cookie. A bearer cannot select the session.
            vec![
                object([(SESSION, Value::Array(vec![]))]),
                object([(STAGING_SESSION, Value::Array(vec![]))]),
                object([]),
            ]
        } else if route.path == "/v1/peers/estop" {
            vec![json!({"peerSession": [], "peerSignature": []})]
        } else if route.path == AUTH_INIT {
            // The local cookie only opens setup. The body code proves the owner is present.
            vec![object([("localBootstrapCookie", Value::Array(vec![]))])]
        } else if is_owner_only(route) {
            vec![
                object([(SESSION, Value::Array(vec![]))]),
                object([(STAGING_SESSION, Value::Array(vec![]))]),
            ]
        } else if matches!(
            route.path,
            ROUTE_MEDIA_PROBE | ROUTE_PREVIEW_HTML_PREPARE | ROUTE_WORKSPACE_FILE
                | "/v1/rag/threads/search"
                | "/v1/rag/engine"
                | "/v1/prompt"
                | "/v1/threads/{id}"
                | "/v1/backlog/propose"
                | "/v1/backlog/{id}/promote"
                | "/v1/backlog/{id}/dismiss"
                | "/v1/backlog/{id}/close"
                | "/v1/approvals"
                | "/v1/backlog/split-slice"
                | "/v1/backlog/claim-next"
                | "/v1/backlog/{id}/claim"
                | "/v1/backlog/{id}/heartbeat"
                | "/v1/backlog/{id}/release"
                | "/v1/backlog/{id}/complete"
                | "/v1/schedules/{id}/run"
                | schedule_state::NOTEPAD
                | schedule_incidents::INCIDENTS
                | schedule_incidents::INCIDENT
        ) {
            // Web hosts also accept session cookies, with Origin checks on mutations.
            vec![
                object([("bearerAuth", Value::Array(vec![]))]),
                object([(SESSION, Value::Array(vec![]))]),
                object([(STAGING_SESSION, Value::Array(vec![]))]),
            ]
        } else if route.requires_auth {
            vec![object([("bearerAuth", Value::Array(vec![]))])]
        } else {
            vec![]
        };
        let (request, body) = bodies(route, &mut schemas);
        let mut responses = json!({"2XX": {"description": "Successful operation"}});
        if route.path == "/v1/sync/stream" {
            responses["101"] = json!({"description": "WebSocket obp.v1, one OBP/1 frame per binary message"});
            responses["400"] = json!({"description": "Invalid WebSocket upgrade", "content": error});
            responses["401"] = json!({"description": "Authentication required. Do not fall back to SSE.", "content": error});
            responses["403"] = json!({"description": "Permission denied. Do not fall back to SSE.", "content": error});
            responses["503"] = json!({"description": "Subscription unavailable", "content": error});
        }
        if route.method == "GET"
            && matches!(
                route.path,
                "/v1/status"
                    | "/v1/providers"
                    | "/v1/delegates"
                    | "/v1/pacing"
                    | "/v1/capabilities"
                    | "/v1/live"
                    | "/v1/threads/{id}"
                    | "/v1/threads"
                    | fw_contract::thread_api::T3_THREADS
                    | fw_contract::thread_api::T3_THREAD
                    | "/v1/rag/query"
            )
        {
            responses["304"] = json!({"description": "Not Modified"});
        }
        if let Some(body) = body {
            if route.path == "/v1/ready" {
                responses["503"] =
                    json!({"description": "Snapshot unavailable or stale", "content": body});
            }
            if matches!(route.path, MESSAGES | MESSAGE_ACK) {
                responses["503"] = json!({"description": "Mailbox unavailable", "content": error});
            }
            if route.method == "POST" && route.path == MESSAGES {
                responses["409"] = json!({
                    "description": "ML delivery refused. Includes the scrubbed receipt.",
                    "content": content::<RefusedMessageResponse>(&mut schemas)
                });
            }
            if matches!(route.path, "/v1/backlog/propose" | "/v1/backlog/{id}/promote" | "/v1/backlog/{id}/dismiss") {
                responses["409"] = json!({"description": "Capacity or review status conflict", "content": error});
            } else if route.method == "POST" && route.path.starts_with("/v1/backlog/") && !route.path.ends_with("/close") {
                responses["409"] = json!({
                    "description": "The lease was refused. No task changed owner.",
                    "content": content::<BacklogLeaseConflict>(&mut schemas)
                });
                responses["503"] = json!({
                    "description": "Main cannot be reached or is not configured. No lease was granted here.",
                    "content": error
                });
            }
            responses["2XX"]["content"] = body;
            responses["default"] = json!({"description": "Daemon error", "content": error});
        }
        if (route.method, route.path) == ("GET", EVENT_STREAM) {
            responses["200"] = json!({
                "description": "Event stream, open until the client or daemon closes it",
                "content": {"text/event-stream": {"schema": {"type": "string"}}}
            });
            responses["400"] = json!({"description": "Unknown or repeated query parameter", "content": error});
            responses["503"] = json!({"description": "Too many subscribers, or the stream is closed", "content": error});
        }
        let mut operation = BTreeMap::from([
            ("summary", route.summary.into()),
            ("x-audience", format!("{:?}", route.audience).into()),
            ("security", Value::Array(security)),
            ("responses", responses),
        ]);
        if let Some(text) = owner_note(route) {
            operation.insert("description", text.into());
        }
        match (route.method, route.path) {
            ("GET", "/v1/rag/threads/search") => {
                operation.insert("description", "Supply q or its alias query.".into());
            }
            ("GET", "/v1/token-economics") => {
                operation.insert(
                    "description",
                    concat!(
                        "The optional usage_anchor object compares local token estimates with ",
                        "provider-reported prompt tokens for recent prompts. It is omitted until a ",
                        "prompt completes. Its token and drift fields are null when status is ",
                        "unknown, never zero."
                    ).into(),
                );
            }
            ("GET", EVENT_STREAM) => {
                operation.insert(
                    "description",
                    concat!(
                        "Resume after an event ID with Last-Event-ID or since. The header wins. ",
                        "A cursor that cannot be resumed gets stream_reset and resnapshot_required ",
                        "before live events. When the daemon requires a bearer token, each connection ",
                        "also gets an open_requests event, ",
                        "repeated on change, with references to open approvals and secret requests. ",
                        "It has no ID and is never replayed."
                    ).into(),
                );
            }
            ("GET", "/v1/peers") => {
                operation.insert("description", concat!(
                    "Use view=readiness for the separately versioned readiness view. Its agents are available ",
                    "runners and its runs are recent workers. The default view is unchanged."
                ).into());
            }
            ("GET", "/v1/fleet/threads") => {
                operation.insert("description", concat!(
                    "Returns hosts with active threads grouped by computer. Unavailable hosts have null threads. ",
                    "Set local_only=1 to exclude all linked computers. Other query values are rejected."
                ).into());
            }
            ("GET", "/v1/live") => {
                operation.insert(
                    "description",
                    concat!(
                        "Served from a short-lived snapshot. Send its ETag in If-None-Match to get ",
                        "304 while it is current. Use view=summary for counts and status only. Its ",
                        "tag ignores generated_at. Use refresh=1 to rerun every probe first."
                    ).into(),
                );
            }
            ("GET", "/v1/threads/{id}") => {
                operation.insert(
                    "description",
                    concat!(
                        "Returns up to 20 messages by default. Use cursor for older messages ",
                        "with or without max_bytes. Setting max_bytes replaces the row limit. ",
                        "Use full=1 alone for a full export or preview=1 for a single truncated ",
                        "message preview. Preview accepts cursor but excludes max_bytes. ",
                        "subthread_total and subthread_running are exact. delegates holds the ",
                        "running subthreads and the newest finished ones."
                    ).into(),
                );
            }
            ("DELETE", schedule_state::NOTEPAD) => {
                operation.insert(
                    "description",
                    "Supply exactly one of key or all=true. A delete without either is refused.".into(),
                );
            }
            _ => {}
        }
        if let Some(request) = request {
            let required = !matches!(route.path, "/v1/backlog/{id}/promote" | "/v1/estop" | "/v1/peers/estop" | "/v1/schedules/{id}/run" | "/v1/hooks/repair"
                | PREVIEW_SNAPSHOT
                | MESSAGE_ACK | DELIVERY_REPLAY | DELIVERY_DISCARD | DEAD_TARGETS_CLEAR);
            operation.insert(
                "requestBody",
                json!({"required": required, "content": request}),
            );
        }
        let mut parameters = Vec::new();
        if route.path == "/v1/peers/estop" {
            use fw_contract::peer_identity::*;
            for name in [
                HEADER_PEER_SENDER, HEADER_PEER_RECEIVER, HEADER_PEER_KEY_ID,
                HEADER_PEER_TIMESTAMP, HEADER_PEER_NONCE, HEADER_PEER_BODY_SHA256,
            ] {
                parameters.push(json!({"name": name, "in": "header", "required": true,
                    "schema": {"type": "string"}}));
            }
        }
        for name in ["project_id", "id", "run"] {
            if route.path.contains(&format!("{{{name}}}")) {
                parameters.push(object([
                    ("name", name.into()),
                    ("in", "path".into()),
                    ("required", true.into()),
                    ("schema", object([("type", "string".into())])),
                ]));
            }
        }
        if (route.method, route.path) == ("GET", EVENT_STREAM) {
            parameters.push(json!({
                "name": "Last-Event-ID", "in": "header", "required": false,
                "schema": {"type": "string"}
            }));
        }
        let removes_note = route.method == "DELETE" && route.path == schedule_state::NOTEPAD;
        let removes_traces = route.method == "DELETE" && route.path == "/v1/traces";
        let resumes = route.method == "DELETE" && route.path == "/v1/estop";
        if resumes {
            operation.insert("description", "Supply activated_at and activated_by together, in that order, to resume only the confirmed stop. A changed record returns 409.".into());
        }
        if route.method == "GET" || removes_note || removes_traces || resumes {
            let query: &[(&str, &str)] = match route.path {
                "/v1/estop" if resumes => &[("activated_at", "string"), ("activated_by", "string")],
                schedule_state::NOTEPAD if removes_note => &[("key", "string"), ("all", "boolean")],
                EVENT_STREAM => &[("since", "string")],
                "/v1/analytics/digest/weekly" => &[("end_day", "integer")],
                "/v1/analytics/fleet-scorecard" => &[("window", "string"), ("repo", "string"), ("group_by", "string")],
                "/v1/analytics/export" => &[
                    ("window", "string"), ("repo", "string"), ("group_by", "string"),
                    ("format", "string"), ("gzip", "boolean"),
                ],
                "/v1/traces" if removes_traces => &[("thread_id", "string")],
                "/v1/traces" => &[("thread_id", "string"), ("before_id", "integer"), ("limit", "integer")],
                "/v1/traces/{id}" => &[("offset", "integer"), ("limit", "integer")],
                "/v1/peers" => &[("view", "string")],
                "/v1/fleet/threads" => &[("local_only", "integer")],
                "/v1/live" => &[("view", "string"), ("refresh", "integer")],
                ROUTE_MEDIA_LOCAL => &[("path", "string"), ("download", "integer")],
                ROUTE_WORKSPACE_FILE => &[("path", "string"), ("root", "string")],
                ROUTE_MEDIA_PROBE => &[("path", "string")],
                "/v1/projects/{project_id}/memory" => &[("q", "string"), ("limit", "integer")],
                TURN_EVENTS => &[
                    ("after_seq", "integer"),
                    ("limit", "integer"),
                    ("thread_id", "string"),
                ],
                MESSAGES => &[
                    ("to", "string"),
                    ("since", "integer"),
                    ("limit", "integer"),
                    ("include_refused", "boolean"),
                ],
                DELIVERIES => &[
                    ("state", "string"),
                    ("target", "string"),
                    ("limit", "integer"),
                    ("before", "integer"),
                ],
                TURN_SETTLEMENT => &[("thread_id", "string"), ("prompt_id", "string")],
                "/v1/threads/{id}" => &[
                    ("max_bytes", "integer"),
                    ("cursor", "string"),
                    ("full", "integer"),
                    ("preview", "integer"),
                ],
                "/v1/rag/threads/search" => &[
                    ("q", "string"),
                    ("query", "string"),
                    ("project_id", "string"),
                    ("thread_id", "string"),
                    ("role", "string"),
                    ("limit", "integer"),
                    ("include_delegates", "boolean"),
                ],
                _ => &[],
            };
            for &(name, kind) in query {
                let schema = if name == "window" {
                    json!({"type": kind, "enum": ["7d", "30d", "90d"], "default": "30d"})
                } else if name == "group_by" {
                    json!({"type": kind, "enum": ["none", "repo", "model", "task_class", "wave"]})
                } else if name == "format" {
                    json!({"type": kind, "enum": ["json", "csv"], "default": "json"})
                } else if name == "end_day" {
                    json!({"type": kind, "description": "Inclusive end date in YYYYMMDD format"})
                } else if name == "max_bytes" {
                    json!({"type": kind, "minimum": 1, "maximum": 768 * 1024})
                } else if name == "view" && route.path == "/v1/peers" {
                    json!({"type": kind, "enum": ["readiness"]})
                } else if name == "view" {
                    json!({"type": kind, "enum": ["full", "summary"], "default": "full"})
                } else if name == "refresh" {
                    json!({"type": kind, "enum": [0, 1]})
                } else if matches!(name, "full" | "preview" | "local_only" | "download") {
                    json!({"type": kind, "enum": [1]})
                } else {
                    json!({"type": kind})
                };
                parameters.push(object([
                    ("name", name.into()),
                    ("in", "query".into()),
                    ("required", (name == "path" && matches!(route.path, ROUTE_MEDIA_LOCAL | ROUTE_MEDIA_PROBE | ROUTE_WORKSPACE_FILE)).into()),
                    ("schema", schema),
                ]));
            }
        }
        if !parameters.is_empty() {
            operation.insert("parameters", Value::Array(parameters));
        }
        if let Some(target) = route.alias_of {
            operation.insert("x-alias-of", target.into());
        }
        fw_contract::thread_api::describe(route, &mut operation, &mut schemas);
        if route.path == ROUTE_MEDIA_LOCAL {
            let parameters = operation.get_mut("parameters").unwrap().as_array_mut().unwrap();
            for name in ["Range", "If-Range"] {
                parameters.push(json!({"in":"header", "name":name, "required":false, "schema":{"type":"string"}}));
            }
            let responses = operation.get_mut("responses").unwrap();
            for mime in ["image/svg+xml", "application/pdf", "video/mp4", "video/quicktime", "video/webm",
                         "audio/mpeg", "audio/wav", "audio/ogg", "audio/mp4"] {
                responses["2XX"]["content"][mime] = json!({"schema":{"type":"string","format":"binary"}});
            }
            responses["206"] = responses["2XX"].clone();
            responses["206"]["description"] = json!("Single byte range. Open-ended requests return up to 4 MiB.");
            responses["416"] = json!({"description":"Invalid or unsatisfiable byte range"});
            for code in ["206", "416"] {
                responses[code]["headers"]["Content-Range"] = json!({"schema":{"type":"string"}});
            }
        }
        let methods = paths.entry(route.path).or_insert_with(BTreeMap::new);
        let previous = methods.insert(route.method.to_ascii_lowercase(), operation);
        assert!(previous.is_none(), "duplicate operation: {route:?}");
    }
    let bearer = object([("type", "http".into()), ("scheme", "bearer".into())]);
    let schemes = object([
        ("bearerAuth", bearer),
        ("peerSession", json!({"type": "apiKey", "in": "header", "name": "Authorization",
            "description": "Peer followed by a space and the linked computer's session token."})),
        ("peerSignature", json!({"type": "apiKey", "in": "header",
            "name": fw_contract::peer_identity::HEADER_PEER_SIGNATURE,
            "description": "Ed25519 signature of the canonical orbis-peer-v1 request."})),
        ("localBootstrapCookie", json!({"type": "apiKey", "in": "cookie", "name": "fw_session",
            "description": "Set by the dashboard on the host computer before login exists (fw_session_staging on staging). It proves nothing about the person."})),
        (SESSION, cookie("fw_session")),
        (STAGING_SESSION, cookie("fw_session_staging")),
    ]);
    let mut doc = object([
        ("openapi", "3.1.0".into()),
        (
            "info",
            object([
                ("title", "Orbis daemon core operations".into()),
                ("version", "1.0.0".into()),
            ]),
        ),
        (
            "components",
            object([
                ("securitySchemes", schemes),
                ("schemas", Value::Object(schemas.take_definitions(true))),
            ]),
        ),
        ("paths", to_value(paths).unwrap()),
    ]);
    doc.sort_all_objects();
    let output = render(&doc, "") + "\n";
    if std::env::args().nth(1).as_deref() == Some("--stdout") {
        print!("{output}");
    } else {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        std::fs::write(root.join("docs/openapi.v1.json"), output).unwrap();
    }
}
