//! Blackboard tools use the local daemon's durable topic store.
use super::daemon_client::{DaemonClient, descriptor, integer, output, string, validate};
use super::rag_search::percent_encode;
use super::{BadArguments, ToolOutput};
use serde_json::{Map, Value, json};
use std::path::Path;

pub(super) const NAMES: &[&str] = &["blackboard_post", "blackboard_read", "blackboard_ack"];
const PATH: &str = "/v1/blackboard";
const ACK_PATH: &str = "/v1/blackboard/ack";

pub(super) fn tool(name: &str) -> Value {
    let cursor = || {
        json!({
            "type":"object", "additionalProperties":false, "required":["updated_ms","seq"],
            "properties":{"updated_ms":integer(0,i64::MAX as u64),"seq":integer(0,i64::MAX as u64)}
        })
    };
    let (description, properties, required): (_, _, &[&str]) = match name {
        "blackboard_post" => (
            "Publish a note to a shared blackboard topic. Reuse idempotency_key for exact retries.",
            json!({"topic":string(128),"author":string(128),"kind":string(64),"body":string(16*1024),
                "ttl_ms":integer(1,30*24*60*60*1000),"idempotency_key":string(256)}),
            &["topic", "author", "kind", "body"],
        ),
        "blackboard_read" => (
            "Fetch a page of blackboard topic posts. Supply next_cursor as cursor to continue or reader to resume from an acknowledgement.",
            json!({"topic":string(128),"reader":string(128),"cursor":cursor(),"limit":integer(1,500)}),
            &["topic"],
        ),
        "blackboard_ack" => (
            "Acknowledge processed posts and save a reader's position on the blackboard. Use a returned cursor.",
            json!({"topic":string(128),"reader":string(128),"cursor":cursor()}),
            &["topic", "reader", "cursor"],
        ),
        _ => unreachable!("unknown blackboard tool"),
    };
    descriptor(
        name,
        description,
        properties,
        required,
        name == "blackboard_read",
        false,
    )
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let schema = tool(name);
    validate(&schema, args)?;
    if let Some(Value::Object(cursor)) = args.get("cursor") {
        validate(
            &json!({"inputSchema":schema["inputSchema"]["properties"]["cursor"]}),
            cursor,
        )?;
    }
    let response = DaemonClient::connect(skill_dir).and_then(|client| match name {
        "blackboard_post" => client.request_with_reason("POST", PATH, &Value::Object(args.clone())),
        "blackboard_ack" => {
            client.request_with_reason("POST", ACK_PATH, &Value::Object(args.clone()))
        }
        "blackboard_read" => {
            let mut route = format!(
                "{PATH}?topic={}",
                percent_encode(args["topic"].as_str().unwrap())
            );
            for key in ["reader", "cursor", "limit"] {
                if let Some(value) = args.get(key) {
                    let encoded = match value.as_str() {
                        Some(text) => percent_encode(text),
                        None => percent_encode(&value.to_string()),
                    };
                    route.push_str(&format!("&{key}={encoded}"));
                }
            }
            client.request("GET", &route, None)
        }
        _ => unreachable!("unknown blackboard tool"),
    });
    Ok(output(response))
}
