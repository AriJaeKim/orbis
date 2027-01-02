//! Re-delivery of open approval and secret requests over the event stream.
//!
//! Every connection starts with one `open_requests` frame and gets another when the set
//! changes, so a request raised while a client was away is never missed. The idea of
//! re-announcing open server requests to a reconnecting client is adapted from Hermes
//! Agent (`tui_gateway/server_requests.py`), <https://github.com/NousResearch/hermes-agent>.
//! Copyright (c) 2025 Nous Research. MIT License, see NOTICE.
//!
//! Frames carry references only. Clients read titles, labels and bindings from the
//! canonical `/v1` routes. Frames have no `id:`, so they never enter the replay ring and
//! never move a client's cursor.
//!
//! Lock order: hub, then store. Neither is taken while a bus or subscriber lock is held,
//! and no lock is held during a socket write.
use super::format_sse_frame;
use crate::{approval_inbox::ApprovalInboxStore, secrets_prompt::SecretPromptStore};
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError},
    time::{Duration, Instant},
};

/// `event:` name of the reference frame.
pub const OPEN_REQUESTS_EVENT: &str = "open_requests";
/// Cap on one encoded frame. With the replay ring it fits the desktop read buffer.
pub const OPEN_REQUESTS_MAX_BYTES: usize = 64 * 1024;
/// How often the stores are re-read while at least one stream is open.
pub const OPEN_REQUESTS_REFRESH: Duration = Duration::from_secs(2);

#[derive(Serialize)]
struct ApprovalRef {
    id: String,
    revision: String,
    requested_at_ms: i64,
}

#[derive(Serialize)]
struct SecretRef {
    request_id: String,
    created_at: String,
    expires_at: String,
}

#[derive(Serialize)]
struct Section<T> {
    status: &'static str,
    truncated: bool,
    items: Vec<T>,
}

impl<T> Section<T> {
    fn new(items: Option<Vec<T>>) -> Self {
        let status = if items.is_some() { "ok" } else { "unavailable" };
        Self { status, truncated: false, items: items.unwrap_or_default() }
    }
}

#[derive(Serialize)]
struct Payload {
    r#type: &'static str,
    approvals: Section<ApprovalRef>,
    secrets: Section<SecretRef>,
}

fn json_len(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

/// Drop the newest items until `total` fits. Returns the remaining total.
fn trim<T: Serialize>(section: &mut Section<T>, mut total: usize) -> usize {
    while total > OPEN_REQUESTS_MAX_BYTES && let Some(item) = section.items.pop() {
        // Each item but the first also costs a comma. Counting it is only a byte too strict.
        total -= json_len(&item);
        section.truncated = true;
    }
    total
}

fn encode(approvals: Option<Vec<ApprovalRef>>, secrets: Option<Vec<SecretRef>>) -> String {
    let mut payload = Payload {
        r#type: OPEN_REQUESTS_EVENT,
        approvals: Section::new(approvals),
        secrets: Section::new(secrets),
    };
    let overhead = format_sse_frame(None, Some(OPEN_REQUESTS_EVENT), "").len();
    let total = overhead + json_len(&payload);
    // A secret prompt blocks a waiting run, so approvals give way first.
    let total = trim(&mut payload.approvals, total);
    trim(&mut payload.secrets, total);
    let data = serde_json::to_string(&payload).expect("serializable open requests");
    format_sse_frame(None, Some(OPEN_REQUESTS_EVENT), &data)
}

#[derive(Default)]
struct HubState {
    refreshed_at: Option<Instant>,
    generation: u64,
    frame: Arc<str>,
}

/// Shared view of the open requests. One per server, so any number of streams costs one
/// read of the stores per [`OPEN_REQUESTS_REFRESH`].
pub(crate) struct OpenRequestHub {
    approvals: Option<ApprovalInboxStore>,
    secrets: Arc<SecretPromptStore>,
    state: Mutex<HubState>,
}

impl OpenRequestHub {
    pub(crate) fn new(state_dir: Option<PathBuf>, secrets: Arc<SecretPromptStore>) -> Self {
        Self {
            approvals: state_dir.map(ApprovalInboxStore::new),
            secrets,
            state: Mutex::default(),
        }
    }

    fn read(&self) -> String {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let approvals = self.approvals.as_ref().and_then(|store| store.list_pending_at(now_ms).ok());
        let approvals = approvals.map(|pending| {
            let mut refs: Vec<_> = pending.into_iter()
                .map(|r| ApprovalRef { id: r.id, revision: r.revision, requested_at_ms: r.requested_at_ms })
                .collect();
            refs.sort_by(|a, b| (a.requested_at_ms, &a.id).cmp(&(b.requested_at_ms, &b.id)));
            refs
        });
        let mut secrets: Vec<_> = self.secrets.list_pending().into_iter()
            .map(|m| SecretRef { request_id: m.request_id, created_at: m.created_at, expires_at: m.expires_at })
            .collect();
        // All timestamps are RFC 3339 in UTC, so text order is time order.
        secrets.sort_by(|a, b| (&a.created_at, &a.request_id).cmp(&(&b.created_at, &b.request_id)));
        encode(approvals, Some(secrets))
    }

    fn refresh(&self, state: &mut MutexGuard<'_, HubState>, now: Instant) {
        let frame = self.read();
        state.refreshed_at = Some(now);
        if *state.frame != *frame {
            state.frame = frame.into();
            state.generation += 1;
        }
    }
}

/// One connection's position in the hub's sequence of frames.
pub(crate) struct OpenRequestFeed {
    hub: Arc<OpenRequestHub>,
    sent: u64,
}

impl OpenRequestFeed {
    pub(crate) fn new(hub: Arc<OpenRequestHub>) -> Self {
        Self { hub, sent: 0 }
    }

    /// Current frame for a new connection, always read fresh and sent even when empty, so
    /// the client can drop requests that closed while it was away.
    pub(super) fn connect_frame(&mut self) -> Arc<str> {
        let mut state = self.hub.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.hub.refresh(&mut state, Instant::now());
        self.sent = state.generation;
        Arc::clone(&state.frame)
    }

    /// A frame this connection has not seen, if any. Never waits: when another stream is
    /// refreshing, the next pass picks the result up.
    pub(super) fn changed_frame(&mut self, now: Instant) -> Option<Arc<str>> {
        let mut state = match self.hub.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        if state.refreshed_at.is_none_or(|at| now.saturating_duration_since(at) >= OPEN_REQUESTS_REFRESH) {
            self.hub.refresh(&mut state, now);
        }
        if state.generation == self.sent {
            return None;
        }
        self.sent = state.generation;
        Some(Arc::clone(&state.frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_payload(frame: &str) -> serde_json::Value {
        let data = frame
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("SSE data line");
        serde_json::from_str(data).unwrap()
    }

    #[test]
    fn encode_marks_missing_approvals_unavailable_and_trims_approvals_before_secrets() {
        let frame = encode(None, Some(Vec::new()));
        assert!(frame.len() <= OPEN_REQUESTS_MAX_BYTES);
        assert!(!frame.contains("\nid: ") && !frame.starts_with("id: "));
        let payload = decode_payload(&frame);
        assert_eq!(payload["approvals"]["status"], "unavailable");
        assert_eq!(payload["secrets"]["status"], "ok");

        let approvals: Vec<ApprovalRef> = (0..180)
            .map(|i| ApprovalRef {
                id: format!("apr-{i:04}-{}", "x".repeat(400)),
                revision: "1".into(),
                requested_at_ms: i,
            })
            .collect();
        let secrets = vec![SecretRef {
            request_id: "sec-1".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            expires_at: "2026-12-01T00:05:00Z".into(),
        }];
        let trimmed = encode(Some(approvals), Some(secrets));
        assert!(trimmed.len() <= OPEN_REQUESTS_MAX_BYTES);
        let payload = decode_payload(&trimmed);
        assert_eq!(payload["approvals"]["truncated"], true);
        assert_eq!(payload["secrets"]["truncated"], false);
        assert_eq!(payload["secrets"]["items"].as_array().unwrap().len(), 1);

        let huge_secrets: Vec<SecretRef> = (0..120)
            .map(|i| SecretRef {
                request_id: format!("sec-{i:04}-{}", "y".repeat(600)),
                created_at: "2026-12-01T00:00:00Z".into(),
                expires_at: "2026-12-01T00:05:00Z".into(),
            })
            .collect();
        let trimmed_secrets = encode(Some(Vec::new()), Some(huge_secrets));
        assert!(trimmed_secrets.len() <= OPEN_REQUESTS_MAX_BYTES);
        let payload = decode_payload(&trimmed_secrets);
        assert_eq!(payload["secrets"]["truncated"], true);
    }

    #[test]
    fn open_request_feed_sends_initial_frame_and_suppresses_unchanged_refreshes() {
        let dir = crate::storage::tests::TempDir::new("open-req-feed");
        let file_as_dir = dir.path().join("not-a-dir");
        std::fs::write(&file_as_dir, b"x").unwrap();
        let secrets = Arc::new(SecretPromptStore::with_temp_dir(dir.path().to_path_buf()));
        let hub = Arc::new(OpenRequestHub::new(Some(file_as_dir), secrets));
        let mut feed = OpenRequestFeed::new(Arc::clone(&hub));

        let initial = feed.connect_frame();
        let payload = decode_payload(&initial);
        assert_eq!(payload["type"], OPEN_REQUESTS_EVENT);
        assert_eq!(payload["approvals"]["status"], "unavailable");

        let now = Instant::now();
        assert!(feed.changed_frame(now).is_none());
        assert!(feed.changed_frame(now + OPEN_REQUESTS_REFRESH).is_none());

        let mut second = OpenRequestFeed::new(hub);
        assert!(second.changed_frame(now).is_some());
        assert!(second.changed_frame(now + OPEN_REQUESTS_REFRESH).is_none());
    }
}
