//! Applies the shared tool-call repair to one thread's history.
//!
//! Providers get text history without native tool messages, so calls and stubs
//! stay internal: only stored messages are returned. Without ids the history
//! comes back exactly as given.

use super::receipts;
use crate::threads::ThreadMessage;
use fw_core::tool_sequence_repair::{RepairStats, ToolPart, repair_tool_sequence};
use std::collections::HashSet;

enum Entry<'a> {
    Message(&'a ThreadMessage),
    Call(String),
    /// `None` is a result known only by its status, or a stub.
    Result(String, Option<&'a ThreadMessage>),
}

/// Repair `messages`, which start with `leading` bookmark or pinned messages
/// from before the clear boundary. Those are replayed as they are.
pub(super) fn repaired<'a>(
    messages: impl Iterator<Item = &'a ThreadMessage>,
    leading: usize,
) -> (Vec<&'a ThreadMessage>, RepairStats) {
    let mut entries = Vec::new();
    // Ids with a stored output in this turn. Some CLIs restart ids every turn.
    let mut stored: HashSet<&str> = HashSet::new();
    for (index, m) in messages.enumerate() {
        if index < leading || super::pinned(m) {
            entries.push(Entry::Message(m));
            continue;
        }
        if m.role == "user" {
            stored.clear();
        }
        if let Some(id) = m.tool_call_id().filter(|_| receipts::is_output(m)) {
            // A producer posts only the result, so its call is implied once.
            if stored.insert(id) {
                entries.push(Entry::Call(id.to_owned()));
            }
            entries.push(Entry::Result(id.to_owned(), Some(m)));
            continue;
        }
        for call in m.tool_calls() {
            if stored.contains(call.tool_call_id.as_str()) {
                continue;
            }
            entries.push(Entry::Call(call.tool_call_id.clone()));
            if call.status.is_some() {
                entries.push(Entry::Result(call.tool_call_id, None));
            }
        }
        entries.push(Entry::Message(m));
    }
    let (entries, stats) = repair_tool_sequence(
        entries,
        |entry| match entry {
            Entry::Message(_) => ToolPart::Other,
            Entry::Call(id) => ToolPart::Call(id),
            Entry::Result(id, _) => ToolPart::Result(id),
        },
        |call| match call {
            Entry::Call(id) | Entry::Result(id, _) => Entry::Result(id.clone(), None),
            Entry::Message(m) => Entry::Message(m),
        },
    );
    let kept = entries
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Message(m) | Entry::Result(_, Some(m)) => Some(m),
            Entry::Call(_) | Entry::Result(_, None) => None,
        })
        .collect();
    (kept, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn message(id: &str, role: &str, metadata: Value) -> ThreadMessage {
        let kind = metadata.get("tool").map(|_| "tool_output");
        serde_json::from_value(json!({
            "id":id, "role":role, "content":id, "created_at":"2026-12-07T00:00:00Z",
            "kind":kind, "metadata":metadata
        }))
        .unwrap()
    }
    fn output(id: &str, call: &str) -> ThreadMessage {
        message(
            id,
            "assistant",
            json!({"tool":"build", "tool_call_id":call}),
        )
    }
    fn ids(messages: &[ThreadMessage], leading: usize) -> (Vec<&str>, RepairStats) {
        let (kept, stats) = repaired(messages.iter(), leading);
        (kept.into_iter().map(|m| m.id.as_str()).collect(), stats)
    }

    #[test]
    fn legacy_and_clean_histories_are_unchanged() {
        let messages = [
            message("u1", "user", Value::Null),
            message("o1", "assistant", json!({"tool":"build"})),
            message("o2", "assistant", json!({"tool":"build"})),
            output("o3", "a"),
            // The reply lists the same call the producer stored, plus one of its own.
            message(
                "r1",
                "assistant",
                json!({"tool_calls":[
                {"tool_call_id":"a","status":"ok"}, {"tool_call_id":"b","status":"error"}]}),
            ),
            message("u2", "user", Value::Null),
            output("o4", "a"),
            message("r2", "assistant", Value::Null),
        ];
        let (kept, stats) = ids(&messages, 0);
        assert_eq!(kept, ["u1", "o1", "o2", "o3", "r1", "u2", "o4", "r2"]);
        assert!(stats.is_clean(), "{stats:?}");
    }

    #[test]
    fn a_repeated_output_in_one_turn_is_dropped() {
        let messages = [
            message("u1", "user", Value::Null),
            output("o1", "a"),
            output("o2", "a"),
            output("o3", "b"),
        ];
        let (kept, stats) = ids(&messages, 0);
        assert_eq!(kept, ["u1", "o1", "o3"]);
        assert_eq!(
            (
                stats.orphans_removed,
                stats.dangling_stubbed,
                stats.reordered
            ),
            (1, 0, 0)
        );
    }

    #[test]
    fn an_interrupted_call_is_counted_without_adding_a_message() {
        let messages = [
            message("u1", "user", Value::Null),
            message(
                "stop",
                "system",
                json!({"tool_calls":[
                {"tool_call_id":"a","status":"ok"}, {"tool_call_id":"b"}]}),
            ),
            message("u2", "user", Value::Null),
        ];
        let (kept, stats) = ids(&messages, 0);
        assert_eq!(kept, ["u1", "stop", "u2"]);
        assert_eq!(
            (
                stats.orphans_removed,
                stats.dangling_stubbed,
                stats.reordered
            ),
            (0, 1, 0)
        );
    }

    #[test]
    fn protected_messages_are_never_dropped() {
        let mut pin = output("pin", "a");
        pin.metadata.as_mut().unwrap()["pinned"] = json!(true);
        let messages = [output("lead", "a"), output("o1", "a"), pin];
        let (kept, stats) = ids(&messages, 1);
        assert_eq!(kept, ["lead", "o1", "pin"]);
        assert!(stats.is_clean());
    }
}
