//! Publishes delegate lifecycle changes on the SSE bus so clients refresh
//! subagent cards on the event instead of waiting for the next poll.
//!
//! Events carry the run ID and state only. Summaries and output stay behind
//! the authenticated `/v1/delegates` reads.
#![forbid(unsafe_code)]

use crate::{
    http::Response,
    runner::{CompletionEvent, CompletionSink},
    sse::{EventBus, LiveEvent},
};
use serde_json::Value;

fn state_changed(task_id: &str, state: &str) -> LiveEvent {
    LiveEvent::DelegateStateChanged {
        task_id: task_id.to_owned(),
        state: state.to_owned(),
        summary: None,
    }
}

/// Forwards terminal delegate states (completed, failed, cancelled, blocked).
pub(crate) struct DelegateEventSink(EventBus);

impl DelegateEventSink {
    pub(crate) fn new(bus: EventBus) -> Self {
        Self(bus)
    }
}

impl CompletionSink for DelegateEventSink {
    fn emit(&self, event: CompletionEvent) {
        self.0.publish(state_changed(&event.run_id, event.state.as_str()));
    }
}

fn created(response: &Response) -> Option<LiveEvent> {
    if !(200..300).contains(&response.status) {
        return None;
    }
    let body = serde_json::from_slice::<Value>(&response.body).ok()?;
    let delegate = &body["delegate"];
    Some(state_changed(delegate["id"].as_str()?, delegate["state"].as_str()?))
}

/// Announce a delegate accepted by `POST /v1/delegates`. Rejections and
/// responses without a delegate record publish nothing.
pub(crate) fn publish_created(bus: &EventBus, response: &Response) {
    if let Some(event) = created(response) {
        bus.publish(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::DelegateState;
    use serde_json::json;

    fn response(status: u16, body: Value) -> Response {
        Response { status, headers: Vec::new(), body: serde_json::to_vec(&body).unwrap() }
    }

    #[test]
    fn accepted_delegates_and_terminal_states_reach_the_bus_without_summaries() {
        let bus = EventBus::default();
        let accepted = response(201, json!({"delegate": {"id": "run-1", "state": "starting"}}));
        assert_eq!(created(&accepted), Some(state_changed("run-1", "starting")));
        publish_created(&bus, &accepted);
        assert_eq!(bus.replay_len(), 1);
        DelegateEventSink::new(bus.clone()).emit(CompletionEvent {
            run_id: "run-1".into(),
            parent_thread_id: "parent".into(),
            provider: "codex".into(),
            model: "m".into(),
            state: DelegateState::Completed,
            summary: Some("private output".into()),
            emitted_at: "2026-12-18T00:00:00Z".into(),
            survivors: None,
        });
        assert_eq!(bus.replay_len(), 2);
        assert_eq!(
            state_changed("run-1", DelegateState::Completed.as_str()),
            LiveEvent::DelegateStateChanged {
                task_id: "run-1".into(),
                state: "completed".into(),
                summary: None,
            }
        );
    }

    #[test]
    fn rejected_or_recordless_responses_publish_nothing() {
        let bus = EventBus::default();
        publish_created(&bus, &response(429, json!({"delegate": {"id": "run-1", "state": "starting"}})));
        publish_created(&bus, &response(202, json!({"queued": true})));
        publish_created(&bus, &Response { status: 201, headers: Vec::new(), body: b"not json".to_vec() });
        assert_eq!(bus.replay_len(), 0);
    }
}
