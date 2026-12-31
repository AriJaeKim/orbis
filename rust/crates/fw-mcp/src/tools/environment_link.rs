use super::daemon_client::{DaemonClient, descriptor, output, string, validate};
use super::{BadArguments, ToolOutput};
use serde_json::{Map, Value, json};
use std::path::Path;

pub(super) fn tool() -> Value {
    descriptor(
        "environment_link",
        "Link a trusted private HTTPS Orbis peer with a single-use code from Settings > Peer Nodes. Redemption consumes it immediately. Keep it out of chat and logs.",
        json!({"url":string(2048), "pairing_code":string(32)}),
        &["url", "pairing_code"],
        false,
        false,
    )
}

pub(super) fn handle_call(
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    validate(&tool(), args)?;
    let mut body = Value::Object(args.clone());
    body["action"] = json!("link");
    Ok(output(DaemonClient::connect(skill_dir).and_then(|client| {
        client.request("POST", "/v1/peers", Some(&body))
            .map(|_| json!({"linked":true}))
    })))
}
