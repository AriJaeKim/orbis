use serde_json::{Map, Value};
use std::fmt;

pub const MAX_DEPTH: usize = 128;
#[derive(Clone, Copy)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_depth: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 4 << 20,
            max_depth: MAX_DEPTH,
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum JsonError {
    Size,
    Depth,
    Syntax,
    DuplicateKey,
    NonFinite,
}
impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid JSON ({self:?})")
    }
}
impl std::error::Error for JsonError {}

/// Remove one UTF-8 BOM at byte zero of a user-editable file. Apply size limits
/// to the original bytes. Wire data, signed documents and logs stay strict.
pub fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

/// Strict JSON for user-editable configuration files, including a possible BOM.
pub fn parse_config(bytes: &[u8], limits: Limits) -> Result<Value, JsonError> {
    if bytes.len() > limits.max_bytes {
        return Err(JsonError::Size);
    }
    parse_strict(strip_utf8_bom(bytes), limits)
}

/// Parse scalar tokens with serde_json. Construct containers ourselves so duplicate
/// keys (including escaped equivalents) and serde's private number tag stay unambiguous.
pub fn parse_strict(bytes: &[u8], limits: Limits) -> Result<Value, JsonError> {
    if bytes.len() > limits.max_bytes {
        return Err(JsonError::Size);
    }
    std::str::from_utf8(bytes).map_err(|_| JsonError::Syntax)?;
    let mut parser = Parser {
        bytes,
        depth_limit: limits.max_depth.min(MAX_DEPTH),
    };
    let value = parser.value(0)?;
    if parser.peek().is_some() {
        return Err(JsonError::Syntax);
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    depth_limit: usize,
}
impl Parser<'_> {
    fn peek(&mut self) -> Option<u8> {
        while matches!(self.bytes.first(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.bytes = &self.bytes[1..]
        }
        self.bytes.first().copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.bytes = &self.bytes[1..];
            true
        } else {
            false
        }
    }
    fn scalar<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, JsonError> {
        let mut stream = serde_json::Deserializer::from_slice(self.bytes).into_iter::<T>();
        let v = stream
            .next()
            .ok_or(JsonError::Syntax)?
            .map_err(|_| JsonError::Syntax)?;
        self.bytes = &self.bytes[stream.byte_offset()..];
        Ok(v)
    }
    fn value(&mut self, depth: usize) -> Result<Value, JsonError> {
        let start = self.peek().ok_or(JsonError::Syntax)?;
        if !matches!(start, b'[' | b'{') {
            let v: Value = self.scalar()?;
            if let Value::Number(n) = &v
                && n.as_str().contains(['.', 'e', 'E'])
                && n.as_f64().is_none_or(|f| !f.is_finite())
            {
                return Err(JsonError::NonFinite);
            }
            return Ok(v);
        }
        if depth >= self.depth_limit {
            return Err(JsonError::Depth);
        }
        self.bytes = &self.bytes[1..];
        if start == b'[' {
            let mut values = Vec::new();
            if !self.eat(b']') {
                loop {
                    values.push(self.value(depth + 1)?);
                    if self.eat(b']') {
                        break;
                    }
                    if !self.eat(b',') {
                        return Err(JsonError::Syntax);
                    }
                }
            }
            Ok(Value::Array(values))
        } else {
            let mut obj = Map::new();
            if !self.eat(b'}') {
                loop {
                    if self.peek() != Some(b'"') {
                        return Err(JsonError::Syntax);
                    }
                    let key: String = self.scalar()?;
                    if obj.contains_key(&key) {
                        return Err(JsonError::DuplicateKey);
                    }
                    if !self.eat(b':') {
                        return Err(JsonError::Syntax);
                    }
                    obj.insert(key, self.value(depth + 1)?);
                    if self.eat(b'}') {
                        break;
                    }
                    if !self.eat(b',') {
                        return Err(JsonError::Syntax);
                    }
                }
            }
            Ok(Value::Object(obj))
        }
    }
}

/// Remove `//` and `/* */` comments outside strings.
pub fn strip_jsonc_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let (mut in_string, mut escaped) = (false, false);
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if escaped { escaped = false; } else if ch == '\\' { escaped = true; } else if ch == '"' { in_string = false; }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            while let Some(&next) = chars.peek() { if next == '\n' { break; } chars.next(); }
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(c) = chars.next() { if c == '*' && chars.peek() == Some(&'/') { chars.next(); break; } }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_config_accepts_one_leading_bom() {
        let limits = Limits::default();
        let bytes = "\u{feff}{\"name\":\"\u{feff}orbis\"}".as_bytes();
        assert_eq!(
            parse_config(bytes, limits).unwrap()["name"],
            "\u{feff}orbis"
        );
        assert_eq!(parse_strict(bytes, limits), Err(JsonError::Syntax));
        for invalid in ["\u{feff}", "\u{feff}\u{feff}{}", " \u{feff}{}"] {
            assert_eq!(
                parse_config(invalid.as_bytes(), limits),
                Err(JsonError::Syntax)
            );
        }
    }

    #[test]
    fn config_counts_the_bom_and_keeps_strict_validation() {
        let bytes = b"\xef\xbb\xbf{}";
        let mut limits = Limits {
            max_bytes: bytes.len(),
            max_depth: 1,
        };
        assert!(parse_config(bytes, limits).is_ok());
        limits.max_bytes -= 1;
        assert_eq!(parse_config(bytes, limits), Err(JsonError::Size));
        limits.max_bytes = 64;
        assert_eq!(
            parse_config(b"\xef\xbb\xbf[[]]", limits),
            Err(JsonError::Depth)
        );
        assert_eq!(
            parse_config(b"\xef\xbb\xbf{\"x\":0,\"\\u0078\":1}", limits),
            Err(JsonError::DuplicateKey)
        );
        assert_eq!(
            parse_config(b"\xef\xbb\xbf\xff", limits),
            Err(JsonError::Syntax)
        );
    }
}
