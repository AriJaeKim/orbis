use super::FIELD_CAP;
use super::settings::HeaderSettings;
use crate::collab::{
    BINDING_PREFIX, ChannelError, RECEIPT_PREFIX, Section, char_len, py_splitlines, take_chars,
};
use crate::tools::ToolOutput;
use serde_json::{Map, Value, json};

const HOT_PART: i64 = 0;

// ── rows ─────────────────────────────────────────────────────────────────────

fn cap(text: &str, cut: &mut bool) -> String {
    let (kept, was_cut) = take_chars(text, FIELD_CAP);
    *cut |= was_cut;
    kept.to_owned()
}

/// collab_mcp.canonical_heading over a row's own fields (`id` / `qualifier` may be null or "").
pub(super) fn canonical_heading(row: &Map<String, Value>) -> String {
    let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("");
    let mut heading = format!(
        "### [{}] {} · {}",
        text("agent"),
        text("time"),
        text("type")
    );
    if !text("id").is_empty() {
        heading.push(' ');
        heading.push_str(text("id"));
    }
    if !text("qualifier").is_empty() {
        heading.push_str(" · ");
        heading.push_str(text("qualifier"));
    }
    if !text("summary").is_empty() {
        heading.push_str(" — ");
        heading.push_str(text("summary"));
    }
    heading
}

/// collab_mcp.entry_view without a body (collab_status rows).
pub(super) fn entry_view(index: usize, s: &Section, headings: bool) -> Map<String, Value> {
    entry_view_with_body(index, s, None, headings, false)
}

/// collab_mcp.entry_view with optional body truncation (`collab_read` rows).
pub(super) fn entry_view_with_body(
    index: usize,
    s: &Section,
    body_limit: Option<usize>,
    headings: bool,
    verbose: bool,
) -> Map<String, Value> {
    let mut cut = false;
    let mut row = Map::new();
    row.insert("index".into(), json!(index));
    row.insert("agent".into(), json!(cap(&s.agent, &mut cut)));
    row.insert("time".into(), json!(cap(&s.when, &mut cut)));
    row.insert("type".into(), json!(s.type_));
    row.insert("id".into(), json!(cap(&s.ident, &mut cut)));
    row.insert("qualifier".into(), json!(cap(&s.qualifier, &mut cut)));
    row.insert("summary".into(), json!(cap(&s.summary, &mut cut)));
    row.insert("heading".into(), json!(cap(&s.heading, &mut cut)));
    row.insert("line".into(), json!(s.line_no));
    if !headings
        && !cut
        && row.get("heading").and_then(Value::as_str) == Some(&canonical_heading(&row))
    {
        row.shift_remove("heading");
    }
    let mut body_cut = false;
    if let Some(limit) = body_limit {
        let body = if verbose {
            s.body_text()
        } else {
            s.visible_text()
        };
        let total_chars = char_len(&body);
        let (kept, was_cut) = take_chars(&body, limit);
        row.insert("body".into(), json!(kept));
        row.insert("body_chars".into(), json!(total_chars));
        body_cut = was_cut;
    }
    row.insert("truncated".into(), json!(cut || body_cut));
    row
}

/// collab_mcp.table: first-seen columns, positional values, null where a row lacks a key.
pub(super) fn table(rows: &[Map<String, Value>]) -> Value {
    let mut columns: Vec<String> = Vec::new();
    for row in rows {
        for key in row.keys() {
            if !columns.contains(key) {
                columns.push(key.clone());
            }
        }
    }
    let values: Vec<Value> = rows
        .iter()
        .map(|row| {
            Value::Array(
                columns
                    .iter()
                    .map(|c| row.get(c).cloned().unwrap_or(Value::Null))
                    .collect(),
            )
        })
        .collect();
    json!({"columns": columns, "rows": values})
}

/// The body preview: receipt-free words joined by single spaces.
fn flat_preview(text: &str) -> String {
    py_splitlines(text)
        .into_iter()
        .filter(|line| {
            let lead = line.trim_start_matches(crate::collab::is_py_space);
            !(lead.starts_with(RECEIPT_PREFIX) || lead.starts_with(BINDING_PREFIX))
        })
        .flat_map(|line| {
            line.split(crate::collab::is_py_space)
                .filter(|w| !w.is_empty())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// ChannelStore._header: one entry's header row, no body.
pub(super) fn header_row(
    hs: &HeaderSettings,
    index: usize,
    s: &Section,
    preview: usize,
    headings: bool,
) -> Map<String, Value> {
    let text = s.visible_text();
    let anchor = s.anchor();
    let (short, _) = take_chars(&anchor, hs.usize_limit("anchor_chars"));
    let opt = |v: &str| if v.is_empty() { Value::Null } else { json!(v) };
    let mut row = Map::new();
    row.insert("index".into(), json!(index));
    row.insert("anchor".into(), json!(short));
    row.insert("agent".into(), json!(s.agent));
    row.insert("time".into(), json!(s.when));
    row.insert("type".into(), json!(s.type_));
    row.insert("id".into(), opt(&s.ident));
    row.insert("qualifier".into(), opt(&s.qualifier));
    row.insert("summary".into(), json!(s.summary));
    row.insert("part".into(), json!(HOT_PART));
    row.insert("archive".into(), Value::Null);
    row.insert("line".into(), json!(s.line_no));
    row.insert("body_chars".into(), json!(char_len(&text)));
    if headings {
        row.insert(
            "heading".into(),
            json!(crate::collab::py_rstrip(&s.heading)),
        );
    }
    if preview > 0 {
        let flat = flat_preview(&text);
        let (kept, cut) = take_chars(&flat, preview);
        row.insert("preview".into(), json!(kept));
        row.insert("truncated".into(), json!(cut));
    }
    row
}

pub(super) fn channel_error(err: &ChannelError) -> ToolOutput {
    let message = match err {
        ChannelError::Read(m) | ChannelError::RotationHold(m) => m,
    };
    ToolOutput {
        payload: json!({"ok": false, "error": message}),
        is_error: true,
    }
}
