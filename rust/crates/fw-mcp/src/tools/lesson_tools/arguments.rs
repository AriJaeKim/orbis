//! Shared argument checks, pinned actor validation, and refusal responses.

use crate::strict_json::{casefold, redact_secrets};
use crate::tools::{BadArguments, ToolOutput};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

const OWNER_NAMES: [&str; 2] = ["o", "owner"];

pub(super) fn lesson_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\AL[0-9]{6,}\z").expect("lesson_id regex"))
}

pub(super) fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[a-z][a-z0-9_-]*\z").expect("name regex"))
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

pub(super) fn hex64_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[0-9a-f]{64}\z").expect("hex64 regex"))
}

/// Validate an agent prefix (`--agent` or `agent` argument) matching `collab.valid_prefix`.
pub fn validate_agent_prefix(raw: &str) -> Result<String, BadArguments> {
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(BadArguments(
            "agent contains a line break or control character; it must be one line".to_owned(),
        ));
    }
    let trimmed = raw.trim();
    if OWNER_NAMES.contains(&casefold(trimmed).as_str()) {
        return Err(BadArguments(
            "agent is reserved for the owner: post under your own Roster prefix".to_owned(),
        ));
    }
    if legacy_question_re().is_match(trimmed) {
        return Err(BadArguments(
            "agent is reserved for legacy question IDs".to_owned(),
        ));
    }
    if !prefix_re().is_match(trimmed) {
        return Err(BadArguments(
            "agent must be your Roster prefix: 1-4 alphanumeric characters starting with a letter, or a two-letter orchestrator prefix followed by -ORCH".to_owned(),
        ));
    }
    Ok(trimmed.to_uppercase())
}

pub(super) fn reject_unknown_args(
    tool: &str,
    args: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), BadArguments> {
    for (k, v) in args {
        if !allowed.contains(&k.as_str()) {
            return Err(BadArguments(format!(
                "{tool}: unknown argument (see the tool schema)"
            )));
        }
        if v.is_null() {
            return Err(BadArguments(format!(
                "{tool}: {k} must not be null (leave it out instead)"
            )));
        }
    }
    Ok(())
}

pub(super) fn require_bounded_str<'a>(
    tool: &str,
    args: &'a Map<String, Value>,
    key: &str,
    max_chars: usize,
) -> Result<&'a str, BadArguments> {
    let Some(val) = args.get(key) else {
        return Err(BadArguments(format!("{tool}: {key} is required")));
    };
    let Some(s) = val.as_str() else {
        return Err(BadArguments(format!("{tool}: {key} must be a string")));
    };
    let len = s.chars().count();
    if len == 0 || len > max_chars {
        return Err(BadArguments(format!(
            "{tool}: {key} must be 1-{max_chars} characters"
        )));
    }
    Ok(s)
}

pub(super) fn optional_bounded_str<'a>(
    tool: &str,
    args: &'a Map<String, Value>,
    key: &str,
    max_chars: usize,
) -> Result<Option<&'a str>, BadArguments> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    let Some(s) = val.as_str() else {
        return Err(BadArguments(format!("{tool}: {key} must be a string")));
    };
    let len = s.chars().count();
    if len == 0 || len > max_chars {
        return Err(BadArguments(format!(
            "{tool}: {key} must be 1-{max_chars} characters"
        )));
    }
    Ok(Some(s))
}

pub(super) fn optional_bounded_usize(
    tool: &str,
    args: &Map<String, Value>,
    key: &str,
    default: usize,
    ceiling: usize,
) -> Result<usize, BadArguments> {
    let Some(val) = args.get(key) else {
        return Ok(default);
    };
    let Some(n) = val.as_u64() else {
        return Err(BadArguments(format!(
            "{tool}: {key} must be an integer from 1 to {ceiling}"
        )));
    };
    let u = usize::try_from(n).unwrap_or(usize::MAX);
    if u < 1 || u > ceiling {
        return Err(BadArguments(format!(
            "{tool}: {key} must be an integer from 1 to {ceiling}"
        )));
    }
    Ok(u)
}

pub(super) fn refused_output(message: impl Into<String>) -> ToolOutput {
    ToolOutput {
        payload: json!({
            "ok": false,
            "error": redact_secrets(&message.into())
        }),
        is_error: true,
    }
}

pub(super) fn refused_with_extra(
    message: impl Into<String>,
    extra: Map<String, Value>,
) -> ToolOutput {
    let mut map = Map::new();
    map.insert("ok".into(), json!(false));
    map.insert("error".into(), json!(redact_secrets(&message.into())));
    for (k, v) in extra {
        map.insert(k, v);
    }
    ToolOutput {
        payload: Value::Object(map),
        is_error: true,
    }
}

pub(super) fn resolve_pinned_actor(
    tool: &str,
    pinned_agent: Option<&str>,
    arg_agent: Option<&str>,
) -> Result<String, BadArguments> {
    let Some(raw_pin) = pinned_agent else {
        return Err(BadArguments(format!(
            "{tool} needs a server pinned to one agent (--agent PREFIX): identity cannot be self-declared"
        )));
    };
    let pin = validate_agent_prefix(raw_pin)?;
    if let Some(arg) = arg_agent {
        let parsed = validate_agent_prefix(arg)?;
        if parsed != pin {
            return Err(BadArguments(format!(
                "{tool}: agent does not match pinned server prefix"
            )));
        }
    }
    Ok(pin)
}
