use super::*;

#[test]
fn refused_runtime_and_missing_cli_release_the_same_mailbox_id_for_retry() {
    let dir = crate::storage::tests::TempDir::new("cli-spawn-retry");
    let opts = Delivery {
        port: 123, mode: DeliveryMode::Queue, request_id: Some("mailbox-1"),
        recheck: None, waiting: false, retry_only: false,
    };
    let attempt = |available: bool| journal::once(
        Some(dir.path()), "target", b"text".to_vec(), opts, |input| {
            deliver_with("send", "target", input, opts, |_| Err(DeliveryError::Runtime), || Ok(()), |(), bytes| {
                if !available {
                    return run(&mut std::process::Command::new(dir.path().join("missing-cli")), bytes);
                }
                Ok(json!({"threadId":"target","runId":"run","messageId":"message",
                    "delivery":"queued","status":"queued"}).to_string().into_bytes())
            })
        },
    );
    let first = attempt(false);
    assert_eq!(first.status, 503);
    assert!(String::from_utf8_lossy(&first.body).contains("t3_send_unavailable"));
    assert_eq!(attempt(true).status, 200);
    assert!(String::from_utf8_lossy(&attempt(false).body).contains("replayed"));
}

#[test]
fn only_explicit_runtime_refusal_can_switch_to_queue() {
    for mode in [DeliveryMode::Auto, DeliveryMode::Queue, DeliveryMode::Steer] {
        let dir = crate::storage::tests::TempDir::new("cli-fallback");
        let opts = Delivery {
            port: 123,
            mode,
            request_id: Some("request"),
            recheck: None,
            waiting: false,
            retry_only: false,
        };
        let response = journal::once(
            Some(dir.path()),
            "target",
            b"text".to_vec(),
            opts,
            |input| {
                deliver_with(
                    "send",
                    "target",
                    input,
                    opts,
                    |_| Err(DeliveryError::Runtime),
                    || Ok(()),
                    |(), bytes| {
                        assert_ne!(mode, DeliveryMode::Steer);
                        assert_eq!(bytes, b"text");
                        Ok(
                            json!({"threadId":"target","runId":"run","messageId":"message",
                    "delivery":"queued","status":"queued"})
                            .to_string()
                            .into_bytes(),
                        )
                    },
                )
            },
        );
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        if mode == DeliveryMode::Steer {
            assert_eq!(response.status, 403);
            assert_eq!(body["error"]["code"], "t3_runtime_restricted");
        } else {
            assert_eq!(response.status, 200);
            assert_eq!(
                body,
                json!({"accepted":true,"source":"t3","thread_id":"target",
                "message_id":"message","run_id":"run","delivery":"queued","status":"queued"})
            );
        }
        for err in [
            DeliveryError::Unconfirmed,
            DeliveryError::Interaction,
            DeliveryError::RuntimeChanged,
        ] {
            assert!(
                deliver_with("send", "target", vec![], opts, |_| Err(err), || Ok(()), |(), _| panic!()).is_err()
            );
        }
    }
}

#[test]
fn cli_rejects_malformed_wrong_target_and_unexpected_answer() {
    for data in [
        json!({}),
        json!({"threadId":"other","runId":"r","messageId":"m","status":"running","delivery":"started"}),
        json!({"threadId":"target","requestId":"r","delivery":"answered"}),
    ] {
        assert!(mcp::cli_receipt(data.to_string().as_bytes(), "target", false).is_none());
    }
}

#[test]
fn active_question_is_not_masked_by_queued_or_resolved_work() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    assert!(super::active_question(&db, "one").is_err());
    db.execute_batch("
        CREATE TABLE orchestration_v2_projection_runs(thread_id,ordinal,status,completed_at);
        INSERT INTO orchestration_v2_projection_runs VALUES
            ('one',1,'waiting',NULL), ('one',2,'queued',NULL),
            ('two',1,'waiting',123), ('three',1,'running',NULL);
    ").unwrap();
    assert!(super::active_question(&db, "one").unwrap());
    assert!(!super::active_question(&db, "two").unwrap());
    assert!(!super::active_question(&db, "three").unwrap());
}
