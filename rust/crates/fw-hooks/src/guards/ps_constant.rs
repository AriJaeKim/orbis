//! The value of a PowerShell expression that is made of constants, such as `'gi' + 't'` or
//! `('a','b') -join ' '`. Text is read, never executed.
#![forbid(unsafe_code)]

use super::ansi_c::decode_base64;
use super::ps_text::{fold_quotes, string_end};
use regex::Regex;
use std::sync::OnceLock;

/// The most groups in each other that are read.
const MAX_DEPTH: usize = 24;
const MAX_VALUE: usize = 1 << 16;
/// The longest text that `*` makes. A short source can repeat many times.
const MAX_REPEATED: usize = 1 << 10;

enum Value {
    Text(String),
    Number(i64),
    List(Vec<String>),
    Bytes(Vec<u8>),
}

impl Value {
    fn items(self) -> Option<Vec<String>> {
        match self {
            Value::Text(text) => Some(vec![text]),
            Value::Number(number) => Some(vec![number.to_string()]),
            Value::List(items) => Some(items),
            Value::Bytes(_) => None,
        }
    }

    /// PowerShell puts a blank between the elements of a list.
    fn text(self) -> Option<String> {
        self.items().map(|items| items.join(" "))
    }
}

/// The text that the expression makes, or `None` when it is not a constant that this can read.
pub(super) fn constant(source: &str) -> Option<String> {
    let mut reader = Reader {
        source,
        at: 0,
        depth: 0,
    };
    let value = reader.joined()?.text()?;
    reader.blanks();
    (reader.at == source.len()).then_some(value)
}

struct Reader<'a> {
    source: &'a str,
    at: usize,
    depth: usize,
}

impl Reader<'_> {
    fn rest(&self) -> &str {
        &self.source[self.at..]
    }

    fn blanks(&mut self) {
        let rest = self.rest();
        let next = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '`');
        self.at += rest.len() - next.len();
    }

    /// Reads the text when it is next, in any case.
    fn takes(&mut self, wanted: &str) -> bool {
        self.blanks();
        let next = self.rest().get(..wanted.len());
        let found = next.is_some_and(|x| x.eq_ignore_ascii_case(wanted));
        self.at += if found { wanted.len() } else { 0 };
        found
    }

    /// Reads one of the operators, with the letter for the case or without it.
    fn operator(&mut self, name: &str) -> bool {
        let start = self.at;
        if self.takes("-") {
            for letter in ["", "c", "i"] {
                let end = format!("{letter}{name}");
                if self.takes(&end) && !self.rest().starts_with(|c: char| c.is_alphanumeric()) {
                    return true;
                }
                self.at = start;
                self.takes("-");
            }
        }
        self.at = start;
        false
    }

    /// `a -join b` and `a -replace b, c`
    fn joined(&mut self) -> Option<Value> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let mut value = if self.operator("join") {
            Value::Text(self.sum()?.items()?.concat())
        } else {
            self.sum()?
        };
        loop {
            if self.operator("join") {
                let with = self.sum()?.text()?;
                value = Value::Text(value.items()?.join(&with));
            } else if self.operator("replace") {
                let mut pair = self.sum()?.items()?.into_iter();
                let (from, to) = (pair.next()?, pair.next().unwrap_or_default());
                let pattern = regex::RegexBuilder::new(&from)
                    .case_insensitive(true)
                    .size_limit(1 << 16)
                    .build()
                    .ok()?;
                let items = value.items()?.into_iter();
                let items = items.map(|x| pattern.replace_all(&x, to.as_str()).into_owned());
                value = Value::List(items.collect());
            } else if self.operator("split") {
                let at = self.sum()?.text()?;
                // Only a separator without operators is read.
                if at.is_empty() || at.contains(|c: char| "\\[](){}.*+?^$|".contains(c)) {
                    return None;
                }
                let items = value.items()?.into_iter();
                let split = |x: String| x.split(&at).map(str::to_owned).collect::<Vec<_>>();
                value = Value::List(items.flat_map(split).collect());
            } else {
                break;
            }
            value = small(value)?;
        }
        self.depth -= 1;
        Some(value)
    }

    fn sum(&mut self) -> Option<Value> {
        let mut value = self.product()?;
        loop {
            if self.takes("+") {
                let next = self.product()?;
                value = added(value, next)?;
            } else if matches!(value, Value::Number(_)) && self.subtracts() {
                let Value::Number(next) = self.product()? else {
                    return None;
                };
                value = added(value, Value::Number(next.checked_neg()?))?;
            } else {
                return Some(value);
            }
        }
    }

    /// Reads a minus that is not the start of an operator such as `-join`.
    fn subtracts(&mut self) -> bool {
        self.blanks();
        let rest = self.rest().strip_prefix('-');
        rest.is_some_and(|x| !x.starts_with(char::is_alphabetic)) && self.takes("-")
    }

    fn product(&mut self) -> Option<Value> {
        let mut value = self.format()?;
        while self.takes("*") {
            value = repeated(value, self.format()?)?;
        }
        Some(value)
    }

    fn format(&mut self) -> Option<Value> {
        let value = self.list()?;
        if self.operator("f") {
            let args = self.list()?.items()?;
            return formatted(&value.text()?, &args).map(Value::Text);
        }
        Some(value)
    }

    fn list(&mut self) -> Option<Value> {
        // A comma before the first element makes a list too.
        self.takes(",");
        let first = self.element()?;
        if !self.takes(",") {
            return Some(first);
        }
        let mut items = first.items()?;
        loop {
            items.extend(self.element()?.items()?);
            if !self.takes(",") {
                return Some(Value::List(items));
            }
        }
    }

    fn element(&mut self) -> Option<Value> {
        static CAST: OnceLock<Regex> = OnceLock::new();
        static CALL: OnceLock<Regex> = OnceLock::new();
        static NUMBER: OnceLock<Regex> = OnceLock::new();
        self.blanks();
        let cast = CAST.get_or_init(|| {
            Regex::new(r"(?i)^\[\s*(?:system\.)?(char|string|object)\s*(?:\[\s*\]\s*)?\]\s*")
                .unwrap()
        });
        let call = CALL.get_or_init(|| {
            Regex::new(concat!(
                r"(?i)^\[\s*(?:system\.)?(string|convert|text\.encoding)\s*\]\s*::\s*",
                r"(?:(ascii|utf8|utf7|unicode|default|latin1)\s*\.\s*)?",
                r"(join|concat|format|new|frombase64string|getstring)\s*\("
            ))
            .unwrap()
        });
        let rest = self.rest();
        if let Some(found) = call.captures(rest) {
            let name = found[3].to_ascii_lowercase();
            let wide = found
                .get(2)
                .is_some_and(|x| x.as_str().eq_ignore_ascii_case("unicode"));
            let length = found[0].len();
            self.at += length;
            let mut args = self.arguments()?.into_iter();
            let value = match name.as_str() {
                "join" => {
                    let with = args.next()?.text()?;
                    let items = args.map(Value::items).collect::<Option<Vec<_>>>()?;
                    Value::Text(items.concat().join(&with))
                }
                "concat" => {
                    let items = args.map(Value::items).collect::<Option<Vec<_>>>()?;
                    Value::Text(items.concat().concat())
                }
                "format" => {
                    let form = args.next()?.text()?;
                    let items = args.map(Value::items).collect::<Option<Vec<_>>>()?;
                    Value::Text(formatted(&form, &items.concat())?)
                }
                "frombase64string" => Value::Bytes(decode_base64(&args.next()?.text()?)?),
                "getstring" => match args.next()? {
                    Value::Bytes(bytes) if wide => {
                        let (pairs, _) = bytes.as_chunks::<2>();
                        let units: Vec<_> = pairs.iter().map(|x| u16::from_le_bytes(*x)).collect();
                        Value::Text(String::from_utf16_lossy(&units))
                    }
                    Value::Bytes(bytes) => {
                        Value::Text(String::from_utf8_lossy(&bytes).into_owned())
                    }
                    _ => return None,
                },
                _ => return None,
            };
            return self.members(value);
        }
        if let Some(found) = cast.captures(rest) {
            let (chars, length) = (found[1].eq_ignore_ascii_case("char"), found[0].len());
            let many = found[0].contains("[]") || found[0].matches('[').count() > 1;
            self.at += length;
            self.depth += 1;
            if self.depth > MAX_DEPTH {
                return None;
            }
            let value = self.element()?;
            self.depth -= 1;
            if let (true, Value::Number(code)) = (chars, &value) {
                let code = char::from_u32(u32::try_from(*code).ok()?)?;
                return Some(Value::Text(code.to_string()));
            }
            if !chars {
                return Some(if many {
                    value
                } else {
                    Value::Text(value.text()?)
                });
            }
            let char_of = |item: String| match item.parse::<u32>() {
                Ok(code) if item.len() > 1 => char::from_u32(code).map(String::from),
                _ => Some(item),
            };
            let items = value.items()?.into_iter().map(char_of);
            return Some(Value::List(items.collect::<Option<_>>()?)).map(|value| match value {
                Value::List(mut items) if items.len() == 1 => Value::Text(items.remove(0)),
                value => value,
            });
        }
        if let Some(end) = string_end(self.source, self.at).filter(|&end| end > self.at) {
            let value = literal(&self.source[self.at..end])?;
            self.at = end;
            return self.members(Value::Text(value));
        }
        let number =
            NUMBER.get_or_init(|| Regex::new(r"(?i)^(?:0x([0-9a-f]{1,6})|\d{1,7})\b").unwrap());
        if let Some(found) = number.captures(rest) {
            let value = match found.get(1) {
                Some(hex) => i64::from_str_radix(hex.as_str(), 16),
                None => found[0].parse(),
            };
            let length = found[0].len();
            self.at += length;
            return value.ok().map(Value::Number);
        }
        let is_list = self.takes("@(");
        if is_list || self.takes("$(") || self.takes("(") {
            let value = self.joined()?;
            self.takes(")").then_some(())?;
            let value = if is_list {
                Value::List(value.items()?)
            } else {
                value
            };
            return self.members(value);
        }
        None
    }

    /// The arguments of a method up to its `)`.
    fn arguments(&mut self) -> Option<Vec<Value>> {
        let mut found = Vec::new();
        if self.takes(")") {
            return Some(found);
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        loop {
            // A comma ends an argument.
            let mut value = self.argument()?;
            while self.takes("+") {
                value = added(value, self.argument()?)?;
            }
            found.push(value);
            if self.takes(")") {
                self.depth -= 1;
                return Some(found);
            }
            self.takes(",").then_some(())?;
        }
    }

    fn argument(&mut self) -> Option<Value> {
        let mut value = self.element()?;
        while self.takes("*") {
            value = repeated(value, self.element()?)?;
        }
        Some(value)
    }

    /// The value after methods such as `.Replace('a', 'b')`.
    fn members(&mut self, mut value: Value) -> Option<Value> {
        static NAME: OnceLock<Regex> = OnceLock::new();
        let name = NAME.get_or_init(|| Regex::new(r"^\s*\.\s*(\w+)\s*\(").unwrap());
        while let Some(found) = name.captures(self.rest()) {
            let method = found[1].to_ascii_lowercase();
            let length = found[0].len();
            self.at += length;
            let args = self.arguments()?.into_iter().map(Value::text);
            let args = args.collect::<Option<Vec<_>>>()?;
            let text = value.text()?;
            value = small(match (method.as_str(), &args[..]) {
                ("trim" | "trimstart" | "trimend", []) => Value::Text(text.trim().to_owned()),
                ("tostring" | "normalize", []) => Value::Text(text),
                ("tolower" | "tolowerinvariant", []) => Value::Text(text.to_lowercase()),
                ("toupper" | "toupperinvariant", []) => Value::Text(text.to_uppercase()),
                ("tochararray", []) => Value::List(text.chars().map(String::from).collect()),
                ("replace", [from, to]) if !from.is_empty() => Value::Text(text.replace(from, to)),
                ("insert", [at, new]) => {
                    let at = at.parse().ok()?;
                    let (before, after) = text.split_at_checked(at)?;
                    Value::Text([before, new, after].concat())
                }
                ("substring" | "remove", [from, length @ ..]) => {
                    let from = from.parse::<usize>().ok()?;
                    let length = length.first().map(|x| x.parse::<usize>().ok());
                    let end = length.map_or(Some(text.len()), |x| from.checked_add(x?))?;
                    let part = text.get(from..end)?;
                    Value::Text(match method.as_str() {
                        "remove" => [&text[..from], &text[end..]].concat(),
                        _ => part.to_owned(),
                    })
                }
                _ => return None,
            })?;
        }
        // An index or another member is not read.
        (!self.rest().starts_with(['.', '[', ':'])).then_some(value)
    }
}

/// `a + b`. The type of the first value decides what the operator does.
fn added(value: Value, next: Value) -> Option<Value> {
    small(match value {
        Value::Number(number) => {
            let next = next.text()?.trim().parse().ok()?;
            Value::Number(number.checked_add(next)?)
        }
        Value::List(mut items) => {
            items.extend(next.items()?);
            Value::List(items)
        }
        value => Value::Text(value.text()? + &next.text()?),
    })
}

/// `a * b`, which repeats a text or a list.
fn repeated(value: Value, times: Value) -> Option<Value> {
    let times: i64 = times.text()?.trim().parse().ok()?;
    if let Value::Number(number) = value {
        return number.checked_mul(times).map(Value::Number);
    }
    let times = usize::try_from(times).ok()?;
    let size = |length: usize| length.checked_mul(times).filter(|x| *x <= MAX_REPEATED);
    Some(match value {
        Value::Text(text) => {
            size(text.len().max(1))?;
            Value::Text(text.repeat(times))
        }
        Value::List(items) => {
            size(items.iter().map(|x| x.len() + 1).sum::<usize>().max(1))?;
            Value::List(std::iter::repeat_n(items, times).flatten().collect())
        }
        _ => return None,
    })
}

fn small(value: Value) -> Option<Value> {
    let size = match &value {
        Value::Text(text) => text.len(),
        Value::Number(_) => 0,
        Value::List(items) => items.iter().map(|x| x.len() + 1).sum(),
        Value::Bytes(bytes) => bytes.len(),
    };
    (size <= MAX_VALUE).then_some(value)
}

/// The text of `'{1}{0}' -f 'b', 'a'`.
fn formatted(form: &str, args: &[String]) -> Option<String> {
    let mut out = String::new();
    let mut chars = form.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' if chars.peek() == Some(&c) => {
                chars.next();
                out.push(c);
            }
            '{' => {
                let index: String = chars.by_ref().take_while(|&c| c != '}').collect();
                out.push_str(args.get(index.trim().parse::<usize>().ok()?)?);
            }
            '}' => return None,
            c => out.push(c),
        }
        if out.len() > MAX_VALUE {
            return None;
        }
    }
    Some(out)
}

/// The text of a literal, or `None` when a variable is a part of it.
fn literal(source: &str) -> Option<String> {
    let folded = fold_quotes(source);
    let (body, here) = match folded.strip_prefix('@') {
        Some(body) => (body, true),
        None => (&*folded, false),
    };
    let quote = body.chars().next()?;
    let body = body.strip_prefix(quote)?;
    let body = if here { body.strip_suffix('@')? } else { body };
    let body = body.strip_suffix(quote)?;
    let body = if here {
        body.trim_matches(['\r', '\n'])
    } else {
        body
    };
    if quote == '"' {
        return expanded(body, here);
    }
    if here {
        return Some(body.to_owned());
    }
    Some(body.replace(&format!("{quote}{quote}"), &quote.to_string()))
}

/// The text between double quotes, which can hold escapes, or `None` when it holds a variable.
fn expanded(body: &str, here: bool) -> Option<String> {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                // A control character in a command hides something, so it is not read.
                '0' | 'a' | 'b' | 'e' | 'f' | 'v' => return None,
                'u' if chars.peek() == Some(&'{') => {
                    chars.next();
                    let code: String = chars.by_ref().take_while(|&c| c != '}').collect();
                    out.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
                }
                c => out.push(c),
            },
            '$' if chars
                .peek()
                .is_some_and(|&c| c.is_alphanumeric() || "_{($?^:".contains(c)) =>
            {
                return None;
            }
            '"' if !here && chars.peek() == Some(&'"') => {
                chars.next();
                out.push('"');
            }
            c => out.push(c),
        }
    }
    Some(out)
}
