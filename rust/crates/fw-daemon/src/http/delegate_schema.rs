//! Request checks for a delegate's `output_schema`.
use super::*;
use fw_core::output_schema::parse_output_schema;
use serde_json::json;
use sha2::{Digest, Sha256};

/// Rejects a bad schema before the request is journaled or placed.
pub(super) fn validate(input: &CreateDelegateBody) -> Result<(), Response> {
    match input.output_schema.as_ref().map(parse_output_schema) {
        Some(Err(err)) => Err(json_response(
            400,
            &json!({"schema_version": SCHEMA_VERSION, "error": {"code": err.code, "path": err.path}}),
        )),
        _ => Ok(()),
    }
}

/// The same prompt with a different reply shape is different work. Unchanged without a schema.
pub(super) fn fingerprint(prompt: Option<&str>, input: &CreateDelegateBody) -> Option<String> {
    let prompt = prompt?;
    let schema = input.output_schema.as_ref().and_then(|schema| parse_output_schema(schema).ok());
    Some(match schema {
        None => prompt.to_owned(),
        Some(schema) => {
            let digest = Sha256::digest(format!("{prompt}\n{}", schema.digest()));
            digest.iter().map(|byte| format!("{byte:02x}")).collect()
        }
    })
}

/// A peer's strict status report has no room to say it supports schemas, and its results
/// carry no structured output. Refuse instead of losing the check silently.
pub(super) fn refuse_peer(input: &CreateDelegateBody) -> Result<(), Response> {
    match input.output_schema {
        Some(_) => Err(error(409, "peer_output_schema_unsupported")),
        None => Ok(()),
    }
}
