//! Canonical JSON serialization, content-class token estimation, and domain-separated band hashing.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Domain separation prefix for prompt band SHA-256 digests.
pub const BAND_DIGEST_DOMAIN: &[u8] = b"orbis.prompt-band.v1\0";

/// Coarse content class used for cold heuristic token estimation before a provider anchor arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentClass {
    Prose,
    JsonSchema,
    Code,
    Mixed,
}

/// Recursively sort every JSON object's keys in deterministic UTF-8 lexicographic order
/// (not strict RFC 8785 UTF-16 code-unit / ES6 number canonicalization) so serializer
/// insertion order can never jitter KV-cache prefix bytes.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&str, Value> = map
                .iter()
                .map(|(k, v)| (k.as_str(), canonicalize_json(v)))
                .collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.to_owned(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        _ => value.clone(),
    }
}

/// Serialize `value` as compact canonical JSON with recursively sorted keys.
pub fn canonical_json_string(value: &Value) -> String {
    let canonical = canonicalize_json(value);
    serde_json::to_string(&canonical).unwrap_or_else(|_| "null".to_owned())
}

/// Estimate tokens using content-class byte/token ratios (avoiding flat `bytes / 4` drift on
/// JSON schemas, code, and non-ASCII UTF-8).
pub fn estimate_tokens(text: &str, class: ContentClass) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let non_ascii_bytes = text.bytes().filter(|b| !b.is_ascii()).count();
    let ascii_bytes = text.len().saturating_sub(non_ascii_bytes);
    // Non-ASCII UTF-8 averages ~2.1 bytes/token across modern BPE tokenizers.
    let non_ascii_tokens = (non_ascii_bytes as f64) / UTF8_BYTES_PER_TOKEN;
    let ascii_divisor = match class {
        ContentClass::Prose => 4.0,
        ContentClass::JsonSchema => 2.9,
        ContentClass::Code => 3.2,
        ContentClass::Mixed => 3.5,
    };
    let total = ((ascii_bytes as f64) / ascii_divisor + non_ascii_tokens).ceil();
    if !total.is_finite() || total <= 0.0 {
        1
    } else if total >= u32::MAX as f64 {
        u32::MAX
    } else {
        (total as u32).max(1)
    }
}

const UTF8_BYTES_PER_TOKEN: f64 = 2.1;

/// Conservative mixed-text estimate when a transport exposes only the byte count.
pub fn opaque_tokens(bytes: usize) -> u32 {
    (bytes as f64 / UTF8_BYTES_PER_TOKEN).ceil() as u32
}

/// Maximum byte reservation guaranteed to fit even for entirely non-ASCII text.
pub fn opaque_capacity(tokens: u32) -> usize {
    (f64::from(tokens) * UTF8_BYTES_PER_TOKEN).floor() as usize
}

/// Compute a domain-separated SHA-256 digest over a compiled band label and its exact rendered text.
pub fn band_digest(band_label: &str, content: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(BAND_DIGEST_DOMAIN);
    hasher.update((band_label.len() as u64).to_le_bytes());
    hasher.update(band_label.as_bytes());
    hasher.update(content.as_bytes());
    hasher.finalize().into()
}

/// Encode a 32-byte digest as lowercase hexadecimal.
pub fn digest_hex(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Exact common leading byte prefix length between two rendered prompts.
pub fn common_prefix_bytes(previous: &str, current: &str) -> usize {
    previous
        .as_bytes()
        .iter()
        .zip(current.as_bytes())
        .take_while(|(a, b)| a == b)
        .count()
}

/// Truncate `text` to at most `max_bytes` along a UTF-8 character boundary.
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
