use super::daemon_client::{descriptor, output, select, tool_error, validate, DaemonClient};
use super::{BadArguments, ToolOutput};
use fw_core::schema_sanitizer::sanitize_parameter_schema;
use serde_json::{json, Map, Value};
use std::path::Path;

pub(crate) const MAX_SUMMARY_BYTES: usize = 2_000;
const ROUTING_TOOLS: [&str; 6] = [
    "create_threads",
    "thread_organize",
    "thread_launch",
    "thread_send",
    "schedule_task",
    "worktree_create",
];

pub(super) fn tool() -> Value {
    descriptor(
        "orchestrator_capabilities",
        "Providers, models and auth. Use summary for routing (tool names), full for input schemas.",
        json!({"view": {"type": "string", "enum": ["summary", "full"], "default": "full"}}),
        &[],
        true,
        false,
    )
}

pub(super) fn handle_call(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(), args)?;
    let summary = args.get("view").and_then(Value::as_str) == Some("summary");
    let result = output((|| {
        let client = DaemonClient::connect(skill_dir)?;
        let (registry, auth, health) = std::thread::scope(|scope| {
            let client = &client;
            let spawn_get = |route: &'static str| {
                let parent = fw_core::trace_context::current();
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    let _trace = fw_core::trace_context::WorkerContext::enter(parent);
                    client.request("GET", route, None)
                })
            };
            let registry = spawn_get("/v1/providers");
            let auth = spawn_get("/v1/providers/auth");
            // Reuse the caller thread for the third probe to cap spawned threads at 2.
            let health = client.request("GET", "/v1/health", None);
            let join = |handle: std::io::Result<
                std::thread::ScopedJoinHandle<'_, Result<Value, ToolOutput>>,
            >,
                        route: &'static str| match handle {
                Ok(worker) => worker
                    .join()
                    .unwrap_or_else(|_| Err(tool_error("probe_worker_failed"))),
                Err(_) => client.request("GET", route, None),
            };
            (
                join(registry, "/v1/providers"),
                join(auth, "/v1/providers/auth"),
                health,
            )
        });
        let (registry, auth, health) = (registry?, auth?, health?);
        let providers = registry["providers"]["providers"]
            .as_object()
            .or_else(|| registry["providers"].as_object())
            .ok_or_else(|| tool_error("invalid_daemon_response"))?;
        let auth_providers = auth["providers"]
            .as_object()
            .ok_or_else(|| tool_error("invalid_daemon_response"))?;
        let providers: Map<String, Value> = providers
            .iter()
            .filter(|(_, provider)| provider.is_object())
            .map(|(id, provider)| {
                let mut entry =
                    select(provider, &["models", "enabled", "protocol", "capabilities"]);
                entry["auth"] = auth_providers.get(id).map_or(Value::Null, |auth| {
                    select(
                        auth,
                        &[
                            "enabled",
                            "installed",
                            "authenticated",
                            "auth_ready",
                            "auth_mode",
                            "auth_method",
                            "status",
                        ],
                    )
                });
                (id.clone(), entry)
            })
            .collect();
        let mut capabilities = json!({
            "providers": providers,
            "auth_registry_ok": auth["ok"],
            "daemon": select(&health, &["ok", "version", "environment", "status", "schema_version"])
        });
        let manager = super::mcp_manager_tools::mcp_tool_enabled(skill_dir);
        if summary {
            let mut names = ROUTING_TOOLS.to_vec();
            if manager {
                names.push("mcp_server_update");
            }
            capabilities["supported_tools"] = json!(names);
        } else {
            let mut options = Map::new();
            for name in ROUTING_TOOLS {
                let tool = super::raw_tool_descriptor_with_context(name, skill_dir, None, None)
                    .expect("registered orchestration tool");
                options.insert(name.into(), sanitize_parameter_schema(&tool["inputSchema"]));
            }
            if manager {
                let tool = super::mcp_manager_tools::descriptor();
                options.insert(
                    "mcp_server_update".into(),
                    sanitize_parameter_schema(&tool["inputSchema"]),
                );
            }
            capabilities["supported_options"] = Value::Object(options);
        }
        Ok(capabilities)
    })());
    // A custom registry can exceed the budget on its own. Never drop routing data.
    if summary
        && !result.is_error
        && super::byte_budget::serialized_len(&result.payload) > MAX_SUMMARY_BYTES
    {
        return Ok(tool_error("summary_too_large_use_full"));
    }
    Ok(result)
}
