use super::arguments::{
    Kind, Spec, as_count, as_usize, bad, check_args, compact_format, spec, without_format,
};
use super::rows::{canonical_heading, channel_error, header_row};
use super::settings::{FETCH_SWITCH, HEADERS_SWITCH, HeaderSettings, json_int};
use super::{ANCHOR_HEX, FETCH_TOOL, HEADERS_TOOL, MAX_COUNT};
use crate::collab::{ChannelError, Section, TYPES, char_len, load_channel, py_strip, take_chars};
use crate::strict_json::casefold;
use crate::tools::{BadArguments, ToolOutput};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::Path;

const HISTORY_OK: &str = "ok";
const CURSOR_MISMATCH: &str = "cursor_mismatch";
const ROTATION_HOLD: &str = "rotation_hold";

// ── collab_headers ───────────────────────────────────────────────────────────

fn headers_spec(hs: &HeaderSettings) -> [Spec; 10] {
    let field = i128::from(hs.limit("field_chars"));
    [
        spec("since", Kind::Int, 0, None),
        spec("until", Kind::Int, 0, None),
        spec("cursor", Kind::Object, 0, None),
        spec(
            "limit",
            Kind::Int,
            1,
            Some(i128::from(hs.limit("page_size_max"))),
        ),
        spec("agent", Kind::Str, 1, Some(field)),
        spec("type", Kind::Str, 1, Some(field)),
        spec(
            "query",
            Kind::Str,
            1,
            Some(i128::from(hs.limit("query_chars"))),
        ),
        spec("search_body", Kind::Bool, 0, None),
        spec(
            "preview",
            Kind::Int,
            0,
            Some(i128::from(hs.limit("preview_max"))),
        ),
        spec("headings", Kind::Bool, 0, None),
    ]
}

/// ChannelStore._text_arg: stripped text of 1..=most characters.
fn text_arg(
    tool: &str,
    name: &str,
    value: Option<&Value>,
    most: i64,
) -> Result<Option<String>, BadArguments> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value.as_str() {
        Some(s) if !py_strip(s).is_empty() && char_len(s) as i128 <= i128::from(most) => {
            Ok(Some(py_strip(s).to_owned()))
        }
        _ => Err(bad(
            tool,
            format_args!("{name} must be text of 1 to {most} characters"),
        )),
    }
}

/// Cursor.from_json: `{index, anchor}` with a null anchor exactly at index 0.
fn parse_cursor(doc: &Map<String, Value>) -> Result<(usize, Option<String>), BadArguments> {
    let is_pair = doc.len() == 2 && doc.contains_key("index") && doc.contains_key("anchor");
    if !is_pair {
        return Err(bad(
            HEADERS_TOOL,
            "cursor must be a cursor a headers read returned, or a saved bridge cursor",
        ));
    }
    let malformed = || {
        bad(
            HEADERS_TOOL,
            format_args!(
                "cursor must be {{\"index\": N, \"anchor\": {ANCHOR_HEX} hex digits, or null at 0}}"
            ),
        )
    };
    let index = json_int(&doc["index"])
        .filter(|n| (0..=MAX_COUNT).contains(n))
        .ok_or_else(malformed)?;
    let anchor = &doc["anchor"];
    if index == 0 {
        return if anchor.is_null() {
            Ok((0, None))
        } else {
            Err(malformed())
        };
    }
    match anchor.as_str() {
        Some(a)
            if a.len() == ANCHOR_HEX
                && a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Ok((as_usize(index), Some(a.to_owned())))
        }
        _ => Err(malformed()),
    }
}

fn cursor_json(entries: &[&Section], next: usize) -> Value {
    let anchor = next.checked_sub(1).map(|i| entries[i].anchor());
    json!({"index": next, "anchor": anchor})
}

fn headers_base() -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("state".into(), json!(HISTORY_OK));
    out.insert("reason".into(), Value::Null);
    out.insert("total_entries".into(), Value::Null);
    out.insert("returned".into(), json!(0));
    out.insert("more".into(), json!(false));
    out.insert("next_since".into(), Value::Null);
    out.insert("prev_until".into(), Value::Null);
    out.insert("cursor".into(), Value::Null);
    out.insert("since_beyond_end".into(), json!(false));
    out.insert("entries".into(), json!([]));
    out
}

fn with_channel(mut out: Map<String, Value>, channel: &Path, is_error: bool) -> ToolOutput {
    out.insert("channel".into(), json!(channel.display().to_string()));
    ToolOutput {
        payload: Value::Object(out),
        is_error,
    }
}

pub(super) fn collab_headers(
    channel: &Path,
    hs: &HeaderSettings,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    let tool = HEADERS_TOOL;
    let compact = compact_format(tool, args)?;
    let args = without_format(args);
    if !hs.on(HEADERS_SWITCH) {
        return Ok(ToolOutput {
            payload: hs.off_doc(HEADERS_SWITCH),
            is_error: false,
        });
    }
    check_args(tool, &args, &headers_spec(hs))?;
    let loaded = load_channel(channel);
    if let Err(e @ ChannelError::Read(_)) = &loaded {
        return Ok(channel_error(e));
    }
    let type_ = match args.get("type").and_then(Value::as_str) {
        Some(t) => {
            let t = py_strip(t).to_uppercase();
            if !TYPES.contains(&t.as_str()) {
                return Err(bad(
                    tool,
                    format_args!("type must be one of {}", TYPES.join(", ")),
                ));
            }
            Some(t)
        }
        None => None,
    };
    let limit = as_usize(as_count(args.get("limit")).unwrap_or(i128::from(hs.limit("page_size"))));
    let preview =
        as_usize(as_count(args.get("preview")).unwrap_or(i128::from(hs.limit("preview_chars"))));
    let since = as_count(args.get("since"));
    let until = as_count(args.get("until"));
    let agent = text_arg(tool, "agent", args.get("agent"), hs.limit("field_chars"))?;
    let query = text_arg(tool, "query", args.get("query"), hs.limit("query_chars"))?;
    let search_body = args
        .get("search_body")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let headings = args
        .get("headings")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let cursor_arg = args.get("cursor");
    if cursor_arg.is_some() && since.is_some() {
        return Err(bad(tool, "pass since or cursor, not both"));
    }
    if let (Some(s), Some(u)) = (since, until) {
        if u < s {
            return Err(bad(tool, "until must not be below since"));
        }
    }
    let cursor = match cursor_arg.and_then(Value::as_object) {
        Some(doc) => Some(parse_cursor(doc)?),
        None => None,
    };
    let mut out = headers_base();
    let ch = match loaded {
        Ok(ch) => ch,
        Err(ChannelError::RotationHold(reason)) | Err(ChannelError::Read(reason)) => {
            out.insert("ok".into(), json!(false));
            out.insert("state".into(), json!(ROTATION_HOLD));
            out.insert("reason".into(), json!(reason));
            out.insert("cursor".into(), cursor_arg.cloned().unwrap_or(Value::Null));
            return Ok(with_channel(out, channel, true));
        }
    };
    let entries = ch.parsed.entries();
    let total = entries.len();
    out.insert("total_entries".into(), json!(total));

    let start: Option<usize> = match &cursor {
        Some((index, _)) => Some(*index),
        None => since.map(as_usize),
    };
    let forward = start.is_some();
    let until = until.map(as_usize);
    let (lower, end) = match start {
        Some(st) => {
            let lower = st.min(total).saturating_sub(1);
            let end = until.map_or(total, |u| u.max(st).min(total));
            (lower, end)
        }
        None => {
            let end = until.map_or(total, |u| u.min(total));
            let filtered = agent.is_some() || type_.is_some() || query.is_some();
            (
                if filtered {
                    0
                } else {
                    end.saturating_sub(limit)
                },
                end,
            )
        }
    };
    if let Some((index, Some(anchor))) = &cursor {
        if *index > total || entries[*index - 1].anchor() != *anchor {
            out.insert("state".into(), json!(CURSOR_MISMATCH));
            out.insert(
                "reason".into(),
                json!("the entry before the cursor is not there"),
            );
            out.insert("next_since".into(), json!(total));
            out.insert("cursor".into(), cursor_json(&entries, total));
            return Ok(with_channel(out, channel, false));
        }
    }
    let lo = if forward { start.unwrap_or(0) } else { lower };
    let folded_agent = agent.as_deref().map(casefold);
    let folded_query = query.as_deref().map(casefold);
    let hit = |s: &Section| -> Option<Vec<&'static str>> {
        if folded_agent
            .as_ref()
            .is_some_and(|a| casefold(&s.agent) != *a)
        {
            return None;
        }
        if type_.as_ref().is_some_and(|t| s.type_ != *t) {
            return None;
        }
        let Some(q) = &folded_query else {
            return Some(Vec::new());
        };
        let mut where_ = Vec::new();
        if casefold(&s.heading).contains(q.as_str()) {
            where_.push("heading");
        }
        if search_body && casefold(&s.body_text()).contains(q.as_str()) {
            where_.push("body");
        }
        (!where_.is_empty()).then_some(where_)
    };
    let matched: Vec<(usize, Vec<&'static str>)> = (lo..end.max(lo))
        .filter_map(|i| hit(entries[i]).map(|h| (i, h)))
        .collect();
    let chosen: &[(usize, Vec<&'static str>)] = if forward {
        &matched[..matched.len().min(limit)]
    } else {
        &matched[matched.len().saturating_sub(limit)..]
    };
    let more = matched.len() > limit || (!forward && lower > 0);
    let next = match chosen.last() {
        Some((i, _)) if forward && matched.len() > limit => i + 1,
        _ => end,
    };
    let first = chosen.first().map_or(lo, |(i, _)| *i);
    let mut rows: Vec<Map<String, Value>> = chosen
        .iter()
        .map(|(i, where_)| {
            let mut row = header_row(hs, *i, entries[*i], preview, headings);
            if query.is_some() {
                row.insert("hit".into(), json!(where_));
            }
            row
        })
        .collect();
    out.insert("returned".into(), json!(rows.len()));
    out.insert("more".into(), json!(more));
    out.insert("next_since".into(), json!(next));
    out.insert(
        "prev_until".into(),
        if first == 0 {
            Value::Null
        } else {
            json!(first)
        },
    );
    out.insert("cursor".into(), cursor_json(&entries, next));
    out.insert(
        "since_beyond_end".into(),
        json!(since.is_some_and(|s| s > total as i128)),
    );
    let entries_value = if compact {
        for row in &mut rows {
            if row.get("heading").and_then(Value::as_str) == Some(&canonical_heading(row)) {
                row.insert("heading".into(), Value::Null);
            }
        }
        let columns: Vec<String> = rows
            .first()
            .map(|r| r.keys().cloned().collect())
            .unwrap_or_default();
        let values: Vec<Value> = rows
            .iter()
            .map(|r| Value::Array(columns.iter().map(|c| r[c].clone()).collect()))
            .collect();
        json!({"columns": columns, "rows": values})
    } else {
        json!(rows)
    };
    out.insert("entries".into(), entries_value);
    Ok(with_channel(out, channel, false))
}

// ── collab_fetch ─────────────────────────────────────────────────────────────

fn fetch_spec(hs: &HeaderSettings) -> [Spec; 6] {
    let most = Some(i128::from(hs.limit("fetch_max")));
    [
        spec("indexes", Kind::List, 1, most),
        spec("start", Kind::Int, 0, None),
        spec("end", Kind::Int, 0, None),
        spec("anchors", Kind::List, 1, most),
        spec("ids", Kind::List, 1, most),
        spec(
            "max_chars",
            Kind::Int,
            1,
            Some(i128::from(hs.limit("fetch_chars"))),
        ),
    ]
}

pub(super) fn collab_fetch(
    channel: &Path,
    hs: &HeaderSettings,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    let tool = FETCH_TOOL;
    if !hs.on(FETCH_SWITCH) {
        return Ok(ToolOutput {
            payload: hs.off_doc(FETCH_SWITCH),
            is_error: false,
        });
    }
    check_args(tool, args, &fetch_spec(hs))?;
    let loaded = load_channel(channel);
    if let Err(e @ ChannelError::Read(_)) = &loaded {
        return Ok(channel_error(e));
    }
    let list = |key: &str| {
        args.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut indexes = Vec::new();
    for v in list("indexes") {
        match json_int(&v).filter(|n| (0..=MAX_COUNT).contains(n)) {
            Some(n) => indexes.push(as_usize(n)),
            None => {
                return Err(bad(
                    tool,
                    format_args!("index must be a whole number from 0 to {MAX_COUNT}"),
                ));
            }
        }
    }
    let (start, end) = (as_count(args.get("start")), as_count(args.get("end")));
    if start.is_some() != end.is_some() {
        return Err(bad(tool, "a range needs both start and end"));
    }
    if let (Some(s), Some(e)) = (start, end) {
        if e < s {
            return Err(bad(tool, "the range end must not be below its start"));
        }
    }
    let anchor_min = hs.usize_limit("anchor_chars");
    let mut anchors = Vec::new();
    for v in list("anchors") {
        match v.as_str() {
            Some(a)
                if (anchor_min..=ANCHOR_HEX).contains(&a.len())
                    && a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                anchors.push(a.to_owned());
            }
            _ => {
                return Err(bad(
                    tool,
                    format_args!(
                        "an anchor must be {anchor_min} to {ANCHOR_HEX} lowercase hex digits"
                    ),
                ));
            }
        }
    }
    let mut ids = Vec::new();
    for v in list("ids") {
        let id = text_arg(tool, "id", Some(&v), hs.limit("field_chars"))?.unwrap_or_default();
        ids.push(id);
    }
    if indexes.is_empty() && anchors.is_empty() && ids.is_empty() && start.is_none() {
        return Err(bad(tool, "name an index, a range, an anchor or an id"));
    }
    let max_chars =
        as_usize(as_count(args.get("max_chars")).unwrap_or(i128::from(hs.limit("fetch_chars"))));

    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("state".into(), json!(HISTORY_OK));
    out.insert("reason".into(), Value::Null);
    out.insert("total_entries".into(), Value::Null);
    out.insert("returned".into(), json!(0));
    out.insert("more".into(), json!(false));
    out.insert(
        "missing".into(),
        json!({"indexes": [], "anchors": [], "ids": []}),
    );
    out.insert("ambiguous".into(), json!([]));
    out.insert("entries".into(), json!([]));
    let ch = match loaded {
        Ok(ch) => ch,
        Err(ChannelError::RotationHold(reason)) | Err(ChannelError::Read(reason)) => {
            out.insert("ok".into(), json!(false));
            out.insert("state".into(), json!(ROTATION_HOLD));
            out.insert("reason".into(), json!(reason));
            return Ok(with_channel(out, channel, true));
        }
    };
    let entries = ch.parsed.entries();
    let total = entries.len();
    out.insert("total_entries".into(), json!(total));

    let mut want: BTreeSet<usize> = indexes.iter().copied().filter(|i| *i < total).collect();
    let missing_indexes: BTreeSet<usize> =
        indexes.iter().copied().filter(|i| *i >= total).collect();
    if let (Some(s), Some(e)) = (start, end) {
        let stop = as_usize(e).saturating_add(1).min(total);
        want.extend(as_usize(s)..stop.max(as_usize(s).min(stop)));
    }
    let full: Vec<String> = if anchors.is_empty() {
        Vec::new()
    } else {
        entries.iter().map(|s| s.anchor()).collect()
    };
    let (mut missing_anchors, mut ambiguous) = (Vec::new(), Vec::new());
    for a in &anchors {
        let hits: Vec<usize> = (0..full.len())
            .filter(|i| full[*i].starts_with(a.as_str()))
            .collect();
        match hits.len() {
            1 => {
                want.insert(hits[0]);
            }
            0 => missing_anchors.push(a.clone()),
            _ => ambiguous.push(a.clone()),
        }
    }
    let mut missing_ids = Vec::new();
    for x in &ids {
        let folded = casefold(x);
        let hits: Vec<usize> = (0..total)
            .filter(|i| !entries[*i].ident.is_empty() && casefold(&entries[*i].ident) == folded)
            .collect();
        if hits.is_empty() {
            missing_ids.push(x.clone());
        }
        want.extend(hits);
    }
    let fetch_max = hs.usize_limit("fetch_max");
    let mut budget = max_chars;
    let mut rows = Vec::new();
    for &i in want.iter().take(fetch_max) {
        let s = entries[i];
        let text = s.visible_text();
        let mut row = header_row(hs, i, s, 0, true);
        let (body, cut) = take_chars(&text, budget);
        budget -= char_len(body);
        row.insert("body".into(), json!(body));
        row.insert("body_truncated".into(), json!(cut));
        row.insert("anchor_sha256".into(), json!(s.anchor()));
        rows.push(Value::Object(row));
    }
    out.insert("returned".into(), json!(rows.len()));
    out.insert("more".into(), json!(want.len() > fetch_max));
    out.insert(
        "missing".into(),
        json!({"indexes": missing_indexes, "anchors": missing_anchors, "ids": missing_ids}),
    );
    out.insert("ambiguous".into(), json!(ambiguous));
    out.insert("entries".into(), json!(rows));
    Ok(with_channel(out, channel, false))
}
