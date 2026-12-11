//! Strict bounded JSON parsing, UTF-8/surrogate-safe serialization, and secret scrubbing.

use regex::Regex;
use serde_json::{Map, Value};
use std::fmt;
use std::sync::OnceLock;

/// Maximum nesting depth allowed in incoming MCP JSON-RPC frames.
pub const MAX_REQUEST_JSON_DEPTH: usize = 64;
/// Maximum nesting depth allowed in local state files.
pub const MAX_FILE_JSON_DEPTH: usize = 128;
/// Default maximum bytes of a single outgoing JSON-RPC line (including trailing `\n`).
pub const MAX_OUTPUT_FRAME_BYTES: usize = 4 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrictJsonError {
    InvalidUtf8,
    Syntax(String),
    DuplicateKey,
    NestingTooDeep,
    NonFiniteNumber,
    EmbeddedNul,
    OutputTooLarge,
}

impl fmt::Display for StrictJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => write!(f, "invalid UTF-8"),
            Self::Syntax(_) => write!(f, "invalid JSON syntax"),
            Self::DuplicateKey => write!(f, "duplicate JSON object key"),
            Self::NestingTooDeep => write!(f, "JSON nesting exceeds limit"),
            Self::NonFiniteNumber => write!(f, "non-finite JSON number"),
            Self::EmbeddedNul => write!(f, "embedded NUL character in JSON"),
            Self::OutputTooLarge => write!(f, "encoded JSON frame exceeds limit"),
        }
    }
}

impl std::error::Error for StrictJsonError {}

/// Explicit container parser over `serde_json` scalar tokens so duplicate object keys,
/// nesting limits, embedded NULs, and `serde_json/arbitrary_precision` private number
/// tags remain unambiguous whether or not `arbitrary_precision` is unified in a workspace.
struct StrictParser<'a> {
    bytes: &'a [u8],
    max_depth: usize,
}

impl StrictParser<'_> {
    fn peek(&mut self) -> Option<u8> {
        while matches!(self.bytes.first(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.bytes = &self.bytes[1..];
        }
        self.bytes.first().copied()
    }

    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.bytes = &self.bytes[1..];
            true
        } else {
            false
        }
    }

    fn scalar<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, StrictJsonError> {
        let mut stream = serde_json::Deserializer::from_slice(self.bytes).into_iter::<T>();
        let value = stream
            .next()
            .ok_or_else(|| StrictJsonError::Syntax("unexpected end of JSON".to_owned()))?
            .map_err(classify_serde_error)?;
        self.bytes = &self.bytes[stream.byte_offset()..];
        Ok(value)
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value, StrictJsonError> {
        let start = self
            .peek()
            .ok_or_else(|| StrictJsonError::Syntax("unexpected end of JSON".to_owned()))?;
        if !matches!(start, b'[' | b'{') {
            let value: Value = self.scalar()?;
            match &value {
                Value::String(s) if s.contains('\0') => {
                    return Err(StrictJsonError::EmbeddedNul);
                }
                Value::Number(n)
                    if n.as_i64().is_none()
                        && n.as_u64().is_none()
                        && !n.as_f64().is_some_and(f64::is_finite) =>
                {
                    return Err(StrictJsonError::NonFiniteNumber);
                }
                _ => {}
            }
            return Ok(value);
        }
        if depth >= self.max_depth {
            return Err(StrictJsonError::NestingTooDeep);
        }
        self.bytes = &self.bytes[1..];
        if start == b'[' {
            let mut items = Vec::new();
            if !self.eat(b']') {
                loop {
                    items.push(self.parse_value(depth + 1)?);
                    if self.eat(b']') {
                        break;
                    }
                    if !self.eat(b',') {
                        return Err(StrictJsonError::Syntax("expected ',' or ']'".to_owned()));
                    }
                }
            }
            Ok(Value::Array(items))
        } else {
            let mut out = Map::new();
            if !self.eat(b'}') {
                loop {
                    if self.peek() != Some(b'"') {
                        return Err(StrictJsonError::Syntax("expected object key string".to_owned()));
                    }
                    let key: String = self.scalar()?;
                    if key.contains('\0') {
                        return Err(StrictJsonError::EmbeddedNul);
                    }
                    if out.contains_key(&key) {
                        return Err(StrictJsonError::DuplicateKey);
                    }
                    if !self.eat(b':') {
                        return Err(StrictJsonError::Syntax("expected ':' after object key".to_owned()));
                    }
                    let val = self.parse_value(depth + 1)?;
                    out.insert(key, val);
                    if self.eat(b'}') {
                        break;
                    }
                    if !self.eat(b',') {
                        return Err(StrictJsonError::Syntax("expected ',' or '}'".to_owned()));
                    }
                }
            }
            Ok(Value::Object(out))
        }
    }
}

/// Parse UTF-8 bytes (with optional single leading UTF-8 BOM) as strict JSON:
/// - rejects invalid UTF-8 and lone UTF-16 surrogates (`\ud800`..`\udfff`)
/// - rejects duplicate object keys at any nesting level
/// - rejects non-finite numbers (`NaN`, `Infinity`, `1e400`)
/// - enforces `max_depth` nesting limit
/// - rejects trailing non-whitespace tokens
pub fn parse_strict_bytes(raw: &[u8], max_depth: usize) -> Result<Value, StrictJsonError> {
    let text = std::str::from_utf8(raw).map_err(|_| StrictJsonError::InvalidUtf8)?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    parse_strict_str(trimmed, max_depth)
}

/// Parse a `&str` as strict JSON with duplicate-key, finite-number, NUL, and depth checks.
pub fn parse_strict_str(text: &str, max_depth: usize) -> Result<Value, StrictJsonError> {
    let mut parser = StrictParser {
        bytes: text.as_bytes(),
        max_depth,
    };
    let value = parser.parse_value(0)?;
    if parser.peek().is_some() {
        return Err(StrictJsonError::Syntax("trailing tokens after JSON value".to_owned()));
    }
    Ok(value)
}

fn classify_serde_error(err: serde_json::Error) -> StrictJsonError {
    let msg = err.to_string();
    if msg.contains("DUPLICATE_KEY") {
        StrictJsonError::DuplicateKey
    } else if msg.contains("EMBEDDED_NUL") {
        StrictJsonError::EmbeddedNul
    } else if msg.contains("NESTING_TOO_DEEP") || msg.contains("recursion limit exceeded") {
        StrictJsonError::NestingTooDeep
    } else if msg.contains("NON_FINITE_NUMBER") || msg.contains("number out of range") {
        StrictJsonError::NonFiniteNumber
    } else {
        StrictJsonError::Syntax(msg)
    }
}

/// Check whether a JSON value tree contains any embedded NUL character (`\0`).
pub fn contains_nul(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('\0'),
        Value::Array(items) => items.iter().any(contains_nul),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| k.contains('\0') || contains_nul(v)),
        _ => false,
    }
}

/// Encode a JSON value as a single newline-terminated UTF-8 JSON-RPC frame, enforcing a byte bound.
///
/// Rust `String` values are guaranteed valid UTF-8 (no lone surrogates), and `serde_json` escapes
/// all control characters (including `\n` and `\r`), guaranteeing strict single-line framing.
pub fn encode_frame(value: &Value, max_bytes: usize) -> Result<Vec<u8>, StrictJsonError> {
    let mut bytes = serde_json::to_vec(value).map_err(|e| StrictJsonError::Syntax(e.to_string()))?;
    // Guard against any impossible unescaped newline in serialized frame.
    if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
        return Err(StrictJsonError::Syntax("unescaped line break in frame".to_owned()));
    }
    bytes.push(b'\n');
    if bytes.len() > max_bytes {
        return Err(StrictJsonError::OutputTooLarge);
    }
    Ok(bytes)
}

/// Compact UTF-8 JSON text encoding (no extra whitespace, valid UTF-8, surrogate-safe).
pub fn encode_compact_string(value: &Value) -> Result<String, StrictJsonError> {
    serde_json::to_string(value).map_err(|e| StrictJsonError::Syntax(e.to_string()))
}

/// Redact secrets, tokens, bearer headers, and absolute filesystem paths from diagnostic strings.
pub fn redact_secrets(text: &str) -> String {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        vec![
            (
                Regex::new(r"(?i)(authorization\s*[:=]\s*(?:bearer|basic)\s+)[^\s,;]+").unwrap(),
                "${1}[REDACTED]",
            ),
            (
                Regex::new(r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]{8,}").unwrap(),
                "${1}[REDACTED]",
            ),
            (
                Regex::new(r"\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{12,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{20,})\b").unwrap(),
                "[REDACTED_SECRET]",
            ),
            (
                Regex::new(r"(?i)\b(api[_-]?key|token|secret|password)\s*[:=]\s*[^\s,;'\x22]+").unwrap(),
                "${1}=[REDACTED]",
            ),
            (
                Regex::new(r"(?i)[A-Za-z]:\\[^\s'\x22,;]+").unwrap(),
                "[REDACTED_PATH]",
            ),
            (
                Regex::new(r"/(?:Users|home|var|etc|tmp)/[^\s'\x22,;]+").unwrap(),
                "[REDACTED_PATH]",
            ),
        ]
    });
    let mut out = text.to_owned();
    for (re, replacement) in patterns {
        out = re.replace_all(&out, *replacement).into_owned();
    }
    out
}

/// Full Unicode case-folding matching Python's `str.casefold()`.
pub fn casefold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}
