use serde_json::{json, Value};

/// Antigravity uses camelCase and sends PreInvocation at the prompt boundary.
/// Reject ambiguous copies of a field, especially the idle and subagent guards.
pub(crate) fn normalize(mut payload: Value) -> Option<Value> {
    let event = payload.as_object_mut()?;
    for (host, native) in [
        ("hookEventName", "hook_event_name"),
        ("sessionId", "session_id"),
        ("conversationId", "conversation_id"),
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
        if let Some(value) = event.remove(host) {
            if event.insert(native.to_owned(), value).is_some() {
                return None;
            }
        }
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
