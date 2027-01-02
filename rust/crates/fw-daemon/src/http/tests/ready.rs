#[test]
fn ready_returns_200_for_fresh_snapshot() {
    for (stamp, age) in [
        ("2026-12-05T20:59:00+00:00", 60.0),
        ("2026-12-05T20:55:00Z", 300.0),
        ("2026-12-05T13:00:00-08:00", 0.0),
        ("2026-12-05T21:00:04.5+00:00", -4.5),
        (" 2026-12-05T20:59:30+00:00 ", 30.0),
    ] {
        let r = ready_at(&ready_status(json!(stamp)), &ready_get(""), Some(&bearer()));
        assert_eq!(r.status, 200, "{stamp}");
        assert!(r.to_bytes().starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(r.header("etag").is_none());
        assert_eq!(
            body(&r),
            json!({"schema_version": 1, "ready": true, "ready_reason": "ok",
                    "snapshot_age_s": age, "max_snapshot_age_s": READY_DEFAULT_MAX_AGE_S}),
            "{stamp}"
        );
    }
    // A custom limit, integer or float, applies and is reported.
    let st = ready_status(json!("2026-12-05T20:50:00+00:00"));
    for (q, max) in [
        ("?max_snapshot_age=600", 600.0),
        ("?max_snapshot_age=600.5", 600.5),
    ] {
        let r = ready_at(&st, &ready_get(q), Some(&bearer()));
        assert_eq!(r.status, 200, "{q}");
        assert_eq!(body(&r)["max_snapshot_age_s"], max);
    }
    // An empty query means the default.
    assert_eq!(ready_at(&st, &ready_get("?"), Some(&bearer())).status, 503);
}

#[test]
fn ready_returns_503_for_stale_snapshot_despite_fresh_heartbeat() {
    let st = ready_status(json!("2026-12-05T20:54:59+00:00"));
    let r = ready_at(&st, &ready_get(""), Some(&bearer()));
    assert_eq!(r.status, 503);
    assert!(
        r.to_bytes()
            .starts_with(b"HTTP/1.1 503 Service Unavailable\r\n")
    );
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(
        body(&r),
        json!({"schema_version": 1, "ready": false, "ready_reason": "snapshot_stale",
                "snapshot_age_s": 301.0, "max_snapshot_age_s": 300.0})
    );
    // A tighter limit makes a minute-old snapshot stale too.
    let st = ready_status(json!("2026-12-05T20:59:00+00:00"));
    let r = ready_at(&st, &ready_get("?max_snapshot_age=10"), Some(&bearer()));
    assert_eq!(
        (r.status, body(&r)["ready_reason"].clone()),
        (503, json!("snapshot_stale"))
    );
    assert_eq!(body(&r)["max_snapshot_age_s"], 10.0);
}

#[test]
fn ready_returns_503_for_missing_corrupt_naive_and_future_snapshots() {
    let cases = [
        (
            json!({"updated_at": NOW, "pid": 1}),
            "snapshot_at_missing",
            Value::Null,
        ),
        (
            ready_status(Value::Null),
            "snapshot_at_missing",
            Value::Null,
        ),
        (
            ready_status(json!(1_765_000_000)),
            "snapshot_at_missing",
            Value::Null,
        ),
        (ready_status(json!("")), "snapshot_at_invalid", Value::Null),
        (
            ready_status(json!("not a time")),
            "snapshot_at_invalid",
            Value::Null,
        ),
        (
            ready_status(json!("2026-12-05T20:59:00")),
            "snapshot_at_invalid",
            Value::Null,
        ),
        (
            ready_status(json!("2026-13-05T20:59:00Z")),
            "snapshot_at_invalid",
            Value::Null,
        ),
        (
            ready_status(json!("2026-12-05T21:00:05.001+00:00")),
            "snapshot_at_in_future",
            json!(-5.001),
        ),
        (
            ready_status(json!("2026-12-06T21:00:00+00:00")),
            "snapshot_at_in_future",
            json!(-86400.0),
        ),
        (json!(null), "status_missing_or_unreadable", Value::Null),
        (
            json!("corrupt"),
            "status_missing_or_unreadable",
            Value::Null,
        ),
        (json!([1, 2]), "status_missing_or_unreadable", Value::Null),
    ];
    for (st, reason, age) in cases {
        let r = ready_at(&st, &ready_get(""), Some(&bearer()));
        assert_eq!(r.status, 503, "{st}");
        assert_eq!(
            body(&r),
            json!({"schema_version": 1, "ready": false, "ready_reason": reason,
                    "snapshot_age_s": age, "max_snapshot_age_s": 300.0}),
            "{st}"
        );
    }
    // Exactly at the skew tolerance is still ready.
    let st = ready_status(json!("2026-12-05T21:00:05+00:00"));
    assert_eq!(ready_at(&st, &ready_get(""), Some(&bearer())).status, 200);
}

#[test]
fn ready_rejects_bad_max_snapshot_age_with_400() {
    let st = ready_status(json!("2026-12-05T20:59:00+00:00"));
    for (q, want) in [
        ("?max_snapshot_age=0", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=-5", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=-0", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=NaN", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=nan", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=inf", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=infinity", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=1e400", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=abc", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=5s", "invalid_max_snapshot_age"),
        ("?max_snapshot_age=%35", "invalid_max_snapshot_age"),
        (
            "?max_snapshot_age=10&max_snapshot_age=20",
            "duplicate_query_parameter",
        ),
        (
            "?max_snapshot_age=10&max_snapshot_age=10",
            "duplicate_query_parameter",
        ),
        ("?max_snapshot_age", "invalid_query"),
        ("?max_snapshot_age=10&", "invalid_query"),
        ("?&max_snapshot_age=10", "invalid_query"),
        ("?MAX_SNAPSHOT_AGE=10", "unknown_query_parameter"),
        ("?max_age=10", "unknown_query_parameter"),
        ("?max_snapshot_age=10&x=1", "unknown_query_parameter"),
    ] {
        let r = ready_at(&st, &ready_get(q), Some(&bearer()));
        assert_eq!(r.status, 400, "{q}");
        assert_eq!(code(&r), want, "{q}");
        assert_eq!(r.header("cache-control"), Some("no-store"));
        // The presented value is never echoed.
        let text = String::from_utf8_lossy(&r.body).into_owned();
        assert!(!text.contains("abc") && !text.contains("1e400"), "{q}");
    }
}

#[test]
fn ready_requires_bearer_before_anything_else() {
    let st = ready_status(json!("2026-12-05T20:59:00+00:00"));
    let mut flipped = TOKEN.to_owned().into_bytes();
    flipped[0] = b'f';
    let flipped = String::from_utf8(flipped).unwrap();
    for extra in [
        String::new(),
        auth(&format!("Bearer {flipped}")),
        auth(&format!("Basic {TOKEN}")),
        auth("Bearer"),
    ] {
        // Fresh, stale and bad-query requests all get the same fixed 401.
        for q in ["", "?max_snapshot_age=0", "?max_snapshot_age=1"] {
            let raw = get(&format!("/v1/ready{q}"), &extra);
            let r = ready_at(&st, &raw, Some(&bearer()));
            assert_unauthorized(&r, &format!("{extra:?} {q}"));
            let text = String::from_utf8_lossy(&r.to_bytes()).into_owned();
            assert!(!text.contains(TOKEN) && !text.contains(&flipped));
        }
    }
    // POST is refused by auth first, then by method once authenticated.
    let post = b"POST /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    assert_unauthorized(&ready_at(&st, post, Some(&bearer())), "POST");
    let post = format!(
        "POST /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
        auth(&format!("Bearer {TOKEN}"))
    );
    assert_eq!(ready_at(&st, post.as_bytes(), Some(&bearer())).status, 405);
    // HEAD keeps the status and drops the body.
    let head = format!(
        "HEAD /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
        auth(&format!("Bearer {TOKEN}"))
    );
    let r = ready_at(&st, head.as_bytes(), Some(&bearer()));
    assert_eq!(r.status, 200);
    assert!(r.body.is_empty());
    let stale = ready_status(json!("2026-12-05T20:00:00+00:00"));
    assert_eq!(
        ready_at(&stale, head.as_bytes(), Some(&bearer())).status,
        503
    );
}

#[test]
fn readiness_ignores_updated_at_entirely() {
    let now = at(NOW);
    // Only a fresh heartbeat: not ready.
    let (ready, reason, age) = readiness(&json!({"updated_at": NOW}), now, 300.0);
    assert_eq!((ready, reason, age), (false, "snapshot_at_missing", None));
    // Stale heartbeat, fresh snapshot: ready.
    let st = json!({"updated_at": "2020-01-01T00:00:00Z", "snapshot_at": NOW});
    assert_eq!(readiness(&st, now, 300.0), (true, "ok", Some(0.0)));
    // The wall-clock entry point serves the same route.
    let fresh = json!({"snapshot_at": Utc::now().to_rfc3339()});
    let p = providers();
    let snap = Snapshot {
        status: &fresh.into(),
        providers: &p,
    };
    assert_eq!(route(&get("/v1/ready", ""), &snap).status, 200);
}
