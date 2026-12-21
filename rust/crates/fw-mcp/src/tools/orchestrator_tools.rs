use super::daemon_client::{descriptor, output, select, tool_error, validate, DaemonClient};
use super::{BadArguments, ToolOutput};
use fw_core::schema_sanitizer::sanitize_parameter_schema;
use serde_json::{json, Map, Value};
use std::path::Path;

pub(super) fn tool() -> Value {
    descriptor(
        "orchestrator_capabilities",
        "Discover the local daemon's providers, models, authentication status, and orchestration inputs.",
        json!({}), &[], true, false,
    )
}

pub(super) fn handle_call(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(), args)?;
    Ok(output((|| {
        let client = DaemonClient::connect(skill_dir)?;
        let registry = client.request("GET", "/v1/providers", None)?;
        let auth = client.request("GET", "/v1/providers/auth", None)?;
        let health = client.request("GET", "/v1/health", None)?;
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
            "daemon": select(&health, &["ok", "version", "environment", "status", "schema_version"]),
            "supported_options": {
                "create_threads": sanitize_parameter_schema(&super::thread_tools::tool("create_threads")["inputSchema"]),
                "thread_organize": sanitize_parameter_schema(&super::thread_tools::tool("thread_organize")["inputSchema"]),
                "thread_launch": sanitize_parameter_schema(&super::thread_tools::tool("thread_launch")["inputSchema"]),
                "thread_send": sanitize_parameter_schema(&super::thread_tools::tool("thread_send")["inputSchema"]),
                "schedule_task": sanitize_parameter_schema(&super::schedule_tools::tool("schedule_task")["inputSchema"]),
                "worktree_create": sanitize_parameter_schema(&super::worktree_tools::tool("worktree_create")["inputSchema"])
            }
        });
        if super::mcp_manager_tools::mcp_tool_enabled(skill_dir) {
            capabilities["supported_options"]["mcp_server_update"] =
                sanitize_parameter_schema(&super::mcp_manager_tools::descriptor()["inputSchema"]);
        }
        Ok(capabilities)
    })()))
}
