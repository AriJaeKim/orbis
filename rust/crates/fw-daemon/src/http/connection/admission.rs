//! Applies the restart admission gate to HTTP requests.
#![forbid(unsafe_code)]

use super::super::*;
use crate::runtime::admission::{Draining, Permit, WorkKind};

/// Clients that honor `Retry-After` should not sleep through a cancelled drain.
const MAX_RETRY_AFTER_S: u64 = 30;

/// `None` means the request neither starts nor completes work.
fn work_kind(res: &Resource<'_>, method: &str) -> Option<WorkKind> {
    if matches!(method, "GET" | "HEAD" | "OPTIONS") {
        return None;
    }
    Some(match res {
        Resource::WebPrompt => WorkKind::Prompt,
        Resource::HarnessPrompt => WorkKind::Harness,
        Resource::Delegates => WorkKind::Delegate,
        Resource::DispatchT3 => WorkKind::Dispatch,
        Resource::CustomScriptRun(_) => WorkKind::Script,
        Resource::ScheduleRun(_) => WorkKind::Schedule,
        Resource::HookTimerRun(_) => WorkKind::HookTimer,
        Resource::CoachTick => WorkKind::Coach,
        // These wait for a person or another agent, and the client repeats them.
        Resource::SecretsRequest | Resource::WakePoll | Resource::UpdaterRestart(_) => {
            return None;
        }
        _ => WorkKind::Callback,
    })
}

fn refusal(draining: Draining) -> Response {
    let mut response = json_response(
        503,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": {"code": "daemon_draining"},
            "drain_remaining_ms": draining.remaining_ms,
        }),
    );
    let seconds = draining.remaining_ms.div_ceil(1000);
    response.headers.push((
        "Retry-After",
        seconds.clamp(1, MAX_RETRY_AFTER_S).to_string(),
    ));
    response
}

impl LoopbackServer {
    /// Admits a request. Requests that complete running work are counted, never refused.
    pub(super) fn admit(
        &self,
        res: &Resource<'_>,
        head: &Head<'_>,
    ) -> Result<Option<Permit>, Response> {
        let (Some(rw), Some(kind)) = (&self.rw_options, work_kind(res, head.method)) else {
            return Ok(None);
        };
        let gate = rw.restart.gate();
        if kind == WorkKind::Callback {
            return Ok(Some(gate.enter_accepted(kind)));
        }
        gate.try_enter(kind).map(Some).map_err(refusal)
    }

    /// Shared by the HTTP handlers and the daemon loop.
    pub(crate) fn restart_control(&self) -> Option<Arc<crate::runtime::restart::RestartControl>> {
        self.rw_options.as_ref().map(|rw| Arc::clone(&rw.restart))
    }

    /// Prompts, harness runs, and scripts (with peer dispatches) that are still running, for the drain census.
    pub(crate) fn running_work(&self) -> (Option<usize>, Option<usize>, Option<usize>) {
        (
            Some(self.active_web_prompts.load(Ordering::Acquire)),
            Some(self.harness.as_ref().map_or(0, |harness| harness.in_flight())),
            Some(
                self.active_script_runs.load(Ordering::Acquire)
                    + self.active_peer_dispatches.load(Ordering::Acquire),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requests_that_start_work_are_refusable() {
        for (res, kind) in [
            (Resource::WebPrompt, WorkKind::Prompt),
            (Resource::HarnessPrompt, WorkKind::Harness),
            (Resource::Delegates, WorkKind::Delegate),
            (Resource::DispatchT3, WorkKind::Dispatch),
            (Resource::CustomScriptRun("s"), WorkKind::Script),
            (Resource::ScheduleRun("s"), WorkKind::Schedule),
            (Resource::HookTimerRun("s"), WorkKind::HookTimer),
            (Resource::CoachTick, WorkKind::Coach),
            (Resource::Messages, WorkKind::Callback),
            (Resource::WakeDelivery, WorkKind::Callback),
            (Resource::ApprovalDecide("a"), WorkKind::Callback),
            (Resource::DelegateCancel("d"), WorkKind::Callback),
            (Resource::PromptSteer, WorkKind::Callback),
        ] {
            assert_eq!(work_kind(&res, "POST"), Some(kind));
            assert_eq!(work_kind(&res, "GET"), None);
        }
        assert_eq!(work_kind(&Resource::WakePoll, "POST"), None);
    }

    #[test]
    fn refusal_reports_the_remaining_drain_and_a_bounded_retry() {
        for (remaining_ms, retry) in [(0, "1"), (1_200, "2"), (900_000, "30")] {
            let response = refusal(Draining { remaining_ms });
            assert_eq!(response.status, 503);
            assert_eq!(response.header("Retry-After"), Some(retry));
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["error"]["code"], "daemon_draining");
            assert_eq!(body["drain_remaining_ms"], remaining_ms);
        }
    }
}
