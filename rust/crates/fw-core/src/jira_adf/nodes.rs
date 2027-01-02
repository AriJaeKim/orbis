//! Shared ADF node accessors, escaping helpers, and text-node builders.

use super::inline::inline_text;
use serde_json::{json, Map, Value};

pub(super) fn node_type(node: &Value) -> Option<&str> {
    node.get("type").and_then(Value::as_str)
}

pub(super) fn is_node(node: &Value) -> bool {
    node_type(node).is_some()
}

pub(super) fn children(node: &Value) -> Vec<&Value> {
    node.get("content")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter(|item| is_node(item)).collect())
        .unwrap_or_default()
}

pub(super) fn attr<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get("attrs")
        .and_then(|attrs| attrs.get(key))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

pub(super) fn number_attr(node: &Value, key: &str) -> Option<f64> {
    match node.get("attrs")?.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub(super) fn is_word(c: char) -> bool {
    c.is_alphanumeric()
}

/// Literal characters Markdown would read as syntax; `_` inside a word is inert.
pub(super) fn escape(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        let needs = match c {
            '\\' | '`' | '*' | '~' | '[' | ']' | '<' | '&' => true,
            '_' => {
                let before = i > 0 && is_word(chars[i - 1]);
                let after = chars.get(i + 1).is_some_and(|n| is_word(*n));
                !(before && after)
            }
            _ => false,
        };
        if needs {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Line openers that would turn a paragraph into a heading, quote, list or setext underline.
pub(super) fn escape_line_starts(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let body = line.trim_start_matches([' ', '\t']);
            let lead = &line[..line.len() - body.len()];
            let mut chars = body.chars();
            match chars.next() {
                Some(c @ ('#' | '>' | '+' | '=' | '-')) => format!("{lead}\\{c}{}", chars.as_str()),
                Some(c) if c.is_ascii_digit() => {
                    let digits = body.chars().take_while(char::is_ascii_digit).count();
                    let rest = &body[digits..];
                    if rest.starts_with(['.', ')']) {
                        format!("{lead}{}\\{rest}", &body[..digits])
                    } else {
                        line.to_string()
                    }
                }
                _ => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A backtick run longer than any inside `code`, so the code cannot close its own fence.
pub(super) fn fence(code: &str, least: usize) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in code.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(least.max(if longest > 0 { longest + 1 } else { 0 }))
}

pub(super) fn code_span(code: &str) -> String {
    let pad = code.starts_with('`')
        || code.ends_with('`')
        || (code.starts_with(' ') && code.ends_with(' ') && code.chars().any(|c| c != ' '));
    let pad = if pad { " " } else { "" };
    let ticks = fence(code, 1);
    format!("{ticks}{pad}{code}{pad}{ticks}")
}

pub(super) fn mark_types(node: &Value) -> Vec<&str> {
    node.get("marks")
        .and_then(Value::as_array)
        .map(|marks| marks.iter().filter_map(node_type).collect())
        .unwrap_or_default()
}

pub(super) fn link_href(node: &Value) -> Option<&str> {
    node.get("marks")?
        .as_array()?
        .iter()
        .find(|mark| node_type(mark) == Some("link"))?
        .get("attrs")?
        .get("href")?
        .as_str()
}

pub(super) fn escape_chars(text: &str, set: &[char]) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if set.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A link destination Markdown reads back whole: parentheses escaped, spaces in angle brackets.
pub(super) fn linked(text: String, node: &Value) -> String {
    let Some(href) = link_href(node) else {
        return text;
    };
    let dest = if href.chars().any(char::is_whitespace) {
        format!("<{}>", escape_chars(href, &['\\', '<', '>']))
    } else {
        escape_chars(href, &['\\', '(', ')'])
    };
    format!("[{text}]({dest})")
}


pub(super) fn mark(kind: &str) -> Value {
    json!({ "type": kind })
}

pub(super) fn with_mark(marks: &[Value], extra: Value) -> Vec<Value> {
    let mut all = marks.to_vec();
    all.push(extra);
    all
}

/// Jira takes one mark of each type, and code beside nothing but a link; the outer mark wins.
pub(super) fn text_node(value: &str, marks: &[Value]) -> Vec<Value> {
    if value.is_empty() {
        return Vec::new();
    }
    let kinds: Vec<&str> = marks.iter().filter_map(node_type).collect();
    let code = kinds.contains(&"code");
    let mut seen: Vec<&str> = Vec::new();
    let mut kept = Vec::new();
    for (m, kind) in marks.iter().zip(&kinds) {
        if seen.contains(kind) || (code && *kind != "code" && *kind != "link") {
            continue;
        }
        seen.push(kind);
        kept.push(m.clone());
    }
    let mut node = Map::new();
    node.insert("type".into(), json!("text"));
    node.insert("text".into(), json!(value));
    if !kept.is_empty() {
        node.insert("marks".into(), Value::Array(kept));
    }
    vec![Value::Object(node)]
}

pub(super) fn flush(buf: &mut String, marks: &[Value], out: &mut Vec<Value>) {
    out.extend(text_node(buf, marks));
    buf.clear();
}

pub(super) fn paragraph(text: &str, lead: &str) -> Value {
    let mut content = text_node(lead, &[]);
    content.extend(inline_text(text.trim()));
    json!({ "type": "paragraph", "content": content })
}
