//! T3 keys are scoped to a single client session. A browser retry can arrive
//! after that session is gone, including after an Orbis restart. Record the
//! attempt before dispatch using the same journal as other daemon operations.
use super::{Delivery, DeliveryError, Path, Response, Value, error, json, json_response};
use crate::execution_journal::{Admission, Phase, Ticket, digest};

const SCOPE: &str = "t3-thread-send";

pub(super) fn once(
    state: Option<&Path>,
    target: &str,
    input: Vec<u8>,
    options: Delivery<'_>,
    attempt: impl FnOnce(Vec<u8>) -> Result<Value, DeliveryError>,
) -> Response {
    let unavailable = || error(503, "t3_send_journal_unavailable");
    let uncertain = || error(503, "t3_delivery_unconfirmed");
    let ticket = if let Some(id) = options.request_id {
        let Some(dir) = state else {
            return unavailable();
        };
        let Ok(root) = digest(&(SCOPE, id)) else {
            return unavailable();
        };
        // Only digests of the key and complete payload go to disk. A different
        // target, delivery mode or attachment list cannot inherit this receipt.
        let Ok(message) = std::str::from_utf8(&input) else {
            return error(400, "invalid_request");
        };
        let payload = (target, options.mode, message);
        let admission = if options.retry_only {
            // A reconnect must never start a fresh send. Missing includes an
            // expired receipt and a first request that never reached Orbis.
            match Ticket::prior_receipt(dir, SCOPE, id, &payload) {
                Ok(Some(receipt)) => Ok(receipt),
                Ok(None) => return error(409, "t3_receipt_missing"),
                Err(err) => Err(err),
            }
        } else {
            Ticket::begin_submitted(dir, SCOPE, id, &payload, &root, None)
        };
        match admission {
            Ok(Admission::New(ticket)) => Some(ticket),
            Ok(Admission::Replay(row))
                if row.phase == Phase::Confirmed && row.status == Some(200) =>
            {
                // The journal intentionally stores no message or upstream IDs.
                // Report acceptance without inferring the original queue state.
                return json_response(
                    200,
                    &json!({
                        "source":"t3","accepted":true,"delivery":"accepted",
                        "thread_id":target, "replayed":true
                    }),
                );
            }
            Ok(Admission::Replay(_)) => return uncertain(),
            Ok(Admission::Conflict) => return error(409, "t3_request_conflict"),
            Ok(Admission::Busy) | Err(_) => return unavailable(),
        }
    } else {
        None
    };
    match attempt(input) {
        Ok(receipt) => {
            if let Some(ticket) = ticket {
                // A failed settlement must never free the durable claim. The
                // direct response is still a positive acknowledgement from T3.
                let _ = ticket.confirm(200);
            }
            json_response(200, &receipt)
        }
        Err(DeliveryError::Unconfirmed) => {
            if let Some(ticket) = ticket {
                let _ = ticket.unknown();
            }
            uncertain()
        }
        Err(rejection) => {
            // Only known pre-submission errors and explicit refusals qualify.
            if let Some(ticket) = ticket
                && ticket.release().is_err()
            {
                return unavailable();
            }
            match rejection {
                DeliveryError::Unavailable => error(503, "t3_send_unavailable"),
                DeliveryError::RuntimeChanged => error(503, "t3_local_runtime_unavailable"),
                DeliveryError::Runtime | DeliveryError::Interaction => error(403, "t3_runtime_restricted"),
                DeliveryError::NotSendable => error(409, "t3_thread_not_sendable"),
                DeliveryError::Unconfirmed => unreachable!(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{storage::tests::TempDir, t3_chat::DeliveryMode};
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    fn options() -> Delivery<'static> {
        Delivery {
            port: 1,
            mode: DeliveryMode::Auto,
            request_id: Some("draft-example-key"),
            retry_only: false,
            recheck: None, waiting: false,
        }
    }
    fn sent(_: Vec<u8>) -> Result<Value, DeliveryError> {
        Ok(json!({"accepted":true,"source":"t3","delivery":"steered"}))
    }
    fn body(response: &Response) -> Value {
        serde_json::from_slice(&response.body).unwrap()
    }

    #[test]
    fn receipt_checks_never_resubmit_missing_or_expired_drafts() {
        let dir = TempDir::new("chat-send-retry-only");
        let state = Some(dir.path());
        let retry = || once(state, "thread", vec![], Delivery { retry_only: true, ..options() },
            |_| panic!("a status check must not send"));
        let missing = retry();
        assert_eq!(missing.status, 409);
        assert_eq!(body(&missing)["error"]["code"], "t3_receipt_missing");
        assert_eq!(once(state, "thread", vec![], options(), sent).status, 200);
        assert_eq!(body(&retry())["replayed"], true);
        crate::storage::remove_if_present(&dir.path().join("execution-journal.json")).unwrap();
        assert_eq!(retry().status, 409);
    }

    #[test]
    fn reopened_journal_remembers_delivery_without_recording_user_content() {
        let dir = TempDir::new("chat-send-journal");
        let state = Some(dir.path());
        let msg = b"example body for the transcript only".to_vec();
        let first = once(state, "target", msg.clone(), options(), sent);
        assert_eq!(body(&first)["delivery"], "steered");
        let replay = once(state, "target", msg.clone(), options(), |_| panic!());
        assert_eq!(body(&replay)["replayed"], true);
        assert_eq!(body(&replay)["delivery"], "accepted");
        assert_eq!(
            once(state, "other", msg.clone(), options(), |_| panic!()).status,
            409
        );
        assert_eq!(
            once(state, "target", vec![b'x'], options(), |_| panic!()).status,
            409
        );
        let queued = Delivery {
            mode: DeliveryMode::Queue,
            ..options()
        };
        assert_eq!(once(state, "target", msg, queued, |_| panic!()).status, 409);
        let raw = std::fs::read_to_string(dir.path().join("execution-journal.json")).unwrap();
        assert!(!raw.contains("example body"));
        assert!(!raw.contains("draft-example-key"));
    }

    #[test]
    fn lost_reply_is_not_reissued_even_after_client_reconnects() {
        let dir = TempDir::new("chat-send-uncertain");
        let state = Some(dir.path());
        let first = once(state, "thread", vec![], options(), |_| {
            Err(DeliveryError::Unconfirmed)
        });
        let second = once(state, "thread", vec![], options(), |_| panic!());
        assert_eq!(first.status, 503);
        assert_eq!(first.body, second.body);
        assert_eq!(
            once(None, "thread", vec![], options(), |_| panic!()).status,
            503
        );
    }

    #[test]
    fn busy_or_confirmed_duplicate_runs_only_one_attempt() {
        let dir = TempDir::new("chat-send-overlap");
        let calls = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(2));
        let statuses = std::thread::scope(|scope| {
            let send = || {
                start.wait();
                once(Some(dir.path()), "thread", vec![], options(), |input| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    sent(input)
                })
                .status
            };
            let other = scope.spawn(send);
            [send(), other.join().unwrap()]
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(statuses.contains(&200));
        assert!(statuses.iter().all(|s| matches!(s, 200 | 503)));
    }

    #[test]
    fn confirmed_refusal_releases_only_the_unsubmitted_request() {
        let dir = TempDir::new("chat-send-refused");
        let state = Some(dir.path());
        for (refusal, status) in [
            (DeliveryError::RuntimeChanged, 503),
            (DeliveryError::NotSendable, 409),
            (DeliveryError::Runtime, 403),
            (DeliveryError::Unavailable, 503),
        ] {
            let rejected = once(state, "thread", vec![], options(), |_| Err(refusal));
            assert_eq!(rejected.status, status);
        }
        assert_eq!(once(state, "thread", vec![], options(), sent).status, 200);
    }
}
