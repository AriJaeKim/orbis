use super::*;

const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

#[test]
fn trace_context_parent_matrix() {
    for flags in ["00", "01", "ff", "80"] {
        let parent = format!("{}{flags}", &VALID[..53]);
        assert_eq!(
            TraceContext::parse(&parent, "").unwrap().traceparent(),
            parent
        );
    }
    for bad in [
        VALID.to_uppercase(),
        VALID[1..].into(),
        format!("{VALID}0"),
        VALID.replacen("00", "ff", 1),
        VALID.replacen("00", "01", 1),
        VALID.replace(&VALID[3..35], &"0".repeat(32)),
        VALID.replace(&VALID[36..52], &"0".repeat(16)),
        VALID.replace('4', "g"),
        VALID.replace('4', "+"),
        VALID.replace('-', ":"),
        VALID.replace("01", "0A"),
        VALID.replace("01", "zz"),
        VALID.replace("4b", "\u{00e9}"),
    ] {
        assert!(TraceContext::parse(&bad, "a=b").is_none(), "{bad}");
    }
}

#[test]
fn trace_context_state_matrix() {
    assert_eq!(
        sanitize_state(" a = hi there , 9a@sys=x*/- \t").unwrap(),
        "a=hi there,9a@sys=x*/-"
    );
    let members = (0..32)
        .map(|i| format!("k{i}=x"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(sanitize_state(&members).is_some());
    assert!(sanitize_state(&format!("{members},extra=x")).is_none());
    let limit = format!("{}={}", "a".repeat(255), "v".repeat(256));
    assert!(sanitize_state(&limit).is_some());
    assert!(sanitize_state(&format!("a{limit}")).is_none());
    for bad in [
        "",
        "a=",
        "=a",
        "a=v,",
        "a=v,,b=x",
        "a=b,a=c",
        "A=b",
        "1a=x",
        "a@1=x",
        "a@@b=v",
        "a=b=c",
        "a=b\nx:y",
        "a=b\r\n",
        "a=b\tc",
        "a=\u{007f}",
        "a=\u{00e9}",
        &format!("a={}", "v".repeat(257)),
        &format!("{}=v", "a".repeat(257)),
        &format!("{}@sys=v", "a".repeat(242)),
        &format!("a@{}=v", "s".repeat(15)),
    ] {
        assert!(sanitize_state(bad).is_none(), "{bad}");
        assert_eq!(TraceContext::parse(VALID, bad).unwrap().tracestate(), "");
    }
}

#[test]
fn trace_context_headers_and_child() {
    let head = format!(
        "GET / HTTP/1.1\r\nTraceParent: {VALID}\r\nTracestate: a=b\r\ntracestate:c=d\r\n\r\ntraceparent: bad"
    );
    let p = TraceContext::from_headers(head.as_bytes()).unwrap();
    let c = p.child_span();
    assert_eq!(p.trace, c.trace);
    assert_ne!(p.span, c.span);
    assert_ne!(c.span, 0);
    assert_eq!(c.tracestate(), "a=b,c=d");
    assert_eq!(TraceContext::from_headers(c.headers().as_bytes()), Some(c));
    assert!(
        TraceContext::from_headers(format!("traceparent:{VALID}\n{head}").as_bytes()).is_none()
    );
    assert!(TraceContext::from_headers(b"tracestate:a=b").is_none());
}

#[test]
fn trace_context_burst_eviction() {
    let mut q = VecDeque::new();
    for id in 0..CAPACITY * 3 {
        append(
            &mut q,
            Record {
                finished_at: chrono::Utc::now(),
                trace_id: 1,
                span_id: id as u64,
                parent_span_id: None,
                hop: Hop::Hook,
                duration_ms: 0,
                status: "ok",
            },
        );
        assert!(q.len() <= CAPACITY);
    }
    assert_eq!(q.len(), CAPACITY);
    assert_eq!(q.front().unwrap().span_id, 2 * CAPACITY as u64);
    assert_eq!(q.back().unwrap().span_id, 3 * CAPACITY as u64 - 1);
}

#[test]
fn trace_context_disable_env_fallback_blocks_stale_env_but_keeps_active_parent() {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            ALLOW_ENV_FALLBACK.store(self.0, Ordering::Relaxed);
        }
    }
    let _reset = Reset(ALLOW_ENV_FALLBACK.load(Ordering::Relaxed));
    disable_env_fallback();
    assert!(!ALLOW_ENV_FALLBACK.load(Ordering::Relaxed));

    // Active thread-local context is still inherited when env fallback is disabled.
    let parent = TraceContext::parse(VALID, "a=b").unwrap();
    let _outer = Span::start(Hop::Hook, Some(parent.clone()));
    let inner = Span::outbound(Hop::Hook);
    assert_eq!(inner.context().trace, parent.trace);
    assert_ne!(inner.context().span, parent.span);
}
