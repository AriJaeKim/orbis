//! Token-efficiency layer for `tools/call` answers.
//!
//! [`CompactOptions`] controls the response shape and size.
//!
//! - **Compact wire JSON**: frames and `content[].text` are serialized with zero insignificant
//!   whitespace (the Python servers put `", "` / `": "` between every outer frame token).
//! - **`FW_COMPACT_MCP` defaults**: when on, `usage_status` / `team_gate` default to `compact: true`
//!   and `queue_status` / `usage_history` default to `format: "compact"`, exactly like the Python
//!   servers under `FW_COMPACT_MCP=1`. An explicit argument always wins.
//! - **Delivery-receipt stripping**: `<!-- collab-delivery: … -->` and `<!-- collab-delivery-entry: … -->`
//!   footer lines never reach an agent (Python `Entry.visible_text` semantics).
//! - **Empty-metadata omission**: in a compact answer, optional metadata keys that are
//!   `null` or empty are dropped (absent means unknown/none in the v1 contract for these keys).
//! - **Byte cap**: an oversized answer is cut on a UTF-8 boundary and ends with [`TRUNCATION_MARKER`]
//!   instead of failing the whole call or flooding an agent's context window.

use serde_json::{json, Map, Value};
use std::borrow::Cow;

/// Environment variable shared with the Python MCP servers (`usage_mcp.py`, `collab_mcp.py`).
pub const COMPACT_ENV: &str = "FW_COMPACT_MCP";
/// Compatibility switch for clients that consume `structuredContent` without an output schema.
pub const DUAL_OUTPUT_ENV: &str = "FW_MCP_DUAL_OUTPUT";
/// Values of [`COMPACT_ENV`] that turn compact defaults on (compared trimmed and ASCII-lowercased).
pub use fw_core::env_bool::TRUE_VALUES as COMPACT_TRUTHY;

/// Line prefix of a delivery receipt footer (`collab.py` `RECEIPT_PREFIX`).
pub const DELIVERY_RECEIPT_PREFIX: &str = "<!-- collab-delivery: ";
/// Line prefix of a delivery binding footer (`collab.py` `BINDING_PREFIX`).
pub const DELIVERY_BINDING_PREFIX: &str = "<!-- collab-delivery-entry: ";
/// Common stem of both prefixes: a cheap pre-check that lets untouched strings stay borrowed.
const DELIVERY_STEM: &str = "<!-- collab-delivery";

/// Marker that ends every byte-capped `content[].text`.
pub const TRUNCATION_MARKER: &str = "[truncated]";
/// `reason` reported in `structuredContent` when an answer was byte-capped.
pub const TRUNCATED_REASON: &str = "response_truncated";
/// Default cap on one tool answer's serialized payload (well above any bounded v1 answer:
/// `usage_history` pages at most 200 rows and `queue_status` at most 100 items).
pub const DEFAULT_MAX_TOOL_TEXT_BYTES: usize = 256 * 1024;
/// Smallest accepted cap: room for the marker plus a useful prefix.
pub const MIN_MAX_TOOL_TEXT_BYTES: usize = 256;

/// Optional top-level metadata keys a compact answer may omit when `null` or empty, per tool.
/// Only keys whose absence already means "unknown / none" to v1 readers are listed; everything
/// that carries state (`available`, `reason`, counts, flags) is always kept.
pub const OMITTABLE_COMPACT_KEYS: [(&str, &[&str]); 4] = [
    ("usage_status", &["snapshot_at", "bad_sources"]),
    ("team_gate", &["observed_at", "failover", "errors"]),
    (
        "queue_status",
        &["stale_unknown", "source_mtime", "source_age_s"],
    ),
    (
        "usage_history",
        &[
            "next_cursor",
            "uncertain",
            "warnings",
            "source_mtime",
            "source_age_s",
        ],
    ),
];

/// Switches for the token-efficiency layer. [`CompactOptions::default`] is the shipped behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactOptions {
    /// Default compact formats when the caller did not choose (`FW_COMPACT_MCP` / `--compact-default`).
    pub compact_default: bool,
    /// Also send structuredContent for tools without an outputSchema.
    pub dual_output: bool,
    /// Drop delivery receipt/binding footer lines from string values.
    pub strip_delivery_receipts: bool,
    /// Drop null or empty optional metadata from compact answers.
    pub omit_empty_metadata: bool,
    /// Byte cap on one answer's serialized payload text.
    pub max_tool_text_bytes: usize,
}

impl Default for CompactOptions {
    fn default() -> Self {
        Self {
            compact_default: true,
            dual_output: false,
            strip_delivery_receipts: true,
            omit_empty_metadata: true,
            max_tool_text_bytes: DEFAULT_MAX_TOOL_TEXT_BYTES,
        }
    }
}

/// Whether an environment switch explicitly opts in.
pub fn env_flag_on(raw: Option<&str>) -> bool {
    raw.and_then(fw_core::env_bool::parse) == Some(true)
}

/// Fill compact defaults the caller left unset (Python `FW_COMPACT_MCP=1` parity).
/// An explicit argument always wins; `usage_status` with `brief: true` stays non-compact.
pub fn apply_compact_defaults(tool: &str, args: &mut Map<String, Value>) {
    match tool {
        "usage_status" => {
            // Projection uses the full keys unless the caller explicitly selects compact.
            if !args.contains_key("fields") && args.get("brief") != Some(&Value::Bool(true)) {
                args.entry("compact").or_insert(Value::Bool(true));
            }
        }
        "team_gate" => {
            args.entry("compact").or_insert(Value::Bool(true));
        }
        "queue_status" | "usage_history" => {
            args.entry("format")
                .or_insert_with(|| Value::String("compact".to_owned()));
        }
        _ => {}
    }
}

fn is_delivery_line(line: &str) -> bool {
    let body = line.trim_start();
    body.starts_with(DELIVERY_RECEIPT_PREFIX) || body.starts_with(DELIVERY_BINDING_PREFIX)
}

/// Remove delivery receipt/binding footer lines from one body.
///
/// Mirrors Python `Entry.visible_text`: only whole lines that start (after indentation) with a
/// receipt prefix are dropped; a prefix mid-line is ordinary text. When nothing matches, the input
/// is returned borrowed and byte-identical. When a footer is dropped, the remaining lines keep their
/// order and content (right-trimmed, as `body_text` already is) and the result is trimmed.
pub fn strip_delivery_receipts(text: &str) -> Cow<'_, str> {
    if !text.contains(DELIVERY_STEM) || !text.split('\n').any(is_delivery_line) {
        return Cow::Borrowed(text);
    }
    let kept: Vec<&str> = text
        .split('\n')
        .filter(|line| !is_delivery_line(line))
        .map(str::trim_end)
        .collect();
    Cow::Owned(kept.join("\n").trim().to_owned())
}

/// Apply [`strip_delivery_receipts`] to every string in a JSON tree. Returns how many strings changed.
pub fn strip_delivery_receipts_in_value(value: &mut Value) -> usize {
    match value {
        Value::String(s) => match strip_delivery_receipts(s) {
            Cow::Borrowed(_) => 0,
            Cow::Owned(clean) => {
                *s = clean;
                1
            }
        },
        Value::Array(items) => items.iter_mut().map(strip_delivery_receipts_in_value).sum(),
        Value::Object(map) => map.values_mut().map(strip_delivery_receipts_in_value).sum(),
        _ => 0,
    }
}

fn is_empty_metadata(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Drop the tool's [`OMITTABLE_COMPACT_KEYS`] that are `null` or empty. Returns how many were dropped.
pub fn omit_empty_metadata(tool: &str, payload: &mut Value) -> usize {
    let Some(keys) = OMITTABLE_COMPACT_KEYS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, keys)| *keys)
    else {
        return 0;
    };
    let Value::Object(map) = payload else {
        return 0;
    };
    let before = map.len();
    map.retain(|k, v| !(keys.contains(&k.as_str()) && is_empty_metadata(v)));
    before - map.len()
}

/// Whether a tool call (after defaults) asked for a compact answer.
pub fn is_compact_call(tool: &str, args: &Map<String, Value>) -> bool {
    match tool {
        "queue_status" | "usage_history" => {
            args.get("format").and_then(Value::as_str) == Some("compact")
        }
        "usage_status" | "team_gate" => {
            args.get("compact") == Some(&Value::Bool(true))
                && args.get("verbose") != Some(&Value::Bool(true))
        }
        _ => false,
    }
}

/// Cut `text` to at most `max_bytes` bytes, ending with [`TRUNCATION_MARKER`] when cut.
///
/// The cut never splits a multibyte character (it backs off to a char boundary), the result is a
/// pure function of its inputs, and a text that already fits is returned borrowed and unchanged.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> Cow<'_, str> {
    if text.len() <= max_bytes {
        return Cow::Borrowed(text);
    }
    let budget = max_bytes.saturating_sub(TRUNCATION_MARKER.len());
    let mut cut = budget.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + TRUNCATION_MARKER.len());
    out.push_str(&text[..cut]);
    out.push_str(TRUNCATION_MARKER);
    Cow::Owned(out)
}

/// Build the `content[0].text` and `structuredContent` for one answer under the byte cap.
///
/// Within the cap both carry the full payload (v1 shape). Over the cap the text is cut by
/// [`truncate_utf8`] and `structuredContent` becomes a minimal v1-projection-shaped object
/// (`available` and `reason` are the keys every projection keeps) that says what happened.
pub fn bound_tool_answer(payload: Value, text: String, max_bytes: usize) -> (String, Value) {
    if text.len() <= max_bytes {
        return (text, payload);
    }
    let available = payload
        .get("available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cut = truncate_utf8(&text, max_bytes).into_owned();
    let summary = json!({
        "available": available,
        "reason": TRUNCATED_REASON,
        "truncated": true,
        "bytes": text.len(),
        "max_bytes": max_bytes
    });
    (cut, summary)
}
