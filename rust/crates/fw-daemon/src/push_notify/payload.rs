use super::PushError;
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Estop,
    Approval,
    Critical,
}

/// Only generated identifiers can enter the sender. The Android grammar alone
/// cannot distinguish a valid identifier from text like a hostname or a key.
#[derive(Clone)]
pub struct Payload {
    id: String,
    pub(super) severity: Severity,
    bytes: Vec<u8>,
}

impl Payload {
    pub fn generate(severity: Severity) -> Result<Self, PushError> {
        let id = crate::storage::nonce().map_err(|_| PushError::Unavailable)?;
        let bytes = encode(&id, severity)?;
        Ok(Self {
            id,
            severity,
            bytes,
        })
    }

    pub fn event_id(&self) -> &str {
        &self.id
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire<'a> {
    event_id: &'a str,
    #[serde(deserialize_with = "severity_string")]
    severity: Severity,
}

// Serde enums also accept object representations. Android requires a string.
fn severity_string<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Severity, D::Error> {
    let value = <&str>::deserialize(de)?;
    Severity::deserialize(serde::de::value::StrDeserializer::new(value))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn encode(event_id: &str, severity: Severity) -> Result<Vec<u8>, PushError> {
    if !valid_id(event_id) {
        return Err(PushError::InvalidPayload);
    }
    let bytes =
        serde_json::to_vec(&Wire { event_id, severity }).map_err(|_| PushError::InvalidPayload)?;
    if bytes.len() > MAX_BYTES {
        return Err(PushError::InvalidPayload);
    }
    Ok(bytes)
}

/// Accept the same unescaped two-field JSON object as Android, in either order.
pub fn validate_payload(bytes: &[u8]) -> Result<(), PushError> {
    if bytes.len() > MAX_BYTES
        || bytes.contains(&b'\\')
        || bytes.iter().copied().find(|b| !b.is_ascii_whitespace()) != Some(b'{')
    {
        return Err(PushError::InvalidPayload);
    }
    let wire: Wire<'_> = serde_json::from_slice(bytes).map_err(|_| PushError::InvalidPayload)?;
    if !valid_id(wire.event_id) {
        return Err(PushError::InvalidPayload);
    }
    Ok(())
}
