//! Read ordered Markdown headings or one section from the authenticated daemon.
use super::{daemon_client::*, BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::path::Path;

const MAX_PROJECT_BYTES: usize = 64;
const MAX_PATH_BYTES: usize = 4096;
const MAX_REVISION_BYTES: usize = 128;
const MAX_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn descriptor() -> Value {
    super::daemon_client::descriptor(
        "rag_document",
        "List a Markdown file's table of contents using a rag_search source as project_id and its relative path. \
         Pass a returned section number for its exact direct span, including the heading. \
         For another page repeat with next_offset as offset and the returned revision. Content is redacted.",
        json!({
            "project_id": string(MAX_PROJECT_BYTES),
            "path": string(MAX_PATH_BYTES),
            "section": integer(0,MAX_DOCUMENT_BYTES),
            "offset": integer(0,MAX_DOCUMENT_BYTES),
            "revision": string(MAX_REVISION_BYTES)
        }),
        &["project_id","path"],true,false,
    )
}

pub(super) fn handle_call(
    skill_dir: &Path,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    validate(&descriptor(), args)?;
    let request = Value::Object(args.clone());
    Ok(output(DaemonClient::connect(skill_dir).and_then(
        |client| client.request("POST", "/v1/rag/document", Some(&request)),
    )))
}
