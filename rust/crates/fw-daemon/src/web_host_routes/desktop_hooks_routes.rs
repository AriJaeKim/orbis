//! Desktop pre-tool settings, safety switches, and approved rule drafts.
use super::{desktop_settings::*, hooks_config, *};

#[path = "guard_preview.rs"]
mod guard_preview;
pub(super) use guard_preview::preview;

const MAX_RULES: usize = 64;
const MAX_LIST_ITEMS: usize = 50;
const MAX_PATTERN_CHARS: usize = 200;
const MAX_TITLE_CHARS: usize = 80;
const MAX_DRAFT_DESCRIPTION_CHARS: usize = 280;
const MAX_LABEL_CHARS: usize = 120;
const MAX_DESCRIPTION_CHARS: usize = 400;
const TIMEOUT_MS: std::ops::RangeInclusive<u64> = 100..=60_000;
const MAX_SWITCHES: usize = 32;
const BUILTIN_HOOKS: &[&str] = &[
    "secret-guard",
    "destructive-cmd-guard",
    "protected-paths-guard",
    "branch-push-guard",
    "auto-refill-advisory",
    "pacing-gate",
];

pub(super) const LIST: SettingsList = SettingsList {
    key: "rules",
    file: "pretool_rules.json",
    max_count: MAX_RULES,
    route: DesktopRoute::Pretool,
    validate: pretool,
};

fn patterns(value: &Value) -> bool {
    value.as_array().is_some_and(|items| {
        items.len() <= MAX_LIST_ITEMS && items.iter().all(|p| text(p, MAX_PATTERN_CHARS, true))
    })
}

fn pretool(rule: &Value) -> bool {
    const FIELD_COUNT: usize = 11;
    let Some(id) = rule["id"].as_str() else {
        return false;
    };
    rule.as_object().is_some_and(|o| o.len() == FIELD_COUNT)
        && id.len() <= MAX_ID_BYTES
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && (rule["builtin"] == false || (rule["builtin"] == true && BUILTIN_HOOKS.contains(&id)))
        && text(&rule["label"], MAX_LABEL_CHARS, true)
        && text(&rule["description"], MAX_DESCRIPTION_CHARS, false)
        && rule["enabled"].is_boolean()
        && matches!(
            rule["action"].as_str(),
            Some("block" | "warn" | "advisory" | "off")
        )
        && rule["failClosed"].is_boolean()
        && rule["timeoutMs"]
            .as_u64()
            .is_some_and(|ms| TIMEOUT_MS.contains(&ms))
        && patterns(&rule["matchTools"])
        && patterns(&rule["patterns"])
        && patterns(&rule["protectedPaths"])
}

fn identifier(id: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(super) fn valid_safety(body: &Value) -> bool {
    body.as_object().is_some_and(|o| o.len() == 2)
        && body["master_disable_hooks"].is_boolean()
        && body["enabled_by_id"].as_object().is_some_and(|ids| {
            (1..=MAX_SWITCHES).contains(&ids.len())
                && ids.iter().all(|(id, on)| identifier(id) && on.is_boolean())
        })
}

fn draft_id(draft: &Value) -> Option<&str> {
    use fw_hooks::guards::valid_matcher;
    const ACTION_ONLY_FIELDS: usize = 3;
    let id = draft["id"].as_str().filter(|id| identifier(id))?;
    let kind = draft["kind"].as_str()?;
    let fields = draft.as_object()?;
    for (key, value) in fields {
        let valid = match key.as_str() {
            "kind" | "id" => true,
            "title" => text(value, MAX_TITLE_CHARS, true),
            "description" => text(value, MAX_DRAFT_DESCRIPTION_CHARS, false),
            "failClosed" => value.is_boolean(),
            "action" => value.is_string() && matches!(kind, "safety_rule" | "hook"),
            "tool" if kind == "safety_rule" => guard_preview::tool(value) || value == "any",
            "matchType" | "pattern" if kind == "safety_rule" => {
                text(value, MAX_PATTERN_CHARS, true)
            }
            "event" | "matcher" if kind == "hook" => text(value, MAX_PATTERN_CHARS, true),
            "handler" if kind == "hook" => value.as_str().is_some_and(identifier),
            "timeoutMs" if kind == "hook" => {
                value.as_u64().is_some_and(|n| TIMEOUT_MS.contains(&n))
            }
            "taskType" | "complexity" | "model" | "target" | "fallback"
                if kind == "routing_rule" =>
            {
                text(value, MAX_ID_BYTES, key != "model")
            }
            "offload" if kind == "routing_rule" => value.is_boolean(),
            "maxConcurrentAgents"
            | "refillFloor"
            | "refillCooldownSec"
            | "ramSoftThrottlePct"
            | "ramHardStopPct"
                if kind == "fleet_policy" =>
            {
                value.is_u64()
            }
            "guardrail" if kind == "fleet_policy" => {
                matches!(value.as_str(), Some("hold" | "throttle" | "warn"))
            }
            _ => false,
        };
        if !valid {
            return None;
        }
    }
    match kind {
        "safety_rule" => {
            let action = draft["action"].as_str()?;
            if !guard_preview::ACTIONS.contains(&action)
                || draft.get("failClosed").is_some_and(|v| v != true)
            {
                return None;
            }
            // Older action-only entries contain exactly id, kind and action.
            if fields.contains_key("matchType")
                || fields.contains_key("pattern")
                || fields.len() > ACTION_ONLY_FIELDS
            {
                let glob = match draft["matchType"].as_str()? {
                    "command_regex" => false,
                    "path_glob" => true,
                    _ => return None,
                };
                if !valid_matcher(draft["pattern"].as_str()?, glob) {
                    return None;
                }
            }
        }
        "hook" => {
            let matcher = draft["matcher"].as_str()?;
            let valid = match draft["event"].as_str()? {
                "pre_tool" => {
                    draft["failClosed"] == true
                        && matches!(draft["action"].as_str(), Some("block" | "warn" | "log"))
                }
                "post_tool" => matches!(draft["action"].as_str(), Some("warn" | "log")),
                "slot_refill" => draft["action"] == "refill",
                _ => false,
            };
            if !valid || (matcher != "*" && !valid_matcher(matcher, false)) {
                return None;
            }
        }
        "routing_rule" | "fleet_policy" if fields.contains_key("title") => {}
        _ => return None,
    }
    Some(id)
}

// Store approved drafts in policy order. An update replaces the existing position.
// The lock covers the entire read/modify/write, including the first insertion.
pub(super) fn save_draft(dir: &Path, body: &Value) -> Response {
    let draft = &body["draft"];
    let Some(id) = draft_id(draft) else {
        return bad_request();
    };
    if !body.as_object().is_some_and(|o| o.len() == 1) {
        return bad_request();
    }
    let path = dir.join("guard_rules.json");
    let Ok(_lock) = hooks_config::lock_for_edit(&path) else {
        return unavailable();
    };
    let limits = Limits {
        max_bytes: MAX_RULES * DesktopRoute::GuardRules.body_limit(),
        ..Limits::default()
    };
    let mut doc = match hooks_config::read_object(&path, limits) {
        Ok(doc) => doc.unwrap_or_else(|| json!({"schema_version":SCHEMA_VERSION,"rules":[]})),
        Err(_) => return unavailable(),
    };
    if doc["schema_version"] != SCHEMA_VERSION {
        return unavailable();
    }
    let Some(rules) = doc["rules"].as_array_mut() else {
        return unavailable();
    };
    let mut ids = std::collections::HashSet::new();
    if rules.len() > MAX_RULES
        || !rules
            .iter()
            .all(|r| draft_id(r).is_some_and(|k| ids.insert(k)))
    {
        return unavailable();
    }
    if let Some(rule) = rules.iter_mut().find(|r| r["id"] == id) {
        *rule = draft.clone();
    } else if rules.len() < MAX_RULES {
        rules.push(draft.clone());
    } else {
        return error(409, "guard_rule_limit");
    }
    let Ok(bytes) = serde_json::to_vec(&doc) else {
        return unavailable();
    };
    if parse_strict(&bytes, limits).is_err() {
        return bad_request();
    }
    if crate::storage::atomic_private(&path, &bytes).is_err() {
        return unavailable();
    }
    json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION, "ok":true,"id":id}),
    )
}
