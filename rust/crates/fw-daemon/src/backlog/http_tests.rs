#[test]
fn backlog_http_lifecycle() {
    let dir = crate::storage::tests::temp_root("backlog-api");
    let store = FeatureRequestStore::new(&dir);
    let services = RouteServices {
        feature_requests: Some(&store),
        ..Default::default()
    };
    let st = status();
    let prov = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let call = |method: &str, path: &str, data: &str| {
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        );
        route_full(
            raw.as_bytes(),
            &snap,
            services,
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    let base = "/v1/backlog";
    let close = "/v1/backlog/BL-0001/close";
    let create = r#"{"repo":"org/fw","title":"urgent","priority":"P0","pr_number":14}"#;
    for _ in 0..2 {
        let response = call("POST", base, create);
        assert_eq!(response.status, 200);
        assert_eq!(body(&response)["id"], "BL-0001");
    }
    assert_eq!(
        call(
            "POST",
            "/v1/backlog",
            r#"{"project_id":"other","prompt":"idea"}"#
        )
        .status,
        200
    );
    let listed = call(
        "GET",
        "/v1/backlog?repo=Org%2FFW.git&status=todo&priority=P0",
        "",
    );
    assert_eq!(body(&listed)["counts"]["total"], 1);
    assert_eq!(body(&listed)["items"][0]["title"], "urgent");
    assert_eq!(call("GET", "/v1/backlog?status=bad", "").status, 400);
    let page = body(&call("GET", "/v1/backlog?limit=1&offset=1", ""));
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], "BL-0002");
    assert_eq!(page["counts"]["total"], 2);
    for query in [
        "limit=0",
        "limit=999999",
        "limit=1&limit=2",
        "offset=-1",
        "offset=bad",
    ] {
        assert_eq!(call("GET", &format!("{base}?{query}"), "").status, 400);
    }
    for cursor in [
        "", "bogus", "0.P1.1", "2.P0.1", "1.P9.1", "3.P1.1", "2.P1.0",
        "2.P1.-1", "2.P1.01", "2.P1.9223372036854775808", "2.P1.1.extra",
        "0.P0.1&offset=0", "0.P0.1&cursor=0.P0.1",
    ] {
        assert_eq!(call("GET", &format!("{base}?cursor={cursor}"), "").status, 400);
    }
    let summary = call("GET", "/v1/backlog/status-summary", "");
    assert_eq!(summary.status, 200);
    assert!(
        String::from_utf8(summary.body)
            .unwrap()
            .contains("P0 BL-0001")
    );
    assert_eq!(call("DELETE", base, "").status, 405);
    assert_eq!(call("GET", close, "").status, 405);
    for invalid in [
        "",
        r#"{"status":"done"}"#,
        r#"{"status":"done","receipt":{"kind":"merged_pr","at":"bad","reference":"fw#14","note":"merged"}}"#,
    ] {
        assert_eq!(call("POST", close, invalid).status, 400);
    }
    let approve = r#"{"id":"BL-0002","action":"approve"}"#;
    assert_eq!(call("POST", base, approve).status, 200);
    assert_eq!(call("POST", base, approve).status, 409);
    let active = body(&call("GET", "/v1/backlog?status=in_progress", ""));
    assert_eq!(active["items"][0]["id"], "BL-0002");
    let done = r#"{"status":"done","receipt":{"kind":"merged_pr","at":"2026-12-01T00:00:00Z","reference":"org/fw#14","note":"merged"}}"#;
    assert_eq!(call("POST", close, done).status, 200);
    assert_eq!(call("POST", close, done).status, 409);
    let history = body(&call("GET", "/v1/backlog?status=done", ""));
    assert_eq!(
        history["items"][0]["terminal_receipt_json"]["reference"],
        "org/fw#14"
    );

    let claim = "/v1/backlog/BL-0003/claim";
    let lease = |r: &Response| body(r)["lease_id"].clone();
    assert_eq!(call("POST", base, r#"{"repo":"org/fw","title":"leased","file_scope":["src"]}"#).status, 200);
    assert_eq!(call("GET", claim, "").status, 405);
    assert_eq!(call("POST", claim, r#"{"worker_id":"w","typo":1}"#).status, 400);
    let won = call("POST", claim, r#"{"host_id":"pc-a","worker_id":"w"}"#);
    assert_eq!(won.status, 200);
    let lost = call("POST", claim, r#"{"host_id":"pc-b","worker_id":"w"}"#);
    assert_eq!((lost.status, body(&lost)["claimed_by_host"].clone()), (409, json!("pc-a")));
    let listed = call("GET", "/v1/backlog?status=in_progress", "");
    let items = body(&listed)["items"].as_array().unwrap().clone();
    let leased = items.iter().find(|item| item["id"] == "BL-0003").unwrap();
    assert_eq!(leased["claim_owner_host"], "pc-a");
    assert!(!String::from_utf8(listed.body).unwrap().contains(lease(&won).as_str().unwrap()));
    // The queue controls cannot take a leased task from its holder.
    assert_eq!(call("POST", base, r#"{"id":"BL-0003","action":"approve"}"#).status, 409);
    assert_eq!(call("POST", "/v1/backlog/BL-0003/heartbeat", &json!({"lease_id": lease(&won)}).to_string()).status, 200);
    assert_eq!(call("POST", "/v1/backlog/BL-0003/release", r#"{"force":true}"#).status, 200);
    let next = call("POST", "/v1/backlog/claim-next", r#"{"host_id":"pc-b","worker_id":"w","project_id":"org/fw"}"#);
    assert_eq!(body(&next)["item"]["id"], "BL-0003");
    let split = r#"{"project_id":"org/fw","slice_id":"s","children":[{"title":"part","file_scope":["docs"]}]}"#;
    assert_eq!(body(&call("POST", "/v1/backlog/split-slice", split))["items"][0]["slice_id"], "s");
    let complete = json!({"lease_id": lease(&next), "pr_url": "https://example.com/pull/1"}).to_string();
    assert_eq!(body(&call("POST", "/v1/backlog/BL-0003/complete", &complete))["item"]["status"], "done");
    let claim_kind = r#"{"status":"done","receipt":{"kind":"completed_by_claim","at":"2026-12-01T00:00:00Z","reference":"x","note":"y"}}"#;
    assert_eq!(call("POST", "/v1/backlog/BL-0004/close", claim_kind).status, 400);

    for (title, priority, status) in [
        ("later", "P3", "todo"), ("orphan", "P3", "orphan_no_pr"),
        ("urgent", "P0", "todo"), ("second", "P1", "todo"),
    ] {
        let data = json!({"repo":"org/fw","title":title,"priority":priority,"status":status});
        assert_eq!(call("POST", base, &data.to_string()).status, 200);
    }
    for (limit, filter) in [(1, ""), (2, "&repo=org%2Ffw"), (1, "&status=todo")] {
        let expected = body(&call("GET", &format!("{base}?limit=100{filter}"), ""));
        let query = format!("limit={limit}{filter}");
        let mut url = format!("{base}?{query}");
        let mut seen = Vec::new();
        loop {
            let page = body(&call("GET", &url, ""));
            assert_eq!(page["counts"], expected["counts"]);
            seen.extend_from_slice(page["items"].as_array().unwrap());
            assert!(seen.len() <= expected["items"].as_array().unwrap().len());
            let Some(cursor) = page["next_cursor"].as_str() else {
                assert_eq!(page.get("next_cursor"), Some(&json!(null)));
                break;
            };
            assert!(!page["items"].as_array().unwrap().is_empty());
            url = format!("{base}?{query}&cursor={cursor}");
        }
        assert_eq!(json!(seen), expected["items"]);
    }
}

#[test]
fn backlog_http_intake_review_and_claim() {
    let dir = crate::storage::tests::TempDir::new("backlog-intake-api");
    let store = FeatureRequestStore::new(dir.path());
    let services = RouteServices { feature_requests: Some(&store), ..Default::default() };
    let st = status();
    let prov = providers();
    let snap = Snapshot { status: &st.into(), providers: &prov };
    let call = |method: &str, path: &str, data: &str| {
        let separator = if path.starts_with('?') { "" } else { "/" };
        let raw = format!(
            "{method} /v1/backlog{separator}{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        );
        route_full(raw.as_bytes(), &snap, services, Some(&bearer()), &T3QuotaConfig::default(), Utc::now())
    };
    let post = |path: &str, data: &str| call("POST", path, data);
    let p = r#"{"title":"Read docs","project":"Org/Fw","source":"online_research","tags":["docs"],"routine":true,"file_scope":["docs"],"description":"Check links"}"#;
    for bad in [r#"{"title":"a","source":"other"}"#,r#"{"title":"a"}"#,r#"{"title":"a","source":"manual","status":"todo"}"#] {
        assert_eq!(post("propose",bad).status,400);
    }
    let created = post("propose",p);
    assert_eq!(created.status,201);
    let result = body(&created);
    assert_eq!(result["deduped"],false);
    let item = &result["item"];
    assert_eq!(item["source"],"online_research");
    assert_eq!(item["status"],"proposed");
    assert_eq!(item["notes"],"Check links");
    assert_eq!(item["tags"],json!(["docs"]));
    assert_eq!(item["routine"],true);
    assert!(item["dedupe_key"].is_string());
    let duplicate = post("propose",p);
    assert_eq!(duplicate.status,200);
    assert_eq!(body(&duplicate)["existing_id"],"BL-0001");
    assert_eq!(post("propose",r#"{"title":"Other","source":"manual"}"#).status,201);
    let filtered = body(&call("GET","?status=proposed&source=online_research",""));
    assert_eq!(filtered["counts"]["total"],1);
    assert_eq!(filtered["items"],json!([item]));
    let close = r#"{"status":"done","receipt":{"kind":"merged_pr","at":"2026-12-01T00:00:00Z","reference":"org/fw#14","note":"merged"}}"#;
    assert_eq!(post("BL-0001/close", close).status, 409);
    let worker = r#"{"host_id":"pc","worker_id":"w"}"#;
    assert_eq!(post("claim-next",worker).status,404);
    assert_eq!(post("BL-0001/claim",worker).status,409);
    assert_eq!(post("BL-0001/promote",r#"{"priority":"bad"}"#).status,400);
    let promoted = post("BL-0001/promote",r#"{"priority":"P1"}"#);
    assert_eq!(promoted.status,200);
    assert_eq!(body(&promoted)["item"]["status"],"todo");
    assert_eq!(post("BL-0001/promote","").status,200);
    let claimed = body(&post("claim-next",worker));
    assert_eq!(claimed["item"]["id"],"BL-0001");
    assert_eq!(claimed["item"]["priority"],"P1");
    assert_eq!(post("BL-0001/promote","{}").status,409);
    let dismiss = "BL-0002/dismiss";
    assert_eq!(post(dismiss,"{}").status,400);
    assert_eq!(post(dismiss,r#"{"reason":" "}"#).status,400);
    let dropped = body(&post(dismiss,r#"{"reason":"obsolete"}"#));
    assert_eq!(dropped["item"]["status"],"dropped");
    assert_eq!(dropped["item"]["terminal_receipt_json"]["note"],"obsolete");
    assert_eq!(post("BL-0002/promote","{}").status,409);
}
