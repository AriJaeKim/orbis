use fw_core::trace_context::{Hop, Span, TraceContext, WorkerContext, current, records};

#[test]
fn trace_context_six_hops_link_across_wire_and_worker() {
    let seed = TraceContext::parse(&TraceContext::root().traceparent(), "vendor=x").unwrap();
    let id = seed.traceparent();
    let trace_id = u128::from_str_radix(&id[3..35], 16).unwrap();
    let mut previous = u64::from_str_radix(&id[36..52], 16).unwrap();
    let hops = [
        Hop::Cli,
        Hop::Daemon,
        Hop::Peer,
        Hop::Delegate,
        Hop::Mcp,
        Hop::Hook,
    ];
    let mut wire = seed.headers();
    for hop in hops {
        let parent = TraceContext::from_headers(wire.as_bytes()).unwrap();
        wire = std::thread::spawn(move || {
            let _scope = WorkerContext::enter(Some(parent.clone()));
            let headers = {
                let span = Span::outbound(hop);
                assert_eq!(span.context().tracestate(), "vendor=x");
                span.context().headers()
            };
            assert_eq!(current(), Some(parent));
            headers
        })
        .join()
        .unwrap();
    }
    let chain: Vec<_> = records()
        .into_iter()
        .filter(|r| r.trace_id == trace_id)
        .collect();
    assert_eq!(chain.len(), hops.len());
    for (hop, record) in hops.into_iter().zip(chain) {
        assert_eq!(record.hop, hop);
        assert_eq!(record.parent_span_id, Some(previous));
        assert_ne!(record.span_id, previous);
        assert_eq!(record.status, "ok");
        previous = record.span_id;
    }
    assert_eq!(
        &TraceContext::from_headers(wire.as_bytes())
            .unwrap()
            .traceparent()[36..52],
        format!("{previous:016x}")
    );
}
