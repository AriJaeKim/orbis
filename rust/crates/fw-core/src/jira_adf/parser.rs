//! Markdown block parser emitting schema-valid Jira ADF.

use super::nodes::{node_type, paragraph, text_node};
use super::{
    ADF_VERSION, MAX_BLOCK_INDENT, MAX_HEADING_LEVEL, MAX_LIST_GAP_SPACES,
    MAX_NESTING_DEPTH, MAX_ORDERED_DIGITS, MIN_FENCE_LEN, MIN_RULE_MARKS,
};
use serde_json::{json, Map, Value};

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
