#[test]
fn analytics_routes_require_bearer_and_serve_scorecard_exports_and_digest() {
    let dir = crate::storage::tests::TempDir::new("analytics-http");
    let choices = ModularChoicesStore::new(dir.path());
    let (status, providers) = (status(), providers());
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let request = |path, header: &str| {
        route_with_modular_choices(&get(path, header), &snap, Some(&choices), Some(&bearer()), Utc::now())
    };
    let header = auth(&format!("Bearer {TOKEN}"));
    for (path, media) in [
        ("/v1/analytics/fleet-scorecard?window=7d&repo=acme%2Fwidgets", "application/json"),
        ("/v1/analytics/export?format=json&window=7d", "application/json"),
        ("/v1/analytics/export?format=csv&window=7d", "text/csv"),
        ("/v1/analytics/digest/weekly?end_day=20261226", "text/markdown"),
    ] {
        assert_unauthorized(&request(path, ""), path);
        assert_unauthorized(&request(path, &auth("Bearer invalid")), path);
        let result = request(path, &header);
        assert_eq!(result.status, 200, "{path}");
        assert!(result.header("Content-Type").unwrap().starts_with(media));
        match media {
            "text/csv" => assert!(result.body.starts_with(b"scope,group,window,start_day,")),
            "text/markdown" => assert!(result.body.starts_with(b"# Orbis Weekly Fleet Digest (JST)")),
            _ => assert_eq!(body(&result)["window"]["label"], "7d"),
        }
    }
    assert_eq!(request("/v1/analytics/export?format=html", &header).status, 400);
    assert_eq!(request("/v1/analytics/export?repo=a%26b", &header).status, 400);
}
