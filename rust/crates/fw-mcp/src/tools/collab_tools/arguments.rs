use super::settings::json_int;
use super::{COMPACT, MAX_COUNT};
use crate::collab::{TYPES, char_len, py_strip};
use crate::strict_json::casefold;
use crate::tools::BadArguments;
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

const OWNER_NAMES: [&str; 2] = ["o", "owner"];

// ── arguments ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Object,
    List,
    Bool,
    Int,
    Str,
}

/// One argument's kind and bounds (strings and lists: length; ints: value).
#[derive(Debug, Clone, Copy)]
pub(super) struct Spec {
    name: &'static str,
    kind: Kind,
    low: i128,
    high: Option<i128>,
}

pub(super) const fn spec(name: &'static str, kind: Kind, low: i128, high: Option<i128>) -> Spec {
    Spec {
        name,
        kind,
        low,
        high,
    }
}

pub(super) fn bad(tool: &str, message: impl std::fmt::Display) -> BadArguments {
    BadArguments(format!("{tool}: {message}"))
}

/// collab_mcp.check_args. Messages name only the argument, never echo its value.
pub(super) fn check_args(
    tool: &str,
    args: &Map<String, Value>,
    specs: &[Spec],
) -> Result<(), BadArguments> {
    for (key, value) in args {
        let Some(s) = specs.iter().find(|s| s.name == key) else {
            return Err(bad(tool, "unknown argument (see the tool schema)"));
        };
        let name = s.name;
        let high = s.high.unwrap_or(MAX_COUNT);
        if value.is_null() {
            return Err(bad(
                tool,
                format_args!("{name} must not be null (leave it out instead)"),
            ));
        }
        match s.kind {
            Kind::Object if !value.is_object() => {
                return Err(bad(tool, format_args!("{name} must be an object")));
            }
            Kind::List => {
                let ok = value
                    .as_array()
                    .is_some_and(|a| (s.low..=high).contains(&(a.len() as i128)));
                if !ok {
                    return Err(bad(
                        tool,
                        format_args!("{name} must be a list of {}-{high} items", s.low),
                    ));
                }
            }
            Kind::Bool if !value.is_boolean() => {
                return Err(bad(tool, format_args!("{name} must be a boolean")));
            }
            Kind::Int => {
                let Some(n) = json_int(value) else {
                    return Err(bad(tool, format_args!("{name} must be an integer")));
                };
                if n < s.low || s.high.is_some_and(|h| n > h) {
                    let range = match s.high {
                        Some(h) => format!("{}-{h}", s.low),
                        None => format!(">= {}", s.low),
                    };
                    return Err(bad(tool, format_args!("{name} must be {range}")));
                }
                if n > MAX_COUNT {
                    return Err(bad(tool, format_args!("{name} must be <= {MAX_COUNT}")));
                }
            }
            Kind::Str => {
                let Some(text) = value.as_str() else {
                    return Err(bad(tool, format_args!("{name} must be a string")));
                };
                if !(s.low..=high).contains(&(char_len(text) as i128)) {
                    return Err(bad(
                        tool,
                        format_args!("{name} must be {}-{high} characters", s.low),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// collab_mcp.compact_format: whether format="compact" was asked for.
pub(super) fn compact_format(tool: &str, args: &Map<String, Value>) -> Result<bool, BadArguments> {
    match args.get("format") {
        None => Ok(false),
        Some(v) if v.as_str() == Some(COMPACT) => Ok(true),
        Some(_) => Err(bad(tool, "format must be compact")),
    }
}

pub(super) fn without_format(args: &Map<String, Value>) -> Map<String, Value> {
    args.iter()
        .filter(|(k, _)| k.as_str() != "format")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub(super) fn as_count(value: Option<&Value>) -> Option<i128> {
    value.and_then(json_int)
}

pub(super) fn as_usize(n: i128) -> usize {
    usize::try_from(n.max(0)).unwrap_or(usize::MAX)
}

fn prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\A(?:(?:[Cc][Xx]|[Tt][Cc])-[Oo][Rr][Cc][Hh]|[A-Za-z][A-Za-z0-9]{0,3})\z")
            .expect("prefix regex")
    })
}

fn legacy_question_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[Qq][0-9]*\z").expect("question regex"))
}

/// collab.valid_prefix for the optional `agent` argument: a Roster prefix, upper-cased.
pub(super) fn resolve_agent(value: Option<&Value>) -> Result<Option<String>, BadArguments> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(raw) = value.as_str() else {
        return Err(BadArguments("agent must be a string".to_owned()));
    };
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(BadArguments(
            "agent contains a line break or control character; it must be one line".to_owned(),
        ));
    }
    let v = py_strip(raw);
    if OWNER_NAMES.contains(&casefold(v).as_str()) {
        return Err(BadArguments(
            "agent is reserved for the owner: post under your own Roster prefix".to_owned(),
        ));
    }
    if legacy_question_re().is_match(v) {
        return Err(BadArguments(
            "agent is reserved for legacy question IDs (PROTOCOL §2)".to_owned(),
        ));
    }
    if !prefix_re().is_match(v) {
        return Err(BadArguments(
            "agent must be your Roster prefix: 1-4 alphanumeric characters starting with a letter, or a two-letter orchestrator prefix followed by -ORCH"
                .to_owned(),
        ));
    }
    Ok(Some(v.to_uppercase()))
}

pub(super) fn parse_entry_type(tool: &str, value: &str) -> Result<String, BadArguments> {
    let t = py_strip(value).to_uppercase();
    if !TYPES.contains(&t.as_str()) {
        return Err(bad(
            tool,
            format_args!("type must be one of {}", TYPES.join(", ")),
        ));
    }
    Ok(t)
}
