use serde_json::{json, Map, Value};

/// Remember which reply the host understands before folding aliases. Flat
/// sessionId/toolName adapters still use the original hookSpecificOutput.
#[derive(Clone, Copy, Default)]
pub(crate) enum Wire {
    #[default]
    Standard,
    Tool,
    Context,
}

impl Wire {
    pub(crate) fn detect(event: &Value) -> Self {
        if event.get("toolCall").is_some() {
            return Self::Tool;
        }
        if event.get("conversationId").is_some() || event.get("lastUserInput").is_some() {
            match event["hookEventName"].as_str() {
                Some("PreToolUse") => return Self::Tool,
                Some("PreInvocation" | "SessionStart") => return Self::Context,
                _ => (),
            }
        }
        Self::Standard
    }

    pub(crate) fn reply(self, envelope: Value) -> Value {
        let inner = &envelope["hookSpecificOutput"];
        let context = inner["additionalContext"].as_str();
        match self {
            Self::Standard => envelope,
            Self::Tool => {
                let action = match inner["permissionDecision"].as_str() {
                    Some(action @ ("deny" | "ask" | "allow")) => action,
                    None if context.is_some()
                        || envelope.as_object().is_some_and(Map::is_empty) =>
                    {
                        "allow"
                    }
                    _ => "deny",
                };
                let reason = inner["permissionDecisionReason"]
                    .as_str()
                    .or(context)
                    .unwrap_or("");
                json!({"decision": action, "reason": reason})
            }
            Self::Context => match context {
                Some(text) => json!({"injectSteps":[{"systemMessage":{"systemMessage":text}}]}),
                None => json!({}),
            },
        }
    }

    pub(crate) fn line(self, output: String) -> String {
        if matches!(self, Self::Standard) || output.trim().is_empty() {
            return output;
        }
        match serde_json::from_str(&output) {
            Ok(value) => format!("{}\n", self.reply(value)),
            Err(_) if matches!(self, Self::Tool) => {
                "{\"decision\":\"deny\",\"reason\":\"Invalid guard response\"}\n".into()
            }
            Err(_) => "{}\n".into(),
        }
    }
}

// An input error can leave only a prefix of the envelope. Inspect complete
// top-level fields only, never a nested payload or a substring in the prompt.
pub(crate) fn prefix(data: &[u8]) -> (Wire, bool) {
    use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};

    struct EventName<'a>(&'a mut Wire, &'a mut bool);
    impl<'de> Visitor<'de> for EventName<'_> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a hook event")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            let mut seen_name = false;
            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "hook_event_name" | "hookEventName" if !seen_name => {
                        seen_name = true;
                        let name = map.next_value::<String>()?;
                        if key == "hookEventName" && name == "PreToolUse" {
                            *self.0 = Wire::Tool;
                        }
                        *self.1 = matches!(name.as_str(), "UserPromptSubmit" | "PreInvocation");
                    }
                    "toolCall" => {
                        *self.0 = Wire::Tool;
                        *self.1 = false;
                        return Ok(());
                    }
                    "hook_event_name" | "hookEventName" | "tool_name" | "tool_input"
                    | "toolName" | "toolInput" => {
                        *self.1 = false;
                        return Ok(());
                    }
                    _ => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(())
        }
    }
    let mut wire = Wire::Standard;
    let mut submit = false;
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    // The rest of the object may be incomplete after an I/O error.
    let _ = serde_json::Deserializer::from_slice(data)
        .deserialize_map(EventName(&mut wire, &mut submit));
    (wire, submit)
}

pub(crate) fn decode(event: Value) -> Option<(Wire, Value)> {
    let wire = Wire::detect(&event);
    Some((wire, normalize(event)?))
}

/// Keep the native name available for explicitly configured rules, and
/// match the defaults used by the other hosts as well.
pub(crate) fn tool_alias(name: &str) -> &str {
    match name {
        "run_command" => "Bash",
        "read_file" => "Read",
        "write_file" => "Write",
        "edit_file" => "Edit",
        _ => name,
    }
}

/// A server configured for eager loading exposes mcp_<server>_<tool>.
pub(crate) fn eager_mcp_tool(registered: &str, tool: &str) -> bool {
    let Some((server, name)) = registered
        .strip_prefix("mcp__")
        .and_then(|id| id.split_once("__"))
    else {
        return false;
    };
    tool.strip_prefix("mcp_")
        .and_then(|id| id.strip_prefix(server))
        .and_then(|suffix| suffix.strip_prefix('_'))
        == Some(name)
}

fn rename(fields: &mut Map<String, Value>, from: &str, to: &str) -> Option<()> {
    if let Some(value) = fields.remove(from) {
        if fields.insert(to.into(), value).is_some() {
            return None;
        }
    }
    Some(())
}

// Antigravity nests proposed calls (https://antigravity.google/docs/hooks/).
// A second, flat spelling must not redirect a guard to different arguments.
fn tool_call(event: &mut Map<String, Value>, mut call: Value) -> Option<()> {
    if event.contains_key("tool_name")
        || event.contains_key("tool_input")
        || !matches!(
            event.get("hook_event_name")?.as_str()?,
            "PreToolUse" | "PostToolUse"
        )
    {
        return None;
    }
    let mut name = call["name"].as_str()?.to_owned();
    let mut args = call.as_object_mut()?.remove("args")?;
    let fields = args.as_object_mut()?;
    match name.as_str() {
        "run_command" => {
            fields.get("CommandLine")?.as_str()?;
            rename(fields, "CommandLine", "command")?;
        }
        "read_file" | "write_file" | "edit_file" => {
            fields.get("Path")?.as_str()?;
            if fields.contains_key("file_path") || fields.contains_key("notebook_path") {
                return None;
            }
            if name == "edit_file" {
                rename(fields, "Replacement", "new_string")?;
            }
        }
        "call_mcp_tool" => {
            let server = fields.get("ServerName")?.as_str()?;
            let tool = fields.get("ToolName")?.as_str()?;
            name = format!("mcp__{server}__{tool}");
            args = fields.remove("Arguments")?;
            args.as_object()?;
        }
        _ => (),
    }
    event.insert("tool_name".into(), Value::String(name));
    event.insert("tool_input".into(), args);
    Some(())
}

/// Antigravity uses camelCase and sends PreInvocation at the prompt boundary.
/// Reject ambiguous copies of a field, especially the idle and subagent guards.
pub(crate) fn normalize(mut payload: Value) -> Option<Value> {
    let event = payload.as_object_mut()?;
    let native_conversation = event.contains_key("conversationId");
    if event.contains_key("lastUserInput") && event.contains_key("user_prompt") {
        return None;
    }
    for (host, native) in [
        ("hookEventName", "hook_event_name"),
        ("sessionId", "session_id"),
        ("conversationId", "conversation_id"),
        ("rootConversationId", "root_conversation_id"),
        ("lastUserInput", "prompt"),
        ("t3ThreadId", "t3_thread_id"),
        ("threadId", "thread_id"),
        ("toolName", "tool_name"),
        ("toolInput", "tool_input"),
        ("activeContextTokens", "active_context_tokens"),
        ("contextTokens", "context_tokens"),
        ("idleSecs", "idle_secs"),
        ("agentId", "agent_id"),
        ("transcriptPath", "transcript_path"),
        ("stopHookActive", "stop_hook_active"),
        ("continuationActive", "continuation_active"),
        ("fullyIdle", "fully_idle"),
        ("lastAssistantMessage", "last_assistant_message"),
    ] {
        rename(event, host, native)?;
    }
    if let Some(call) = event.remove("toolCall") {
        tool_call(event, call)?;
    }
    if native_conversation && !event.contains_key("session_id") {
        let id = event.get("conversation_id")?.as_str()?.to_owned();
        event.insert("session_id".into(), Value::String(id));
        event.entry("provider").or_insert(json!("antigravity"));
    }
    if event.get("hook_event_name").and_then(Value::as_str) == Some(crate::registry::PRE_INVOCATION)
    {
        event.insert(
            "hook_event_name".into(),
            json!(crate::registry::USER_PROMPT_SUBMIT),
        );
    }
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_decisions_preserve_prompts_and_reject_invalid_guard_responses() {
        let ask = crate::guards::envelope("guard_commands", "ask", "confirm", "Review command");
        let answer: Value = serde_json::from_str(&Wire::Tool.line(ask)).unwrap();
        assert_eq!(answer["decision"], "ask");
        assert!(answer["reason"]
            .as_str()
            .unwrap()
            .contains("Review command"));
        assert_eq!(Wire::Tool.reply(json!({}))["decision"], "allow");
        assert_eq!(Wire::Tool.reply(json!({"bad":true}))["decision"], "deny");
        let (wire, submit) = prefix(br#"{"toolCall":{"name":"run_command","args":"#);
        assert!(!submit);
        assert_eq!(
            wire.reply(json!({"hookSpecificOutput":{"permissionDecision":"deny"}}))["decision"],
            "deny"
        );
    }

    #[test]
    fn native_file_calls_match_default_guard_rules() {
        use crate::guards::{config, evaluate, PATHS};

        let cfg = config(
            &json!({"enabled":true, "modules":{"guard_paths":{
                "enabled":true, "rules":[{"id":"protected", "prefixes":["/workspace/private"]}]
            }}}),
            PATHS,
        )
        .unwrap();
        for name in ["read_file", "write_file", "edit_file"] {
            let input = json!({"hookEventName":"PreToolUse","cwd":"/workspace",
                "toolCall":{"name":name,"args":{"Path":"/workspace/private/notes",
                    "Replacement":"changed", "Target":"old"}}});
            let (wire, normalized) = decode(input).unwrap();
            if name == "edit_file" {
                assert_eq!(normalized["tool_input"]["new_string"], "changed");
            }
            let output = wire.line(evaluate(PATHS, &cfg, &normalized).unwrap());
            let decision: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(decision["decision"], "deny");
            assert!(decision["reason"].as_str().unwrap().contains("protected"));
        }
    }

    #[test]
    fn rejects_ambiguous_native_arguments_and_prompt_fields() {
        let call = json!({"name":"run_command","args":{"CommandLine":"test","command":"other"}});
        assert!(normalize(json!({"hookEventName":"PreToolUse","toolCall":call})).is_none());
        for key in ["prompt", "user_prompt"] {
            let mut event = json!({"hookEventName":"PreInvocation","lastUserInput":"native"});
            event[key] = json!("decoy");
            assert!(normalize(event).is_none());
        }
    }

    #[test]
    fn normalizes_host_routing_without_ambiguous_ids() {
        let event = json!({"hookEventName":"PreInvocation", "sessionId":"session",
            "conversationId":"conversation", "threadId":"thread", "t3ThreadId":"t3"});
        let expected = json!({"hook_event_name":"UserPromptSubmit", "session_id":"session",
            "conversation_id":"conversation", "thread_id":"thread", "t3_thread_id":"t3"});
        assert_eq!(normalize(event.clone()), Some(expected.clone()));
        assert_eq!(normalize(expected.clone()), Some(expected.clone()));
        for key in expected.as_object().unwrap().keys() {
            let mut ambiguous = event.clone();
            ambiguous[key] = expected[key].clone();
            assert!(normalize(ambiguous).is_none(), "{key}");
        }
    }
}
