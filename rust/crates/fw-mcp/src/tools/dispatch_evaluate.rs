//! Read-only plan preview. Policy and ordering belong to the daemon.
use super::daemon_client::{DaemonClient, boolean, descriptor, output, string, validate};
use super::{BadArguments, ToolOutput};
use serde_json::{Map, Value, json};
use std::path::Path;

pub(super) const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_PROJECT_BYTES: usize = 128;
const MAX_PATHS: usize = 256;
const MAX_PATH_BYTES: usize = 512;

pub(super) fn task_properties() -> Value {
    json!({
        "task_kind": {"type":"string", "enum":["review","blind_review","implementation","fix","mechanical","research","verification"]},
        "risk_level": {"type":"string", "enum":["low","medium","high"]},
        "scope_size": {"type":"string", "enum":["small","medium","large"]},
        "author_provider": {"type":"string","enum":["claude","codex","gemini","antigravity","agy","qwen4","bonsai"]},
        "reviewer_family": {"type":"string","enum":["claude","codex","gemini","antigravity","agy"]},
        "text_only": boolean(),
        "touches_ml": boolean(),
        "prompt_context": string(MAX_BODY_BYTES),
        "touched_paths": {"type":"array","maxItems":MAX_PATHS,"items":string(MAX_PATH_BYTES)}
    })
}

pub(super) fn tool() -> Value {
    descriptor(
        "dispatch_evaluate",
        "Preview worker, model, effort, approvals and fallbacks without spawning. Supply author_provider and reviewer_family for blind reviews. text_only permits evidence-only local work.",
        {
            let mut props = task_properties();
            props["prompt"] = string(MAX_BODY_BYTES);
            // The repository name. Its saved worker pool can hold the dispatch.
            props["project_id"] = string(MAX_PROJECT_BYTES);
            props
        },
        &["task_kind", "risk_level"],
        true,
        false,
    )
}

pub(super) fn handle_call(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(), args)?;
    let payload = Value::Object(args.clone());
    if payload.to_string().len() > MAX_BODY_BYTES {
        return Err(BadArguments("dispatch input too large".into()));
    }
    Ok(output(DaemonClient::connect(skill_dir).and_then(
        |client| client.request("POST", "/v1/dispatch/evaluate", Some(&payload)),
    )))
}
