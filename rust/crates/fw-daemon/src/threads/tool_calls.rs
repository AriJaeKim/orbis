//! Tool-call identity kept with thread messages.
//!
//! Ids and names live in message `metadata`, never in new top-level fields or
//! roles: older binaries reject both when they load a thread. Commands, inputs
//! and outputs of a CLI's tools are never copied here.

use super::ThreadMessage;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Metadata key listing the tool calls of the turn a reply or note ended.
pub(crate) const TOOL_CALLS_META_KEY: &str = "tool_calls";
pub(crate) const MAX_TOOL_CALL_ID_LEN: usize = 128;
pub(crate) const MAX_TOOL_CALLS: usize = 64;
const MAX_TOOL_CALLS_BYTES: usize = 8 * 1024;

/// One tool call of a turn, together with whether its result arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// `ok` or `error` once the result arrived. `None` means it never did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// Ids are opaque provider tokens, so anything else is refused rather than stored.
pub(crate) fn valid_tool_call_id(id: &str) -> bool {
    (1..=MAX_TOOL_CALL_ID_LEN).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// Keep the newest calls that fit the storage bounds. `None` when there are none.
pub(crate) fn bounded_tool_calls(calls: &[ToolCallRecord]) -> Option<Value> {
    let mut start = calls.len().saturating_sub(MAX_TOOL_CALLS);
    loop {
        let kept = calls.get(start..).filter(|kept| !kept.is_empty())?;
        let value = serde_json::to_value(kept).ok()?;
        if value.to_string().len() <= MAX_TOOL_CALLS_BYTES {
            return Some(value);
        }
        start += 1;
    }
}

/// Add `calls` to a message's metadata unless that would exceed its size limit,
/// which would fail the save of the reply itself.
pub(crate) fn attach_tool_calls(metadata: &mut Map<String, Value>, calls: Option<&Value>) {
    let Some(calls) = calls else { return };
    metadata.insert(TOOL_CALLS_META_KEY.into(), calls.clone());
    if serde_json::to_vec(metadata).map_or(true, |v| v.len() > super::MAX_MESSAGE_METADATA_BYTES) {
        metadata.remove(TOOL_CALLS_META_KEY);
    }
}

impl ThreadMessage {
    pub(crate) fn awaiting_tool_result(&self) -> bool {
        matches!(
            self.finish_reason.as_deref(),
            Some("tool_calls" | "tool_use" | "function_call")
        ) || self.tool_calls().iter().any(|call| {
            !matches!(call.status.as_deref(), Some("ok" | "error"))
        })
    }

    fn meta_str(&self, key: &str) -> Option<&str> {
        self.metadata.as_ref()?.get(key)?.as_str()
    }

    /// Id of the call this stored tool output answers. `None` on messages saved without one.
    #[must_use]
    pub fn tool_call_id(&self) -> Option<&str> {
        self.meta_str("tool_call_id")
            .filter(|id| valid_tool_call_id(id))
    }

    /// Name of the tool that produced this stored output.
    #[must_use]
    pub fn tool_name(&self) -> Option<&str> {
        self.meta_str("tool")
    }

    /// Tool calls of the turn this reply or note ended. Empty on older messages,
    /// and entries that do not parse are skipped so they cannot break a load.
    #[must_use]
    pub fn tool_calls(&self) -> Vec<ToolCallRecord> {
        self.metadata
            .as_ref()
            .and_then(|m| m.get(TOOL_CALLS_META_KEY)?.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| ToolCallRecord::deserialize(v).ok())
            .filter(|call| valid_tool_call_id(&call.tool_call_id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        storage::tests::TempDir,
        threads::{NewMessage, NewThread, ThreadStore},
    };
    use serde_json::json;

    fn call(id: &str, status: Option<&str>) -> ToolCallRecord {
        ToolCallRecord {
            tool_call_id: id.into(),
            tool_name: Some("Bash".into()),
            status: status.map(Into::into),
        }
    }

    #[test]
    fn calls_survive_a_reload_and_legacy_lines_load_unchanged() {
        let dir = TempDir::new("tool-call-metadata");
        let now = chrono::Utc::now();
        let open = || ThreadStore::open(dir.path()).unwrap();
        open()
            .create_thread(
                NewThread {
                    id: Some("t".into()),
                    title: "Tools".into(),
                    provider: "codex".into(),
                    model: "m".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let log = dir.path().join("sessions/threads/t.messages.jsonl");
        let legacy = concat!(
            r#"{"id":"m1","role":"assistant","content":"old","created_at":"2026-12-07T00:00:00Z","kind":"tool_output","metadata":{"tool":"build"}}"#,
            "\n",
            r#"{"id":"m2","role":"user","content":"hi","created_at":"2026-12-07T00:00:00Z"}"#,
            "\n"
        );
        std::fs::write(&log, legacy).unwrap();

        let calls = [call("toolu_01", Some("ok")), call("item_1", None)];
        let mut metadata = Map::new();
        attach_tool_calls(&mut metadata, bounded_tool_calls(&calls).as_ref());
        let message = NewMessage {
            id: None,
            role: "assistant".into(),
            content: "done".into(),
            finish_reason: None,
            partial: false,
        };
        open()
            .append_message_with_metadata("t", message, Some(metadata.into()), now)
            .unwrap();

        let thread = open().get_thread("t").unwrap();
        for old in &thread.messages[..2] {
            assert_eq!(old.tool_call_id(), None);
            assert!(old.tool_calls().is_empty());
        }
        assert_eq!(thread.messages[0].tool_name(), Some("build"));
        assert_eq!(thread.messages[2].tool_calls(), calls);
        // Rows written before this field stay byte-identical.
        assert!(std::fs::read_to_string(&log).unwrap().starts_with(legacy));
    }

    #[test]
    fn malformed_entries_are_ignored() {
        let mut m: ThreadMessage = serde_json::from_value(json!({
            "id":"m", "role":"assistant", "content":"x", "created_at":"2026-12-07T00:00:00Z",
            "metadata":{"tool_call_id":"has space", "tool_calls":[
                1, {}, {"tool_call_id":""}, {"tool_call_id":"a\nb"},
                {"tool_call_id":"ok", "future":true}]}
        }))
        .unwrap();
        assert_eq!(m.tool_call_id(), None);
        assert_eq!(m.tool_calls().len(), 1);
        m.metadata = Some(json!({"tool_calls":"nope", "tool_call_id":7}));
        assert_eq!(m.tool_call_id(), None);
        assert!(m.tool_calls().is_empty());
    }

    #[test]
    fn storage_is_bounded_and_keeps_the_newest_calls() {
        assert_eq!(bounded_tool_calls(&[]), None);
        let many: Vec<_> = (0..200)
            .map(|i| call(&format!("item_{i}"), Some("ok")))
            .collect();
        let kept = bounded_tool_calls(&many).unwrap();
        assert_eq!(kept.as_array().unwrap().len(), MAX_TOOL_CALLS);
        assert_eq!(kept[MAX_TOOL_CALLS - 1]["tool_call_id"], "item_199");
        let long: Vec<_> = (100..200)
            .map(|i| call(&format!("{i}{}", "x".repeat(125)), None))
            .collect();
        let kept = bounded_tool_calls(&long).unwrap();
        assert!(kept.to_string().len() <= MAX_TOOL_CALLS_BYTES);
        assert!(
            kept.as_array().unwrap().last().unwrap()["tool_call_id"]
                .as_str()
                .unwrap()
                .starts_with("199")
        );

        // Metadata already near its limit keeps its own fields.
        let mut full = Map::new();
        full.insert(
            "usage".into(),
            json!("u".repeat(crate::threads::MAX_MESSAGE_METADATA_BYTES - 100)),
        );
        attach_tool_calls(&mut full, Some(&kept));
        assert_eq!(full.len(), 1);
    }
}
