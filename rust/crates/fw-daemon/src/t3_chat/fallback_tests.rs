use super::*;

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
                    |bytes| {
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
                deliver_with("send", "target", vec![], opts, |_| Err(err), |_| panic!()).is_err()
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
