use super::arguments::{Kind, Spec, as_count, as_usize, check_args, parse_entry_type, spec};
use super::rows::{channel_error, entry_view_with_body};
use super::{
    BODY_CHARS, BODY_CHARS_MAX, FILTER_MAX, READ_BODY_BUDGET, READ_LAST, READ_LAST_MAX, READ_TOOL,
    TYPE_FILTER_MAX,
};
use crate::collab::{Channel, char_len, load_channel, py_strip};
use crate::strict_json::casefold;
use crate::tools::{BadArguments, ToolOutput};
use serde_json::{Map, Value, json};
use std::path::Path;

// ── collab_read ──────────────────────────────────────────────────────────────

const READ_SPEC: [Spec; 8] = [
    spec("since", Kind::Int, 0, None),
    spec("last", Kind::Int, 1, Some(READ_LAST_MAX as i128)),
    spec("agent", Kind::Str, 1, Some(FILTER_MAX as i128)),
    spec("type", Kind::Str, 1, Some(TYPE_FILTER_MAX as i128)),
    spec("include_body", Kind::Bool, 0, None),
    spec("max_body_chars", Kind::Int, 0, Some(BODY_CHARS_MAX as i128)),
    spec("verbose", Kind::Bool, 0, None),
    spec("headings", Kind::Bool, 0, None),
];

pub(super) fn collab_read(
    channel: &Path,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    check_args(READ_TOOL, args, &READ_SPEC)?;
    let since = as_count(args.get("since"));
    let last = as_usize(as_count(args.get("last")).unwrap_or(i128::from(READ_LAST)));
    let want_type = match args.get("type").and_then(Value::as_str) {
        Some(t) => Some(parse_entry_type(READ_TOOL, t)?),
        None => None,
    };
    let want_agent = args
        .get("agent")
        .and_then(Value::as_str)
        .map(|a| casefold(py_strip(a)));
    let include_body = args
        .get("include_body")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let verbose = args
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let headings = args
        .get("headings")
        .and_then(Value::as_bool)
        .unwrap_or(verbose);
    let max_body = as_usize(as_count(args.get("max_body_chars")).unwrap_or(i128::from(BODY_CHARS)));

    let ch: Channel = match load_channel(channel) {
        Ok(ch) => ch,
        Err(e) => return Ok(channel_error(&e)),
    };
    let entries = ch.parsed.entries();
    let total = entries.len();
    let start = since.map_or(0, |s| as_usize(s).min(total));

    let (chosen, more, next_since): (Vec<usize>, bool, usize) =
        if want_type.is_none() && want_agent.is_none() {
            if since.is_none() {
                let lo = total.saturating_sub(last);
                ((lo..total).collect(), total > last, total)
            } else {
                let stop = start.saturating_add(last).min(total);
                let chosen: Vec<usize> = (start..stop).collect();
                let more = total.saturating_sub(start) > last;
                let next_since = if more {
                    chosen.last().map_or(total, |i| i + 1)
                } else {
                    total
                };
                (chosen, more, next_since)
            }
        } else if since.is_none() {
            let mut found = Vec::new();
            for i in (0..total).rev() {
                let s = entries[i];
                if want_type.as_ref().is_none_or(|t| s.type_ == *t)
                    && want_agent.as_ref().is_none_or(|a| casefold(&s.agent) == *a)
                {
                    found.push(i);
                    if found.len() > last {
                        break;
                    }
                }
            }
            let more = found.len() > last;
            found.truncate(last);
            found.reverse();
            (found, more, total)
        } else {
            let mut found = Vec::new();
            for (i, s) in entries.iter().enumerate().skip(start) {
                if want_type.as_ref().is_none_or(|t| s.type_ == *t)
                    && want_agent.as_ref().is_none_or(|a| casefold(&s.agent) == *a)
                {
                    found.push(i);
                    if found.len() > last {
                        break;
                    }
                }
            }
            let more = found.len() > last;
            found.truncate(last);
            let next_since = if more {
                found.last().map_or(total, |i| i + 1)
            } else {
                total
            };
            (found, more, next_since)
        };

    let mut budget = READ_BODY_BUDGET;
    let mut rows = Vec::with_capacity(chosen.len());
    for i in chosen {
        let limit = include_body.then_some(max_body.min(budget));
        let row = entry_view_with_body(i, entries[i], limit, headings, verbose);
        if include_body {
            if let Some(body) = row.get("body").and_then(Value::as_str) {
                budget = budget.saturating_sub(char_len(body));
            }
        }
        rows.push(Value::Object(row));
    }

    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    if verbose {
        out.insert("channel".into(), json!(channel.display().to_string()));
    }
    out.insert("total_entries".into(), json!(total));
    out.insert("next_since".into(), json!(next_since));
    out.insert("returned".into(), json!(rows.len()));
    out.insert("more".into(), json!(more));
    out.insert(
        "since_beyond_end".into(),
        json!(since.is_some_and(|s| s > total as i128)),
    );
    out.insert("entries".into(), Value::Array(rows));
    Ok(ToolOutput {
        payload: Value::Object(out),
        is_error: false,
    })
}
