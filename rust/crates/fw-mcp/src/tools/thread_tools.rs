use super::daemon_client::{
    boolean, caller_requires_full_access, descriptor, id, integer, output, string, tool_error,
    redacted, valid_id, validate, DaemonClient, PERMISSION_MODE_ENV, WEB_PROMPT_PATH,
};
use super::{BadArguments, ToolOutput};
use fw_contract::thread_api::{MAX_THREAD_ID_LEN, OUTPUT_ID_PATTERN};
use serde_json::{json, Map, Value};
use std::path::Path;

#[cfg(test)]
mod pagination_tests;

pub(super) const NAMES: &[&str] = &[
    "thread_list",
    "thread_read",
    "thread_launch",
    "create_threads",
    "thread_send",
    "thread_interrupt",
    "thread_organize",
    "thread_bookmark",
    "thread_restore",
    "thread_steer",
];

const MAX_BATCH: usize = 20;
const MAX_BOOKMARK_SUMMARY_BYTES: usize = 32 * 1024;
const MAX_BOOKMARK_NEXT_STEP_BYTES: usize = 4 * 1024;
const MAX_BOOKMARK_LIST_ITEMS: usize = 32;
const MAX_BOOKMARK_ITEM_BYTES: usize = 1024;
const MAX_STEER_MESSAGE_BYTES: usize = 4 * 1024;
const MAX_QUEUED_STEERS: usize = 16;
const SHA256_HEX_LEN: usize = 64;
const DEFAULT_PAGE_BYTES: u64 = 12 * 1024;
const TOOL_BYTES: usize = crate::compact::DEFAULT_MAX_TOOL_TEXT_BYTES;
const MAX_PAGE_BYTES: u64 = 768 * 1024;
// Daemon list requests allowed while shrinking a page that redaction lengthens.
const MAX_LIST_REPAGES: usize = 4;
// The summary cursor is a nonzero offset followed by a snapshot digest, both hex.
const SUMMARY_OFFSET_LEN: usize = 16;
const SUMMARY_CURSOR_LEN: usize = SUMMARY_OFFSET_LEN + 64;

pub(super) fn tool(name: &str) -> Value {
    match name {
        "thread_list" => descriptor(name, concat!(
            "List local threads. Rows hold metadata and subthread counts. Read messages with ",
            "thread_read. Use include_children=true for child links. Pass next_cursor as cursor with the same view, filters and limit."
        ),
            json!({"project":string(64),"limit":integer(1,1000),"archived":boolean(),
                "view":{"type":"string","enum":["full","summary"]},"include_children":boolean(),
                "cursor":{"type":"string","minLength":SUMMARY_CURSOR_LEN,"maxLength":SUMMARY_CURSOR_LEN}}), &[], true, false),
        "thread_read" => descriptor(name, concat!(
            "Read the newest page (default 12 KiB, capped at 256 KiB, oversized messages previewed). ",
            "Pass older_cursor as cursor for earlier messages. Only those pages allow ",
            "include_delegates=false to skip delegate details."
        ),
            json!({"id":id(),"max_bytes":integer(1,MAX_PAGE_BYTES),"cursor":string(4096),
                "include_delegates":boolean()}), &["id"], true, false),
        "create_threads" => descriptor(name, "Launch 1-20 independent threads concurrently. Results follow input order. Check each result before retrying. Prompt replies remain in the threads.",
            json!({"threads":{"type":"array","minItems":1,"maxItems":MAX_BATCH,
                "items":tool("thread_launch")["inputSchema"]}}), &["threads"], false, false),
        "thread_launch" => descriptor(name, "Create a thread. Optional prompts need an enabled harness. Dispatch errors retain the thread ID.",
            json!({"id":id(),"title":string(256),"provider":string(128),"model":string(128),
                "project_id":string(64),"prompt":string(8192),"effort":string(64)}),
            &["title","provider","model"], false, false),
        "thread_send" => descriptor(name, "Run a prompt in an existing thread with recent history. Wait for the enabled harness to reply.",
            json!({"id":id(),"prompt":string(8192),"effort":string(64)}), &["id","prompt"], false, false),
        "thread_interrupt" => descriptor(name, concat!(
            "Request interruption of the active prompt. Pass expected_prompt_id to avoid ",
            "interrupting a replacement turn. Omit it to stop whatever is running."
        ),
            json!({"id":id(),"expected_prompt_id":{"type":"string","minLength":1,
                "maxLength":MAX_THREAD_ID_LEN,"pattern":OUTPUT_ID_PATTERN}}), &["id"], false, true),
        "thread_organize" => descriptor(name, "Rename, pin, star, archive or settle a thread. Settled suppresses automatic recovery. Set false to undo. Supply at least one change.",
            json!({"id":id(),"title":string(256),"pinned":boolean(),"starred":boolean(),"archived":boolean(),"settled":boolean()}), &["id"], false, false),
        "thread_bookmark" => descriptor(
            name,
            "Read or save a dual JSON/Markdown bookmark for a thread. action=get reads it; action=save requires summary (up to 32 KiB).",
            json!({"id":id(),"action":{"type":"string","enum":["get","save"]},
                "source":{"type":"string","enum":["manual","external_hook"]},
                "summary":string(MAX_BOOKMARK_SUMMARY_BYTES),"message_id":id(),
                "active_goals":{"type":"array","maxItems":MAX_BOOKMARK_LIST_ITEMS,"items":string(MAX_BOOKMARK_ITEM_BYTES)},
                "pending_tasks":{"type":"array","maxItems":MAX_BOOKMARK_LIST_ITEMS,"items":string(MAX_BOOKMARK_ITEM_BYTES)},
                "open_files":{"type":"array","maxItems":MAX_BOOKMARK_LIST_ITEMS,"items":string(MAX_BOOKMARK_ITEM_BYTES)},
                "key_decisions":{"type":"array","maxItems":MAX_BOOKMARK_LIST_ITEMS,"items":string(MAX_BOOKMARK_ITEM_BYTES)},
                "next_step":string(MAX_BOOKMARK_NEXT_STEP_BYTES)}),
            &["id","action"], false, false),
        "thread_restore" => descriptor(
            name,
            "Restore a saved thread bookmark bundle. Optional expected_sha256 guards against stale digests.",
            json!({"id":id(),"expected_sha256":{"type":"string","minLength":SHA256_HEX_LEN,"maxLength":SHA256_HEX_LEN}}),
            &["id"], false, false),
        "thread_steer" => descriptor(
            name,
            concat!(
                "Read, enqueue, or acknowledge steering guidance for a thread. ",
                "action=get lists queued steers (drain=true claims them); ",
                "action=send requires message; action=ack requires ack_ids."
            ),
            json!({"id":id(),"action":{"type":"string","enum":["get","send","ack"]},
                "message":string(MAX_STEER_MESSAGE_BYTES),"drain":boolean(),
                "ack_ids":{
                    "type":"array","minItems":1,"maxItems":MAX_QUEUED_STEERS,
                    "items":{"type":"string","minLength":1,"maxLength":64,"pattern":"^steer_[A-Za-z0-9_-]{1,58}$"}
                },
                "client_request_id":super::daemon_client::client_request_id(),
                "when_idle":{"type":"string","enum":["queue","reject"]}}),
            &["id","action"], false, false),
        _ => unreachable!("unknown thread tool"),
    }
}

fn caller_thread_prompt_blocker(permission_mode: Option<&str>) -> Option<ToolOutput> {
    caller_requires_full_access(
        permission_mode,
        "thread_prompt_requires_full_access",
        "Limited agent sessions cannot dispatch thread prompts via thread_send, thread_launch, or create_threads because target threads can execute outside the caller's permission limit.",
    )
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    max_text_bytes: usize,
) -> Result<ToolOutput, BadArguments> {
    let caller_mode = std::env::var(PERMISSION_MODE_ENV).ok();
    handle_call_with_permission(name, args, skill_dir, caller_mode.as_deref(), max_text_bytes)
}

fn handle_call_with_permission(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    caller_permission_mode: Option<&str>,
    max_text_bytes: usize,
) -> Result<ToolOutput, BadArguments> {
    // A page larger than the answer cap is cut mid-JSON and loses its cursor.
    let budget = max_text_bytes.min(TOOL_BYTES);
    if name == "create_threads" {
        return create_threads(args, skill_dir, caller_permission_mode);
    }
    validate_call(name, args)?;
    let dispatches_prompt = name == "thread_send"
        || (name == "thread_launch" && args.contains_key("prompt"))
        || (name == "thread_steer"
            && matches!(
                args.get("action").and_then(Value::as_str),
                Some("send" | "ack")
            ))
        || (name == "thread_steer"
            && args.get("action").and_then(Value::as_str) == Some("get")
            && args.get("drain") == Some(&Value::Bool(true)));
    if dispatches_prompt {
        if let Some(blocker) = caller_thread_prompt_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
    }
    Ok(output((|| {
        let client = DaemonClient::connect(skill_dir)?;
        let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
        let route = format!("/v1/threads/{id}");
        match name {
            "thread_list" => list_page(args, budget, |path| client.request("GET", path, None)),
            "thread_read" => read_page(&route, args, budget, |path| client.request("GET", path, None)),
            "thread_send" => run_prompt(&client, id, args),
            "thread_launch" => launch(&client, args),
            "thread_interrupt" => client.request(
                "POST",
                &format!("{route}/interrupt"),
                interrupt_body(args).as_ref(),
            ),
            "thread_organize" => {
                let mut patch = args.clone();
                patch.remove("id");
                client.request("PATCH", &route, Some(&Value::Object(patch)))
            }
            "thread_bookmark" => match args["action"].as_str() {
                Some("get") => client.request("GET", &format!("{route}/bookmark"), None),
                Some("save") => {
                    let mut body = args.clone();
                    body.remove("id");
                    body.remove("action");
                    client.request("POST", &format!("{route}/bookmark"), Some(&Value::Object(body)))
                }
                _ => unreachable!("validated bookmark action"),
            },
            "thread_restore" => {
                let body = args
                    .get("expected_sha256")
                    .and_then(Value::as_str)
                    .map_or_else(
                        || json!({}),
                        |sha| json!({"expected_sha256": sha.to_ascii_lowercase()}),
                    );
                client.request("POST", &format!("{route}/restore"), Some(&body))
            }
            "thread_steer" => match args["action"].as_str() {
                Some("get") => {
                    let mut path = format!("/v1/prompt/steer?thread_id={id}");
                    if args.get("drain") == Some(&Value::Bool(true)) {
                        path.push_str("&drain=1");
                    }
                    client.request("GET", &path, None)
                }
                Some("send") => {
                    let mut body = json!({"thread_id": id, "message": args["message"]});
                    if let Some(req_id) = args.get("client_request_id") {
                        body["client_request_id"] = req_id.clone();
                    }
                    if let Some(when_idle) = args.get("when_idle") {
                        body["whenIdle"] = when_idle.clone();
                    }
                    client.request("POST", "/v1/prompt/steer", Some(&body))
                }
                Some("ack") => {
                    let body = json!({"thread_id": id, "ack_ids": args["ack_ids"]});
                    client.request("POST", "/v1/prompt/steer", Some(&body))
                }
                _ => unreachable!("validated steer action"),
            },
            _ => unreachable!("unknown thread tool"),
        }
    })()))
}

fn interrupt_body(args: &Map<String, Value>) -> Option<Value> {
    args.get("expected_prompt_id")
        .map(|prompt| json!({"expected_prompt_id":prompt}))
}

fn list_route(args: &Map<String, Value>) -> String {
    let mut filters = Vec::new();
    for field in ["project", "limit", "archived", "view", "cursor"] {
        if let Some(value) = args.get(field) {
            // validate_call restricts strings to query-safe IDs, enum values and hex.
            match value {
                Value::String(text) => filters.push(format!("{field}={text}")),
                _ => filters.push(format!("{field}={value}")),
            }
        }
    }
    if args.get("include_children") == Some(&Value::Bool(true)) {
        filters.push("include_children=1".into());
    }
    let mut route = String::from("/v1/threads");
    if !filters.is_empty() {
        route.push('?');
        route.push_str(&filters.join("&"));
    }
    route
}

// Only the daemon can issue a cursor for the last row that actually fit.
// Leave normal requests compatible with hosts predating summary byte limits.
fn list_page(
    args: &Map<String, Value>,
    budget: usize,
    mut get: impl FnMut(&str) -> Result<Value, ToolOutput>,
) -> Result<Value, ToolOutput> {
    let route = list_route(args);
    let page = redacted(get(&route)?);
    if page.to_string().len() <= budget {
        return Ok(page);
    }
    if args.get("view").and_then(Value::as_str) == Some("full") {
        return Err(tool_error("thread_list_too_large_use_summary"));
    }
    let separator = if route.contains('?') { '&' } else { '?' };
    let mut limit = budget;
    for _ in 0..MAX_LIST_REPAGES {
        let raw = get(&format!("{route}{separator}max_bytes={limit}"))?;
        let raw_len = raw.to_string().len();
        let page = redacted(raw);
        let sent = page.to_string().len();
        if sent <= budget {
            return Ok(page);
        }
        // Proportional, so a page that more than doubles still gets a positive limit.
        // Shrinking from the raw length asks for less than the page just returned.
        limit = limit.min(raw_len) * budget / sent;
        if limit == 0 {
            break;
        }
    }
    Err(tool_error("thread_list_page_too_large"))
}

fn read_page(
    route: &str,
    args: &Map<String, Value>,
    budget: usize,
    mut get: impl FnMut(&str) -> Result<Value, ToolOutput>,
) -> Result<Value, ToolOutput> {
    let max_bytes = args.get("max_bytes").and_then(Value::as_u64);
    let cursor = args
        .get("cursor")
        .and_then(Value::as_str)
        .map(|token| format!("&cursor={token}"))
        .unwrap_or_default();
    let mut path = format!(
        "{route}?max_bytes={}{cursor}",
        max_bytes.unwrap_or(DEFAULT_PAGE_BYTES).min(budget as u64)
    );
    if args.get("include_delegates") == Some(&Value::Bool(false)) {
        path.push_str("&include_delegates=0");
    }
    match get(&path).map(redacted) {
        // Preview already omits delegates and rejects the opt-out parameter.
        Err(err) if err.payload["http_status"] == 413
            && max_bytes.is_none_or(|n| n > budget as u64) => {}
        // The daemon counts messages before adding the delegate tray.
        Ok(page) if page.to_string().len() > budget => {}
        result => return result,
    }
    fit_preview(get(&format!("{route}?preview=1{cursor}"))?, budget)
}

// Generic truncation would drop `older_cursor`, so shorten the message itself.
fn fit_preview(page: Value, budget: usize) -> Result<Value, ToolOutput> {
    const CONTENT: &str = "/thread/messages/0/content";
    // Redact before cutting: half a secret no longer matches.
    let mut page = redacted(page);
    if page.to_string().len() <= budget {
        return Ok(page);
    }
    let too_large = || tool_error("thread_preview_too_large");
    let content = page.pointer(CONTENT).and_then(Value::as_str).ok_or_else(too_large)?.to_owned();
    page["content_truncated"] = json!(true);
    let set = |page: &mut Value, end: usize| {
        if let Some(slot) = page.pointer_mut(CONTENT) {
            *slot = json!(&content[..end]);
        }
    };
    let ends: Vec<usize> = content.char_indices().map(|(end, _)| end).collect();
    let fitting = ends.partition_point(|&end| {
        set(&mut page, end);
        // A cut through a redaction marker can match again and grow.
        redacted(page.clone()).to_string().len() <= budget
    });
    let end = *fitting.checked_sub(1).and_then(|i| ends.get(i)).ok_or_else(too_large)?;
    set(&mut page, end);
    Ok(page)
}

fn run_prompt(
    client: &DaemonClient,
    id: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolOutput> {
    let mut request = json!({"thread_id":id, "prompt":args["prompt"], "record_in_thread":true});
    if let Some(effort) = args.get("effort") {
        request["effort"] = effort.clone();
    }
    let result = client
        .request("POST", WEB_PROMPT_PATH, Some(&request))
        .and_then(|result| {
            if result["ok"] == true && result["thread_id"] == id && result["reply"].is_string() {
                Ok(result)
            } else {
                Err(tool_error("invalid_daemon_response"))
            }
        });
    result.map_err(|mut error| {
        error.payload["thread_id"] = json!(id);
        error.payload["stage"] = json!("dispatch");
        error
    })
}

fn validate_call(name: &str, args: &Map<String, Value>) -> Result<(), BadArguments> {
    validate(&tool(name), args)?;
    if name == "thread_organize" && args.len() == 1 {
        return Err(BadArguments("provide at least one thread change".into()));
    }
    if name == "thread_bookmark" {
        match args["action"].as_str() {
            Some("get") if args.len() != 2 => {
                return Err(BadArguments("bookmark get takes id and action only".into()));
            }
            Some("save") if !args.contains_key("summary") => {
                return Err(BadArguments("bookmark save requires summary".into()));
            }
            _ => {}
        }
    }
    if name == "thread_restore"
        && args.get("expected_sha256").is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| s.len() != SHA256_HEX_LEN || !s.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    {
        return Err(BadArguments("expected_sha256 must be 64 hex characters".into()));
    }
    if name == "thread_steer" {
        match args["action"].as_str() {
            Some("get")
                if ["message", "ack_ids", "client_request_id", "when_idle"]
                    .iter()
                    .any(|key| args.contains_key(*key)) =>
            {
                return Err(BadArguments("steer get accepts id, action, and drain only".into()));
            }
            Some("send")
                if !args.contains_key("message")
                    || args.contains_key("drain")
                    || args.contains_key("ack_ids") =>
            {
                return Err(BadArguments(
                    "steer send requires message and forbids drain and ack_ids".into(),
                ));
            }
            Some("ack") => {
                if args.len() != 3 || !args.contains_key("ack_ids") {
                    return Err(BadArguments(
                        "steer ack requires id, action, and ack_ids only".into(),
                    ));
                }
                let ok = args["ack_ids"].as_array().is_some_and(|items| {
                    !items.is_empty()
                        && items.iter().all(|item| {
                            item.as_str()
                                .is_some_and(|s| s.starts_with("steer_") && valid_id(s))
                        })
                });
                if !ok {
                    return Err(BadArguments(
                        "ack_ids must contain 1-16 valid steer_* identifiers".into(),
                    ));
                }
            }
            _ => {}
        }
    }
    if name == "thread_launch" && args.contains_key("effort") && !args.contains_key("prompt") {
        return Err(BadArguments("effort requires an initial prompt".into()));
    }
    for field in ["project", "project_id"] {
        if args
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|project| {
                project.contains("..")
                    || !project
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            })
        {
            return Err(BadArguments("invalid project ID".into()));
        }
    }
    // Validate the wire format here. The daemon checks the snapshot or thread generation.
    let cursor = args.get("cursor").and_then(Value::as_str);
    // Slim rows are the default, so only an explicit full view cannot page.
    let full = args.get("view").and_then(Value::as_str) == Some("full");
    if args.contains_key("include_children") && full {
        return Err(BadArguments("include_children cannot be used with view=full".into()));
    }
    if args.get("include_delegates") == Some(&Value::Bool(false)) && cursor.is_none() {
        return Err(BadArguments(
            "include_delegates=false requires a history cursor".into(),
        ));
    }
    if let Some(token) = cursor {
        let hex = token.bytes().all(|b| b.is_ascii_hexdigit());
        if name == "thread_list" {
            if full
                || !hex
                || token.len() != SUMMARY_CURSOR_LEN
                || token.bytes().take(SUMMARY_OFFSET_LEN).all(|b| b == b'0')
            {
                return Err(BadArguments(
                    "expected a thread list cursor, without view=full".into(),
                ));
            }
        } else if !hex || token.len() % 2 != 0 {
            return Err(BadArguments(
                "cursor must be a daemon thread page cursor".into(),
            ));
        }
    }
    Ok(())
}

fn launch(client: &DaemonClient, args: &Map<String, Value>) -> Result<Value, ToolOutput> {
    let mut body = args.clone();
    body.remove("prompt");
    body.remove("effort");
    let mut created = client.request("POST", "/v1/threads", Some(&Value::Object(body)))?;
    let created_id = created["thread"]["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(|| tool_error("invalid_daemon_response"))?;
    if args.contains_key("prompt") {
        match run_prompt(client, created_id, args) {
            Ok(dispatch) => created["dispatch"] = dispatch,
            Err(mut error) => {
                // The creation succeeded. Give the caller its ID for follow-up.
                error.payload["thread"] = super::daemon_client::select(&created["thread"], &["id"]);
                return Err(error);
            }
        }
    }
    Ok(created)
}

fn create_threads(
    args: &Map<String, Value>,
    skill_dir: &Path,
    caller_permission_mode: Option<&str>,
) -> Result<ToolOutput, BadArguments> {
    let items = args
        .get("threads")
        .and_then(Value::as_array)
        .filter(|items| args.len() == 1 && (1..=MAX_BATCH).contains(&items.len()))
        .ok_or_else(|| BadArguments("expected 1-20 threads".into()))?;
    // Validate the entire batch before any daemon mutation.
    let mut ids = std::collections::HashSet::new();
    let mut launches = Vec::with_capacity(items.len());
    for item in items {
        let fields = item
            .as_object()
            .ok_or_else(|| BadArguments("expected thread object".into()))?;
        validate_call("thread_launch", fields)?;
        if fields
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !ids.insert(id.to_ascii_lowercase()))
        {
            return Err(BadArguments("duplicate thread id".into()));
        }
        launches.push(fields);
    }
    if launches.iter().any(|fields| fields.contains_key("prompt")) {
        if let Some(blocker) = caller_thread_prompt_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
    }
    let client = match DaemonClient::connect(skill_dir) {
        Ok(client) => client,
        Err(error) => return Ok(error),
    };
    let results = std::thread::scope(|scope| {
        let client = &client;
        // Start every launch before joining the first.
        let mut workers = Vec::new();
        for fields in launches {
            let parent = fw_core::trace_context::current();
            workers.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                let _trace = fw_core::trace_context::WorkerContext::enter(parent);
                match launch(client, fields) {
                    Ok(created) => json!({"ok":true,"thread_id":created["thread"]["id"]}),
                    Err(error) => error.payload,
                }
            }));
        }
        workers
            .into_iter()
            .map(|worker| match worker {
                Ok(handle) => handle
                    .join()
                    .unwrap_or_else(|_| tool_error("launch_outcome_unknown").payload),
                Err(_) => tool_error("launch_worker_unavailable").payload,
            })
            .collect::<Vec<_>>()
    });
    let ok = results.iter().all(|row| row["ok"] == true);
    Ok(output(Ok(json!({"ok":ok,"results":results}))))
}
