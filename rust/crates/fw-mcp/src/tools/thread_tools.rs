use super::daemon_client::{
    boolean, descriptor, id, integer, output, string, tool_error, valid_id, validate, DaemonClient,
    WEB_PROMPT_PATH,
};
use super::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;

pub(super) const NAMES: &[&str] = &[
    "thread_list",
    "thread_read",
    "thread_launch",
    "thread_send",
    "thread_interrupt",
    "thread_organize",
];

const DEFAULT_PAGE_BYTES: u64 = 256 * 1024;
const MAX_PAGE_BYTES: u64 = 768 * 1024;

pub(super) fn tool(name: &str) -> Value {
    match name {
        "thread_list" => descriptor(name, "List local threads. Optionally filter by project or archive status.",
            json!({"project":string(64),"limit":integer(1,1000),"archived":boolean()}), &[], true, false),
        "thread_read" => descriptor(name, "Read the newest page of a thread. Pass older_cursor from the result to read earlier messages.",
            json!({"id":id(),"max_bytes":integer(1,MAX_PAGE_BYTES),"cursor":string(4096)}), &["id"], true, false),
        "thread_launch" => descriptor(name, "Create a thread. Optional prompts need an enabled harness. Dispatch errors retain the thread ID.",
            json!({"id":id(),"title":string(256),"provider":string(128),"model":string(128),
                "project_id":string(64),"prompt":string(8192),"effort":string(64)}),
            &["title","provider","model"], false, false),
        "thread_send" => descriptor(name, "Run a prompt in an existing thread with recent history. Wait for the enabled harness to reply.",
            json!({"id":id(),"prompt":string(8192),"effort":string(64)}), &["id","prompt"], false, false),
        "thread_interrupt" => descriptor(name, "Request interruption of the active prompt for a thread.",
            json!({"id":id()}), &["id"], false, true),
        "thread_organize" => descriptor(name, "Rename, pin, unpin, archive, or unarchive a thread. Supply at least one change.",
            json!({"id":id(),"title":string(256),"pinned":boolean(),"archived":boolean()}), &["id"], false, false),
        _ => unreachable!("unknown thread tool"),
    }
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(name), args)?;
    if name == "thread_organize" && args.len() == 1 {
        return Err(BadArguments("provide at least one thread change".into()));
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
    if args
        .get("cursor")
        .and_then(Value::as_str)
        .is_some_and(|cursor| {
            cursor.len() % 2 != 0 || !cursor.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err(BadArguments(
            "cursor must be a daemon thread page cursor".into(),
        ));
    }
    Ok(output((|| {
        let client = DaemonClient::connect(skill_dir)?;
        let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
        let route = format!("/v1/threads/{id}");
        match name {
            "thread_list" => {
                let mut filters = Vec::new();
                if let Some(project) = args.get("project").and_then(Value::as_str) {
                    filters.push(format!("project={project}"));
                }
                for field in ["limit", "archived"] {
                    if let Some(value) = args.get(field) {
                        filters.push(format!("{field}={value}"));
                    }
                }
                let route = format!("/v1/threads?{}", filters.join("&"));
                client.request("GET", route.trim_end_matches('?'), None)
            }
            "thread_read" => {
                let max_bytes = args
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_PAGE_BYTES);
                let mut read_route = format!("{route}?max_bytes={max_bytes}");
                if let Some(cursor) = args.get("cursor").and_then(Value::as_str) {
                    read_route.push_str("&cursor=");
                    read_route.push_str(cursor);
                }
                client.request("GET", &read_route, None)
            }
            "thread_send" => run_prompt(&client, id, args),
            "thread_launch" => {
                let mut body = args.clone();
                body.remove("prompt");
                body.remove("effort");
                let mut created =
                    client.request("POST", "/v1/threads", Some(&Value::Object(body)))?;
                let created_id = created["thread"]["id"]
                    .as_str()
                    .filter(|id| valid_id(id))
                    .ok_or_else(|| tool_error("invalid_daemon_response"))?;
                if args.contains_key("prompt") {
                    match run_prompt(&client, created_id, args) {
                        Ok(dispatch) => created["dispatch"] = dispatch,
                        Err(mut error) => {
                            // The creation succeeded. Give the caller its ID for follow-up.
                            error.payload["thread"] =
                                super::daemon_client::select(&created["thread"], &["id"]);
                            return Err(error);
                        }
                    }
                }
                Ok(created)
            }
            "thread_interrupt" => client.request("POST", &format!("{route}/interrupt"), None),
            "thread_organize" => {
                let mut patch = args.clone();
                patch.remove("id");
                client.request("PATCH", &route, Some(&Value::Object(patch)))
            }
            _ => unreachable!("unknown thread tool"),
        }
    })()))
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
