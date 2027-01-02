//! HTTP bodies (extracted from `http.rs`).

use super::*;

fn supplied_title<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn default_thread_provider() -> String {
    crate::threads::MAIN_CONSOLE_PROVIDER.into()
}

fn default_thread_model() -> String {
    crate::threads::MAIN_CONSOLE_MODEL.into()
}

#[test]
fn new_threads_default_to_auto_and_preserve_explicit_bonsai() {
    let empty: CreateThreadBody = serde_json::from_value(json!({})).unwrap();
    assert!(empty.title.is_none());
    let default: CreateThreadBody = serde_json::from_value(json!({"title": "New"})).unwrap();
    assert_eq!(default.title.as_deref(), Some("New"));
    assert_eq!(default.provider, "auto");
    assert_eq!(default.model, "auto");

    let explicit: CreateThreadBody = serde_json::from_value(json!({
        "title": "Local", "provider": "bonsai", "model": "bonsai-2.5-27b"
    }))
    .unwrap();
    assert_eq!(explicit.provider, "bonsai");
    assert_eq!(explicit.model, "bonsai-2.5-27b");
}

/// A new thread, from `POST /v1/threads` or `create_thread` on `POST /v1/prompt`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateThreadBody {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default, deserialize_with = "supplied_title")]
    pub(crate) title: Option<String>,
    #[serde(default = "default_thread_provider")]
    pub(crate) provider: String,
    #[serde(default = "default_thread_model")]
    pub(crate) model: String,
    #[serde(default)]
    pub(crate) project_id: Option<String>,
    /// Saved reasoning effort for the thread. Null or "" keeps the default.
    #[serde(default)]
    pub(crate) effort: Option<String>,
    /// First user prompt, recorded atomically with the new thread so a send
    /// that fails afterwards cannot leave an empty thread behind.
    #[serde(default)]
    pub(crate) initial_message: Option<String>,
}

/// What `CreateThreadBody` asks the thread store to create.
pub(crate) struct NewChat {
    pub(crate) thread: NewThread,
    pub(crate) initial_message: Option<String>,
    /// The title is a placeholder that the first message replaces.
    pub(crate) pending_title: bool,
    pub(crate) effort: Option<String>,
}

impl CreateThreadBody {
    pub(crate) fn into_parts(self) -> NewChat {
        let pending_title = self.title.is_none();
        let thread = NewThread {
            id: self.id,
            title: self.title.unwrap_or_else(|| {
                crate::text_generation_prompts::placeholder_thread_title("Orbis", 0)
            }),
            provider: self.provider,
            model: self.model,
            project_id: self.project_id,
        };
        NewChat {
            thread,
            initial_message: self.initial_message,
            pending_title,
            effort: self.effort,
        }
    }
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(try_from = "String")]
pub(super) enum MessageResponseView {
    #[default]
    Full,
    Receipt,
}

impl TryFrom<String> for MessageResponseView {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "full" => Ok(Self::Full),
            "receipt" => Ok(Self::Receipt),
            _ => Err("invalid message response view"),
        }
    }
}

// The explicit harness includes these fields on assistant replies. Never
// accept arbitrary server-owned metadata (e.g. attachment references).
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AssistantTrace {
    rag_trace: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    rag_context_preview: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateMessageBody {
    #[serde(default)]
    pub(super) response_view: MessageResponseView,
    pub(super) metadata: Option<AssistantTrace>,
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) role: String,
    pub(super) content: String,
    #[serde(default)]
    pub(super) finish_reason: Option<String>,
    #[serde(default)]
    pub(super) partial: bool,
    pub(super) tool_result: Option<ToolOutputBody>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ToolOutputBody {
    pub(super) project_id: String,
    pub(super) tool: String,
    pub(super) exit_status: Option<i32>,
    pub(super) verdict: Option<String>,
    pub(super) stderr: Option<String>,
    pub(super) tool_call_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClearThreadBody {
    pub(super) expected_last_message_id: String,
    pub(super) handoff_summary: String,
}

pub(crate) fn client_request_id<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<String>, D::Error> {
    let id = String::deserialize(de)?;
    if !valid_client_request_id(&id) {
        return Err(serde::de::Error::custom("invalid client_request_id"));
    }
    Ok(Some(id))
}

pub(super) fn valid_client_request_id(id: &str) -> bool {
    const MAX_ID_BYTES: usize = 128;
    (1..=MAX_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn delegate_permission_mode<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<crate::runner::PermissionMode>, D::Error> {
    crate::runner::PermissionMode::deserialize(de).map(Some)
}

fn delegate_author_provider<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<crate::dispatch_eval::ProviderKind>, D::Error> {
    use serde::de::IntoDeserializer;

    Option::<String>::deserialize(de)?
        .map(|provider| {
            let normalized = provider.trim().to_ascii_lowercase();
            let canonical = crate::web_host_routes::provider_name_aliases(&normalized)
                .first()
                .copied()
                .unwrap_or(&normalized);
            crate::dispatch_eval::ProviderKind::deserialize(canonical.into_deserializer())
        })
        .transpose()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateDelegateBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) remote_project_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "client_request_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) client_request_id: Option<String>,
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) parent_thread_id: String,
    pub(super) provider: String,
    #[serde(default)]
    pub(super) model: Option<String>,
    pub(super) prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_kind: Option<crate::dispatch_eval::TaskKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) text_only: Option<bool>,
    /// JSON Schema the final reply must match. Checked before placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) output_schema: Option<serde_json::Value>,
    #[serde(
        default,
        alias = "author",
        deserialize_with = "delegate_author_provider",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) author_provider: Option<crate::dispatch_eval::ProviderKind>,
    #[serde(
        default,
        alias = "reviewer_provider",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) reviewer_family: Option<crate::dispatch_eval::ProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) effort: Option<crate::dispatch_eval::EffortLevel>,
    #[serde(skip)]
    pub(super) routing: Option<fw_contract::work::DelegateRouting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scope_size: Option<crate::dispatch_eval::ScopeSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) risk_level: Option<crate::dispatch_eval::RiskLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) touched_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) touches_ml: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prompt_context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) batch_group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) batch_size: Option<usize>,
    #[serde(default)]
    pub(super) worktree: Option<String>,
    /// `"worktree"` runs the delegate in a fresh git worktree; `"none"` (or absent) keeps
    /// the caller-supplied `worktree` behavior.
    #[serde(default)]
    pub(super) isolation: Option<String>,
    /// Base ref for an isolated worktree (default: the repository HEAD).
    #[serde(default)]
    pub(super) base_branch: Option<String>,
    /// Repository to branch the isolated worktree from (default: the configured repo).
    #[serde(default)]
    pub(super) repo_path: Option<String>,
    /// Omitted requests use the supervised default, subject to the stored parent ceiling.
    #[serde(
        default,
        deserialize_with = "delegate_permission_mode",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) permission_mode: Option<crate::runner::PermissionMode>,
    #[serde(default)]
    pub(super) target_node: Option<String>,
    #[serde(default)]
    pub(super) required_capabilities: Vec<String>,
    /// Delegation contract (see `fw_contract::delegation_contract`). The daemon
    /// rejects orchestrator claims and merge, publish or delegate grants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) execution_role: Option<fw_contract::delegation_contract::ExecutionRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) capability_grant: Option<fw_contract::delegation_contract::CapabilityGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) seat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_packet: Option<fw_contract::delegation_contract::TaskPacket>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WatchPrBody {
    pub(super) url: String,
    #[serde(default)]
    pub(super) thread_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkPrBody {
    pub(super) url: String,
    pub(super) thread_id: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct CiRerunBody {
    #[serde(default)]
    pub(super) run_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CancelDelegateBody {
    #[serde(default)]
    pub(super) reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateWorktreeBody {
    pub(super) id: String,
    pub(super) branch: String,
    #[serde(default)]
    pub(super) base_ref: Option<String>,
    #[serde(default)]
    pub(super) repo_path: Option<String>,
}

pub(super) fn map_worktree_error(err: WorktreeError) -> Response {
    match err {
        WorktreeError::IgnoredUntrackedFiles { count } => json_response(
            409,
            &json!({"schema_version":SCHEMA_VERSION,"error":{"code":"ignored_untracked_files","count":count}}),
        ),
        WorktreeError::IgnoredInventoryIncomplete => error(409, "ignored_inventory_incomplete"),
        WorktreeError::InvalidInput(_) => error(400, "invalid_request"),
        WorktreeError::ForbiddenPath(_) => error(403, "forbidden_path"),
        WorktreeError::NotFound(_) => error(404, "not_found"),
        WorktreeError::AlreadyExists(_) | WorktreeError::Conflict(_) => error(409, "conflict"),
        WorktreeError::TimedOut(_) => error(504, "git_timeout"),
        WorktreeError::LimitExceeded(_) => error(502, "git_output_limit"),
        WorktreeError::GitFailed { .. } => error(502, "git_error"),
        WorktreeError::Io(_) => crate::http_guards::internal_error_response(),
    }
}

pub(super) fn query_byte_options(
    query: Option<&str>,
    max_bytes: usize,
    allow_cursor: bool,
) -> Result<(Option<usize>, Option<crate::runner::LogCursor>), &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok((None, None));
    }
    let mut cap = None;
    let mut cursor = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if allow_cursor && name == "cursor" {
            let parsed = crate::runner::LogCursor::parse(value)?;
            if cursor.replace(parsed).is_some() {
                return Err("duplicate_query_parameter");
            }
            continue;
        }
        if name != "max_bytes" {
            return Err("unknown_query_parameter");
        }
        let parsed = value
            .parse::<usize>()
            .ok()
            .filter(|&v| v > 0 && v <= max_bytes && value.bytes().all(|b| b.is_ascii_digit()))
            .ok_or("invalid_max_bytes")?;
        if cap.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok((cap, cursor))
}

pub(super) fn worktree_remove_force(query: Option<&str>) -> Result<bool, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(false);
    }
    let mut force = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != "force" {
            return Err("unknown_query_parameter");
        }
        let parsed = match value {
            "true" => true,
            "false" => false,
            _ => return Err("invalid_force_parameter"),
        };
        if force.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(force.unwrap_or(false))
}

#[test]
fn create_routes_accept_only_safe_client_request_ids() {
    use crate::schedules::CreateScheduleBody;
    let mut delegate = json!({"parent_thread_id":"thread","provider":"codex","prompt":"work"});
    let mut schedule =
        json!({"name":"daily","prompt":"work","cadence":{"kind":"interval","interval_secs":60}});
    let check = |d: &Value, s: &Value, expected: Option<&str>, valid: bool| {
        let a = parse_json_body::<CreateDelegateBody>(&serde_json::to_vec(d).unwrap());
        let b = parse_json_body::<CreateScheduleBody>(&serde_json::to_vec(s).unwrap());
        if valid {
            assert_eq!(a.unwrap().client_request_id.as_deref(), expected);
            assert_eq!(b.unwrap().client_request_id.as_deref(), expected);
        } else {
            assert_eq!(a.err().unwrap().status, 400);
            assert_eq!(b.unwrap_err().status, 400);
        }
    };
    check(&delegate, &schedule, None, true);
    for id in [
        json!("abc_.-09"),
        json!("a".repeat(128)),
        json!("a".repeat(129)),
        json!(""),
        json!("x/y"),
        json!("\u{e9}"),
        json!(null),
        json!(1),
    ] {
        delegate["client_request_id"] = id.clone();
        schedule["client_request_id"] = id.clone();
        check(
            &delegate,
            &schedule,
            id.as_str(),
            id.as_str()
                .is_some_and(|v| v == "abc_.-09" || v.len() == 128),
        );
    }
    for body in [&mut delegate, &mut schedule] {
        body["client_request_id"] = json!("ok");
        body["unknown"] = json!(true);
    }
    check(&delegate, &schedule, None, false);
}

#[test]
fn query_byte_options_and_worktree_remove_force_reject_malformed_queries() {
    assert!(matches!(query_byte_options(None, 1024, false), Ok((None, None))));
    assert!(matches!(query_byte_options(Some(""), 1024, true), Ok((None, None))));
    assert!(matches!(query_byte_options(Some("max_bytes=512"), 1024, false), Ok((Some(512), None))));
    for (query, allow_cursor, expected) in [
        ("max_bytes=+10", false, "invalid_max_bytes"),
        ("max_bytes=0", false, "invalid_max_bytes"),
        ("max_bytes=1025", false, "invalid_max_bytes"),
        ("max_bytes=10&max_bytes=20", false, "duplicate_query_parameter"),
        ("cursor=0", false, "unknown_query_parameter"),
        ("badpair", true, "invalid_query"),
        ("foo=1", true, "unknown_query_parameter"),
    ] {
        assert_eq!(
            query_byte_options(Some(query), 1024, allow_cursor).err(),
            Some(expected),
            "{query}"
        );
    }
    assert_eq!(worktree_remove_force(None), Ok(false));
    assert_eq!(worktree_remove_force(Some("force=true")), Ok(true));
    assert_eq!(worktree_remove_force(Some("force=false")), Ok(false));
    for (query, expected) in [
        ("force=1", "invalid_force_parameter"),
        ("force=true&force=false", "duplicate_query_parameter"),
        ("other=true", "unknown_query_parameter"),
        ("force", "invalid_query"),
    ] {
        assert_eq!(worktree_remove_force(Some(query)).err(), Some(expected), "{query}");
    }
}

#[test]
fn message_response_view_and_map_worktree_error_boundaries() {
    let bad_view = br#"{"role":"user","content":"hi","response_view":"compact"}"#;
    assert_eq!(parse_json_body::<CreateMessageBody>(bad_view).err().unwrap().status, 400);
    let bad_trace = br#"{"role":"assistant","content":"hi","metadata":{"rag_trace":{},"attachment":"x"}}"#;
    assert_eq!(parse_json_body::<CreateMessageBody>(bad_trace).err().unwrap().status, 400);

    let secret = "PRIVATE_PATH_OR_SECRET";
    let cases = [
        (WorktreeError::IgnoredUntrackedFiles { count: 3 }, 409),
        (WorktreeError::IgnoredInventoryIncomplete, 409),
        (WorktreeError::InvalidInput(secret.into()), 400),
        (WorktreeError::ForbiddenPath(secret.into()), 403),
        (WorktreeError::NotFound(secret.into()), 404),
        (WorktreeError::AlreadyExists(secret.into()), 409),
        (WorktreeError::TimedOut(secret.into()), 504),
        (WorktreeError::LimitExceeded(secret.into()), 502),
        (WorktreeError::GitFailed { code: Some(128), message: secret.into() }, 502),
        (WorktreeError::Io(std::io::Error::other(secret)), 500),
    ];
    for (err, expected_status) in cases {
        let resp = map_worktree_error(err);
        assert_eq!(resp.status, expected_status);
        assert!(!String::from_utf8_lossy(&resp.body).contains(secret));
    }
}
