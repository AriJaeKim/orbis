use super::daemon_client::{
    descriptor, id, output, select, string, tool_error, validate, DaemonClient,
};
use super::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;

pub(super) const NAMES: &[&str] = &["worktree_list", "worktree_create", "worktree_remove"];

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
