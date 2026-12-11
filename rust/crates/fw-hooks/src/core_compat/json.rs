//! Iterative strict JSON parser, Python-compatible JSON formatting, and numeric helpers.
//!
//! Uses an explicit heap stack so pathological 200k-deep inputs return `DepthExceeded`
//! instead of overflowing the call stack, and handles `serde_json` `arbitrary_precision`
//! + `preserve_order` cleanly without Serde visitor pitfalls.

use serde_json::{Map, Value};
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonFinitePolicy {
    Reject,
    Null,
    Preserve,
}

#[derive(Debug, Clone, Copy)]
pub struct JsonLimits {
    pub max_bytes: usize,
    pub max_depth: usize,
    pub allow_bom: bool,
    pub reject_duplicate_keys: bool,
    pub non_finite: NonFinitePolicy,
    pub max_int_digits: Option<usize>,
    pub reject_out_of_range_ints: bool,
}

impl JsonLimits {
    pub fn strict(max_bytes: usize, max_depth: usize) -> Self {
        Self {
            max_bytes,
            max_depth,
            allow_bom: true,
            reject_duplicate_keys: true,
            non_finite: NonFinitePolicy::Reject,
            max_int_digits: Some(4300),
            reject_out_of_range_ints: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonError {
    TooLarge,
    InvalidUtf8,
    Syntax,
    DuplicateKey,
    DepthExceeded,
    NonFiniteNumber,
    IntegerTooLarge,
    NumberOutOfRange,
    LoneSurrogate,
}

fn non_finite_sentinel() -> Value {
    // With `serde_json` `arbitrary_precision`, "1e400" parses into a Value::Number
    // whose `as_f64()` is None/non-finite while keeping `is_number() == true` and
    // `is_null() == false` (distinguishing invalid numbers from JSON null).
    serde_json::from_str::<Value>("1e400").expect("1e400 parses under arbitrary_precision")
}

/// Extract a finite `f64` from a JSON number (never a boolean, string, or non-finite value).
pub fn finite_number(value: &Value) -> Option<f64> {
    let n = value.as_number()?;
    let x = n.as_f64()?;
    x.is_finite().then_some(x)
}

/// Extract a finite `f64` from a JSON number or numeric string (never a boolean).
/// Matches Python `usage_statusline._num` / `usage_meters._num`.
pub fn parse_number_lenient(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            trimmed.parse::<f64>().ok().filter(|x| x.is_finite())
        }
        _ => None,
    }
}

/// Strict non-negative integer check (rejects booleans, floats like `10.0`, negatives).
pub fn strict_u64(value: &Value) -> Option<u64> {
    value.as_number()?.as_u64()
}

/// Strict signed integer check (rejects booleans, floats like `10.0`, strings).
pub fn strict_i64(value: &Value) -> Option<i64> {
    value.as_number()?.as_i64()
}

/// Python-equivalent `round(x, ndigits)` using exact decimal ties-to-even rounding.
pub fn round_ties_even(x: f64, ndigits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let formatted = format!("{x:.ndigits$}");
    let parsed = formatted.parse::<f64>().unwrap_or(x);
    if parsed == 0.0 {
        0.0
    } else {
        parsed
    }
}

/// Python-equivalent `'%d' % round(x)` using ties-to-even rounding (normalizing `-0` to `0`).
pub fn format_round_ties_even_int(x: f64) -> String {
    let r = x.round_ties_even();
    let r = if r == 0.0 { 0.0 } else { r };
    if r.abs() < 1e18 {
        format!("{}", r as i128)
    } else {
        format!("{r:.0}")
    }
}

/// Python-equivalent `'%g' % x` (6 significant digits, trimming trailing zeros).
pub fn format_py_g(x: f64) -> String {
    if !x.is_finite() {
        return x.to_string();
    }
    let x = if x == 0.0 { 0.0 } else { x };
    // Round once to 6 significant digits using exact decimal ties-to-even formatting,
    // then choose fixed vs scientific notation from the post-rounding exponent (C99 / Python '%g').
    let sci = format!("{x:.5e}");
    let Some((mantissa, exp_str)) = sci.split_once('e') else {
        return sci;
    };
    let Ok(exp) = exp_str.parse::<i32>() else {
        return sci;
    };
    if !(-4..6).contains(&exp) {
        let trimmed = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.')
        } else {
            mantissa
        };
        return format!("{trimmed}e{exp:+03}");
    }
    let (sign, unsigned) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = unsigned.chars().filter(|&c| c != '.').collect();
    if exp >= 0 {
        let int_len = (exp + 1) as usize;
        if int_len >= digits.len() {
            let mut out = String::with_capacity(sign.len() + int_len);
            out.push_str(sign);
            out.push_str(&digits);
            for _ in 0..(int_len - digits.len()) {
                out.push('0');
            }
            return out;
        }
        let int_part = &digits[..int_len];
        let frac_part = digits[int_len..].trim_end_matches('0');
        if frac_part.is_empty() {
            format!("{sign}{int_part}")
        } else {
            format!("{sign}{int_part}.{frac_part}")
        }
    } else {
        let leading_zeros = (-exp - 1) as usize;
        let mut frac = String::with_capacity(leading_zeros + digits.len());
        for _ in 0..leading_zeros {
            frac.push('0');
        }
        frac.push_str(&digits);
        let frac_trimmed = frac.trim_end_matches('0');
        if frac_trimmed.is_empty() {
            "0".to_owned()
        } else {
            format!("{sign}0.{frac_trimmed}")
        }
    }
}

/// Compare two JSON values with Python equality semantics (e.g. `12 == 12.0`).
pub fn json_eq_python(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(xf), Some(yf)) if xf.is_finite() && yf.is_finite() => xf == yf,
            _ => x.as_str() == y.as_str(),
        },
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| json_eq_python(x, y))
        }
        (Value::Object(xm), Value::Object(ym)) => {
            xm.len() == ym.len()
                && xm
                    .iter()
                    .all(|(k, v)| ym.get(k).is_some_and(|yv| json_eq_python(v, yv)))
        }
        _ => false,
    }
}

/// Escape a JSON string with Python's default `ensure_ascii=True` rules (`\uXXXX` / surrogate pairs).
pub fn to_python_json_string_literal(s: &str) -> String {
    let raw = serde_json::to_string(s).expect("string serialization cannot fail");
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out
}

/// Serialize a JSON `Value` matching Python's `json.dumps(obj)` default formatting
/// (`separators=(", ", ": ")`, `ensure_ascii=True`).
pub fn to_python_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out, None, 0);
    out
}

/// Serialize a JSON `Value` with compact separators `(",", ":")` and `ensure_ascii=True`.
pub fn to_python_json_compact(value: &Value) -> String {
    let mut out = String::new();
    write_python_json_compact(value, &mut out);
    out
}

/// Serialize a JSON `Value` with `indent` spaces per level (matching Python `json.dump(..., indent=1)`).
pub fn to_python_json_indented(value: &Value, indent: usize) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out, Some(indent), 0);
    out
}

fn write_python_json_compact(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(n.as_str()),
        Value::String(s) => out.push_str(&to_python_json_string_literal(s)),
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_python_json_compact(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&to_python_json_string_literal(k));
                out.push(':');
                write_python_json_compact(v, out);
            }
            out.push('}');
        }
    }
}

fn write_python_json(value: &Value, out: &mut String, indent: Option<usize>, level: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(n.as_str()),
        Value::String(s) => out.push_str(&to_python_json_string_literal(s)),
        Value::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Some(ind) = indent {
                    out.push('\n');
                    for _ in 0..(ind * (level + 1)) {
                        out.push(' ');
                    }
                } else if i > 0 {
                    out.push(' ');
                }
                write_python_json(item, out, indent, level + 1);
            }
            if let Some(ind) = indent {
                out.push('\n');
                for _ in 0..(ind * level) {
                    out.push(' ');
                }
            }
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Some(ind) = indent {
                    out.push('\n');
                    for _ in 0..(ind * (level + 1)) {
                        out.push(' ');
                    }
                } else if i > 0 {
                    out.push(' ');
                }
                out.push_str(&to_python_json_string_literal(k));
                out.push_str(": ");
                write_python_json(v, out, indent, level + 1);
            }
            if let Some(ind) = indent {
                out.push('\n');
                for _ in 0..(ind * level) {
                    out.push(' ');
                }
            }
            out.push('}');
        }
    }
}

enum Frame {
    Array(Vec<Value>),
    Object {
        map: Map<String, Value>,
        pending_key: Option<String>,
    },
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    limits: JsonLimits,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() {
            match self.src[self.pos] {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        if self.pos + 4 > self.src.len() {
            return Err(JsonError::Syntax);
        }
        let mut val = 0u16;
        for &b in &self.src[self.pos..self.pos + 4] {
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err(JsonError::Syntax),
            };
            val = (val << 4) | d;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        if self.peek() != Some(b'"') {
            return Err(JsonError::Syntax);
        }
        self.pos += 1;
        let mut out = String::new();
        let mut chunk_start = self.pos;
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            match b {
                b'"' => {
                    if chunk_start < self.pos {
                        let s = std::str::from_utf8(&self.src[chunk_start..self.pos])
                            .map_err(|_| JsonError::InvalidUtf8)?;
                        out.push_str(s);
                    }
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    if chunk_start < self.pos {
                        let s = std::str::from_utf8(&self.src[chunk_start..self.pos])
                            .map_err(|_| JsonError::InvalidUtf8)?;
                        out.push_str(s);
                    }
                    self.pos += 1;
                    let esc = self.peek().ok_or(JsonError::Syntax)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.pos + 2 <= self.src.len()
                                    && self.src[self.pos] == b'\\'
                                    && self.src[self.pos + 1] == b'u'
                                {
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if !(0xDC00..=0xDFFF).contains(&low) {
                                        return Err(JsonError::LoneSurrogate);
                                    }
                                    let combined = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    let ch =
                                        char::from_u32(combined).ok_or(JsonError::LoneSurrogate)?;
                                    out.push(ch);
                                } else {
                                    return Err(JsonError::LoneSurrogate);
                                }
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return Err(JsonError::LoneSurrogate);
                            } else {
                                let ch = char::from_u32(code as u32).ok_or(JsonError::Syntax)?;
                                out.push(ch);
                            }
                        }
                        _ => return Err(JsonError::Syntax),
                    }
                    chunk_start = self.pos;
                }
                0x00..=0x1F => return Err(JsonError::Syntax),
                _ => self.pos += 1,
            }
        }
        Err(JsonError::Syntax)
    }

    fn parse_literal(&mut self, lit: &[u8]) -> bool {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_nonfinite_token(&mut self) -> Result<Value, JsonError> {
        match self.limits.non_finite {
            NonFinitePolicy::Reject => Err(JsonError::NonFiniteNumber),
            NonFinitePolicy::Null => Ok(Value::Null),
            NonFinitePolicy::Preserve => Ok(non_finite_sentinel()),
        }
    }

    fn parse_number(&mut self) -> Result<Value, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
            if self.parse_literal(b"Infinity") {
                return self.parse_nonfinite_token();
            }
        }
        let int_start = self.pos;
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    return Err(JsonError::Syntax);
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err(JsonError::Syntax),
        }
        let int_digits = self.pos - int_start;
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(JsonError::Syntax);
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(JsonError::Syntax);
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.src[start..self.pos]).map_err(|_| JsonError::Syntax)?;
        if !is_float {
            if let Some(max_d) = self.limits.max_int_digits {
                if int_digits > max_d {
                    return Err(JsonError::IntegerTooLarge);
                }
            }
            if self.limits.reject_out_of_range_ints
                && raw.parse::<i64>().is_err()
                && raw.parse::<u64>().is_err()
            {
                return Err(JsonError::NumberOutOfRange);
            }
            return serde_json::from_str::<Value>(raw).map_err(|_| JsonError::Syntax);
        }
        match raw.parse::<f64>() {
            Ok(f) if f.is_finite() => {
                serde_json::from_str::<Value>(raw).map_err(|_| JsonError::Syntax)
            }
            _ => match self.limits.non_finite {
                NonFinitePolicy::Reject => Err(JsonError::NonFiniteNumber),
                NonFinitePolicy::Null => Ok(Value::Null),
                NonFinitePolicy::Preserve => {
                    serde_json::from_str::<Value>(raw).map_err(|_| JsonError::Syntax)
                }
            },
        }
    }

    fn parse_root(&mut self) -> Result<Value, JsonError> {
        let mut stack: Vec<Frame> = Vec::new();
        let mut completed: Option<Value> = None;

        loop {
            if let Some(mut val) = completed.take() {
                loop {
                    match stack.last_mut() {
                        None => {
                            self.skip_ws();
                            if self.pos != self.src.len() {
                                return Err(JsonError::Syntax);
                            }
                            return Ok(val);
                        }
                        Some(Frame::Array(arr)) => {
                            arr.push(val);
                            self.skip_ws();
                            match self.peek() {
                                Some(b',') => {
                                    self.pos += 1;
                                    break;
                                }
                                Some(b']') => {
                                    self.pos += 1;
                                    if let Some(Frame::Array(done)) = stack.pop() {
                                        val = Value::Array(done);
                                        continue;
                                    }
                                    unreachable!();
                                }
                                _ => return Err(JsonError::Syntax),
                            }
                        }
                        Some(Frame::Object { map, pending_key }) => {
                            let key = pending_key.take().ok_or(JsonError::Syntax)?;
                            if self.limits.reject_duplicate_keys && map.contains_key(&key) {
                                return Err(JsonError::DuplicateKey);
                            }
                            map.insert(key, val);
                            self.skip_ws();
                            match self.peek() {
                                Some(b',') => {
                                    self.pos += 1;
                                    self.skip_ws();
                                    let next_key = self.parse_string()?;
                                    self.skip_ws();
                                    if self.peek() != Some(b':') {
                                        return Err(JsonError::Syntax);
                                    }
                                    self.pos += 1;
                                    if let Some(Frame::Object { pending_key, .. }) =
                                        stack.last_mut()
                                    {
                                        *pending_key = Some(next_key);
                                    }
                                    break;
                                }
                                Some(b'}') => {
                                    self.pos += 1;
                                    if let Some(Frame::Object { map, .. }) = stack.pop() {
                                        val = Value::Object(map);
                                        continue;
                                    }
                                    unreachable!();
                                }
                                _ => return Err(JsonError::Syntax),
                            }
                        }
                    }
                }
            }

            self.skip_ws();
            let b = self.peek().ok_or(JsonError::Syntax)?;
            match b {
                b'{' => {
                    if stack.len() >= self.limits.max_depth {
                        return Err(JsonError::DepthExceeded);
                    }
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        completed = Some(Value::Object(Map::new()));
                    } else {
                        let key = self.parse_string()?;
                        self.skip_ws();
                        if self.peek() != Some(b':') {
                            return Err(JsonError::Syntax);
                        }
                        self.pos += 1;
                        stack.push(Frame::Object {
                            map: Map::new(),
                            pending_key: Some(key),
                        });
                    }
                }
                b'[' => {
                    if stack.len() >= self.limits.max_depth {
                        return Err(JsonError::DepthExceeded);
                    }
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        completed = Some(Value::Array(Vec::new()));
                    } else {
                        stack.push(Frame::Array(Vec::new()));
                    }
                }
                b'"' => {
                    completed = Some(Value::String(self.parse_string()?));
                }
                b't' => {
                    if !self.parse_literal(b"true") {
                        return Err(JsonError::Syntax);
                    }
                    completed = Some(Value::Bool(true));
                }
                b'f' => {
                    if !self.parse_literal(b"false") {
                        return Err(JsonError::Syntax);
                    }
                    completed = Some(Value::Bool(false));
                }
                b'n' => {
                    if !self.parse_literal(b"null") {
                        return Err(JsonError::Syntax);
                    }
                    completed = Some(Value::Null);
                }
                b'N' => {
                    if !self.parse_literal(b"NaN") {
                        return Err(JsonError::Syntax);
                    }
                    completed = Some(self.parse_nonfinite_token()?);
                }
                b'I' => {
                    if !self.parse_literal(b"Infinity") {
                        return Err(JsonError::Syntax);
                    }
                    completed = Some(self.parse_nonfinite_token()?);
                }
                b'-' | b'0'..=b'9' => {
                    completed = Some(self.parse_number()?);
                }
                _ => return Err(JsonError::Syntax),
            }
        }
    }
}

/// Parse UTF-8 JSON bytes according to `limits`.
pub fn parse_strict(bytes: &[u8], limits: JsonLimits) -> Result<Value, JsonError> {
    if bytes.len() > limits.max_bytes {
        return Err(JsonError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| JsonError::InvalidUtf8)?;
    let text = if limits.allow_bom {
        text.strip_prefix('\u{feff}').unwrap_or(text)
    } else {
        text
    };
    let mut parser = Parser {
        src: text.as_bytes(),
        pos: 0,
        limits,
    };
    parser.parse_root()
}
