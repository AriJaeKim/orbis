//! Strict JSON parsing (no duplicate keys, bounded depth, finite numbers, UTF-8)
//! and deterministic canonical JSON serialization matching Python's `sort_keys=True, separators=(',', ':')`.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

pub const MAX_JSON_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonStrictError {
    InvalidUtf8,
    Syntax(String),
    DuplicateKey(String),
    DepthExceeded,
    NonFiniteNumber,
    NotObject,
}

impl fmt::Display for JsonStrictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonStrictError::InvalidUtf8 => write!(f, "invalid UTF-8"),
            JsonStrictError::Syntax(msg) => write!(f, "invalid JSON syntax: {msg}"),
            JsonStrictError::DuplicateKey(_) => write!(f, "duplicate JSON object key"),
            JsonStrictError::DepthExceeded => write!(f, "JSON nesting exceeds maximum depth"),
            JsonStrictError::NonFiniteNumber => write!(f, "non-finite JSON number"),
            JsonStrictError::NotObject => write!(f, "JSON root must be an object"),
        }
    }
}

struct StrictValueSeed {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for StrictValueSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictValueVisitor { depth: self.depth })
    }
}

struct StrictValueVisitor {
    depth: usize,
}

impl<'de> Visitor<'de> for StrictValueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        if !v.is_finite() {
            return Err(E::custom("non_finite_number"));
        }
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non_finite_number"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("depth_exceeded"));
        }
        let mut out = Vec::new();
        while let Some(elem) = seq.next_element_seed(StrictValueSeed {
            depth: self.depth + 1,
        })? {
            out.push(elem);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        // With serde_json's `arbitrary_precision`, numbers deserialize via a special single-key
        // map `$serde_json::private::Number`. Handle that sentinel before container depth check.
        let mut out = Map::new();
        let mut checked_depth = false;
        while let Some(key) = map.next_key::<String>()? {
            if key == "$serde_json::private::Number" && out.is_empty() && !checked_depth {
                let raw: String = map.next_value()?;
                let num: Number = serde_json::from_str(&raw)
                    .map_err(|_| serde::de::Error::custom("invalid_number"))?;
                if let Some(f) = num.as_f64() {
                    if !f.is_finite() {
                        return Err(serde::de::Error::custom("non_finite_number"));
                    }
                } else {
                    return Err(serde::de::Error::custom("non_finite_number"));
                }
                return Ok(Value::Number(num));
            }
            if !checked_depth {
                if self.depth >= MAX_JSON_DEPTH {
                    return Err(serde::de::Error::custom("depth_exceeded"));
                }
                checked_depth = true;
            }
            if out.contains_key(&key) {
                return Err(serde::de::Error::custom(format!("duplicate_key:{key}")));
            }
            let val = map.next_value_seed(StrictValueSeed {
                depth: self.depth + 1,
            })?;
            out.insert(key, val);
        }
        if !checked_depth && self.depth >= MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("depth_exceeded"));
        }
        Ok(Value::Object(out))
    }
}

/// Strictly parse UTF-8 JSON bytes (optional UTF-8 BOM), rejecting duplicate keys,
/// nesting past `MAX_JSON_DEPTH`, non-finite numbers, and trailing tokens.
pub fn parse_strict(bytes: &[u8]) -> Result<Value, JsonStrictError> {
    let text = std::str::from_utf8(bytes).map_err(|_| JsonStrictError::InvalidUtf8)?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut de = serde_json::Deserializer::from_str(stripped);
    let value = StrictValueSeed { depth: 0 }
        .deserialize(&mut de)
        .map_err(|e| {
            let msg = e.to_string();
            if let Some(rest) = msg.strip_prefix("duplicate_key:") {
                JsonStrictError::DuplicateKey(rest.to_owned())
            } else if msg.contains("depth_exceeded") || msg.contains("recursion limit exceeded") {
                JsonStrictError::DepthExceeded
            } else if msg.contains("non_finite_number") {
                JsonStrictError::NonFiniteNumber
            } else {
                JsonStrictError::Syntax(msg)
            }
        })?;
    de.end().map_err(|e| JsonStrictError::Syntax(e.to_string()))?;
    Ok(value)
}

/// Strictly parse UTF-8 JSON bytes and require a top-level JSON object.
pub fn parse_object_strict(bytes: &[u8]) -> Result<Map<String, Value>, JsonStrictError> {
    match parse_strict(bytes)? {
        Value::Object(map) => Ok(map),
        _ => Err(JsonStrictError::NotObject),
    }
}

/// Recursively sort all object keys into lexicographical order for deterministic JSON output.
pub fn sort_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let ordered: BTreeMap<&String, &Value> = map.iter().collect();
            let mut sorted = Map::with_capacity(map.len());
            for (k, v) in ordered {
                sorted.insert(k.clone(), sort_value(v));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_value).collect()),
        other => other.clone(),
    }
}

/// Serialize a JSON value deterministically with sorted keys and 2-space indentation.
pub fn to_pretty_sorted_json(value: &Value) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&sort_value(value))
}

/// Write a JSON string fragment while escaping every non-ASCII code point as `\uXXXX`
/// (UTF-16 surrogate pairs above the BMP), matching Python `json.dumps(..., ensure_ascii=True)`.
fn write_ascii_string_fragment<W: ?Sized + std::io::Write>(
    w: &mut W,
    fragment: &str,
) -> std::io::Result<()> {
    // serde_json has already escaped quotes, backslashes and control characters;
    // fragments only carry literal text, so escape just the non-ASCII code points.
    let mut start = 0;
    for (idx, ch) in fragment.char_indices() {
        if ch.is_ascii() {
            continue;
        }
        w.write_all(&fragment.as_bytes()[start..idx])?;
        let mut units = [0u16; 2];
        for unit in ch.encode_utf16(&mut units) {
            write!(w, "\\u{unit:04x}")?;
        }
        start = idx + ch.len_utf8();
    }
    w.write_all(&fragment.as_bytes()[start..])
}

/// Compact formatter that escapes every non-ASCII code point as `\uXXXX`.
struct AsciiCompactFormatter;

impl serde_json::ser::Formatter for AsciiCompactFormatter {
    fn write_string_fragment<W: ?Sized + std::io::Write>(
        &mut self,
        w: &mut W,
        fragment: &str,
    ) -> std::io::Result<()> {
        write_ascii_string_fragment(w, fragment)
    }
}

/// Pretty (2-space) formatter that escapes every non-ASCII code point as `\uXXXX`
/// (UTF-16 surrogate pairs above the BMP), matching Python `json.dumps(..., ensure_ascii=True)`.
///
/// Output bytes are pure 7-bit ASCII, so redirected stdout decodes under any
/// ASCII-compatible console code page (CP1252, CP437, UTF-8) without encoding errors,
/// while a JSON parser reconstructs the original Unicode strings exactly.
struct AsciiPrettyFormatter {
    inner: serde_json::ser::PrettyFormatter<'static>,
}

impl AsciiPrettyFormatter {
    fn new() -> Self {
        Self {
            inner: serde_json::ser::PrettyFormatter::new(),
        }
    }
}

impl serde_json::ser::Formatter for AsciiPrettyFormatter {
    fn begin_array<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.inner.begin_array(w)
    }

    fn end_array<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.inner.end_array(w)
    }

    fn begin_array_value<W: ?Sized + std::io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        self.inner.begin_array_value(w, first)
    }

    fn end_array_value<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.inner.end_array_value(w)
    }

    fn begin_object<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.inner.begin_object(w)
    }

    fn end_object<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.inner.end_object(w)
    }

    fn begin_object_key<W: ?Sized + std::io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        self.inner.begin_object_key(w, first)
    }

    fn begin_object_value<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.inner.begin_object_value(w)
    }

    fn end_object_value<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.inner.end_object_value(w)
    }

    fn write_string_fragment<W: ?Sized + std::io::Write>(
        &mut self,
        w: &mut W,
        fragment: &str,
    ) -> std::io::Result<()> {
        write_ascii_string_fragment(w, fragment)
    }
}

/// Serialize a JSON value deterministically (sorted keys, 2-space indentation) as pure
/// ASCII, escaping non-ASCII characters as `\uXXXX`. Identical to [`to_pretty_sorted_json`]
/// for ASCII-only input; for machine-readable stdout that may be redirected on Windows.
pub fn to_pretty_sorted_ascii_json(value: &Value) -> Result<String, serde_json::Error> {
    use serde::Serialize;

    let mut buf = Vec::with_capacity(128);
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, AsciiPrettyFormatter::new());
    sort_value(value).serialize(&mut ser)?;
    // Every byte written is ASCII (escaped above, structural punctuation, digits, literals).
    String::from_utf8(buf).map_err(|e| <serde_json::Error as serde::ser::Error>::custom(e.to_string()))
}

/// Serialize a JSON value deterministically (sorted keys, compact `,`/`:`, single line) as
/// pure ASCII, escaping non-ASCII characters as `\uXXXX`. For compact machine-readable stdout
/// that may be redirected under non-UTF-8 Windows console code pages.
pub fn to_compact_sorted_ascii_json(value: &Value) -> Result<String, serde_json::Error> {
    use serde::Serialize;

    let mut buf = Vec::with_capacity(128);
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, AsciiCompactFormatter);
    sort_value(value).serialize(&mut ser)?;
    String::from_utf8(buf).map_err(|e| <serde_json::Error as serde::ser::Error>::custom(e.to_string()))
}

/// Serialize a JSON value canonically (sorted keys, compact `,`/`:`, UTF-8) matching
/// Python `json.dumps(obj, sort_keys=True, separators=(',', ':'), ensure_ascii=False, allow_nan=False)`.
pub fn to_canonical_json_bytes(value: &Value) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&sort_value(value))
}

/// Extract a strict finite f64 from a JSON value (rejects bools, strings, NaN/Inf).
pub fn finite_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        _ => None,
    }
}

/// Extract a strict integer i64 from a JSON value (rejects floats like 1.0, bools, strings).
pub fn strict_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicate_keys_nested() {
        let raw = br#"{"a": {"x": 1, "x": 2}}"#;
        assert!(matches!(parse_strict(raw), Err(JsonStrictError::DuplicateKey(_))));
    }

    #[test]
    fn rejects_excessive_depth() {
        let mut s = String::new();
        for _ in 0..140 {
            s.push('[');
        }
        for _ in 0..140 {
            s.push(']');
        }
        assert_eq!(parse_strict(s.as_bytes()), Err(JsonStrictError::DepthExceeded));
    }

    #[test]
    fn rejects_trailing_garbage() {
        assert!(matches!(
            parse_strict(br#"{"ok": true} trailing"#),
            Err(JsonStrictError::Syntax(_))
        ));
    }

    #[test]
    fn strict_i64_distinguishes_int_and_float() {
        let val = parse_strict(br#"{"int": 1, "flt": 1.0, "b": true}"#).unwrap();
        assert_eq!(strict_i64(&val["int"]), Some(1));
        assert_eq!(strict_i64(&val["flt"]), None);
        assert_eq!(strict_i64(&val["b"]), None);
    }

    #[test]
    fn ascii_json_escapes_bmp_and_astral_like_python_ensure_ascii() {
        let val = serde_json::json!({"s": "caf\u{e9} \u{b7} \u{2014} \u{1F600}"});
        let text = to_pretty_sorted_ascii_json(&val).unwrap();
        // Lowercase hex and surrogate pairs, exactly as Python json.dumps(ensure_ascii=True).
        assert_eq!(
            text,
            "{\n  \"s\": \"caf\\u00e9 \\u00b7 \\u2014 \\ud83d\\ude00\"\n}"
        );
        assert!(text.is_ascii());
    }

    #[test]
    fn ascii_json_round_trips_unicode_keys_values_and_escapes() {
        let original = serde_json::json!({
            "z\u{fc}rich": ["\u{65e5}\u{672c}\u{8a9e}", "\u{10FFFF}", "\u{FFFF}", "\u{80}"],
            "ctrl": "tab\tnl\nquote\"bs\\nul\u{0}",
            "mixed": "a\u{e9}b\u{1F680}c",
            "n": 42.5,
            "nested": {"\u{442}": null, "b": true}
        });
        let text = to_pretty_sorted_ascii_json(&original).unwrap();
        assert!(text.bytes().all(|b| b.is_ascii()), "non-ASCII byte in {text}");
        let back = parse_strict(text.as_bytes()).unwrap();
        assert_eq!(back, original);
        // CP1252 round trip: every byte < 0x80 maps 1:1, so a CP1252 decode is lossless.
        let as_cp1252: String = text.bytes().map(char::from).collect();
        assert_eq!(as_cp1252, text);
    }

    #[test]
    fn ascii_json_matches_utf8_pretty_output_for_ascii_input() {
        let val = parse_strict(
            br#"{"z": [1, 2.5, -3e-7, null, true], "a": {"d": "x\ty", "c": {}}, "e": []}"#,
        )
        .unwrap();
        assert_eq!(
            to_pretty_sorted_ascii_json(&val).unwrap(),
            to_pretty_sorted_json(&val).unwrap()
        );
    }

    #[test]
    fn utf8_pretty_output_still_emits_raw_unicode() {
        let val = serde_json::json!({"s": "\u{e9}"});
        assert_eq!(to_pretty_sorted_json(&val).unwrap(), "{\n  \"s\": \"\u{e9}\"\n}");
    }

    #[test]
    fn canonical_json_sorts_recursively_without_spaces() {
        let val = parse_strict(br#"{"z": 1, "a": {"d": 2, "c": 3}}"#).unwrap();
        let bytes = to_canonical_json_bytes(&val).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            r#"{"a":{"c":3,"d":2},"z":1}"#
        );
    }

    #[test]
    fn compact_ascii_json_escapes_unicode_and_round_trips() {
        let val = serde_json::json!({
            "z\u{fc}rich": "caf\u{e9} \u{b7} \u{2014} \u{1F600}",
            "a": 1
        });
        let text = to_compact_sorted_ascii_json(&val).unwrap();
        assert!(text.is_ascii(), "non-ASCII byte in {text}");
        assert!(!text.contains('\n'));
        assert_eq!(
            text,
            r#"{"a":1,"z\u00fcrich":"caf\u00e9 \u00b7 \u2014 \ud83d\ude00"}"#
        );
        assert_eq!(parse_strict(text.as_bytes()).unwrap(), val);
    }
}
