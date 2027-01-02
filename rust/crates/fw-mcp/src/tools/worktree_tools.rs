use super::daemon_client::{
    descriptor, id, output, select, string, tool_error, validate, DaemonClient,
};
use super::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;

/// Largest accepted `max_bytes` query cap for `GET /v1/worktrees/{id}/diff`.
const MAX_DIFF_MAX_BYTES: u64 = 512 * 1024;

pub(super) const NAMES: &[&str] = &[
    "worktree_list",
    "worktree_create",
    "worktree_remove",
    "worktree_diff",
];

pub(super) fn tool(name: &str) -> Value {
    match name {
        "worktree_list" => descriptor(
            name,
            "List managed Git worktrees by ID, branch, and HEAD.",
            json!({}),
            &[],
            true,
            false,
        ),
        "worktree_create" => descriptor(
            name,
            "Create a managed Git worktree for an allowlisted repository.",
            json!({"id":id(),"branch":string(256),"base_ref":string(256),"repo_path":string(4096)}),
            &["id", "branch"],
            false,
            false,
        ),
        "worktree_remove" => descriptor(
            name,
            "Remove a clean managed Git worktree by ID.",
            json!({"id":id()}),
            &["id"],
            false,
            true,
        ),
        "worktree_diff" => descriptor(
            name,
            "Read git status, diff stat, and optional bounded patch for a managed Git worktree.",
            json!({
                "id": id(),
                "max_bytes": super::daemon_client::integer(1, MAX_DIFF_MAX_BYTES),
                "stat_only": super::daemon_client::boolean()
            }),
            &["id"],
            true,
            false,
        ),
        _ => unreachable!("unknown worktree tool"),
    }
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(name), args)?;
    Ok(output((|| {
        let client = DaemonClient::connect(skill_dir)?;
        if name == "worktree_list" {
            let result = client.request("GET", "/v1/worktrees", None)?;
            let rows: Vec<_> = result["worktrees"]
                .as_array()
                .ok_or_else(|| tool_error("invalid_daemon_response"))?
                .iter()
                .map(|row| select(row, &["id", "branch", "head_sha"]))
                .collect();
            return Ok(json!({"schema_version":result["schema_version"],"worktrees":rows}));
        }
        if name == "worktree_diff" {
            let id = args["id"].as_str().expect("validated ID");
            let mut params = Vec::new();
            if let Some(max_bytes) = args.get("max_bytes").and_then(Value::as_u64) {
                params.push(format!("max_bytes={max_bytes}"));
            }
            if args.get("stat_only") == Some(&Value::Bool(true)) {
                params.push("stat_only=1".to_owned());
            }
            let route = if params.is_empty() {
                format!("/v1/worktrees/{id}/diff")
            } else {
                format!("/v1/worktrees/{id}/diff?{}", params.join("&"))
            };
            return client.request("GET", &route, None);
        }
        let result = if name == "worktree_create" {
            client.request("POST", "/v1/worktrees", Some(&Value::Object(args.clone())))?
        } else {
            let id = args["id"].as_str().expect("validated ID");
            client.request("DELETE", &format!("/v1/worktrees/{id}"), None)?
        };
        if !result["worktree"].is_object() {
            return Err(tool_error("invalid_daemon_response"));
        }
        Ok(json!({"schema_version":result["schema_version"],
            "worktree":select(&result["worktree"], &["id", "branch", "head_sha", "removed"])}))
    })()))
}
