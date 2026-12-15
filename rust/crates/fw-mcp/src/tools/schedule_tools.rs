use super::daemon_client::{
    boolean, descriptor, id, integer, output, string, validate, DaemonClient,
};
use super::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;

pub(super) const NAMES: &[&str] = &["schedule_task", "schedule_list", "schedule_delete"];

pub(super) fn tool(name: &str) -> Value {
    match name {
        "schedule_task" => descriptor(name,
            "Save a five-field UTC cron schedule. Set once for one occurrence. A record-only daemon records ticks without executing prompts.",
            json!({
                "name": string(96), "prompt": string(8192), "cron": string(256), "once": boolean(),
                "target_thread_id": id(), "provider": string(128), "model": string(128),
                "reasoning_effort": {"type":"string","enum":["low","medium","high","xhigh","max"]},
                "max_iterations": integer(1, u64::MAX),
                "status": {"type":"string","enum":["active","paused"]},
                "timezone": {"type":"string","minLength":1,"maxLength":64,"description":"Display timezone for previews"}
            }),
            &["name", "prompt", "cron"], false, false),
        "schedule_list" => descriptor(name, "List saved schedules and their status.",
            json!({"category":{"type":"string","enum":["custom","autopilot"]},"compact":boolean()}),
            &[], true, false),
        "schedule_delete" => descriptor(name, "Delete a saved schedule by ID.",
            json!({"id":id()}), &["id"], false, true),
        _ => unreachable!("unknown schedule tool"),
    }
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(name), args)?;
    let once = args.get("once") == Some(&Value::Bool(true));
    if once && args.get("max_iterations").is_some_and(|n| n != &json!(1)) {
        return Err(BadArguments(
            "once requires max_iterations to be omitted or 1".into(),
        ));
    }
    Ok(output((|| {
        let client = DaemonClient::connect(skill_dir)?;
        match name {
            "schedule_task" => {
                let mut body = args.clone();
                let cron = body.remove("cron").expect("validated cron");
                body.remove("once");
                body.insert("cadence".into(), json!({"kind":"cron","expression":cron}));
                if once {
                    body.insert("max_iterations".into(), json!(1));
                }
                client.request("POST", "/v1/schedules", Some(&Value::Object(body)))
            }
            "schedule_list" => {
                let mut route = "/v1/schedules?compact=".to_owned();
                route.push_str(if args.get("compact") == Some(&Value::Bool(false)) {
                    "0"
                } else {
                    "1"
                });
                if let Some(category) = args.get("category").and_then(Value::as_str) {
                    route.push_str("&category=");
                    route.push_str(category);
                }
                client.request("GET", &route, None)
            }
            "schedule_delete" => {
                let id = args["id"].as_str().expect("validated ID");
                client.request("DELETE", &format!("/v1/schedules/{id}"), None)
            }
            _ => unreachable!("unknown schedule tool"),
        }
    })()))
}
