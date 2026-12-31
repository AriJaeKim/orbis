use serde_json::{json, Map, Value};

/// Native PreInvocation only. Null means the host did not supply usable text.
pub(crate) const PROMPT_DIGEST: &str = "last_user_input_sha256";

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
                let reason = [inner["permissionDecisionReason"].as_str(), context]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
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
    let (wire, submit, _) = inspect_prefix(data);
    (wire, submit)
}

pub(crate) fn inspect_prefix(data: &[u8]) -> (Wire, bool, bool) {
    use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};

    #[derive(Default)]
    struct Header {
        fields: Map<String, Value>,
        submit: bool,
        pre_tool: bool,
    }
    impl<'de> Visitor<'de> for &mut Header {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a hook event")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            let mut seen_name = false;
            let mut ambiguous = false;
            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "hook_event_name" | "hookEventName" => {
                        ambiguous |= seen_name;
                        seen_name = true;
                        self.submit = false;
                        let name = map.next_value::<String>()?;
                        self.pre_tool |= name == "PreToolUse";
                        self.submit = !ambiguous
                            && matches!(name.as_str(), "UserPromptSubmit" | "PreInvocation");
                        self.fields.insert(key, Value::String(name));
                    }
                    "toolCall" => {
                        self.fields.insert(key, Value::Null);
                        ambiguous = true;
                        self.submit = false;
                        map.next_value::<IgnoredAny>()?;
                    }
                    "tool_name" | "tool_input" | "toolName" | "toolInput" => {
                        ambiguous = true;
                        self.submit = false;
                        map.next_value::<IgnoredAny>()?;
                    }
                    "conversationId" | "lastUserInput" => {
                        self.fields.insert(key, Value::Null);
                        map.next_value::<IgnoredAny>()?;
                    }
                    _ => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(())
        }
    }
    let mut header = Header::default();
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    // The rest of the object may be incomplete after an I/O error.
    let _ = serde_json::Deserializer::from_slice(data).deserialize_map(&mut header);
    (Wire::detect(&Value::Object(header.fields)), header.submit, header.pre_tool)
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

pub(crate) fn mcp_tool_id(tool: &str) -> Option<&str> {
    let (prefix, id) = tool.split_at_checked(4)?;
    prefix.eq_ignore_ascii_case("mcp_").then_some(id)
}

// A native MCP pair retains its exact eager spelling. Null marks a direct
// eager call whose tool_name already contains that spelling.
const NATIVE_EAGER_NAME: &str = "native_mcp_eager_name";

#[derive(Clone, Copy)]
enum McpSource<'a> {
    Flat,
    Direct,
    Pair(&'a str),
}

#[derive(Clone, Copy)]
pub(crate) struct ToolName<'a> {
    pub name: &'a str,
    source: McpSource<'a>,
}

impl<'a> ToolName<'a> {
    pub fn flat(name: &'a str) -> Self {
        Self {
            name,
            source: McpSource::Flat,
        }
    }

    pub fn from_event(event: &'a Value) -> Option<Self> {
        Some(Self {
            name: event.get("tool_name")?.as_str()?,
            source: match event.get(NATIVE_EAGER_NAME) {
                None => McpSource::Flat,
                Some(Value::Null) => McpSource::Direct,
                Some(eager) => McpSource::Pair(eager.as_str()?),
            },
        })
    }

    /// Native calls retain their exact eager name. Only a flattened
    /// mcp__server__tool can spend two extra characters on separators.
    pub fn within_limit(self, limit: usize) -> bool {
        let name = match self.source {
            McpSource::Pair(eager) => eager,
            McpSource::Direct | McpSource::Flat => self.name,
        };
        let len = name.chars().count();
        if len <= limit {
            return len != 0;
        }
        matches!(self.source, McpSource::Flat)
            && len - limit <= 2
            && mcp_tool_id(name)
                .and_then(|id| id.strip_prefix('_'))
                // Require a nonempty server and tool on either side of "__".
                .is_some_and(|pair| pair.as_bytes().windows(4).any(|w| &w[1..3] == b"__"))
    }

    pub fn matches(self, rule: &str) -> bool {
        match self.source {
            McpSource::Pair(eager) => {
                rule.eq_ignore_ascii_case(self.name) || rule.eq_ignore_ascii_case(eager)
            }
            McpSource::Direct | McpSource::Flat => {
                rule == self.name || mcp_tool_matches(rule, self)
            }
        }
    }
}

/// A flattened lazy name has no authoritative server boundary. Each "__"
/// may be the separator. Collapsing any pair within one run gives the same name.
fn mcp_tool_matches(rule: &str, tool: ToolName<'_>) -> bool {
    fn eager_mcp_tool(lazy: &str, eager: &str) -> bool {
        let Some(lazy) = lazy.strip_prefix('_') else {
            return false;
        };
        if lazy.len() != eager.len() + 1 {
            return false;
        }
        let eager = eager.as_bytes();
        lazy.match_indices("__").any(|(i, _)| {
            lazy.as_bytes()[..i].eq_ignore_ascii_case(&eager[..i])
                && lazy.as_bytes()[i + 1..].eq_ignore_ascii_case(&eager[i..])
        })
    }

    let (Some(a), Some(b)) = (mcp_tool_id(rule), mcp_tool_id(tool.name)) else {
        return false;
    };
    a.eq_ignore_ascii_case(b)
        || eager_mcp_tool(a, b)
        || matches!(tool.source, McpSource::Flat) && eager_mcp_tool(b, a)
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
            event.insert(
                NATIVE_EAGER_NAME.into(),
                Value::String(format!("mcp_{server}_{tool}")),
            );
            args = fields.remove("Arguments")?;
            args.as_object()?;
        }
        _ if mcp_tool_id(&name).is_some() => {
            event.insert(NATIVE_EAGER_NAME.into(), Value::Null);
        }
        _ => (),
    }
    event.insert("tool_name".into(), Value::String(name));
    event.insert("tool_input".into(), args);
    Some(())
}

/// Antigravity sends PreInvocation before every model call, including tool loops.
/// Reject ambiguous copies of a field, especially the idle and subagent guards.
pub(crate) fn normalize(mut payload: Value) -> Option<Value> {
    let event = payload.as_object_mut()?;
    let native_conversation = event.contains_key("conversationId");
    // Only the original host fields may establish derived identity.
    if event.contains_key(PROMPT_DIGEST) || event.contains_key(NATIVE_EAGER_NAME) {
        return None;
    }
    if native_conversation
        && event.get("hookEventName").and_then(Value::as_str)
            == Some(crate::registry::PRE_INVOCATION)
    {
        let digest = event
            .get("lastUserInput")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|text| crate::handoff_snapshot::sha256_hex(text.as_bytes()));
        event.insert(PROMPT_DIGEST.into(), Value::from(digest));
    }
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
    fn native_detection_uses_top_level_markers_on_error_paths() {
        let denied = json!({"hookSpecificOutput":{"permissionDecision":"deny"}});
        for (input, native) in [
            (
                r#"{"hookEventName":"PreToolUse","toolName":"Bash","toolInput":{}}"#,
                false,
            ),
            (
                r#"{"hookEventName":"PreToolUse","toolInput":{"toolCall":{}}}"#,
                false,
            ),
            (
                r#"{"conversationId":"id","hookEventName":"PreToolUse"}"#,
                true,
            ),
            (
                r#"{"hookEventName":"PreToolUse","lastUserInput":"text"}"#,
                true,
            ),
            (r#"{"toolCall":{}}"#, true),
        ] {
            let event: Value = serde_json::from_str(input).unwrap();
            let reply = prefix(input.as_bytes()).0.reply(denied.clone());
            assert_eq!(reply, Wire::detect(&event).reply(denied.clone()));
            assert_eq!(reply.get("decision").is_some(), native, "{input}");
        }
        let (wire, _) = prefix(br#"{"hookEventName":"PreToolUse","toolName":"Bash","toolInput":"#);
        assert_eq!(wire.reply(denied.clone()), denied);
    }

    #[test]
    fn native_decisions_keep_both_the_rule_and_warning() {
        for decision in ["ask", "deny"] {
            let reply = Wire::Tool.reply(json!({"hookSpecificOutput":{
                "permissionDecision":decision, "permissionDecisionReason":"rule",
                "additionalContext":"warning"
            }}));
            assert_eq!(reply, json!({"decision":decision,"reason":"rule\nwarning"}));
        }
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
    fn flat_mcp_names_try_every_separator_in_both_directions() {
        let lazy = "mcp__a__b__c";
        for eager in ["mcp_a__b_c", "MCP_A_B__C"] {
            assert!(ToolName::flat(eager).matches(lazy));
            assert!(ToolName::flat(lazy).matches(eager));
        }
        assert!(ToolName::flat("mcp_a___b_c").matches("mcp__a___b__c"));
        assert!(!ToolName::flat("mcp_a__b_d").matches(lazy));
        assert!(!ToolName::flat("mcp_a_b_c").matches(lazy));
    }

    #[test]
    fn native_mcp_calls_keep_the_supplied_server_boundary() {
        let mut event = json!({"hookEventName":"PreToolUse","toolCall":{
            "name":"call_mcp_tool","args":{"ServerName":"a__b","ToolName":"c","Arguments":{}}
        }});
        let normalized = normalize(event.clone()).unwrap();
        let tool = ToolName::from_event(&normalized).unwrap();
        assert!(tool.matches("mcp__a__b__c"));
        assert!(tool.matches("mcp_a__b_c"));
        assert!(!tool.matches("mcp_a_b__c"));
        let mut hook = crate::team_gate::HookSettings::defaults();
        hook.tools = vec![
            ("mcp_a_b__c".into(), "thread".into()),
            ("mcp_a__b_c".into(), "delegate".into()),
        ];
        assert_eq!(hook.kind_for(tool), Some("delegate"));
        event[NATIVE_EAGER_NAME] = json!("mcp_a_b__c");
        assert!(normalize(event).is_none());
    }

    #[test]
    fn mcp_guard_limit_counts_the_eager_spelling_for_all_call_forms() {
        check_mcp_guard_limit(&"s".repeat(48));
    }

    #[test]
    fn direct_eager_name_resembling_a_lazy_name_gets_no_extra_space() {
        // The eager prefix "mcp__a__b_" leaves exactly 90 characters for the tool.
        check_mcp_guard_limit("_a__b");
        let event = normalize(json!({"hookEventName":"PreToolUse",
            "toolCall":{"name":"mcp__a__b_c","args":{}}}))
        .unwrap();
        let direct = ToolName::from_event(&event).unwrap();
        assert!(direct.matches("mcp___a__b__c"));
        assert!(!direct.matches("mcp_a_b_c"));
    }

    fn check_mcp_guard_limit(server: &str) {
        use crate::guards::{config, envelope, evaluate, Failure, PATHS};

        let prefix = format!("mcp_{server}_");
        let eager = |len: usize| format!("{prefix}{}", "t".repeat(len - prefix.len()));
        let tools: Vec<_> = (98..=100).map(eager).collect();
        let cfg = config(
            &json!({"enabled":true,"modules":{"guard_paths":{
                "enabled":true,"on_error":"allow","rules":[{"id":"protected",
                    "tools":tools,"prefixes":["/private"]}]
            }}}),
            PATHS,
        )
        .unwrap();
        let args = json!({"file_path":"/private/notes"});
        for len in 98..=101 {
            let name = eager(len);
            let tool = &name[prefix.len()..];
            let lazy = format!("mcp__{server}__{tool}");
            let expected = if len <= 100 {
                Ok(envelope(PATHS, "deny", "protected", ""))
            } else {
                Err(Failure::Invalid)
            };
            for event in [
                json!({"hookEventName":"PreToolUse","toolCall":{"name":name,"args":args}}),
                json!({"hookEventName":"PreToolUse","toolCall":{"name":"call_mcp_tool",
                    "args":{"ServerName":server,"ToolName":tool,"Arguments":args}}}),
                json!({"hook_event_name":"PreToolUse","tool_name":lazy,"tool_input":args}),
            ] {
                let normalized = normalize(event).unwrap();
                assert_eq!(
                    evaluate(PATHS, &cfg, &normalized),
                    expected,
                    "length {len}: {normalized}"
                );
            }
        }
    }

    #[test]
    fn guard_limit_does_not_grant_separator_space_to_other_names() {
        for name in [
            "x".repeat(101),
            format!("mcp__{}", "a".repeat(96)),
            format!("mcp__{}__", "a".repeat(94)),
            format!("mcp____{}", "a".repeat(94)),
        ] {
            assert!(!ToolName::flat(&name).within_limit(100), "{name}");
        }
    }

    #[test]
    fn native_mcp_path_rules_cover_eager_and_lazy_calls_in_both_directions() {
        use crate::guards::{config, evaluate, PATHS};

        let args = json!({"file_path":"/workspace/private/notes"});
        let lazy = json!({"name":"call_mcp_tool","args":{
            "ServerName":"my-srv_v2.dev__lab","ToolName":"read_file","Arguments":args
        }});
        let eager = json!({"name":"mcp_my-srv_v2.dev__lab_read_file","args":args});
        for rule in [
            "mcp__My-Srv_v2.DEV__lab__read_file",
            "MCP_my-srv_v2.dev__lab_READ_FILE",
        ] {
            let cfg = config(
                &json!({"enabled":true,"modules":{"guard_paths":{"enabled":true,"rules":[{
                    "id":"protected","tools":[rule],"prefixes":["/workspace/private"]
                }]}}}),
                PATHS,
            )
            .unwrap();
            let decide = |call: &Value| {
                let (wire, event) =
                    decode(json!({"hookEventName":"PreToolUse","toolCall":call})).unwrap();
                let output = wire.line(evaluate(PATHS, &cfg, &event).unwrap());
                serde_json::from_str::<Value>(&output).unwrap()
            };
            for call in [&lazy, &eager] {
                let reply = decide(call);
                assert_eq!(reply["decision"], "deny", "{rule} {call}");
                assert!(reply["reason"].as_str().unwrap().contains("protected"));
            }
            if rule.starts_with("MCP_") {
                // Same flattened lazy string, but the actual server is different.
                let other_pair = json!({"name":"call_mcp_tool","args":{
                    "ServerName":"my-srv_v2.dev","ToolName":"lab__read_file","Arguments":args
                }});
                assert_eq!(decide(&other_pair)["decision"], "allow");
            }
            let other = json!({"name":"mcp_my-srv_v2.dev__lab_read_file_extra","args":args});
            assert_eq!(decide(&other)["decision"], "allow");
        }
    }

    #[test]
    fn rejects_ambiguous_native_arguments_and_prompt_fields() {
        let call = json!({"name":"run_command","args":{"CommandLine":"test","command":"other"}});
        assert!(normalize(json!({"hookEventName":"PreToolUse","toolCall":call})).is_none());
        for key in ["prompt", "user_prompt", PROMPT_DIGEST] {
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
        let mut native = expected.clone();
        native[PROMPT_DIGEST] = Value::Null;
        assert_eq!(normalize(event.clone()), Some(native));
        assert_eq!(normalize(expected.clone()), Some(expected.clone()));
        for key in expected.as_object().unwrap().keys() {
            let mut ambiguous = event.clone();
            ambiguous[key] = expected[key].clone();
            assert!(normalize(ambiguous).is_none(), "{key}");
        }
    }
}
