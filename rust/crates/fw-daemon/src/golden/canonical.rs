use super::{INVALID, Result, limits::*, require};
use fw_core::json::{Limits, parse_strict};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub fn parse(bytes: &[u8], max_bytes: usize) -> Result<Value> {
    parse_strict(
        bytes,
        Limits {
            max_bytes,
            max_depth: MAX_JSON_DEPTH,
        },
    )
    .map_err(|_| INVALID)
}

fn integers(value: &Value) -> Result<()> {
    match value {
        Value::Number(n) => require(n.as_u64().is_some_and(|n| n <= MAX_SAFE_INTEGER)),
        Value::Object(map) => map.values().try_for_each(integers),
        Value::Array(values) => values.iter().try_for_each(integers),
        _ => Ok(()),
    }
}

pub fn trace(bytes: &[u8], max: usize) -> Result<Value> {
    let value = parse(bytes, max)?;
    integers(&value)?;
    // Some serde_json configurations normalize the integer token -0 to 0.
    let (mut quoted, mut escaped) = (false, false);
    for b in bytes {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'-' if !quoted => return Err(INVALID),
            _ => (),
        }
    }
    Ok(value)
}

pub fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut sorted = serde_json::to_value(value).map_err(|_| INVALID)?;
    sorted.sort_all_objects();
    serde_json::to_vec(&sorted).map_err(|_| INVALID)
}

pub fn sealed<T: DeserializeOwned + Serialize>(bytes: &[u8], max: usize) -> Result<T> {
    let value = trace(bytes, max)?;
    super::redact::check(&value, bytes)?;
    let typed: T = serde_json::from_value(value).map_err(|_| INVALID)?;
    // Also enforces required nullable keys and wire spellings.
    require(encode(&typed)? == bytes)?;
    Ok(typed)
}

pub fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
pub fn digest(value: &impl Serialize) -> Result<String> {
    Ok(hash(&encode(value)?))
}
pub fn excluding(value: &impl Serialize, key: &str) -> Result<Vec<u8>> {
    let mut value = serde_json::to_value(value).map_err(|_| INVALID)?;
    value
        .as_object_mut()
        .and_then(|m| m.remove(key))
        .ok_or(INVALID)?;
    encode(&value)
}
pub fn hex_string(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn bits(f: f64) -> String {
    debug_assert!(f.is_finite());
    format!("{:016x}", if f == 0.0 { 0 } else { f.to_bits() })
}

pub fn ratio(text: &str) -> Result<f64> {
    require(hex_string(text, DOUBLE_HEX_LEN))?;
    let f = f64::from_bits(u64::from_str_radix(text, 16).map_err(|_| INVALID)?);
    crate::experiment_eval::validate_split_ratio(f).map_err(|_| INVALID)?;
    Ok(f)
}
