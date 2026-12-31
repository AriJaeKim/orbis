//! Authenticated project memory tools. The daemon owns the only persistent store.
use super::{daemon_client::*, rag_search::percent_encode, BadArguments, ToolOutput};
use fw_core::project_memory::*;
use serde_json::{json, Map, Value};
use std::path::Path;

pub(super) const NAMES: &[&str] = &[
    "project_memory_list",
    "project_memory_upsert",
    "project_memory_delete",
];

pub(super) fn tool(name: &str) -> Value {
    match name {
        "project_memory_list" => descriptor(name,
            "List one project's memories or search with q. Search defaults to the top five matches.",
            json!({"project_id":id(),"q":string(MAX_QUERY_BYTES),"limit":integer(1,MAX_ENTRIES as u64)}),
            &["project_id"], true, false),
        "project_memory_upsert" => descriptor(name,
            "Create with key, category and content, or patch only supplied fields by id. Use a full commit SHA. Set clear_evidence_ref or clear_commit_sha to remove a reference.",
            json!({"project_id":id(), "id":id(), "key":string(MAX_KEY_BYTES),
                "category":{"type":"string","enum":CATEGORIES}, "content":string(MAX_CONTENT_BYTES),
                "evidence_ref":string(MAX_EVIDENCE_BYTES), "commit_sha":string(SHA256_LENGTH),
                "clear_evidence_ref":boolean(), "clear_commit_sha":boolean(), "pinned":boolean()}),
            &["project_id"], false, true),
        "project_memory_delete" => descriptor(name,
            "Delete one memory by project and memory id.", json!({"project_id":id(),"id":id()}),
            &["project_id","id"], false, true),
        _ => unreachable!(),
    }
}

fn build_request(
    name: &str,
    args: &Map<String, Value>,
) -> Result<(&'static str, String, Option<Value>), BadArguments> {
    validate(&tool(name), args)?;
    let project = args["project_id"].as_str().unwrap();
    if project.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(BadArguments("invalid project_id".into()));
    }
    let mut path = format!("/v1/projects/{project}/memory");
    let item = args.get("id").and_then(Value::as_str);
    if let Some(id) = item {
        path.push('/');
        path.push_str(id);
    }
    match name {
        "project_memory_list" => {
            let mut params = Vec::new();
            if let Some(q) = args.get("q").and_then(Value::as_str) {
                params.push(format!("q={}", percent_encode(q)));
            }
            if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
                if args.contains_key("q") && limit > MAX_TOP_K as u64 {
                    return Err(BadArguments("search limit too large".into()));
                }
                params.push(format!("limit={limit}"));
            }
            if !params.is_empty() {
                path.push('?');
                path.push_str(&params.join("&"));
            }
            Ok(("GET", path, None))
        }
        "project_memory_delete" => Ok(("DELETE", path, None)),
        "project_memory_upsert" => {
            let mut body = args.clone();
            body.remove("id");
            body.remove("project_id");
            for field in ["evidence_ref", "commit_sha"] {
                if body.remove(&format!("clear_{field}")) == Some(Value::Bool(true))
                    && (item.is_none() || body.insert(field.to_string(), Value::Null).is_some())
                {
                    return Err(BadArguments(format!("invalid clear_{field}")));
                }
            }
            if body.is_empty()
                || item.is_none()
                    && ["key", "category", "content"]
                        .iter()
                        .any(|key| !body.contains_key(*key))
            {
                return Err(BadArguments("supply memory fields".into()));
            }
            Ok((
                if item.is_some() { "PATCH" } else { "POST" },
                path,
                Some(Value::Object(body)),
            ))
        }
        _ => unreachable!(),
    }
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let (method, path, body) = build_request(name, args)?;
    Ok(output(DaemonClient::connect(skill_dir).and_then(
        |client| client.request(method, &path, body.as_ref()),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_memory_routes_encode_query_and_scope_mutations() {
        let request = |name, a: Value| build_request(name, a.as_object().unwrap()).unwrap();
        assert_eq!(
            request(NAMES[0], json!({"project_id":"app","q":"x & y","limit":2})),
            (
                "GET",
                "/v1/projects/app/memory?q=x%20%26%20y&limit=2".into(),
                None
            )
        );
        let create = json!({"key":"build","category":"build","content":"cargo test"});
        let mut args = create.clone();
        args["project_id"] = json!("app");
        assert_eq!(
            request(NAMES[1], args),
            ("POST", "/v1/projects/app/memory".into(), Some(create))
        );
        let item = "/v1/projects/app/memory/mem_1";
        assert_eq!(
            request(
                NAMES[1],
                json!({"project_id":"app","id":"mem_1","pinned":true,"clear_commit_sha":true})
            ),
            (
                "PATCH",
                item.into(),
                Some(json!({"pinned":true,"commit_sha":null}))
            )
        );
        assert_eq!(
            request(NAMES[2], json!({"project_id":"app","id":"mem_1"})),
            ("DELETE", item.into(), None)
        );
    }

    #[test]
    fn project_memory_rejects_path_and_field_injection() {
        for args in [
            json!({"project_id":"../app","id":"x","pinned":true}),
            json!({"project_id":"app","id":"a/b","pinned":true}),
            json!({"project_id":"app","pinned":true}),
            json!({"project_id":"app","id":"a","updated_at_ms":1}),
            json!({"project_id":"app","id":"a","clear_commit_sha":true,"commit_sha":"xyz"}),
        ] {
            assert!(build_request(NAMES[1], args.as_object().unwrap()).is_err());
        }
    }
}
