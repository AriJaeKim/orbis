use super::arguments::{
    Kind, Spec, as_count, as_usize, check_args, compact_format, resolve_agent, spec, without_format,
};
use super::rows::{channel_error, entry_view, table};
use super::{
    ADDRESSED_MAX, ADDRESSED_SCAN, FIELD_CAP, FILTER_MAX, FORMAT_MAX, IDENTITY, STATUS_AGENTS_MAX,
    STATUS_LAST, STATUS_LAST_MAX, STATUS_TOOL,
};
use crate::collab::{Channel, Section, load_channel, take_chars};
use crate::tools::{BadArguments, ToolOutput};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

// ── collab_status ────────────────────────────────────────────────────────────

const STATUS_SPEC: [Spec; 5] = [
    spec("agent", Kind::Str, 1, Some(FILTER_MAX as i128)),
    spec("last", Kind::Int, 1, Some(STATUS_LAST_MAX as i128)),
    spec("addressed", Kind::Bool, 0, None),
    spec("headings", Kind::Bool, 0, None),
    spec("format", Kind::Str, 1, Some(FORMAT_MAX as i128)),
];

/// The addressed-to-me heuristics of collab_mcp.addressed_reasons (lookarounds as edge classes).
struct AddressRules {
    tagged_text: Regex,
    tagged_body: Regex,
    addressed_body: Regex,
    addressed_text: Regex,
    named: Option<Regex>,
    /// `ME\d` at the start of an upper-cased id (Unicode decimal digits, as Python's `\d`).
    numbered: Regex,
}

impl AddressRules {
    fn new(me: &str) -> Self {
        let e = regex::escape(me);
        let build = |pattern: String| Regex::new(&pattern).expect("addressed regex");
        Self {
            tagged_text: build(format!(r"(?i)(?:\A|[^A-Za-z0-9])@{e}(?:[^A-Za-z0-9]|\z)")),
            tagged_body: build(format!(r"(?i)\[{e}\]")),
            addressed_body: build(format!(r"(?im)^[ \t>*-]*(?:to:?[ \t]+)?{e}[:,](?:[ \t]|$)")),
            addressed_text: build(format!(
                r"(?i:\b(?:to|for|cc|ask|asking))[ \t]+{e}(?:[^A-Za-z0-9:/\\]|\z)"
            )),
            named: (me.chars().count() > 1)
                .then(|| build(format!(r"(?:\A|[^A-Za-z0-9]){e}(?:[^A-Za-z0-9]|\z)"))),
            numbered: build(format!(r"\A{e}\d")),
        }
    }

    fn reasons(&self, s: &Section, me: &str) -> Vec<&'static str> {
        let body = s.body_text();
        let text = format!("{}\n{}", s.heading, body);
        let mut why = BTreeSet::new();
        if self.tagged_text.is_match(&text) || self.tagged_body.is_match(&body) {
            why.insert("tagged");
        }
        if self.addressed_body.is_match(&body) || self.addressed_text.is_match(&text) {
            why.insert("addressed");
        }
        if self.named.as_ref().is_some_and(|re| re.is_match(&text)) {
            why.insert("named");
        }
        let ident = s.ident.to_uppercase();
        let answers = ident.starts_with(&format!("{me}-Q")) || self.numbered.is_match(&ident);
        if matches!(s.type_.as_str(), "ANSWER" | "RESPONSE") && answers {
            why.insert("answers_yours");
        }
        why.into_iter().collect()
    }
}

pub(super) fn collab_status(
    channel: &Path,
    args: &Map<String, Value>,
) -> Result<ToolOutput, BadArguments> {
    check_args(STATUS_TOOL, args, &STATUS_SPEC)?;
    let compact = compact_format(STATUS_TOOL, args)?;
    let args = without_format(args);
    let headings = args
        .get("headings")
        .and_then(Value::as_bool)
        .unwrap_or(!compact);
    let me = resolve_agent(args.get("agent"))?;
    let last = as_usize(as_count(args.get("last")).unwrap_or(i128::from(STATUS_LAST)));
    let ch: Channel = match load_channel(channel) {
        Ok(ch) => ch,
        Err(e) => return Ok(channel_error(&e)),
    };
    let entries = ch.parsed.entries();
    let total = entries.len();

    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut last_pos: HashMap<String, usize> = HashMap::new();
    for (i, s) in entries.iter().enumerate() {
        let upper = s.agent.to_uppercase();
        let key = take_chars(&upper, FIELD_CAP).0.to_owned();
        *counts.entry(key.clone()).or_default() += 1;
        last_pos.insert(key, i);
    }
    let mut recent: Vec<(&String, &usize)> = last_pos.iter().collect();
    recent.sort_by(|a, b| b.1.cmp(a.1));
    recent.truncate(STATUS_AGENTS_MAX);
    let mut agents = Map::new();
    let mut agent_rows = Vec::new();
    for (key, &pos) in &recent {
        let (when, _) = take_chars(&entries[pos].when, FIELD_CAP);
        let doc = json!({"entries": counts[*key], "last_index": pos, "last_time": when});
        let mut row = Map::new();
        row.insert("agent".into(), json!(key));
        if let Value::Object(fields) = &doc {
            row.extend(fields.clone());
        }
        agent_rows.push(row);
        agents.insert((*key).clone(), doc);
    }
    let last_rows: Vec<Map<String, Value>> = (total.saturating_sub(last)..total)
        .map(|i| entry_view(i, entries[i], headings))
        .collect();

    let mut result = Map::new();
    result.insert("ok".into(), json!(true));
    result.insert("channel".into(), json!(channel.display().to_string()));
    result.insert("size_bytes".into(), json!(ch.size_bytes));
    result.insert("mtime".into(), json!(ch.mtime));
    result.insert("total_entries".into(), json!(total));
    result.insert("next_since".into(), json!(total));
    result.insert(
        "unparsed_headings".into(),
        json!(ch.parsed.unparsed_headings()),
    );
    result.insert(
        "last".into(),
        if compact {
            table(&last_rows)
        } else {
            json!(last_rows)
        },
    );
    result.insert(
        "agents".into(),
        if compact {
            table(&agent_rows)
        } else {
            Value::Object(agents)
        },
    );
    result.insert(
        "agents_truncated".into(),
        json!(counts.len() > recent.len()),
    );
    result.insert("me".into(), json!(me));
    result.insert("identity".into(), json!(IDENTITY));
    result.insert("my_last_index".into(), Value::Null);
    result.insert("addressed_to_me".into(), Value::Null);
    // Ack suppression lives in the Python server's state folder; unknown is never reported as 0.
    result.insert(
        "ack_suppression".into(),
        json!({"enabled": null, "suppressed_total": null}),
    );
    if let Some(me) = me.filter(|_| {
        args.get("addressed")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }) {
        let mine: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, s)| s.agent.to_uppercase() == me)
            .map(|(i, _)| i)
            .collect();
        let start = mine
            .last()
            .map_or(total.saturating_sub(ADDRESSED_SCAN), |m| m + 1);
        let rules = AddressRules::new(&me);
        let mut hits = Vec::new();
        for (i, s) in entries.iter().enumerate().skip(start) {
            if s.agent.to_uppercase() == me {
                continue;
            }
            let why = rules.reasons(s, &me);
            if !why.is_empty() {
                let mut row = entry_view(i, s, headings);
                row.insert("why".into(), json!(why));
                hits.push(row);
            }
        }
        let more = hits.len() > ADDRESSED_MAX;
        let kept = hits.split_off(hits.len().saturating_sub(ADDRESSED_MAX));
        result.insert("my_last_index".into(), json!(mine.last()));
        result.insert("addressed_scanned_from".into(), json!(start));
        result.insert(
            "addressed_to_me".into(),
            if compact { table(&kept) } else { json!(kept) },
        );
        result.insert("addressed_more".into(), json!(more));
    }
    Ok(ToolOutput {
        payload: Value::Object(result),
        is_error: false,
    })
}
