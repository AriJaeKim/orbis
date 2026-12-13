use super::*;

#[test]
fn delegate_reads_survive_newer_shared_toggles_but_creation_fails_closed() {
    let (root, svc, _) = session_harness();
    let store = ToggleStore::new(&root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &Snapshot {
                status: &status(),
                providers: &providers(),
            },
            RouteServices {
                sessions: Some(&svc),
                toggles: Some(&store),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let list = get("/v1/delegates", &hdr);
    let baseline = send(&list);
    assert_eq!(baseline.status, 200);
    assert_eq!(body(&baseline)["delegates"], json!([]));

    // A newer daemon sharing the directory wrote an additive setting.
    let mut state = serde_json::to_value(store.load().unwrap()).unwrap();
    state["future_setting"] = json!(true);
    let bytes = serde_json::to_vec(&state).unwrap();
    std::fs::write(store.path(), &bytes).unwrap();
    let read = send(&list);
    assert_eq!(read.status, 200);
    assert_eq!(read.body, baseline.body);
    let head = send(&json_request("HEAD", "/v1/delegates", &hdr, b""));
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    let create = send(&post("/v1/delegates", &hdr, b"{}"));
    assert_eq!(create.status, 503);
    assert_eq!(code(&create), "pacing_settings_unavailable");
    assert_eq!(std::fs::read(store.path()).unwrap(), bytes);
    let _ = std::fs::remove_dir_all(root);
}
