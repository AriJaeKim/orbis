//! A signed run request whose ID must survive a refusal before anything is queued.
use super::*;
use crate::schedules::{MAX_RUN_HISTORY, ScheduleDispatcher};
use crate::webhooks::{Key, TEST_SIGNED_SCHEDULE, test_secret};

struct Done;

impl ScheduleDispatcher for Done {
    fn dispatch(&self, _run: &DueScheduleRun) -> Result<String, String> {
        Ok("done".into())
    }
}

fn error_code(response: &Response) -> String {
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    body["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn refused_webhook_delivery_can_be_retried_with_the_same_id() {
    let dir = crate::storage::tests::TempDir::new("schedule-webhook-retry");
    let access = ScheduleAccess::open_with_dispatcher(dir.path(), Box::new(Done));
    let service = access.service().unwrap();
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let record = service
        .store()
        .create(
            serde_json::from_value(json!({
                "name": "signed", "prompt": "run",
                "cadence": {"kind": "interval", "interval_secs": 3600}
            }))
            .unwrap(),
            now_ms,
        )
        .unwrap();
    TEST_SIGNED_SCHEDULE.set(Some(record.id.clone()));

    let mut raw = format!(
        "POST /v1/schedules/{}/run HTTP/1.1\r\nHost: localhost\r\n",
        record.id
    );
    for (name, value) in Key::parse(&test_secret()).unwrap().sign(b"").unwrap() {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    let deliver = || {
        let head = parse_head(raw.as_bytes()).unwrap();
        let run = Resource::ScheduleRun(&record.id);
        respond_schedules(run, &head, raw.as_bytes(), Some(&access), now)
    };
    let run_count = || service.store().get(&record.id).unwrap().unwrap().run_count as usize;

    for _ in 0..MAX_RUN_HISTORY {
        service.request_run(&record.id, now_ms).unwrap();
    }
    // Two refusals in a row: the first must not turn the second into a replay.
    for _ in 0..2 {
        let refused = deliver();
        assert_eq!(refused.status, 429);
        assert_eq!(error_code(&refused), "schedule_run_backlog_full");
    }
    assert_eq!(run_count(), MAX_RUN_HISTORY);

    service.tick(now_ms);
    assert_eq!(deliver().status, 202);
    assert_eq!(run_count(), MAX_RUN_HISTORY + 1);

    // The accepted delivery is still protected from replay.
    let replay = deliver();
    assert_eq!(replay.status, 403);
    assert_eq!(error_code(&replay), "webhook_verification_failed");
    assert_eq!(run_count(), MAX_RUN_HISTORY + 1);
    TEST_SIGNED_SCHEDULE.set(None);
}
