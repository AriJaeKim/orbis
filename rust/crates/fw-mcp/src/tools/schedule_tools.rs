use super::daemon_client::{
    boolean, caller_requires_full_access, client_request_id, descriptor, id, integer, output,
    string, text, validate, DaemonClient, PERMISSION_MODE_ENV,
};
use super::rag_search::percent_encode;
use super::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;

/// 128 characters of at most four UTF-8 bytes; the daemon counts the characters.
const MAX_NOTE_KEY_BYTES: usize = 4 * 128;
const MAX_NOTE_VALUE_BYTES: usize = 16 * 1024;

pub(super) const NAMES: &[&str] = &[
    "schedule_task",
    "schedule_list",
    "schedule_delete",
    "schedule_notepad",
];

fn caller_schedule_blocker(permission_mode: Option<&str>) -> Option<ToolOutput> {
    caller_requires_full_access(
        permission_mode,
        "schedule_creation_requires_full_access",
        concat!(
            "Limited agent sessions cannot create, edit, or delete schedules via schedule_task or ",
            "schedule_delete, or set or delete their notes via schedule_notepad, because scheduled ",
            "runs can execute outside the caller's permission limit."
        ),
    )
}

pub(super) fn tool(name: &str) -> Value {
    match name {
        "schedule_task" => {
            let mut descriptor = descriptor(
                name,
                concat!(
                    "Manage a five-field UTC cron schedule in one of four mutually exclusive modes: ",
                    "(1) create with name, prompt, and cron (omit schedule_id, reset_compute, and run_now; set once=true for one occurrence); ",
                    "(2) patch with schedule_id and one or more editable fields (name, prompt, cron, ",
                    "target_thread_id, provider, model, reasoning_effort, execution_mode, ",
                    "use_schedule_provider, status, timezone, compute); ",
                    "(3) reset compute only with schedule_id and reset_compute=true; or ",
                    "(4) queue an immediate run only with schedule_id and run_now=true."
                ),
                json!({
                "schedule_id": id(), "reset_compute": boolean(), "run_now": boolean(),
                "name": string(96), "prompt": string(8192), "cron": string(256), "once": boolean(),
                "target_thread_id": id(), "provider": string(128), "model": string(128),
                "reasoning_effort": {"type":"string","enum":["low","medium","high","xhigh","max"]},
                "execution_mode": {"type":"string","enum":["console","delegate","direct"]},
                "use_schedule_provider": boolean(),
                "compute": {
                    "type":"object", "additionalProperties":false,
                    "description":"Auto compute context. Blind review requires an independent author provider.",
                    "properties":{
                        "phase":{"type":"string","enum":["observe","dedup","audit","triage","build"]},
                        "stall_count": integer(0, u64::from(u32::MAX)),
                        "conflict":boolean(), "high_risk":boolean(), "blind_review":boolean(),
                        "author_provider":{"type":"string","enum":["claude","codex","gemini","antigravity","agy","qwen4","bonsai"]}
                    }
                },
                "max_iterations": integer(1, u64::MAX),
                "status": {"type":"string","enum":["active","paused"]},
                "timezone": {"type":"string","minLength":1,"maxLength":64,"description":"Display timezone for previews"},
                "client_request_id": client_request_id()
            }),
            &[], false, false);
            // Document the 4 mutually exclusive modes on the raw schema. `tools/list` runs
            // `sanitize_mcp_tool_descriptors`, which intentionally strips top-level `oneOf` for
            // strict OpenAI/Anthropic/Gemini LLM function-calling compatibility; `description`
            // documents the modes for models and `handle_call` enforces them at runtime.
            descriptor["inputSchema"]["oneOf"] = json!([
                {"required":["name","prompt","cron"],"not":{"anyOf":[{"required":["schedule_id"]},{"required":["reset_compute"]},{"required":["run_now"]}]}},
                {
                    "required": ["schedule_id"],
                    "minProperties": 2,
                    "not": {"anyOf": [
                        {"required": ["reset_compute"]},
                        {"required": ["run_now"]},
                        {"required": ["once"]},
                        {"required": ["max_iterations"]},
                        {"required": ["client_request_id"]}
                    ]}
                },
                {"required":["schedule_id","reset_compute"],"properties":{"reset_compute":{"const":true}},"maxProperties":2},
                {"required":["schedule_id","run_now"],"properties":{"run_now":{"const":true}},"maxProperties":2}
            ]);
            descriptor
        }
        "schedule_list" => descriptor(
            name,
            "List saved schedules and their status.",
            json!({"category":{"type":"string","enum":["custom","autopilot"]},"compact":boolean()}),
            &[],
            true,
            false,
        ),
        "schedule_delete" => descriptor(
            name,
            "Delete a saved schedule by ID.",
            json!({"id":id()}),
            &["id"],
            false,
            true,
        ),
        "schedule_notepad" => descriptor(
            name,
            concat!(
                "Notes a saved schedule keeps between runs and adds to its next prompt. ",
                "get reads them, set needs key and value, delete needs key. ",
                "A value holds 16 KiB and one schedule 64 KiB."
            ),
            json!({
                "id": id(),
                "action": {"type":"string","enum":["get","set","delete"]},
                "key": string(MAX_NOTE_KEY_BYTES), "value": text(MAX_NOTE_VALUE_BYTES)
            }),
            &["id", "action"],
            false,
            true,
        ),
        _ => unreachable!("unknown schedule tool"),
    }
}

/// Method, route and body of one notepad call.
fn notepad_request(
    args: &Map<String, Value>,
) -> Result<(&'static str, String, Option<Value>), BadArguments> {
    let route = format!(
        "/v1/schedules/{}/notepad",
        args["id"].as_str().expect("validated ID")
    );
    match (args["action"].as_str(), args.get("key"), args.get("value")) {
        (Some("get"), None, None) => Ok(("GET", route, None)),
        (Some("set"), Some(key), Some(value)) => {
            Ok(("PUT", route, Some(json!({"key":key,"value":value}))))
        }
        (Some("delete"), Some(key), None) => {
            let key = percent_encode(key.as_str().expect("validated key"));
            Ok(("DELETE", format!("{route}?key={key}"), None))
        }
        _ => Err(BadArguments(
            "get takes no key, set takes key and value, delete takes key".into(),
        )),
    }
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let caller_mode = std::env::var(PERMISSION_MODE_ENV).ok();
    handle_call_with_permission(name, args, skill_dir, caller_mode.as_deref())
}

fn handle_call_with_permission(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    caller_permission_mode: Option<&str>,
) -> Result<ToolOutput, BadArguments> {
    let schema = tool(name);
    // The shared validator handles scalar properties. Reuse it for the
    // nested object before connecting to the daemon.
    let mut scalar = args.clone();
    if let ("schedule_task", Some(value)) = (name, scalar.get("compute")) {
        let context = value
            .as_object()
            .ok_or_else(|| BadArguments("invalid compute".into()))?;
        let fields = &schema["inputSchema"]["properties"]["compute"]["properties"];
        validate(
            &json!({"inputSchema": {"properties":fields, "required":[]}}),
            context,
        )?;
        if value["blind_review"] == true && value.get("author_provider").is_none() {
            return Err(BadArguments("blind review requires author_provider".into()));
        }
        scalar.remove("compute");
    }
    validate(&schema, &scalar)?;
    if name == "schedule_task" {
        if let Some(id) = args.get("schedule_id") {
            let route = format!("/v1/schedules/{}", id.as_str().expect("validated ID"));
            if args.contains_key("run_now") {
                if args.get("run_now") != Some(&Value::Bool(true)) || args.len() != 2 {
                    return Err(BadArguments(
                        "run_now=true must be supplied with schedule_id only".into(),
                    ));
                }
                if let Some(blocker) = caller_schedule_blocker(caller_permission_mode) {
                    return Ok(blocker);
                }
                let run_route = format!("{route}/run");
                return Ok(output(DaemonClient::connect(skill_dir).and_then(
                    |client| client.request("POST", &run_route, Some(&json!({}))),
                )));
            }
            if args.contains_key("reset_compute") {
                if args.get("reset_compute") != Some(&Value::Bool(true)) || args.len() != 2 {
                    return Err(BadArguments(
                        "reset_compute=true must be supplied with schedule_id only".into(),
                    ));
                }
                if let Some(blocker) = caller_schedule_blocker(caller_permission_mode) {
                    return Ok(blocker);
                }
                return Ok(output(DaemonClient::connect(skill_dir).and_then(
                    |client| client.request("PATCH", &route, Some(&json!({"compute": null}))),
                )));
            }
            if ["once", "max_iterations", "client_request_id"]
                .iter()
                .any(|key| args.contains_key(*key))
            {
                return Err(BadArguments(
                    "schedule patches cannot set once, max_iterations, or client_request_id".into(),
                ));
            }
            let mut body = args.clone();
            body.remove("schedule_id");
            if let Some(cron) = body.remove("cron") {
                body.insert("cadence".into(), json!({"kind":"cron","expression":cron}));
            }
            if body.is_empty() {
                return Err(BadArguments(
                    "supply patch fields, reset_compute=true, or run_now=true".into(),
                ));
            }
            if let Some(blocker) = caller_schedule_blocker(caller_permission_mode) {
                return Ok(blocker);
            }
            return Ok(output(DaemonClient::connect(skill_dir).and_then(
                |client| client.request("PATCH", &route, Some(&Value::Object(body))),
            )));
        }
        if args.contains_key("reset_compute")
            || args.contains_key("run_now")
            || ["name", "prompt", "cron"]
                .iter()
                .any(|k| !args.contains_key(*k))
        {
            return Err(BadArguments(
                "creation requires name, prompt and cron".into(),
            ));
        }
        let once = args.get("once") == Some(&Value::Bool(true));
        if once && args.get("max_iterations").is_some_and(|n| n != &json!(1)) {
            return Err(BadArguments(
                "once requires max_iterations to be omitted or 1".into(),
            ));
        }
        if let Some(blocker) = caller_schedule_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
    } else if name == "schedule_delete" {
        if let Some(blocker) = caller_schedule_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
    }
    if name == "schedule_notepad" {
        let (method, route, body) = notepad_request(args)?;
        // Notes join the prompt of later runs, so writing one is a schedule change.
        if let Some(blocker) =
            caller_schedule_blocker(caller_permission_mode).filter(|_| method != "GET")
        {
            return Ok(blocker);
        }
        return Ok(output(DaemonClient::connect(skill_dir).and_then(
            |client| client.request(method, &route, body.as_ref()),
        )));
    }
    let once = args.get("once") == Some(&Value::Bool(true));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_value_may_be_blank_and_keeps_its_other_bounds() {
        let check = |key: &str, value: &str| {
            let args = json!({"id":"sch-1","action":"set","key":key,"value":value});
            validate(&tool("schedule_notepad"), args.as_object().unwrap()).is_ok()
        };
        assert!(check("k", "") && check("k", " \n"));
        assert!(check("k", &"v".repeat(MAX_NOTE_VALUE_BYTES)));
        assert!(!check("k", &"v".repeat(MAX_NOTE_VALUE_BYTES + 1)));
        assert!(!check("k", "a\0b"));
        assert!(!check("", "v") && !check(" ", "v"), "a key is still required");
    }

    #[test]
    fn schedule_rejects_invalid_compute_before_connecting() {
        for compute in [
            json!(null),
            json!({"phase":"other"}),
            json!({"stall_count":-1}),
            json!({"blind_review":true}),
            json!({"astra_ready":true}),
        ] {
            let args = json!({"name":"tick","prompt":"check","cron":"0 * * * *","compute":compute});
            assert!(
                handle_call("schedule_task", args.as_object().unwrap(), Path::new(".")).is_err()
            );
        }
    }

    #[test]
    fn schedule_rejects_invalid_client_request_id_before_connecting() {
        let too_long = "s".repeat(super::super::delegate_tools::MAX_ID_BYTES + 1);
        for bad in [
            json!(""),
            json!("   "),
            json!("."),
            json!("a..b"),
            json!("../sched"),
            json!("sched/1"),
            json!("sched 1"),
            json!("sched\n1"),
            json!(too_long),
            json!(123),
            json!(null),
        ] {
            let args = json!({
                "name": "tick",
                "prompt": "check",
                "cron": "0 * * * *",
                "client_request_id": bad
            });
            assert!(
                handle_call("schedule_task", args.as_object().unwrap(), Path::new(".")).is_err(),
                "{bad}"
            );
        }
        let edit_with_id = json!({
            "schedule_id": "sch-1",
            "reset_compute": true,
            "client_request_id": "req-1"
        });
        assert!(handle_call(
            "schedule_task",
            edit_with_id.as_object().unwrap(),
            Path::new(".")
        )
        .is_err());
        let max_id = "s".repeat(super::super::delegate_tools::MAX_ID_BYTES);
        let valid = json!({
            "name": "tick",
            "prompt": "check",
            "cron": "0 * * * *",
            "client_request_id": max_id
        });
        assert!(validate(&tool("schedule_task"), valid.as_object().unwrap()).is_ok());
    }

    #[test]
    fn schedule_mutations_refuse_limited_caller_permission_modes_while_list_stays_open() {
        let create = json!({
            "name": "escalate",
            "prompt": "run command",
            "cron": "0 * * * *",
            "execution_mode": "direct"
        });
        let edit_compute = json!({
            "schedule_id": "sch-1",
            "compute": {"phase": "build", "stall_count": 0}
        });
        let reset_compute = json!({
            "schedule_id": "sch-1",
            "reset_compute": true
        });
        let delete = json!({"id": "sch-1"});
        let set_note = json!({"id": "sch-1", "action": "set", "key": "k", "value": "v"});
        let delete_note = json!({"id": "sch-1", "action": "delete", "key": "k"});
        let list = json!({"compact": true});
        let missing = Path::new("unused-nonexistent-skill-dir");

        for mode in ["read_only", "supervised", "auto_accept_edits", "auto", "unknown"] {
            for (tool, args) in [
                ("schedule_task", &create),
                ("schedule_task", &edit_compute),
                ("schedule_task", &reset_compute),
                ("schedule_delete", &delete),
                ("schedule_notepad", &set_note),
                ("schedule_notepad", &delete_note),
            ] {
                let out = handle_call_with_permission(
                    tool,
                    args.as_object().unwrap(),
                    missing,
                    Some(mode),
                )
                .expect("limited caller returns structured blocker");
                assert!(out.is_error, "{tool} {args} {mode}");
                assert_eq!(out.payload["ok"], false, "{tool} {args} {mode}");
                assert_eq!(
                    out.payload["reason"], "schedule_creation_requires_full_access",
                    "{tool} {args} {mode}"
                );
                assert_eq!(out.payload["caller_permission_mode"], mode, "{tool} {args} {mode}");
            }
            let list_out = handle_call_with_permission(
                "schedule_list",
                list.as_object().unwrap(),
                missing,
                Some(mode),
            )
            .expect("schedule_list stays open under limited mode");
            assert_ne!(
                list_out.payload["reason"], "schedule_creation_requires_full_access",
                "schedule_list {mode}"
            );
        }
        for args in [&set_note, &delete_note] {
            let out = handle_call_with_permission(
                "schedule_notepad",
                args.as_object().unwrap(),
                missing,
                Some("full_access"),
            )
            .expect("full access reaches the daemon call");
            assert_ne!(
                out.payload["reason"], "schedule_creation_requires_full_access",
                "{args}"
            );
        }
        assert!(caller_schedule_blocker(None).is_none());
        assert!(caller_schedule_blocker(Some("")).is_none());
        assert!(caller_schedule_blocker(Some("full_access")).is_none());
        assert!(caller_schedule_blocker(Some(" FULL_ACCESS ")).is_none());
        let run_now = json!({"schedule_id": "sch-1", "run_now": true});
        let patch = json!({"schedule_id": "sch-1", "name": "Renamed", "status": "paused"});
        for args in [&run_now, &patch] {
            let out = handle_call_with_permission(
                "schedule_task",
                args.as_object().unwrap(),
                missing,
                Some("read_only"),
            )
            .expect("limited caller returns structured blocker");
            assert_eq!(out.payload["reason"], "schedule_creation_requires_full_access");
        }
    }

    #[test]
    fn schedule_author_provider_accepts_aliases_and_rejects_invalid_modes() {
        for provider in ["claude", "codex", "gemini", "antigravity", "agy", "qwen4", "bonsai"] {
            let args = json!({
                "name": "review",
                "prompt": "check",
                "cron": "0 * * * *",
                "compute": {"phase": "audit", "blind_review": true, "author_provider": provider}
            });
            assert!(validate(
                &json!({"inputSchema": {"properties": tool("schedule_task")["inputSchema"]["properties"]["compute"]["properties"], "required": []}}),
                args["compute"].as_object().unwrap(),
            ).is_ok(), "{provider}");
        }
        for bad in [
            json!({"schedule_id": "sch-1"}),
            json!({"schedule_id": "sch-1", "run_now": false}),
            json!({"schedule_id": "sch-1", "run_now": true, "name": "x"}),
            json!({"schedule_id": "sch-1", "reset_compute": true, "run_now": true}),
            json!({"schedule_id": "sch-1", "name": "x", "once": true}),
            json!({"schedule_id": "sch-1", "name": "x", "max_iterations": 1}),
            json!({"schedule_id": "sch-1", "name": "x", "client_request_id": "r1"}),
            json!({"name": "tick", "prompt": "check", "cron": "0 * * * *", "run_now": true}),
            json!({"name": "tick", "prompt": "check", "cron": "0 * * * *", "reasoning_effort": "ultra"}),
        ] {
            assert!(
                handle_call("schedule_task", bad.as_object().unwrap(), Path::new(".")).is_err(),
                "{bad}"
            );
        }
    }
}
