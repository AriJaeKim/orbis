//! The account watch config submits one batch at a time while holding its lock.
//! Keep the last commit ID even after prompt acknowledgement and history eviction.
use super::*;

pub(super) const FILE: &str = "account-wake-events.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    pub last_batch: String,
    pub events: Vec<RetainedEvent>,
}

#[derive(Serialize)]
struct Pending<'a> {
    last_batch: &'a str,
    events: Vec<&'a RetainedEvent>,
}

pub(super) fn encode(state: &InboxState) -> std::io::Result<Vec<u8>> {
    let last_batch = state
        .last_account_batch
        .as_deref()
        .ok_or_else(|| crate::storage::invalid("missing account batch"))?;
    let events = state.events.iter().filter(|row| is_account(row)).collect();
    Ok(serde_json::to_vec(&Pending { last_batch, events })?)
}

pub(super) fn is_account(row: &RetainedEvent) -> bool {
    row.event.kind == KIND_ACCOUNT_WATCH_ITEM
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_payload(value: &Value) -> bool {
    value["source"] == "x_watch"
        && value["account"].as_str().is_some_and(|s| !s.is_empty())
        && value["id"].as_str().is_some_and(|s| !s.is_empty())
        && value["source_kind"].is_string()
        && value["title"].is_string()
        && (value["url"].is_null() || value["url"].is_string())
}

pub(super) fn valid_row(row: &RetainedEvent) -> bool {
    is_account(row) && valid_payload(&row.event.payload)
}

impl WakeInbox {
    /// A partial batch cannot be visible. The cursor may advance on a failed
    /// sidecar write, but the same batch ID remains safe to resubmit.
    pub(crate) fn push_account_batch(
        &self,
        id: &str,
        thread: &str,
        stamp: &str,
        items: Vec<Value>,
    ) -> bool {
        if self.disk.is_none()
            || !valid_id(id)
            || crate::threads::validate_id(thread).is_err()
            || items.is_empty()
            || !items.iter().all(valid_payload)
        {
            return false;
        }
        self.update(&mut self.lock_state(), |state| {
            if state.last_account_batch.as_deref() == Some(id) {
                return;
            }
            for payload in items {
                state.append(
                    thread,
                    KIND_ACCOUNT_WATCH_ITEM,
                    payload,
                    stamp.to_owned(),
                    Vec::new(),
                );
            }
            state.last_account_batch = Some(id.to_owned());
            state.trim_history();
        })
        .map_err(|e| eprintln!("account wake persistence failed: {e}"))
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn batch_over_history_limit_survives_restart_and_replay_after_eviction() {
        let tmp = TempDir::new("fw-account-pressure");
        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let id = crate::storage::nonce().unwrap();
        let submit = |inbox: &WakeInbox| {
            let items = (0..=MAX_INBOX_EVENTS)
                .map(|i| {
                    json!({
                        "account": "example", "source": "x_watch", "source_kind": "github_atom",
                        "id": i.to_string(), "title": "example", "url": null,
                    })
                })
                .collect();
            assert!(inbox.push_account_batch(&id, "thread", "2026-12-12T00:00:00Z", items));
        };
        submit(&inbox);
        let reopened = WakeInbox::open(tmp.path()).unwrap();
        let pending = reopened.pending_for_prompt("thread");
        let dropped = MAX_INBOX_EVENTS + 1 - durable::MAX_PENDING_ACCOUNT_EVENTS;
        assert_eq!(pending.len(), durable::MAX_PENDING_ACCOUNT_EVENTS);
        assert_eq!(pending[0].payload["id"], dropped.to_string());
        assert_eq!(reopened.poll(None, 0, 1).discarded_through, dropped as u64);
        reopened.mark_applied_to_prompt(&pending.iter().map(|e| e.sequence).collect());
        reopened
            .update(&mut reopened.lock_state(), |state| {
                for _ in 0..MAX_INBOX_EVENTS {
                    state.append("other", "transient", Value::Null, String::new(), Vec::new());
                }
                state.trim_history();
            })
            .unwrap();
        let restored = WakeInbox::open(tmp.path()).unwrap();
        assert!(restored.events_for("thread").is_empty());
        let cursor = restored.latest_sequence();
        submit(&restored);
        assert_eq!(restored.latest_sequence(), cursor);
        assert!(restored.pending_for_prompt("thread").is_empty());
    }

    #[test]
    fn unavailable_account_sidecar_does_not_block_completions() {
        let tmp = TempDir::new("fw-account-isolated");
        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let path = tmp.path().join(FILE);
        std::fs::File::create(&path).unwrap().set_len(32 * 1024 * 1024 + 1).unwrap();
        inbox.complete_delegate("parent", "run", json!({
            "run_id": "run", "parent_thread_id": "parent"
        }), "now".into()).unwrap();
        let reopened = WakeInbox::open(tmp.path()).unwrap();
        assert_eq!(reopened.pending_for_prompt("parent").len(), 1);
        assert_eq!(std::fs::metadata(path).unwrap().len(), 32 * 1024 * 1024 + 1);
    }

    #[test]
    fn open_peer_observes_new_and_acknowledged_account_alerts_without_reopen() {
        let tmp = TempDir::new("fw-account-peer-refresh");
        let writer = WakeInbox::open(tmp.path()).unwrap();
        let reader = WakeInbox::open(tmp.path()).unwrap();
        assert!(reader.pending_for_prompt("thread").is_empty());
        let id = crate::storage::nonce().unwrap();
        assert!(writer.push_account_batch(
            &id,
            "thread",
            "2026-12-12T00:00:00Z",
            vec![json!({
                "account": "example", "source": "x_watch", "source_kind": "github_atom",
                "id": "a1", "title": "new alert", "url": null,
            })],
        ));
        let seen = reader.pending_for_prompt("thread");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].payload["id"], "a1");
        writer.mark_applied_to_prompt(&seen.iter().map(|e| e.sequence).collect());
        assert!(reader.pending_for_prompt("thread").is_empty());
    }
}
