//! OpenAPI additions for the daemon's thread and T3 projections.
use crate::{
    ROUTE_MEDIA_LOCAL, Route, T3_ATTACHMENT,
    operations::{ThreadMessage, ThreadRecord},
    payload::ErrorEnvelope,
};
use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const T3_THREADS: &str = "/v1/integrations/t3/threads";
pub const T3_THREAD: &str = "/v1/integrations/t3/threads/{id}";
pub const T3_SEND: &str = "/v1/integrations/t3/threads/{id}/send";
pub const T3_MESSAGE: &str = "/v1/integrations/t3/threads/{id}/messages/{message_id}";
pub const T3_OUTPUTS: &str = "/v1/integrations/t3/outputs";
pub const INTERRUPT: &str = "/v1/threads/{id}/interrupt";
pub const CONTEXT: &str = "/v1/threads/{id}/context";
pub const CLEAR: &str = "/v1/threads/{id}/clear";
pub const MESSAGES: &str = "/v1/threads/{id}/messages";
pub const THREAD_OUTPUT: &str = "/v1/thread-output";
pub const MAX_THREAD_ID_LEN: usize = 128;
pub const OUTPUT_ID_PATTERN: &str = r"^(?!\.$)(?!.*\.\.)[a-zA-Z0-9:_.-]+$";

/// Thread output and prompt trace IDs share the same bounded ASCII grammar.
#[must_use]
pub fn is_valid_thread_output_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_THREAD_ID_LEN {
        return false;
    }
    if id.contains("..") || id == "." {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadInterruptRequest {
    /// Only stop this accepted prompt. An empty body or {} targets the current prompt.
    #[serde(default)]
    #[schemars(with = "String", extend("pattern" = OUTPUT_ID_PATTERN, "minLength" = 1, "maxLength" = MAX_THREAD_ID_LEN))]
    pub expected_prompt_id: Option<String>,
}

#[derive(JsonSchema)]
pub struct ThreadInterruptResponse {
    pub thread_id: String,
    #[schemars(extend("const" = true))]
    pub interrupt_requested: bool,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClearThreadBody {
    pub expected_last_message_id: String,
    pub handoff_summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadContextAction {
    ClearAndRestore,
    ClearContext,
}

#[derive(serde::Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadContextRequest {
    pub action: ThreadContextAction,
}

#[derive(serde::Serialize, JsonSchema)]
pub struct ThreadContextResponse {
    pub schema_version: u8,
    pub thread_key: String,
    pub action: ThreadContextAction,
    /// The newly verified handoff. Absent for a clean context.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bookmark_sha256: Option<String>,
    /// Accepted fresh turn on T3. Native context changes do not start a turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

#[derive(JsonSchema)]
pub struct ThreadClearResponse {
    pub schema_version: u8,
    pub thread: ThreadRecord,
}

#[derive(JsonSchema)]
pub struct ThreadOutputMessage {
    pub role: String,
    pub content: String,
    #[serde(default)]
    #[schemars(with = "String")]
    pub timestamp: Option<String>,
}

#[derive(JsonSchema)]
pub struct ThreadOutputResponse {
    #[schemars(extend("const" = true))]
    pub ok: bool,
    pub thread_id: String,
    #[schemars(extend("maxItems" = 200))]
    pub messages: Vec<ThreadOutputMessage>,
}

// These keys are always present. An unknown count is null, never an inferred zero.
#[derive(JsonSchema)]
#[schemars(inline)]
#[serde(untagged)]
pub enum Nullable<T> {
    Present(T),
    Null(()),
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadCreateRequest {
    pub id: Option<String>,
    pub title: Option<String>,
    /// Omit to use the default provider. Null is rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub provider: Option<String>,
    /// Omit to use the default model. Null is rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub model: Option<String>,
    pub project_id: Option<String>,
    /// Null or "" uses the model default.
    pub effort: Option<String>,
    pub initial_message: Option<String>,
}

#[derive(JsonSchema)]
pub struct ThreadSummary {
    /// The computer that runs this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    pub id: String,
    pub title: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_ceiling: Option<String>,
    /// False with `supervised`: the starting value, which does not limit background
    /// CLI runs. False with `read_only`: the saved ceiling is missing or invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_ceiling_user_selected: Option<bool>,
    /// Saved reasoning effort. Absent uses the model default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub role: Nullable<String>,
    pub project_id: Nullable<String>,
    pub created_at: String,
    pub updated_at: String,
    pub pinned: bool,
    pub settled: bool,
    pub starred: bool,
    pub archived: bool,
    pub message_count: Nullable<usize>,
    /// Every delegate this thread started. Absent when the delegate store cannot be read.
    pub subthread_total: Option<usize>,
    pub subthread_running: Option<usize>,
}

#[derive(JsonSchema)]
#[serde(untagged)]
#[schemars(inline)]
pub enum ThreadListItem<T> {
    Native(T),
    Child(Box<ThreadListChild>),
}

#[derive(JsonSchema)]
pub struct ThreadListChild {
    /// The computer that runs this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    pub id: String,
    #[schemars(extend("enum" = ["t3", "delegate"]))]
    pub source: String,
    pub parent_thread_id: String,
    pub delegate_id: Option<String>,
    pub title: String,
    pub provider: Nullable<String>,
    pub model: Nullable<String>,
    pub updated_at: T3Timestamp,
    pub status: Option<String>,
}

#[derive(JsonSchema)]
#[serde(untagged)]
pub enum ThreadListResponse {
    Full {
        schema_version: u8,
        threads: Vec<ThreadListItem<ThreadRecord>>,
    },
    Summary {
        schema_version: u8,
        threads: Vec<ThreadListItem<ThreadSummary>>,
        #[schemars(extend("pattern" = "^[0-9a-f]{80}$"))]
        next_cursor: Nullable<String>,
        has_more: bool,
        /// Rows that match the filters, across all pages.
        total: usize,
    },
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadAssistantTrace {
    pub rag_trace: Value,
    pub rag_context_preview: Option<String>,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadToolResult {
    pub project_id: String,
    #[schemars(extend("pattern" = r"\S"))]
    pub tool: String,
    pub exit_status: Option<i32>,
    pub verdict: Option<String>,
    pub stderr: Option<String>,
    /// Provider id of the call this result answers. A second result with the same id
    /// in one turn stays in the transcript but is left out of model history.
    #[schemars(extend("pattern" = r"^[A-Za-z0-9_.:-]{1,128}$"))]
    pub tool_call_id: Option<String>,
}

#[derive(JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum ThreadAppendRequest {
    Plain {
        id: Option<String>,
        role: String,
        content: String,
        finish_reason: Option<String>,
        #[serde(default)]
        partial: bool,
        #[serde(default)]
        #[schemars(with = "String", extend("enum" = ["full", "receipt"], "default" = "full"))]
        response_view: Option<String>,
    },
    WithTrace {
        id: Option<String>,
        #[schemars(extend("const" = "assistant"))]
        role: String,
        content: String,
        finish_reason: Option<String>,
        #[serde(default)]
        partial: bool,
        #[schemars(extend("const" = "receipt"))]
        response_view: String,
        metadata: ThreadAssistantTrace,
    },
    ToolOutput {
        #[schemars(extend("const" = "assistant"))]
        role: String,
        content: String,
        #[serde(default)]
        #[schemars(extend("const" = false))]
        partial: bool,
        #[serde(default)]
        #[schemars(with = "String", extend("enum" = ["full", "receipt"], "default" = "full"))]
        response_view: Option<String>,
        tool_result: ThreadToolResult,
    },
}

#[derive(JsonSchema)]
pub struct ThreadReceipt {
    pub thread_id: String,
    pub updated_at: String,
    pub message_count: usize,
}

#[derive(JsonSchema)]
#[serde(untagged)]
pub enum ThreadAppendResponse {
    Full {
        schema_version: u8,
        message: ThreadMessage,
        thread: Box<ThreadRecord>,
    },
    Compact {
        schema_version: u8,
        message: ThreadMessage,
        receipt: ThreadReceipt,
    },
}

#[derive(JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum T3CreateRequest {
    Message { project_id: String, message: String },
    Handoff { project_id: String, thread_id: String },
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct T3SendRequest {
    /// Required even for an upload-only send, when it can be empty.
    pub message: String,
    #[serde(default)]
    #[schemars(extend("maxItems" = 8))]
    pub upload_ids: Vec<String>,
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["auto", "queue", "steer"], "default" = "auto"))]
    pub mode: Option<String>,
    #[serde(default)]
    #[schemars(with = "String", extend("pattern" = "^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"))]
    pub client_request_id: Option<String>,
    /// Check an existing receipt without sending again. Requires client_request_id when true.
    #[serde(default)]
    pub retry_only: bool,
}

#[derive(JsonSchema)]
pub struct T3Accepted {
    #[schemars(extend("const" = true))]
    pub accepted: bool,
    #[schemars(extend("const" = "t3"))]
    pub source: String,
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["accepted", "steered", "queued", "started"]))]
    pub delivery: Option<String>,
    /// What T3 reported. Absent on a replay, which cannot confirm it.
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["steered", "queued", "started"]))]
    pub delivered_mode: Option<String>,
    pub thread_id: Option<String>,
    pub message_id: Option<String>,
    pub run_id: Option<String>,
    pub status: Option<String>,
}

#[derive(JsonSchema)]
#[serde(untagged)]
pub enum T3Timestamp {
    Millis(i64),
    Text(String),
}

#[derive(JsonSchema)]
pub struct T3Attachment {
    pub id: String,
    #[serde(rename = "type")]
    #[schemars(extend("const" = "image"))]
    pub kind: String,
    pub name: Nullable<String>,
    pub mime_type: Nullable<String>,
    pub size_bytes: Nullable<u64>,
    pub url: String,
}

#[derive(JsonSchema)]
pub struct T3RecentOutput {
    #[serde(default)]
    #[schemars(extend("maxItems" = 16))]
    pub image_refs: Vec<String>,
    pub id: String,
    pub text: String,
    pub created_at: T3Timestamp,
    pub streaming: u8,
    #[serde(default)]
    pub attachments: Vec<T3Attachment>,
}

#[derive(JsonSchema)]
pub struct T3ThreadSummary {
    /// The computer that runs this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    pub parent_thread_id: Option<String>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
    pub starred: Option<bool>,
    #[schemars(extend("const" = "t3"))]
    pub source: String,
    pub id: String,
    pub title: String,
    pub project: Nullable<String>,
    pub project_id: Nullable<String>,
    pub status: String,
    pub provider: Option<String>,
    pub model: Nullable<String>,
    pub updated_at: T3Timestamp,
    pub subagents_count: usize,
    pub preview: Nullable<String>,
    pub recent_outputs: Vec<T3RecentOutput>,
}

#[derive(JsonSchema)]
pub struct T3DetachedSummary {
    /// The computer that runs this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    #[schemars(extend("const" = "t3"))]
    pub source: String,
    pub id: String,
    pub title: String,
    #[schemars(extend("const" = "detached"))]
    pub status: String,
    #[schemars(extend("const" = true))]
    pub detached: bool,
    pub project_id: Option<String>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
    pub starred: Option<bool>,
}

#[derive(JsonSchema)]
#[serde(untagged)]
#[schemars(inline)]
pub enum T3ThreadListItem {
    Live(T3ThreadSummary),
    Detached(T3DetachedSummary),
}

#[derive(JsonSchema)]
pub struct T3ThreadsResponse {
    #[serde(default)]
    #[schemars(with = "bool", extend("const" = true))]
    pub detached: Option<bool>,
    pub threads: Vec<T3ThreadListItem>,
    pub next_offset: Nullable<u64>,
}

#[derive(JsonSchema)]
pub struct T3Message {
    #[serde(default)]
    #[schemars(extend("maxItems" = 16))]
    pub image_refs: Vec<String>,
    pub thread_id: String,
    pub message_id: String,
    pub role: String,
    pub created_at: T3Timestamp,
    pub content: String,
    pub content_revision: String,
    pub total_chars: usize,
    pub truncated: bool,
    pub streaming: bool,
    pub attachments: Vec<T3Attachment>,
}

#[derive(JsonSchema)]
pub struct T3Subagent {
    pub id: String,
    pub title: Nullable<String>,
    pub status: String,
    pub child_thread_id: Nullable<String>,
    pub model: Nullable<String>,
    pub started_at: Nullable<String>,
    pub updated_at: T3Timestamp,
    pub completed_at: Nullable<T3Timestamp>,
}

#[derive(JsonSchema)]
pub struct T3Trace {
    pub id: String,
    pub seq: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: Nullable<String>,
    pub updated_at: T3Timestamp,
    pub summary: Nullable<String>,
    pub elapsed_ms: Option<i64>,
    pub exit_code: Option<i64>,
    pub output: Option<String>,
    pub stderr: Option<String>,
    pub title: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub child_thread_id: Option<String>,
}

#[derive(JsonSchema)]
pub struct T3ThreadResponse {
    /// The computer that runs this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    /// The live read succeeded, but the saved copy could not be refreshed.
    #[serde(default)]
    #[schemars(with = "String", extend("const" = "degraded"))]
    pub snapshot_status: Option<String>,
    #[serde(default)]
    #[schemars(with = "bool", extend("const" = true))]
    pub detached: Option<bool>,
    #[schemars(extend("const" = "t3"))]
    pub source: String,
    pub id: String,
    pub parent_thread_id: Option<String>,
    pub messages: Vec<T3Message>,
    /// Running subthreads, then the newest finished ones. Older ones need `subthreads_cursor`.
    pub subagents: Vec<T3Subagent>,
    pub subagents_total: usize,
    pub subagents_truncated: bool,
    pub subthread_total: Option<usize>,
    pub subthread_running: Option<usize>,
    pub subthreads_has_more: Option<bool>,
    pub subthreads_next_cursor: Option<String>,
    pub traces: Vec<T3Trace>,
    pub next_before_id: Nullable<String>,
    pub next_before_seq: Nullable<i64>,
    pub next_before_trace_id: Nullable<String>,
    /// Only with `since_position`. Null when no newer message is left.
    #[serde(default)]
    pub next_since_position: Option<String>,
}

#[derive(JsonSchema)]
pub struct T3Output {
    #[serde(default)]
    #[schemars(extend("maxItems" = 16))]
    pub image_refs: Vec<String>,
    pub message_id: String,
    pub thread_id: String,
    pub thread_title: String,
    pub created_at_ms: i64,
    pub preview: String,
    pub total_chars: usize,
    pub truncated: bool,
    #[serde(default)]
    pub attachments: Vec<T3Attachment>,
}

#[derive(JsonSchema)]
pub struct T3OutputsResponse {
    pub outputs: Vec<T3Output>,
    #[schemars(extend("pattern" = "^([0-9a-f]{2})+$", "maxLength" = 2304))]
    pub next_cursor: Nullable<String>,
}

fn content<T: JsonSchema>(schemas: &mut SchemaGenerator) -> Value {
    json!({"application/json": {"schema": schemas.subschema_for::<T>()}})
}

fn query(name: &str, schema: Value) -> Value {
    json!({"in": "query", "name": name, "required": false, "schema": schema})
}

fn history_id() -> Value {
    json!({"type":"string", "maxLength":1024,
        "pattern":"^(?!.*\\.\\.)[a-zA-Z0-9]([a-zA-Z0-9:_.-]|%[a-fA-F0-9]{2})*$"})
}

fn described(mut schema: Value, text: &str) -> Value {
    schema["description"] = json!(text);
    schema
}

fn view(text: &str) -> Value {
    query("view", described(json!({"type":"string","enum":["full","summary"],"default":"full"}), text))
}

fn subthread_parameters() -> [Value; 2] {
    let mut limit = query("subthreads_limit", json!({"type":"integer","minimum":1,"maximum":100,"default":20}));
    limit["description"] = json!("Newest finished subthreads to return. The first page adds up to 100 running ones.");
    let mut cursor = query("subthreads_cursor", json!({"type":"string","pattern":"^([0-9a-fA-F]{2})+$"}));
    cursor["description"] = json!("Pass subthreads_next_cursor unchanged for older subthreads.");
    [limit, cursor]
}

fn thread_parameters(path: &str, operation: &mut BTreeMap<&str, Value>) {
    let limit = || query("limit", json!({"type":"integer","minimum":1,"maximum":100}));
    let bytes = || json!({"type":"integer","minimum":1,"maximum":262144});
    let hex = "^([0-9a-fA-F]{2})+$";
    let mut params = match operation.remove("parameters") {
        Some(Value::Array(params)) => params,
        None => vec![],
        _ => unreachable!(),
    };
    if matches!(path, T3_THREAD | T3_MESSAGE | T3_SEND) {
        params[0]["schema"] = json!({"type":"string", "maxLength":256,
            "pattern":"^(?!.*\\.\\.)[a-zA-Z0-9]([a-zA-Z0-9:_.-]|%3A)*$"});
    }
    match path {
        THREAD_OUTPUT => params.push(json!({
            "name":"id", "in":"query", "required":true,
            "description":"Pass the literal thread ID. URL-encode it once.",
            "schema":{"type":"string", "minLength":1, "maxLength":MAX_THREAD_ID_LEN,
                "pattern":OUTPUT_ID_PATTERN}
        })),
        "/v1/threads" => {
            operation.insert("description", concat!(
                "Returns metadata rows with exact subthread counts. Messages are on ",
                "/v1/threads/{id}, or here with view=full, which reads every message log. ",
                "Set include_children=1 to mix in read-only T3 and delegate links. A request ",
                "without view and limit includes them. Child links are omitted for project ",
                "filters or archived-only queries. Pass next_cursor unchanged with the same ",
                "view, filters and limit. Restart from page one on 409. A null message_count means unknown."
            ).into());
            params.extend([
                query("view", json!({"type":"string","enum":["full","summary"],"default":"summary"})),
                query("include_children", json!({"type":"string","enum":["1"]})),
                query("project", json!({"type":"string"})),
                query("archived", json!({"type":"boolean"})),
                query("limit", json!({"type":"integer","minimum":1,"maximum":1000})),
                query("cursor", json!({"type":"string","pattern":"^[0-9a-f]{80}$"})),
            ]);
        }
        "/v1/threads/{id}" => {
            let cursor = params.iter_mut().find(|p| p["name"] == "cursor").unwrap();
            cursor["schema"]["pattern"] = json!(hex);
            cursor["description"] = json!("Pass older_cursor unchanged, an opaque hex token for this thread.");
            params.push(query("include_delegates", json!({
                "type":"integer","enum":[0],
                "description":"Omit repeated delegate details on older pages. Requires cursor and excludes preview."
            })));
            params.extend(subthread_parameters());
        }
        "/v1/delegates" => {
            operation.insert("description", concat!(
                "Returns one short row per run, newest first. Task packets, receipts, checkpoints ",
                "and whole summaries are on /v1/delegates/{id}, or here with view=full, which ",
                "has no paging. Pass next_cursor unchanged."
            ).into());
            params.extend([
                query("limit", json!({"type":"integer","minimum":1,"maximum":500,"default":100})),
                query("cursor", json!({"type":"string","pattern":hex,"maxLength":1024})),
                query("view", json!({"type":"string","enum":["summary","full"],"default":"summary"})),
            ]);
        }
        T3_THREADS => {
            params.push(query("offset", json!({"type":"integer","minimum":0,"maximum":u32::MAX})));
            params.push(query("limit", json!({
                "type":"integer","minimum":1,"maximum":100,"default":100,
                "description":"Detached saved threads are added to the first page beyond this limit."
            })));
            params.push(view("summary leaves recent_outputs empty."));
        }
        T3_THREAD => {
            operation.insert("description", concat!(
                "Use next_before_id for older messages. For traces pass next_before_seq ",
                "and next_before_trace_id together. IDs are literal keys, URL-encoded once. ",
                "An unknown before_id or since_position returns 409 cursor_expired."
            ).into());
            params.extend([
                limit(),
                query("tail", json!({"type":"integer","minimum":1,"maximum":100,
                    "description":"The newest messages. The same as limit without a cursor."})),
                query("before", described(history_id(), "The same as before_id.")),
                query("since_position", described(history_id(), concat!(
                    "Messages after this message_id, oldest first. Pass next_since_position until it is null. ",
                    "Edits to earlier messages, including one still streaming, are not repeated."
                ))),
                view("summary shortens long messages and omits traces."),
                query("max_chars", bytes()),
                query("max_bytes", bytes()),
                query("before_id", history_id()),
                query("before_seq", json!({"type":"integer","minimum":0,"maximum":i64::MAX})),
                query("before_trace_id", history_id()),
            ]);
            params.extend(subthread_parameters());
        }
        T3_MESSAGE => params.push(json!({
            "name":"message_id","in":"path","required":true,"schema":history_id()
        })),
        T3_OUTPUTS => params.extend([
            limit(),
            query("cursor", json!({"type":"string","pattern":hex,"maxLength":2304,
                "description":"Pass the opaque hex next_cursor unchanged."})),
        ]),
        T3_ATTACHMENT => {
            params[0]["schema"] = json!({"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9_-]{0,255}$"});
        }
        _ => {}
    }
    if !params.is_empty() {
        operation.insert("parameters", Value::Array(params));
    }
}

/// Called once per operation after the common path and query parameters are set.
pub fn describe(
    route: &Route,
    operation: &mut BTreeMap<&str, Value>,
    schemas: &mut SchemaGenerator,
) {
    use crate::thread_bookmark::*;
    use crate::thread_lifecycle::*;
    use crate::thread_profile::*;
    let (request, response) = match (route.method, route.path) {
        ("GET", PROFILE) => (None, content::<ThreadProfileResponse>(schemas)),
        ("PATCH", PROFILE) => (
            Some(content::<ThreadProfilePatch>(schemas)),
            content::<ThreadProfileResponse>(schemas),
        ),
        ("GET", HEALTH) => (None, content::<ThreadHealthResponse>(schemas)),
        ("GET", BOOKMARK) => (None, content::<ThreadBookmarkResponse>(schemas)),
        ("POST", BOOKMARK) => (
            Some(content::<ThreadBookmarkSaveRequest>(schemas)),
            content::<ThreadBookmarkSaveResponse>(schemas),
        ),
        ("POST", EVALUATE) => (
            Some(content::<ThreadLifecycleObservation>(schemas)),
            content::<ThreadLifecycleEvaluation>(schemas),
        ),
        ("POST", RESTORE) => (
            Some(content::<ThreadBookmarkRestoreRequest>(schemas)),
            content::<BookmarkRestoreBundle>(schemas),
        ),
        ("GET", THREAD_OUTPUT) => (None, content::<ThreadOutputResponse>(schemas)),
        ("GET", "/v1/threads") => (None, content::<ThreadListResponse>(schemas)),
        ("POST", "/v1/threads") => (
            Some(content::<ThreadCreateRequest>(schemas)),
            content::<ThreadClearResponse>(schemas),
        ),
        ("GET", "/v1/threads/{id}" | "/v1/delegates") => {
            thread_parameters(route.path, operation);
            return;
        }
        ("POST", INTERRUPT) => (
            Some(content::<ThreadInterruptRequest>(schemas)),
            content::<ThreadInterruptResponse>(schemas),
        ),
        ("POST", CONTEXT) => (
            Some(content::<ThreadContextRequest>(schemas)),
            content::<ThreadContextResponse>(schemas),
        ),
        ("POST", CLEAR) => (
            Some(content::<ClearThreadBody>(schemas)),
            content::<ThreadClearResponse>(schemas),
        ),
        ("POST", MESSAGES) => (
            Some(content::<ThreadAppendRequest>(schemas)),
            content::<ThreadAppendResponse>(schemas),
        ),
        ("GET", T3_THREADS) => (None, content::<T3ThreadsResponse>(schemas)),
        ("POST", T3_THREADS) => (
            Some(content::<T3CreateRequest>(schemas)),
            content::<T3Accepted>(schemas),
        ),
        ("GET", T3_THREAD) => (None, content::<T3ThreadResponse>(schemas)),
        ("GET", T3_MESSAGE) => (None, content::<T3Message>(schemas)),
        ("POST", T3_SEND) => (
            Some(content::<T3SendRequest>(schemas)),
            content::<T3Accepted>(schemas),
        ),
        ("GET", T3_OUTPUTS) => (None, content::<T3OutputsResponse>(schemas)),
        ("GET", T3_ATTACHMENT | ROUTE_MEDIA_LOCAL) => {
            let mut media = json!({});
            for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
                media[mime] = json!({"schema":{"type":"string","format":"binary"}});
            }
            (None, media)
        }
        _ => return,
    };
    if matches!(route.path, PROFILE | HEALTH | BOOKMARK | RESTORE | CONTEXT | EVALUATE) {
        operation.insert("description", "URL-encode the ID once. Use orbis:<id>, a bare native ID or t3:<raw_id>.".into());
    }
    if route.method == "GET" || route.path == T3_SEND {
        thread_parameters(route.path, operation);
    }
    operation.insert("security", json!([
        {"bearerAuth":[]}, {"sessionCookie":[]}, {"stagingSessionCookie":[]}
    ]));
    if let Some(body) = request {
        operation.insert("requestBody", json!({"required": !matches!(route.path, INTERRUPT | RESTORE), "content": body}));
    }
    let responses = operation.get_mut("responses").unwrap();
    responses["2XX"]["content"] = response;
    responses["default"] = json!({"description":"Daemon error","content":content::<ErrorEnvelope>(schemas)});
    if route.path == INTERRUPT {
        responses["202"] = responses["2XX"].clone();
        responses["202"]["description"] = json!("Cancellation requested. Wait for the trace to confirm termination.");
        responses["409"] = responses["default"].clone();
        responses["409"]["description"] = json!("No active prompt, or the active prompt differs from expected_prompt_id. No interruption requested.");
    }
    if route.path == MESSAGES {
        responses["201"] = responses["2XX"].clone();
        responses["201"]["description"] = json!("Message appended. Full thread by default, receipt on request.");
    }
}
