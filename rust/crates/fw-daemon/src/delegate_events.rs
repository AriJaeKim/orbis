//! Publishes delegate lifecycle changes on the SSE bus so clients refresh
//! subagent cards on the event instead of waiting for the next poll.
//!
//! Events carry the run ID and state only. Summaries and output stay behind
//! the authenticated `/v1/delegates` reads. The same changes are kept in the
//! local trace history, which redacts before it writes.
#![forbid(unsafe_code)]

use crate::{
    sse::{EventBus, LiveEvent},
    trace_history::{Timing, TraceHistory, TraceRecord},
};
use fw_http_proto::Response;
use serde_json::Value;
use std::{path::Path, sync::Arc};

/// One history row per delegate run.
fn keep(
    history: &TraceHistory,
    parent: Option<&str>,
    run_id: &str,
    state: &str,
    output: Option<&str>,
) {
    history.record(&TraceRecord {
        thread_id: parent,
        run_id,
        call_id: "subagent",
        tool_name: Some("subagent"),
        state,
        output,
        finished: !matches!(state, "queued" | "starting" | "working"),
        timing: Timing::Wall,
    });
}

fn state_changed(task_id: &str, state: &str) -> LiveEvent {
    LiveEvent::DelegateStateChanged {
        task_id: task_id.to_owned(),
        state: state.to_owned(),
        summary: None,
    }
}

/// Forwards terminal delegate states (completed, failed, cancelled, blocked).
pub(crate) struct DelegateEventSink {
    bus: EventBus,
    history: Arc<TraceHistory>,
}

impl DelegateEventSink {
    pub(crate) fn new(bus: EventBus, state_dir: &Path) -> Self {
        Self {
            bus,
            history: TraceHistory::shared(state_dir),
        }
    }
}

impl DelegateEventSink {
    pub(crate) fn finished(&self, run_id: &str, parent: &str, state: &str, reply: Option<&str>) {
        self.bus.publish(state_changed(run_id, state));
        keep(&self.history, Some(parent), run_id, state, reply);
    }
}

/// The event for an accepted delegate, and its record.
fn created(response: &Response) -> Option<(LiveEvent, Value)> {
    if !(200..300).contains(&response.status) {
        return None;
    }
    let mut body = serde_json::from_slice::<Value>(&response.body).ok()?;
    let delegate = body["delegate"].take();
    let event = state_changed(delegate["id"].as_str()?, delegate["state"].as_str()?);
    Some((event, delegate))
}

/// Announce a delegate accepted by `POST /v1/delegates`. Rejections and
/// responses without a delegate record publish nothing.
pub(crate) fn publish_created(
    bus: &EventBus,
    history: Option<&Arc<TraceHistory>>,
    response: &Response,
) {
    let Some((event, delegate)) = created(response) else {
        return;
    };
    bus.publish(event);
    if let (Some(history), Some(id), Some(state)) =
        (history, delegate["id"].as_str(), delegate["state"].as_str())
    {
        keep(
            history,
            delegate["parent_thread_id"].as_str(),
            id,
            state,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{CompletionEvent, CompletionSink};
    use crate::threads::DelegateState;
    use serde_json::json;

    fn response(status: u16, body: Value) -> Response {
        Response {
            status,
            headers: Vec::new(),
            body: serde_json::to_vec(&body).unwrap(),
        }
    }

    #[test]
    fn accepted_delegates_and_terminal_states_reach_the_bus_without_summaries() {
        let bus = EventBus::default();
        let accepted = response(
            201,
            json!({"delegate": {"id": "run-1", "state": "starting"}}),
        );
        assert_eq!(
            created(&accepted).map(|(event, _)| event),
            Some(state_changed("run-1", "starting"))
        );
        publish_created(&bus, None, &accepted);
        assert_eq!(bus.replay_len(), 1);
        let state = crate::storage::tests::TempDir::new("delegate-events");
        DelegateEventSink::new(bus.clone(), state.path()).emit(CompletionEvent {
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
        publish_created(
            &bus,
            None,
            &response(
                429,
                json!({"delegate": {"id": "run-1", "state": "starting"}}),
            ),
        );
        publish_created(&bus, None, &response(202, json!({"queued": true})));
        publish_created(
            &bus,
            None,
            &Response {
                status: 201,
                headers: Vec::new(),
                body: b"not json".to_vec(),
            },
        );
        assert_eq!(bus.replay_len(), 0);
    }
}
