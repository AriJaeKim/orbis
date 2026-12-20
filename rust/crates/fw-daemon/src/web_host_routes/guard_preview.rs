//! Synthetic command_regex replay. Compile each pattern once with the native hook engine.
//! A non-shell tool isolates the requested regex from unrelated built-in shell guards.
use super::*;
use fw_hooks::guards::{self, COMMANDS};

const MAX_EXAMPLES: usize = 32;
const MAX_COMMAND_CHARS: usize = 4096;
const MAX_SCAN_CHARS: usize = 65_536;
const PREVIEW_TOOL: &str = "Preview";
pub(super) const ACTIONS: [&str; 3] = ["block", "require_approval", "warn"];

pub(super) fn tool(value: &Value) -> bool {
    matches!(value.as_str(), Some("bash" | "edit" | "write" | "read"))
}

struct Rule<'a> {
    id: &'a str,
    action: &'a str,
    // None means this tool is outside the rule's scope.
    matches: Vec<Option<bool>>,
}

impl<'a> Rule<'a> {
    fn compile(rule: &'a Value, examples: &[Value]) -> Option<Self> {
        let id = rule["id"].as_str().filter(|id| identifier(id))?;
        let action = rule["action"].as_str().filter(|s| ACTIONS.contains(s))?;
        if rule["matchType"] != "command_regex"
            || rule["failClosed"] != true
            || !text(&rule["title"], MAX_TITLE_CHARS, true)
            || !(tool(&rule["tool"]) || rule["tool"] == "any")
            || !text(&rule["pattern"], MAX_PATTERN_CHARS, true)
        {
            return None;
        }
        let config = guards::config(
            &json!({"enabled":true,"modules":{(COMMANDS):{
                "enabled":true,"rules":[{"id":"preview","tools":[PREVIEW_TOOL],
                    "pattern":rule["pattern"],"action":"deny"}]
            }}}),
            COMMANDS,
        )
        .ok()?;
        let hit = guards::envelope(COMMANDS, "deny", "preview", "");
        let mut matches = Vec::with_capacity(examples.len());
        for example in examples {
            if rule["tool"] != "any" && rule["tool"] != example["tool"] {
                matches.push(None);
                continue;
            }
            let event = json!({"hook_event_name":"PreToolUse","tool_name":PREVIEW_TOOL,
                "tool_input":{"command":example["command"]}});
            let response = guards::evaluate(COMMANDS, &config, &event).ok()?;
            if response != guards::ALLOW && response != hit {
                return None;
            }
            matches.push(Some(response == hit));
        }
        Some(Self {
            id,
            action,
            matches,
        })
    }
}

// Highest severity wins. Preserve policy order for ties and replace a draft in place.
fn decide<'a>(policy: &[&Rule<'a>], index: usize) -> (&'a str, Option<&'a str>) {
    for action in ACTIONS {
        for rule in policy {
            if rule.action != action {
                continue;
            }
            if rule.matches[index] == Some(true) {
                return (rule.action, Some(rule.id));
            }
        }
    }
    ("allow", None)
}

pub(in crate::web_host_routes) fn preview(body: &Value) -> Option<Response> {
    let policy = body["currentPolicy"].as_array()?;
    let examples = body["examples"].as_array()?;
    if body.as_object()?.len() != 4
        || body["matcherType"] != "command_regex"
        || policy.len() > MAX_RULES
        || examples.len() > MAX_EXAMPLES
    {
        return None;
    }
    let mut ids = std::collections::HashSet::new();
    // Charge the entire request before compiling or evaluating any regex.
    // A draft replacement still requires both old and new matches.
    let mut budget = MAX_SCAN_CHARS;
    for example in examples {
        let command = example["command"].as_str()?;
        let len = command.chars().count();
        let scans = policy
            .iter()
            .chain(std::iter::once(&body["draftRule"]))
            .filter(|rule| rule["tool"] == "any" || rule["tool"] == example["tool"])
            .count();
        budget = budget.checked_sub(len.checked_mul(scans)?)?;
        if !ids.insert(example["id"].as_str()?)
            || !example["label"].is_string()
            || !tool(&example["tool"])
            || command.contains('\0')
            || len > MAX_COMMAND_CHARS
        {
            return None;
        }
    }
    let rules = policy
        .iter()
        .map(|r| Rule::compile(r, examples))
        .collect::<Option<Vec<_>>>()?;
    ids.clear();
    if !rules.iter().all(|r| ids.insert(r.id)) {
        return None;
    }
    let draft = Rule::compile(&body["draftRule"], examples)?;
    let current: Vec<_> = rules.iter().collect();
    let mut proposed = current.clone();
    if let Some(index) = current.iter().position(|r| r.id == draft.id) {
        proposed[index] = &draft;
    } else {
        proposed.push(&draft);
    }
    let mut results = Vec::with_capacity(examples.len());
    for (i, e) in examples.iter().enumerate() {
        let (before, old_id) = decide(&current, i);
        let (after, new_id) = decide(&proposed, i);
        results.push(json!({
            "exampleId":e["id"],"label":e["label"],"tool":e["tool"],"command":e["command"],
            "currentDecision":before,"currentRuleId":old_id,"draftDecision":after,
            "draftRuleId":new_id,"changed":before != after
        }));
    }
    Some(json_response(
        200,
        &json!({"schema_version":SCHEMA_VERSION,"results":results}),
    ))
}
