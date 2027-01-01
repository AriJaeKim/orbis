use super::*;

const NOW: i64 = 1_700_000_000_000;
// Independently computed with Python hmac.digest for the raw body "{}".
const TAG: &str = "v1,XAnzWmPotZlGGTteDo8BpB3vJU3mVQ091iizSi3iTzM=";

fn headers() -> String {
    format!(
        "POST / HTTP/1.1\r\nWebhook-Id: msg_test\r\nwebhook-timestamp: 1700000000\r\nWebhook-Signature: v1,bad {TAG}\r\n\r\n"
    )
}

#[test]
fn raw_bytes_rotation_clock_boundaries_and_replay() {
    let seen = Mutex::new(DedupeStore::default());
    let raw = headers();
    let check = |body: &[u8], now| {
        receive("a", Some(&test_secret()), raw.as_bytes(), body, now, &seen).is_some()
    };
    assert!(!check(b"{ }", NOW));
    assert!(!check(b"{}", NOW - 301_000));
    assert!(!check(b"{}", NOW + 301_000));
    assert!(check(b"{}", NOW - 300_000));
    assert!(!check(b"{}", NOW));
    assert!(
        receive(
            "b",
            Some(&test_secret()),
            raw.as_bytes(),
            b"{}",
            NOW + 300_000,
            &seen
        )
        .is_some()
    );
}

#[test]
fn release_frees_only_the_released_delivery() {
    let seen = Mutex::new(DedupeStore::default());
    let raw = headers();
    let send = |schedule| {
        receive(
            schedule,
            Some(&test_secret()),
            raw.as_bytes(),
            b"{}",
            NOW,
            &seen,
        )
    };
    let first = send("a").expect("fresh");
    let _other = send("b").expect("fresh for another schedule");
    first.release_from(&seen);
    let _retry = send("a").expect("released ID is accepted again");
    assert!(send("a").is_none(), "the accepted retry blocks replays");
    assert!(send("b").is_none(), "other schedules keep their IDs");

    // An unsigned run has no ID to release.
    receive("a", None, b"", b"{}", NOW, &seen)
        .unwrap()
        .release_from(&seen);
    assert!(send("a").is_none());
}

#[test]
fn no_unsigned_downgrade_or_ambiguous_metadata() {
    let seen = Mutex::new(DedupeStore::default());
    let check = |secret: Option<&str>, raw: &str| {
        receive("a", secret, raw.as_bytes(), b"{}", NOW, &seen).is_some()
    };
    assert!(check(None, ""));
    assert!(!check(None, &headers()));
    for secret in [
        "",
        "whsec_AAAA",
        "whsec_*",
        &format!("whsec_{}", "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh4="),
    ] {
        assert!(!check(Some(secret), &headers()));
    }
    for raw in [
        String::new(),
        headers().replace(TAG, "v2,test"),
        headers().replace("msg_test", "msg_other"),
        headers().replace("1700000000", "1700000001"),
        headers().replace("1700000000", "18446744073709551615"),
        headers().replace("Webhook-Id:", "webhook-id: extra\r\nWebhook-Id:"),
        headers().replace("Webhook-Signature:", "Other:"),
        headers().replace("webhook-timestamp:", "Other:"),
    ] {
        assert!(!check(Some(&test_secret()), &raw));
    }
}

#[test]
fn outbound_headers_verify_on_exact_payload() {
    let key = Key::parse(&test_secret()).unwrap();
    let body = b"{\"event\":true}\n";
    let signed = key.sign(body).unwrap();
    let mut raw = String::from("POST / HTTP/1.1\r\n");
    for (name, value) in signed {
        assert!(!value.contains(&test_secret()));
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    assert!(
        receive(
            "a",
            Some(&test_secret()),
            raw.as_bytes(),
            body,
            chrono::Utc::now().timestamp_millis(),
            &Mutex::new(DedupeStore::default())
        )
        .is_some()
    );
}
