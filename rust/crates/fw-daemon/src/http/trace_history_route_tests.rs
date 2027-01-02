#[test]
fn trace_history_routes_read_delete_and_bound_stored_traces() {
    use crate::trace_history::{Timing, TraceHistory, TraceRecord};
    let dir = crate::storage::tests::TempDir::new("trace-routes");
    let choices = ModularChoicesStore::new(dir.path());
    let history = TraceHistory::shared(dir.path());
    for (thread, call) in [("thread a", "one"), ("thread-b", "two"), ("thread-b", "three")] {
        history.record(&TraceRecord {
            thread_id: Some(thread),
            run_id: "run",
            call_id: call,
            tool_name: Some("Bash"),
            state: "completed",
            output: Some("visible output"),
            finished: true,
            timing: Timing::Turn(None),
        });
    }
    let snapshot = Snapshot {
        status: &status().into(),
        providers: &json!({}),
    };
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |method: &str, path: &str, data: &[u8]| {
        let raw = if method == "GET" {
            get(path, &hdr)
        } else {
            json_request(method, path, &hdr, data)
        };
        route_full(
            &raw,
            &snapshot,
            RouteServices {
                modular_choices: Some(&choices),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    let read = |method: &str, path: &str, data: &[u8]| {
        let response = send(method, path, data);
        assert_eq!(response.status, 200, "{method} {path}: {:?}", body(&response));
        body(&response)
    };

    for path in ["/v1/traces", "/v1/traces/1", "/v1/traces/spans", "/v1/traces/policy"] {
        let raw = get(path, "");
        assert_eq!(route_with_auth(&raw, &snapshot, None).status, 401, "{path}");
        assert_eq!(send("PATCH", path, b"{}").status, 405, "{path}");
    }

    use fw_core::trace_context::{CAPACITY, Hop, Span};
    let span = Span::start(Hop::Daemon, None);
    let parent = span.context().traceparent();
    drop(span);
    let ring = read("GET", "/v1/traces/spans", b"");
    let rows = ring["records"].as_array().unwrap();
    assert_eq!(ring["retention"]["capacity"], CAPACITY);
    assert_eq!(ring["retention"]["retained_count"], rows.len());
    assert!(rows.iter().any(|row| row["trace_id"] == parent[3..35]
        && row["span_id"] == parent[36..52] && row["hop"] == "Daemon"));
    assert_eq!(send("DELETE", "/v1/traces/spans", b"").status, 405);
    assert_eq!(send("GET", "/v1/traces/spans?limit=1", b"").status, 400);

    let listed = read("GET", "/v1/traces?limit=2", b"");
    assert_eq!(listed["traces"].as_array().unwrap().len(), 2);
    assert_eq!(listed["next_before_id"], 2);
    assert!(!listed.to_string().contains("visible output"));
    let filtered = read("GET", "/v1/traces?thread_id=thread%20a", b"");
    assert_eq!(filtered["traces"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["next_before_id"], Value::Null);

    let page = read("GET", "/v1/traces/1?offset=8&limit=6", b"");
    assert_eq!(page["output_chunk"], "output");
    assert_eq!(page["has_more"], false);
    assert_eq!(send("GET", "/v1/traces/999", b"").status, 404);
    assert_eq!(send("GET", "/v1/traces/nope", b"").status, 404);
    assert_eq!(send("GET", "/v1/traces/1?offset=-1", b"").status, 400);

    // A mistyped or empty filter must not delete everything.
    for query in ["thread=thread-b", "thread_id="] {
        let path = format!("/v1/traces?{query}");
        assert_eq!(send("DELETE", &path, b"").status, 400, "{query}");
    }
    assert_eq!(read("DELETE", "/v1/traces?thread_id=thread%20a", b"")["deleted"], 1);

    let current = read("GET", "/v1/traces/policy", b"");
    assert_eq!(current["policy"]["retention_days"], 7);
    assert_eq!(send("PUT", "/v1/traces/policy", b"{\"enabled\":true}").status, 400);
    let tight = json!({"enabled": false, "retention_days": 3, "max_bytes": 0});
    let saved = read("PUT", "/v1/traces/policy", tight.to_string().as_bytes());
    assert_eq!(saved["policy"], tight);
    assert_eq!(saved["removed"], 2);
    assert_eq!(read("GET", "/v1/traces/policy", b"")["policy"], tight);
    // A new process reads the saved policy back.
    let reopened = TraceHistory::new(dir.path(), Default::default());
    assert_eq!(reopened.policy().retention_days, 3);
    assert!(!reopened.policy().enabled);

    assert_eq!(read("DELETE", "/v1/traces", b"")["deleted"], 0);
}
