//! Synthetic command_regex replay. Compile each pattern once with the native hook engine.
//! Shares the deobfuscated command-guard engine with `fw-hooks` (`guard_commands`).
use super::*;
use fw_hooks::guards::{
    self, BuiltinPreviewVerdict, COMMANDS, Failure, PREVIEW_POWERSHELL_TOOL, PREVIEW_TOOL,
};

const MAX_EXAMPLES: usize = 32;
const MAX_COMMAND_CHARS: usize = 4096;
const MAX_SCAN_CHARS: usize = 65_536;
pub(super) const ACTIONS: [&str; 3] = ["block", "require_approval", "warn"];

pub(super) fn tool(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("bash" | "powershell" | "edit" | "write" | "read")
    )
}

fn example_powershell(example: &Value) -> Option<bool> {
    let ps_field = match example.get("ps") {
        Some(v) => Some(v.as_bool()?),
        None => None,
    };
    let shell_field = match example.get("shell") {
        Some(v) => match v.as_str()?.to_ascii_lowercase().as_str() {
            "powershell" | "pwsh" => Some(true),
            "bash" | "sh" | "posix" => Some(false),
            _ => return None,
        },
        None => None,
    };
    if let (Some(a), Some(b)) = (ps_field, shell_field)
        && a != b
    {
        return None;
    }
    Some(
        ps_field
            .or(shell_field)
            .unwrap_or_else(|| example["tool"] == "powershell"),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    Outside,
    No,
    Yes,
    Error,
}

struct Rule<'a> {
    id: &'a str,
    action: &'a str,
    matches: Vec<Match>,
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
                "enabled":true,"rules":[{"id":"preview","tools":[PREVIEW_TOOL,PREVIEW_POWERSHELL_TOOL],
                    "pattern":rule["pattern"],"action":"deny"}]
            }}}),
            COMMANDS,
        )
        .ok()?;
        let hit = guards::envelope(COMMANDS, "deny", "preview", "");
        let mut matches = Vec::with_capacity(examples.len());
        for example in examples {
            if rule["tool"] != "any" && rule["tool"] != example["tool"] {
                matches.push(Match::Outside);
                continue;
            }
            let tool = if example_powershell(example)? {
                PREVIEW_POWERSHELL_TOOL
            } else {
                PREVIEW_TOOL
            };
            let event = json!({"hook_event_name":"PreToolUse","tool_name":tool,
                "tool_input":{"command":example["command"]}});
            let evaluated = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                guards::evaluate(COMMANDS, &config, &event)
            }));
            let matched = match evaluated {
                Ok(Ok(response)) if response == hit => Match::Yes,
                Ok(Ok(response)) if response == guards::ALLOW => Match::No,
                Ok(Err(Failure::ParserBudgetExceeded)) => Match::No,
                Err(_) => Match::Error,
                Ok(_) => return None,
            };
            matches.push(matched);
        }
        Some(Self {
            id,
            action,
            matches,
        })
    }
}

// Highest severity wins. Preserve policy order for ties and replace a draft in place.
// Built-in deobfuscated shell guards apply to `bash` and `powershell` examples at the same
// severity tiers.
fn decide<'a>(
    policy: &[&Rule<'a>],
    index: usize,
    builtin: Option<BuiltinPreviewVerdict>,
) -> (&'a str, Option<&'a str>) {
    for action in ACTIONS {
        for rule in policy {
            if rule.action != action {
                continue;
            }
            if rule.matches[index] == Match::Yes {
                return (rule.action, Some(rule.id));
            }
        }
        if let Some(verdict) = builtin
            && verdict.decision == action
        {
            return (verdict.decision, Some(verdict.rule_id));
        }
        if action == "require_approval"
            && policy.iter().any(|rule| rule.matches[index] == Match::Error)
        {
            return ("require_approval", Some("guard_error"));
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
            || example_powershell(example).is_none()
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
        let builtin = if matches!(e["tool"].as_str(), Some("bash" | "powershell")) {
            let ps = example_powershell(e)?;
            e["command"]
                .as_str()
                .and_then(|cmd| guards::preview_builtin_command_with_shell(cmd, ps))
        } else {
            None
        };
        let (before, old_id) = decide(&current, i, builtin);
        let (after, new_id) = decide(&proposed, i, builtin);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_preview_decide_fails_closed_on_rule_error_without_downgrading_block() {
        let err_rule = Rule {
            id: "err",
            action: "warn",
            matches: vec![Match::Error],
        };
        let block_rule = Rule {
            id: "blk",
            action: "block",
            matches: vec![Match::Yes],
        };
        assert_eq!(
            decide(&[&err_rule], 0, None),
            ("require_approval", Some("guard_error"))
        );
        assert_eq!(
            decide(&[&err_rule, &block_rule], 0, None),
            ("block", Some("blk"))
        );
        let builtin_block = Some(BuiltinPreviewVerdict {
            decision: "block",
            rule_id: "hardline-windows",
        });
        assert_eq!(
            decide(&[&err_rule], 0, builtin_block),
            ("block", Some("hardline-windows"))
        );
    }
}
