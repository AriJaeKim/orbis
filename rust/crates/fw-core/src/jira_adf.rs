#![forbid(unsafe_code)]
//! Jira Cloud rich text (Atlassian Document Format, ADF) to and from Markdown.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//!
//! Reading keeps what Markdown can say and names the rest; writing produces only nodes
//! Jira's schema accepts, since Jira refuses a whole document over one bad node. Both
//! directions bound their recursion at [`MAX_NESTING_DEPTH`], so hostile input cannot
//! overflow the stack.

use serde_json::{json, Map, Value};

/// Deepest nesting either converter follows; anything deeper is dropped (ADF) or kept as text (Markdown).
pub const MAX_NESTING_DEPTH: usize = 32;

const MAX_HEADING_LEVEL: usize = 6;
const MIN_FENCE_LEN: usize = 3;
const MAX_BLOCK_INDENT: usize = 3;
const MIN_RULE_MARKS: usize = 3;
const MAX_ORDERED_DIGITS: usize = 9;
const MAX_LIST_GAP_SPACES: usize = 4;
const HARD_BREAK_SPACES: usize = 2;
const STRONG_LEN: usize = 2;
const STRIKE_LEN: usize = 2;
const EM_LEN: usize = 1;
const MILLIS_PER_SECOND: i64 = 1000;
const ADF_VERSION: u64 = 1;
const ATTACHMENT: &str = "_(attachment, open in Jira to view)_";
const DEFAULT_MENTION: &str = "@someone";

// ---------------------------------------------------------------------------------------------
// ADF -> Markdown
// ---------------------------------------------------------------------------------------------

fn node_type(node: &Value) -> Option<&str> {
    node.get("type").and_then(Value::as_str)
}

fn is_node(node: &Value) -> bool {
    node_type(node).is_some()
}

fn children(node: &Value) -> Vec<&Value> {
    node.get("content")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter(|item| is_node(item)).collect())
        .unwrap_or_default()
}

fn attr<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get("attrs")
        .and_then(|attrs| attrs.get(key))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn number_attr(node: &Value, key: &str) -> Option<f64> {
    match node.get("attrs")?.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric()
}

/// Literal characters Markdown would read as syntax; `_` inside a word is inert.
fn escape(text: &str) -> String {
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
fn escape_line_starts(text: &str) -> String {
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
fn fence(code: &str, least: usize) -> String {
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

fn code_span(code: &str) -> String {
    let pad = code.starts_with('`')
        || code.ends_with('`')
        || (code.starts_with(' ') && code.ends_with(' ') && code.chars().any(|c| c != ' '));
    let pad = if pad { " " } else { "" };
    let ticks = fence(code, 1);
    format!("{ticks}{pad}{code}{pad}{ticks}")
}

fn mark_types(node: &Value) -> Vec<&str> {
    node.get("marks")
        .and_then(Value::as_array)
        .map(|marks| marks.iter().filter_map(node_type).collect())
        .unwrap_or_default()
}

fn link_href(node: &Value) -> Option<&str> {
    node.get("marks")?
        .as_array()?
        .iter()
        .find(|mark| node_type(mark) == Some("link"))?
        .get("attrs")?
        .get("href")?
        .as_str()
}

fn escape_chars(text: &str, set: &[char]) -> String {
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
fn linked(text: String, node: &Value) -> String {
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

fn iso_date(node: &Value) -> String {
    let Some(millis) = number_attr(node, "timestamp").filter(|m| m.is_finite()) else {
        return String::new();
    };
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a date does not need the fraction of a millisecond"
    )]
    let millis = millis as i64;
    chrono::DateTime::from_timestamp(millis.div_euclid(MILLIS_PER_SECOND), 0)
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn inline(node: &Value, depth: usize) -> String {
    if depth > MAX_NESTING_DEPTH {
        return String::new();
    }
    match node_type(node).unwrap_or_default() {
        "text" => {
            let raw = node.get("text").and_then(Value::as_str).unwrap_or_default();
            let marks = mark_types(node);
            if marks.contains(&"code") {
                return linked(code_span(raw), node);
            }
            // A delimiter beside whitespace does not close, so edge spaces stay outside the marks.
            let core = raw.trim();
            if core.is_empty() {
                return raw.to_string();
            }
            let start = raw.len() - raw.trim_start().len();
            let (before, after) = (&raw[..start], &raw[start + core.len()..]);
            let mut text = escape(core);
            for mark in marks {
                text = match mark {
                    "strong" => format!("**{text}**"),
                    "em" => format!("*{text}*"),
                    "strike" => format!("~~{text}~~"),
                    _ => text,
                };
            }
            format!("{before}{}{after}", linked(text, node))
        }
        "hardBreak" => "\\\n".to_string(),
        "mention" => attr(node, "text").unwrap_or(DEFAULT_MENTION).to_string(),
        "emoji" => attr(node, "text")
            .or_else(|| attr(node, "shortName"))
            .unwrap_or_default()
            .to_string(),
        "inlineCard" => attr(node, "url").unwrap_or_default().to_string(),
        "status" => attr(node, "text").unwrap_or_default().to_string(),
        "date" => iso_date(node),
        "mediaInline" => ATTACHMENT.to_string(),
        _ => inlines(node, depth + 1),
    }
}

fn inlines(node: &Value, depth: usize) -> String {
    children(node)
        .into_iter()
        .map(|c| inline(c, depth))
        .collect()
}

/// Indents every line after the first (the caller supplies the first line's lead).
fn indent_rest(text: &str, prefix: &str) -> String {
    text.split('\n')
        .enumerate()
        .map(|(i, line)| match (i, line.is_empty()) {
            (0, _) => line.to_string(),
            (_, true) => prefix.trim_end().to_string(),
            _ => format!("{prefix}{line}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn indent_all(text: &str, prefix: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.is_empty() {
                prefix.trim_end().to_string()
            } else {
                format!("{prefix}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn list(node: &Value, marker: &dyn Fn(usize) -> String, depth: usize) -> String {
    children(node)
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let lead = marker(index);
            // Paragraphs keep a blank line between them, or they read back as one; so does a
            // nested ordered list not starting at 1.
            let kids = children(item);
            let mut body = String::new();
            for (at, child) in kids.iter().enumerate() {
                body.push_str(&block(child, depth + 1));
                if let Some(next) = kids.get(at + 1) {
                    let loose = node_type(next) == Some("paragraph")
                        || (node_type(next) == Some("orderedList")
                            && number_attr(next, "order")
                                .filter(|n| *n != 0.0)
                                .unwrap_or(1.0)
                                != 1.0);
                    body.push_str(if loose { "\n\n" } else { "\n" });
                }
            }
            format!("{lead}{}", indent_rest(&body, &" ".repeat(lead.len())))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn table(node: &Value, depth: usize) -> String {
    let rows: Vec<Vec<String>> = children(node)
        .into_iter()
        .map(|row| {
            children(row)
                .into_iter()
                .map(|cell| {
                    blocks(&children(cell), " ", depth + 1)
                        .replace("\\\n", " ")
                        .replace('\n', " ")
                        .replace('|', "\\|")
                })
                .collect()
        })
        .collect();
    // Merged cells leave rows of different lengths; the widest row sets the column count.
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let Some((head, rest)) = rows.split_first() else {
        return String::new();
    };
    if width == 0 {
        return String::new();
    }
    let line = |cells: &[String]| {
        let mut padded = cells.to_vec();
        padded.resize(width, String::new());
        format!("| {} |", padded.join(" | "))
    };
    let mut lines = vec![line(head), line(&vec!["---".to_string(); width])];
    lines.extend(rest.iter().map(|row| line(row)));
    lines.join("\n")
}

fn heading_level(node: &Value) -> usize {
    let level = number_attr(node, "level").unwrap_or(1.0);
    if level >= 1.0 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the value is at least 1 and capped at the highest heading level first"
        )]
        let level = level.min(MAX_HEADING_LEVEL as f64) as usize;
        level
    } else {
        1
    }
}

fn block(node: &Value, depth: usize) -> String {
    if depth > MAX_NESTING_DEPTH {
        return String::new();
    }
    match node_type(node).unwrap_or_default() {
        "paragraph" => escape_line_starts(&inlines(node, depth + 1)),
        "heading" => {
            let text = inlines(node, depth + 1);
            // A trailing `#` would read as the heading's closing sequence.
            let text = if text.ends_with('#') {
                let trimmed = text.trim_end_matches('#');
                format!("{trimmed}\\{}", &text[trimmed.len()..])
            } else {
                text
            };
            format!("{} {text}", "#".repeat(heading_level(node)))
        }
        "bulletList" => list(node, &|_| "- ".to_string(), depth),
        "orderedList" => {
            let start = number_attr(node, "order")
                .filter(|n| *n != 0.0)
                .unwrap_or(1.0);
            #[allow(
                clippy::cast_possible_truncation,
                reason = "list starts are whole numbers, and the cast saturates outside i64"
            )]
            let start = start as i64;
            #[allow(
                clippy::cast_possible_wrap,
                reason = "a list index never exceeds isize::MAX, which fits in i64"
            )]
            list(
                node,
                &|index| format!("{}. ", start.saturating_add(index as i64)),
                depth,
            )
        }
        "taskList" => children(node)
            .into_iter()
            .map(|item| {
                let done = item
                    .get("attrs")
                    .and_then(|a| a.get("state"))
                    .and_then(Value::as_str)
                    == Some("DONE");
                format!(
                    "- [{}] {}",
                    if done { "x" } else { " " },
                    inlines(item, depth + 1)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        "codeBlock" => {
            let code: String = children(node)
                .into_iter()
                .map(|c| c.get("text").and_then(Value::as_str).unwrap_or_default())
                .collect();
            let ticks = fence(&code, MIN_FENCE_LEN);
            format!(
                "{ticks}{}\n{code}\n{ticks}",
                attr(node, "language").unwrap_or_default()
            )
        }
        "blockquote" | "panel" => indent_all(&blocks(&children(node), "\n\n", depth + 1), "> "),
        "rule" => "---".to_string(),
        "expand" | "nestedExpand" => {
            let mut parts = Vec::new();
            if let Some(title) = attr(node, "title") {
                parts.push(format!("**{title}**"));
            }
            parts.push(blocks(&children(node), "\n\n", depth + 1));
            parts.join("\n\n")
        }
        "table" => table(node, depth),
        "mediaSingle" | "mediaGroup" => ATTACHMENT.to_string(),
        "blockCard" | "embedCard" => attr(node, "url").unwrap_or_default().to_string(),
        _ => {
            if node.get("content").is_none() {
                inline(node, depth + 1)
            } else {
                blocks(&children(node), "\n\n", depth + 1)
            }
        }
    }
}

fn blocks(nodes: &[&Value], separator: &str, depth: usize) -> String {
    nodes
        .iter()
        .map(|n| block(n, depth))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// Markdown for a Jira description or comment body; empty for none (Jira sends `null`).
/// A plain string passes through unchanged.
#[must_use]
pub fn adf_to_markdown(document: &Value) -> String {
    if let Some(text) = document.as_str() {
        return text.to_string();
    }
    if is_node(document) {
        blocks(&children(document), "\n\n", 0)
    } else {
        String::new()
    }
}

// ---------------------------------------------------------------------------------------------
// Markdown -> ADF
// ---------------------------------------------------------------------------------------------

fn mark(kind: &str) -> Value {
    json!({ "type": kind })
}

fn with_mark(marks: &[Value], extra: Value) -> Vec<Value> {
    let mut all = marks.to_vec();
    all.push(extra);
    all
}

/// Jira takes one mark of each type, and code beside nothing but a link; the outer mark wins.
fn text_node(value: &str, marks: &[Value]) -> Vec<Value> {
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

fn flush(buf: &mut String, marks: &[Value], out: &mut Vec<Value>) {
    out.extend(text_node(buf, marks));
    buf.clear();
}

fn backtick_run(chars: &[char], at: usize) -> (usize, usize) {
    let run = chars[at..].iter().take_while(|c| **c == '`').count();
    (run, at + run)
}

fn find_backtick_close(chars: &[char], from: usize, len: usize) -> Option<usize> {
    let mut j = from;
    while j < chars.len() {
        if chars[j] == '`' {
            let (run, next) = backtick_run(chars, j);
            if run == len {
                return Some(j);
            }
            j = next;
        } else {
            j += 1;
        }
    }
    None
}

/// Index of the `]` closing the `[` at `open`, skipping escapes, code spans and nested brackets.
fn close_bracket(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '`' => {
                let (run, next) = backtick_run(chars, i);
                i = find_backtick_close(chars, next, run).map_or(next, |end| end + run);
                continue;
            }
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Parses `(destination "title")` starting at the `(`; returns the destination and the index after `)`.
fn link_destination(chars: &[char], open: usize) -> Option<(String, usize)> {
    let skip_space = |mut i: usize| {
        while chars.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        i
    };
    let mut i = skip_space(open + 1);
    let mut dest = String::new();
    if chars.get(i) == Some(&'<') {
        i += 1;
        loop {
            match *chars.get(i)? {
                '>' => break,
                '\\' if chars.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                    dest.push(chars[i + 1]);
                    i += 2;
                }
                '\n' => return None,
                c => {
                    dest.push(c);
                    i += 1;
                }
            }
        }
        i += 1;
    } else {
        let mut parens = 0usize;
        while let Some(&c) = chars.get(i) {
            match c {
                '\\' if chars.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                    dest.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                '(' => parens += 1,
                ')' if parens == 0 => break,
                ')' => parens -= 1,
                c if c.is_whitespace() => break,
                _ => {}
            }
            dest.push(c);
            i += 1;
        }
    }
    i = skip_space(i);
    if chars.get(i) == Some(&'"') {
        i += 1;
        while *chars.get(i)? != '"' {
            i += 1;
        }
        i = skip_space(i + 1);
    }
    (chars.get(i) == Some(&')')).then_some((dest, i + 1))
}

/// Closer for an emphasis-like delimiter of `len` copies of `ch`, searching from `from`.
fn find_closer(chars: &[char], from: usize, ch: char, len: usize) -> Option<usize> {
    let mut j = from;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '`' => {
                let (run, next) = backtick_run(chars, j);
                j = find_backtick_close(chars, next, run).map_or(next, |end| end + run);
            }
            c if c == ch => {
                let run = chars[j..].iter().take_while(|x| **x == ch).count();
                let pos = j + run.saturating_sub(len);
                let fits = run >= len && (len > 1 || run == 1);
                let flanked = pos > from && !chars[pos - 1].is_whitespace();
                let word_ok = ch != '_' || !chars.get(j + run).is_some_and(|n| is_word(*n));
                if fits && flanked && word_ok {
                    return Some(pos);
                }
                j += run;
            }
            _ => j += 1,
        }
    }
    None
}

fn inline_md(chars: &[char], marks: &[Value], depth: usize) -> Vec<Value> {
    if depth > MAX_NESTING_DEPTH {
        return text_node(&chars.iter().collect::<String>(), marks);
    }
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\\' if next == Some('\n') => {
                flush(&mut buf, marks, &mut out);
                out.push(json!({ "type": "hardBreak" }));
                i += 2;
            }
            '\\' if next.is_some_and(|n| n.is_ascii_punctuation()) => {
                buf.push(chars[i + 1]);
                i += 2;
            }
            '`' => {
                let (run, after) = backtick_run(chars, i);
                if let Some(end) = find_backtick_close(chars, after, run) {
                    let code: String = chars[after..end]
                        .iter()
                        .map(|c| if *c == '\n' { ' ' } else { *c })
                        .collect();
                    let code = if code.len() >= HARD_BREAK_SPACES
                        && code.starts_with(' ')
                        && code.ends_with(' ')
                        && code.chars().any(|c| c != ' ')
                    {
                        code[1..code.len() - 1].to_string()
                    } else {
                        code
                    };
                    flush(&mut buf, marks, &mut out);
                    out.extend(text_node(&code, &with_mark(marks, mark("code"))));
                    i = end + run;
                } else {
                    buf.push_str(&"`".repeat(run));
                    i = after;
                }
            }
            '[' | '!' if c == '[' || next == Some('[') => {
                let open = if c == '!' { i + 1 } else { i };
                let linked = close_bracket(chars, open)
                    .filter(|close| chars.get(close + 1) == Some(&'('))
                    .and_then(|close| {
                        link_destination(chars, close + 1).map(|(url, end)| (close, url, end))
                    });
                if let Some((close, url, end)) = linked {
                    flush(&mut buf, marks, &mut out);
                    let link =
                        with_mark(marks, json!({ "type": "link", "attrs": { "href": url } }));
                    let inner = &chars[open + 1..close];
                    if c == '!' {
                        let alt: String = inner.iter().collect();
                        out.extend(text_node(if alt.is_empty() { &url } else { &alt }, &link));
                    } else {
                        out.extend(inline_md(inner, &link, depth + 1));
                    }
                    i = end;
                } else {
                    buf.push(c);
                    i += 1;
                }
            }
            '*' | '~' | '_' => {
                let run = chars[i..].iter().take_while(|x| **x == c).count();
                let attempt = |len: usize, kind: &str| {
                    let opens = chars.get(i + len).is_some_and(|n| !n.is_whitespace())
                        && (c != '_' || i == 0 || !is_word(chars[i - 1]));
                    if run < len || !opens {
                        return None;
                    }
                    let close = find_closer(chars, i + len, c, len)?;
                    let inner = inline_md(
                        &chars[i + len..close],
                        &with_mark(marks, mark(kind)),
                        depth + 1,
                    );
                    Some((inner, close + len))
                };
                let found = match c {
                    '~' => attempt(STRIKE_LEN, "strike"),
                    _ => attempt(STRONG_LEN, "strong").or_else(|| attempt(EM_LEN, "em")),
                };
                if let Some((inner, end)) = found {
                    flush(&mut buf, marks, &mut out);
                    out.extend(inner);
                    i = end;
                } else {
                    buf.push_str(&c.to_string().repeat(run));
                    i += run;
                }
            }
            _ => {
                buf.push(c);
                i += 1;
            }
        }
    }
    flush(&mut buf, marks, &mut out);
    out
}

fn inline_text(text: &str) -> Vec<Value> {
    // A line ending in two spaces is a hard break, same as a trailing backslash.
    let normalized = text
        .split('\n')
        .map(|line| {
            let trimmed = line.trim_end_matches(' ');
            if line.len() - trimmed.len() >= HARD_BREAK_SPACES {
                format!("{trimmed}\\")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let chars: Vec<char> = normalized.chars().collect();
    inline_md(&chars, &[], 0)
}

fn paragraph(text: &str, lead: &str) -> Value {
    let mut content = text_node(lead, &[]);
    content.extend(inline_text(text.trim()));
    json!({ "type": "paragraph", "content": content })
}

struct Ctx {
    task_seq: usize,
}

struct ListMarker {
    ordered: bool,
    start: u64,
    delim: char,
    /// Column where the item's content begins.
    offset: usize,
}

fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

fn strip_indent(line: &str, n: usize) -> &str {
    &line[indent_of(line).min(n)..]
}

fn list_marker(line: &str) -> Option<ListMarker> {
    let indent = indent_of(line);
    if indent > MAX_BLOCK_INDENT {
        return None;
    }
    let body = &line[indent..];
    let first = body.chars().next()?;
    let (ordered, start, delim, len) = if matches!(first, '-' | '+' | '*') {
        (false, 0, first, 1)
    } else if first.is_ascii_digit() {
        let digits = body.chars().take_while(char::is_ascii_digit).count();
        let delim = body[digits..].chars().next()?;
        if digits > MAX_ORDERED_DIGITS || !matches!(delim, '.' | ')') {
            return None;
        }
        (true, body[..digits].parse().ok()?, delim, digits + 1)
    } else {
        return None;
    };
    let rest = &body[len..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let gap = rest.chars().take_while(|c| *c == ' ').count();
    let gap = if rest.trim().is_empty() || gap > MAX_LIST_GAP_SPACES {
        1
    } else {
        gap
    };
    Some(ListMarker {
        ordered,
        start,
        delim,
        offset: indent + len + gap,
    })
}

fn is_rule(line: &str) -> bool {
    if indent_of(line) > MAX_BLOCK_INDENT {
        return false;
    }
    let marks: Vec<char> = line.chars().filter(|c| !c.is_whitespace()).collect();
    marks.len() >= MIN_RULE_MARKS
        && matches!(marks[0], '-' | '*' | '_')
        && marks.iter().all(|c| *c == marks[0])
}

fn fence_open(line: &str) -> Option<(char, usize, String)> {
    if indent_of(line) > MAX_BLOCK_INDENT {
        return None;
    }
    let body = line.trim_start();
    let ch = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = body.chars().take_while(|c| *c == ch).count();
    let info = body[run..].trim();
    (run >= MIN_FENCE_LEN && !(ch == '`' && info.contains('`'))).then(|| {
        (
            ch,
            run,
            info.split_whitespace().next().unwrap_or("").to_string(),
        )
    })
}

fn heading_line(line: &str) -> Option<(usize, String)> {
    if indent_of(line) > MAX_BLOCK_INDENT {
        return None;
    }
    let body = line.trim_start();
    let level = body.chars().take_while(|c| *c == '#').count();
    let rest = &body[level..];
    if level == 0
        || level > MAX_HEADING_LEVEL
        || !(rest.is_empty() || rest.starts_with([' ', '\t']))
    {
        return None;
    }
    let text = rest.trim();
    // A closing sequence of `#`s must follow whitespace (or be the whole content).
    let hashes = text.chars().rev().take_while(|c| *c == '#').count();
    let stem = &text[..text.len() - hashes];
    let text = if hashes > 0 && (stem.is_empty() || stem.ends_with(' ')) {
        stem.trim_end()
    } else {
        text
    };
    Some((level, text.to_string()))
}

fn is_quote(line: &str) -> bool {
    indent_of(line) <= MAX_BLOCK_INDENT && line.trim_start().starts_with('>')
}

fn split_row(line: &str) -> Vec<String> {
    let body = line.trim();
    let body = body.strip_prefix('|').unwrap_or(body);
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                cell.push(c);
                if let Some(n) = chars.next() {
                    cell.push(n);
                }
            }
            '|' => cells.push(std::mem::take(&mut cell).trim().to_string()),
            _ => cell.push(c),
        }
    }
    if !cell.trim().is_empty() {
        cells.push(cell.trim().to_string());
    }
    cells
}

fn is_delimiter_row(line: &str) -> bool {
    line.contains('-')
        && line.contains('|')
        && split_row(line).iter().all(|cell| {
            let core = cell.trim_matches(':');
            !core.is_empty() && core.chars().all(|c| c == '-')
        })
}

/// Whether `line` ends a paragraph in progress.
fn interrupts_paragraph(line: &str) -> bool {
    line.trim().is_empty()
        || heading_line(line).is_some()
        || fence_open(line).is_some()
        || is_quote(line)
        || is_rule(line)
        || list_marker(line).is_some_and(|m| !m.ordered || m.start == 1)
}

fn parse_table(rows: &[Vec<String>], nested: bool, out: &mut Vec<Value>) {
    let width = rows[0].len();
    let table_rows: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let cells: Vec<Value> = (0..width)
                .map(|col| {
                    let text = row.get(col).map_or("", String::as_str);
                    let kind = if index == 0 {
                        "tableHeader"
                    } else {
                        "tableCell"
                    };
                    json!({ "type": kind, "content": [paragraph(text, "")] })
                })
                .collect();
            json!({ "type": "tableRow", "content": cells })
        })
        .collect();
    if nested {
        // Jira takes only text, lists and code inside a list item or quote.
        for row in &table_rows {
            for cell in row["content"].as_array().into_iter().flatten() {
                out.extend(cell["content"].as_array().cloned().unwrap_or_default());
            }
        }
    } else {
        out.push(json!({ "type": "table", "content": table_rows }));
    }
}

fn parse_blocks(lines: &[&str], depth: usize, nested: bool, ctx: &mut Ctx) -> Vec<Value> {
    if depth > MAX_NESTING_DEPTH {
        let text = lines.join("\n");
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![paragraph(&text, "")]
        };
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
        } else if let Some((ch, run, lang)) = fence_open(line) {
            let mut code = Vec::new();
            i += 1;
            while i < lines.len() {
                let body = lines[i].trim();
                let closes = body.chars().take_while(|c| *c == ch).count();
                i += 1;
                if closes >= run && closes == body.chars().count() {
                    break;
                }
                code.push(lines[i - 1]);
            }
            let mut node = Map::new();
            node.insert("type".into(), json!("codeBlock"));
            if !lang.is_empty() {
                node.insert("attrs".into(), json!({ "language": lang }));
            }
            node.insert(
                "content".into(),
                Value::Array(text_node(&code.join("\n"), &[])),
            );
            out.push(Value::Object(node));
        } else if let Some((level, text)) = heading_line(line) {
            i += 1;
            let mut node = paragraph(&text, "");
            if !nested {
                node["type"] = json!("heading");
                node["attrs"] = json!({ "level": level });
            }
            out.push(node);
        } else if is_rule(line) {
            i += 1;
            if !nested {
                out.push(json!({ "type": "rule" }));
            }
        } else if is_quote(line) {
            let mut inner: Vec<&str> = Vec::new();
            while i < lines.len() && is_quote(lines[i]) {
                let body = lines[i].trim_start().trim_start_matches('>');
                inner.push(body.strip_prefix(' ').unwrap_or(body));
                i += 1;
            }
            let content = parse_blocks(&inner, depth + 1, true, ctx);
            if nested {
                out.extend(content);
            } else {
                out.push(json!({ "type": "blockquote", "content": content }));
            }
        } else if let Some(first) = list_marker(line) {
            i = parse_list(lines, i, &first, depth, nested, ctx, &mut out);
        } else if line.contains('|') && lines.get(i + 1).is_some_and(|n| is_delimiter_row(n)) {
            let mut rows = vec![split_row(line)];
            i += 2;
            while i < lines.len() && !lines[i].trim().is_empty() && lines[i].contains('|') {
                rows.push(split_row(lines[i]));
                i += 1;
            }
            parse_table(&rows, nested, &mut out);
        } else {
            let mut para = vec![line];
            i += 1;
            while i < lines.len() && !interrupts_paragraph(lines[i]) {
                para.push(lines[i]);
                i += 1;
            }
            out.push(paragraph(&para.join("\n"), ""));
        }
    }
    out
}

struct Item {
    blocks: Vec<Value>,
    checked: Option<bool>,
    seq: usize,
}

fn parse_list(
    lines: &[&str],
    mut i: usize,
    first: &ListMarker,
    depth: usize,
    nested: bool,
    ctx: &mut Ctx,
    out: &mut Vec<Value>,
) -> usize {
    let mut items: Vec<Item> = Vec::new();
    while i < lines.len() {
        let Some(marker) = list_marker(lines[i]) else {
            break;
        };
        if marker.ordered != first.ordered || marker.delim != first.delim {
            break;
        }
        let mut body: Vec<&str> = vec![&lines[i][marker.offset.min(lines[i].len())..]];
        i += 1;
        while i < lines.len() {
            let line = lines[i];
            if line.trim().is_empty() {
                // A blank line stays in the item only when indented content follows.
                let more = lines[i..].iter().find(|l| !l.trim().is_empty());
                if more.is_some_and(|l| indent_of(l) >= marker.offset) {
                    body.push("");
                    i += 1;
                    continue;
                }
                break;
            }
            if indent_of(line) >= marker.offset {
                body.push(strip_indent(line, marker.offset));
            } else if body.last().is_some_and(|l| !l.trim().is_empty())
                && !interrupts_paragraph(line)
            {
                body.push(line.trim_start());
            } else {
                break;
            }
            i += 1;
        }
        let mut checked = None;
        for (prefix, state) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
            if let Some(rest) = body[0].strip_prefix(prefix) {
                checked = Some(state);
                body[0] = rest;
                break;
            }
        }
        let seq = ctx.task_seq;
        ctx.task_seq += 1;
        items.push(Item {
            blocks: parse_blocks(&body, depth + 1, true, ctx),
            checked,
            seq,
        });
        // Blank lines between items are fine; anything else ends the list.
        let mut peek = i;
        while peek < lines.len() && lines[peek].trim().is_empty() {
            peek += 1;
        }
        if peek < lines.len() && list_marker(lines[peek]).is_some() {
            i = peek;
        } else {
            break;
        }
    }
    let checklist = !nested
        && !first.ordered
        && !items.is_empty()
        && items.iter().all(|item| {
            item.checked.is_some()
                && item.blocks.len() == 1
                && node_type(&item.blocks[0]) == Some("paragraph")
        });
    if checklist {
        let content: Vec<Value> = items
            .iter()
            .map(|item| {
                let state = if item.checked == Some(true) {
                    "DONE"
                } else {
                    "TODO"
                };
                json!({
                    "type": "taskItem",
                    "attrs": { "localId": format!("task-{}", item.seq), "state": state },
                    "content": item.blocks[0]["content"].clone(),
                })
            })
            .collect();
        out.push(json!({
            "type": "taskList",
            "attrs": { "localId": format!("task-{}", items[0].seq) },
            "content": content,
        }));
        return i;
    }
    let content: Vec<Value> = items.into_iter().map(list_item).collect();
    let mut node = Map::new();
    node.insert(
        "type".into(),
        json!(if first.ordered {
            "orderedList"
        } else {
            "bulletList"
        }),
    );
    if first.ordered && first.start != 1 {
        node.insert("attrs".into(), json!({ "order": first.start }));
    }
    node.insert("content".into(), Value::Array(content));
    out.push(Value::Object(node));
    i
}

fn list_item(item: Item) -> Value {
    let mut blocks = item.blocks;
    if let Some(state) = item.checked {
        // A box Jira's task nodes cannot hold stays as text.
        let lead = if state { "[x] " } else { "[ ] " };
        match blocks
            .first_mut()
            .filter(|b| node_type(b) == Some("paragraph"))
        {
            Some(para) => {
                if let Some(content) = para["content"].as_array_mut() {
                    for (at, node) in text_node(lead, &[]).into_iter().enumerate() {
                        content.insert(at, node);
                    }
                }
            }
            None => blocks.insert(0, paragraph("", lead)),
        }
    }
    json!({ "type": "listItem", "content": blocks })
}

/// Converts Markdown into a Jira ADF document (`version` 1, `type` `doc`).
#[must_use]
pub fn markdown_to_adf(markdown: &str) -> Value {
    let normalized = markdown.replace("\r\n", "\n").replace('\t', "    ");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut ctx = Ctx { task_seq: 0 };
    json!({
        "version": ADF_VERSION,
        "type": "doc",
        "content": parse_blocks(&lines, 0, false, &mut ctx),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Far past the cap, yet shallow enough that dropping the test value (recursive in serde_json) is safe.
    const HOSTILE_DEPTH: usize = 500;
    const HOSTILE_MARKDOWN_DEPTH: usize = 50_000;

    fn roundtrip(md: &str) -> String {
        adf_to_markdown(&markdown_to_adf(md))
    }

    fn text(value: &str) -> Value {
        json!({ "type": "text", "text": value })
    }

    fn para(value: &str) -> Value {
        json!({ "type": "paragraph", "content": [text(value)] })
    }

    /// Wraps `child` without cloning it (`json!` would serialize, i.e. deep-copy, the child).
    fn wrap(kind: &str, child: Value) -> Value {
        let mut node = Map::new();
        node.insert("type".into(), Value::String(kind.into()));
        node.insert("content".into(), Value::Array(vec![child]));
        Value::Object(node)
    }

    fn doc(content: Vec<Value>) -> Value {
        let mut node = Map::new();
        node.insert("type".into(), json!("doc"));
        node.insert("version".into(), json!(1));
        node.insert("content".into(), Value::Array(content));
        Value::Object(node)
    }

    #[test]
    fn roundtrips_the_reference_document() {
        let md = [
            "# Crash on launch",
            "Opens **then** *dies* with `EPIPE`, see [the log](https://logs.test/1).",
            "- first\n- second\n  1. nested",
            "```ts\nconst a = 1;\n```",
            "> quoted",
            "- [x] shipped\n- [ ] review",
            "## Release \\#",
            "Line one\\\nline two, [go](https://a.test/a\\)b) and [docs](<https://a.test/a\\\\) b>)",
            "- first\n\n  second\n\n  2. third",
            "| a | b |\n| --- | --- |\n| 1 | 2 |",
            "---",
            r"Typed \*stars\*, \_under\_ but snake_case, \~\~gone\~\~, \[box\] \<b> \& a \\ \`tick\`",
            "\\# heading\n\\> quote\n\\- list\n\\+ list\n1\\. list\n2\\) list\n\\=== setext",
            "Run ``a ` b`` or `` `edge` `` or `  padded  `.",
            "````md\n```\nnested\n```\n````",
        ]
        .join("\n\n");
        assert_eq!(roundtrip(&md), md);
    }

    #[test]
    fn writes_checklists_as_task_lists() {
        let adf = markdown_to_adf("- [x] shipped\n- [ ] review");
        let list = &adf["content"][0];
        assert_eq!(list["type"], "taskList");
        assert_eq!(list["content"][0]["attrs"]["state"], "DONE");
        assert_eq!(list["content"][0]["content"][0]["text"], "shipped");
        assert_eq!(list["content"][1]["attrs"]["state"], "TODO");
    }

    #[test]
    fn mixed_checklist_stays_text() {
        let adf = markdown_to_adf("- \\[x\\] done\n- plain");
        assert_eq!(adf["content"][0]["type"], "bulletList");
        assert_eq!(adf_to_markdown(&adf), "- \\[x\\] done\n- plain");
    }

    #[test]
    fn reads_what_markdown_cannot_say_as_text() {
        let underlined =
            json!({ "type": "text", "text": " today", "marks": [{ "type": "underline" }] });
        let document = doc(vec![
            json!({ "type": "paragraph", "content": [
                { "type": "mention", "attrs": { "id": "1", "text": "@Theo" } },
                text(" see "),
                { "type": "inlineCard", "attrs": { "url": "https://acme.atlassian.net/browse/ENG-1" } },
                text(" is "),
                { "type": "status", "attrs": { "text": "In Progress", "color": "blue" } },
                text(" "),
                { "type": "emoji", "attrs": { "shortName": ":tada:", "text": "🎉" } },
                underlined,
            ]}),
            json!({ "type": "table", "content": [
                { "type": "tableRow", "content": [
                    { "type": "tableHeader", "attrs": { "colspan": 2 }, "content": [para("Both")] }
                ]},
                { "type": "tableRow", "content": [
                    { "type": "tableCell", "content": [para("1")] },
                    { "type": "tableCell", "content": [para("2")] },
                ]},
            ]}),
            json!({ "type": "mediaSingle", "content": [{ "type": "media", "attrs": { "id": "m" } }] }),
        ]);
        assert_eq!(
            adf_to_markdown(&document),
            [
                "@Theo see https://acme.atlassian.net/browse/ENG-1 is In Progress 🎉 today",
                "| Both |  |\n| --- | --- |\n| 1 | 2 |",
                "_(attachment, open in Jira to view)_",
            ]
            .join("\n\n")
        );
    }

    #[test]
    fn null_and_strings_are_handled() {
        assert_eq!(adf_to_markdown(&Value::Null), "");
        assert_eq!(adf_to_markdown(&json!("plain")), "plain");
        assert_eq!(adf_to_markdown(&json!({ "no": "type" })), "");
    }

    #[test]
    fn mention_defaults_and_dates() {
        let document = doc(vec![json!({ "type": "paragraph", "content": [
            { "type": "mention", "attrs": { "id": "1" } },
            text(" "),
            { "type": "date", "attrs": { "timestamp": "1700000000000" } },
            text(" "),
            { "type": "date", "attrs": { "timestamp": "nope" } },
        ]})]);
        assert_eq!(adf_to_markdown(&document), "@someone 2023-11-14 ");
    }

    #[test]
    fn converts_marks_hard_breaks_and_lists() {
        let document = doc(vec![
            json!({ "type": "heading", "attrs": { "level": 9 }, "content": [text("Big")] }),
            json!({ "type": "paragraph", "content": [
                { "type": "text", "text": "bold ", "marks": [{ "type": "strong" }] },
                { "type": "text", "text": "link", "marks": [
                    { "type": "em" }, { "type": "strike" },
                    { "type": "link", "attrs": { "href": "https://x.test" } } ] },
                { "type": "hardBreak" },
                { "type": "text", "text": "a*b", "marks": [{ "type": "code" }] },
            ]}),
            json!({ "type": "orderedList", "attrs": { "order": 3 }, "content": [
                { "type": "listItem", "content": [para("x")] },
                { "type": "listItem", "content": [para("y")] },
            ]}),
            json!({ "type": "codeBlock", "attrs": { "language": "rs" }, "content": [text("let a = 1;")] }),
            json!({ "type": "blockquote", "content": [para("q1"), para("q2")] }),
        ]);
        assert_eq!(
            adf_to_markdown(&document),
            "###### Big\n\n**bold** [~~*link*~~](https://x.test)\\\n`a*b`\n\n3. x\n4. y\n\n```rs\nlet a = 1;\n```\n\n> q1\n>\n> q2"
        );
    }

    #[test]
    fn writes_expected_adf_shapes() {
        let adf =
            markdown_to_adf("# T\n\nHi **b** [l](https://a.test)\n\n3. a\n4. b\n\n```\nx\n```");
        assert_eq!(adf["version"], 1);
        assert_eq!(adf["type"], "doc");
        assert_eq!(adf["content"][0]["type"], "heading");
        assert_eq!(adf["content"][0]["attrs"]["level"], 1);
        let p = &adf["content"][1]["content"];
        assert_eq!(p[1]["marks"][0]["type"], "strong");
        assert_eq!(p[3]["marks"][0]["attrs"]["href"], "https://a.test");
        assert_eq!(adf["content"][2]["attrs"]["order"], 3);
        assert_eq!(adf["content"][3]["type"], "codeBlock");
        assert!(adf["content"][3].get("attrs").is_none());
    }

    #[test]
    fn code_marks_drop_other_marks_except_links() {
        let adf = markdown_to_adf("**`x`**");
        let marks = adf["content"][0]["content"][0]["marks"].as_array().unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0]["type"], "code");
    }

    #[test]
    fn unmatched_delimiters_stay_literal() {
        assert_eq!(roundtrip("a * b and 2 * 3"), "a \\* b and 2 \\* 3");
        assert_eq!(roundtrip("[not a link] (x)"), "\\[not a link\\] (x)");
    }

    #[test]
    fn crlf_input_is_accepted() {
        assert_eq!(roundtrip("a\r\n\r\nb"), "a\n\nb");
    }

    #[test]
    fn adf_deep_nesting_is_capped_not_overflowed() {
        let mut node = para("leaf");
        for _ in 0..HOSTILE_DEPTH {
            node = wrap("blockquote", node);
        }
        let out = adf_to_markdown(&doc(vec![node]));
        assert!(!out.contains("leaf"));
        let mut lists = para("leaf");
        for _ in 0..HOSTILE_DEPTH {
            lists = wrap("bulletList", wrap("listItem", lists));
        }
        assert!(!adf_to_markdown(&doc(vec![lists])).contains("leaf"));
    }

    #[test]
    fn markdown_deep_nesting_is_capped_not_overflowed() {
        let _ = markdown_to_adf(&format!("{}deep", "> ".repeat(HOSTILE_MARKDOWN_DEPTH)));
        let _ = markdown_to_adf(&format!("{}deep", "- ".repeat(HOSTILE_MARKDOWN_DEPTH)));
        let _ = markdown_to_adf(&format!(
            "{}x{}",
            "*".repeat(HOSTILE_MARKDOWN_DEPTH),
            "*".repeat(HOSTILE_MARKDOWN_DEPTH)
        ));
        let _ = markdown_to_adf(&format!(
            "{}x{}",
            "[".repeat(HOSTILE_MARKDOWN_DEPTH),
            "](u)".repeat(HOSTILE_MARKDOWN_DEPTH)
        ));
    }

    #[test]
    fn shallow_nesting_within_the_cap_is_preserved() {
        let mut node = para("leaf");
        for _ in 0..(MAX_NESTING_DEPTH / 4) {
            node = wrap("blockquote", node);
        }
        assert!(adf_to_markdown(&doc(vec![node])).contains("leaf"));
    }
}
