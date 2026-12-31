use super::*;
use crate::storage::tests::TempDir;
use serde_json::json;

fn set_main(dir: &Path, main: Value) {
    let patch: crate::toggles::TogglePatch = serde_json::from_value(json!({"fleet_sharing": {"backlog_main": main}})).unwrap();
    ToggleStore::new(dir).apply_patch(&patch, 1).unwrap();
}
fn store_link(dir: &Path) {
    let link = json!([{"name": "main.example.org", "ip": "192.168.2.3", "port": 9, "session": null}]);
    crate::auth_store::peer_links::save(dir, link.to_string().as_bytes()).unwrap();
}
fn add(dir: &Path, repo: &str) -> String {
    let shared = Ledger::shared(dir).unwrap();
    let mut db = shared.lock().unwrap();
    db.upsert(&super::super::Entry { repo: repo.into(), title: "task".into(), ..Default::default() }).unwrap()
}
fn code(response: &Response) -> (u16, String) {
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    let error = &body["error"];
    (response.status, error.as_str().or_else(|| error["code"].as_str()).unwrap_or_default().to_owned())
}
fn post(dir: &Path, path: &str, body: Value) -> Response {
    let body = body.to_string();
    let raw = format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    respond(&crate::http::parse(raw.as_bytes()).unwrap(), dir)
}
fn claimed(dir: &Path) -> i64 {
    let shared = Ledger::shared(dir).unwrap();
    let db = shared.lock().unwrap();
    db.0.query_row("SELECT count(*) FROM backlog_items WHERE claim_lease_id IS NOT NULL", [], |r| r.get(0)).unwrap()
}

#[test]
fn only_a_certain_main_grants_leases() {
    let dir = TempDir::new("backlog-authority");
    let dir = dir.path();
    let id = add(dir, "fw");
    let claim = || post(dir, &format!("/v1/backlog/{id}/claim"), json!({"host_id": "pc-a", "worker_id": "w"}));
    let free = || post(dir, &format!("/v1/backlog/{id}/release"), json!({"force": true}));
    // A computer without links is its own Main.
    assert_eq!(resolve(dir), Ok(Authority::Main));
    assert_eq!(claim().status, 200);
    assert_eq!(free().status, 200);

    store_link(dir);
    assert_eq!(code(&claim()), (503, "main_not_configured".into()));
    // Refill keeps working on its own ledger until Main is chosen.
    assert!(!refill_held(dir));
    set_main(dir, json!("main.example.org"));
    assert_eq!(code(&claim()), (503, "main_unreachable".into()));
    assert!(forwards(&ToggleStore::new(dir)) && refill_held(dir));
    assert_eq!(claimed(dir), 0);

    set_main(dir, json!("local"));
    assert!(!forwards(&ToggleStore::new(dir)) && !refill_held(dir));
    assert_eq!(claim().status, 200);
    assert_eq!(code(&claim()), (409, "already_claimed".into()));

    set_main(dir, json!(null));
    assert_eq!(code(&claim()), (503, "main_not_configured".into()));
    std::fs::write(ToggleStore::new(dir).path(), b"{broken").unwrap();
    assert_eq!(code(&claim()), (503, "backlog_unavailable".into()));
    assert!(refill_held(dir));
}

#[test]
fn an_unreachable_main_is_never_replaced_by_the_local_ledger() {
    let dir = TempDir::new("backlog-forward");
    let dir = dir.path();
    let id = add(dir, "fw");
    let balancer = WorkloadBalancer::new(dir.to_owned());
    balancer.simulated_refused_link();
    set_main(dir, json!("linked.example.org"));
    let body = json!({"worker_id": "w"}).to_string();
    let raw = format!("POST /v1/backlog/{id}/claim HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    let head = crate::http::parse(raw.as_bytes()).unwrap();
    assert_eq!(code(&forward(&head, &balancer)), (503, "main_unreachable".into()));
    set_main(dir, json!("local"));
    assert_eq!(code(&forward(&head, &balancer)), (503, "main_changed".into()));
    assert_eq!(claimed(dir), 0);
}

#[test]
fn main_can_be_on_the_local_network() {
    let dir = TempDir::new("backlog-lan-main");
    let balancer = WorkloadBalancer::new(dir.path().to_owned());
    for (name, ip) in [("a.example.org", "192.168.2.3"), ("b.example.org", "10.0.0.1"), ("c.example.org", "100.64.0.1")] {
        balancer.simulated_named_link(name, ip);
        assert_eq!(balancer.backlog_main_link(name).unwrap().ip, ip);
    }
    assert!(balancer.backlog_main_link("unlinked.example.org").is_none());
}

#[test]
fn a_followers_emergency_stop_blocks_new_leases_before_asking_main() {
    let dir = TempDir::new("backlog-forward-estop");
    let dir = dir.path();
    let balancer = WorkloadBalancer::new(dir.to_owned());
    balancer.simulated_refused_link();
    set_main(dir, json!("linked.example.org"));
    crate::estop::engage(dir, None, Utc::now()).unwrap();
    let ask = |path: &str, body: Value| {
        let body = body.to_string();
        let raw = format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        code(&forward(&crate::http::parse(raw.as_bytes()).unwrap(), &balancer))
    };
    for path in ["/v1/backlog/BL-0001/claim", "/v1/backlog/claim-next"] {
        assert_eq!(ask(path, json!({"worker_id": "w"})), (503, crate::estop::BLOCKED.into()));
    }
    // Work that is already leased can still be renewed or handed back, so these reach the link.
    for op in ["heartbeat", "release", "complete"] {
        assert_eq!(ask(&format!("/v1/backlog/BL-0001/{op}"), json!({"lease_id": "x"})), (503, "main_unreachable".into()));
    }
}

#[test]
fn mains_answer_is_relayed_but_other_failures_are_unavailable() {
    let answer = |status: u16, body: Value| Some((status, body.to_string().into_bytes()));
    let lost = json!({"error": "already_claimed", "claimed_by_host": "pc-a"});
    let reply = relay(answer(409, lost.clone()));
    assert_eq!((reply.status, serde_json::from_slice::<Value>(&reply.body).unwrap()["claimed_by_host"].clone()), (409, json!("pc-a")));
    for (given, expected) in [
        (None, (503, "main_unreachable")),
        (Some((200, b"not json".to_vec())), (503, "main_unreachable")),
        (answer(302, json!({})), (503, "main_unreachable")),
        (answer(500, lost), (503, "main_unreachable")),
        (answer(401, json!({"error": {"code": "unauthorized"}})), (503, "main_denied")),
        (answer(403, json!({"error": {"code": "force_requires_main"}})), (403, "force_requires_main")),
        (answer(503, json!({"error": {"code": "not_main"}})), (503, "not_main")),
    ] {
        assert_eq!(code(&relay(given)), (expected.0, expected.1.to_owned()));
    }
}

#[test]
fn a_peer_reaches_only_main_and_its_shared_projects() {
    let dir = TempDir::new("backlog-receive");
    let dir = dir.path();
    let (private, shared) = (add(dir, "private"), add(dir, "books"));
    let store = ToggleStore::new(dir);
    let balancer = crate::failover_leases::tests::alone();
    let projects = [SharedProject { id: "lib".into(), name: "Library".into(), repo_tag: "books".into() }];
    let ask = |op: &str, id: &str, request: Value| {
        receive(&store, &balancer, "pc-b", &projects, json!({"op": op, "id": id, "request": request}).to_string().as_bytes())
    };
    let worker = || json!({"host_id": "pretend", "worker_id": "w"});
    assert_eq!(ask("claim", &private, worker()).status, 404);
    let won = ask("claim", &shared, worker());
    assert_eq!(won.status, 200);
    assert_eq!(serde_json::from_slice::<Value>(&won.body).unwrap()["claimed_by_host"], "pc-b");
    assert_eq!(code(&ask("release", &shared, json!({"force": true}))), (403, "force_requires_main".into()));
    assert_eq!(receive(&store, &balancer, "pc-b", &projects, b"{}").status, 400);
    set_main(dir, json!("main.example.org"));
    assert_eq!(code(&ask("claim", &shared, worker())), (503, "not_main".into()));
}

#[test]
fn an_emergency_stop_blocks_new_leases_only() {
    let dir = TempDir::new("backlog-estop");
    let dir = dir.path();
    let id = add(dir, "fw");
    let path = |op: &str| format!("/v1/backlog/{id}/{op}");
    assert_eq!(post(dir, &path("claim"), json!({"worker_id": "w"})).status, 200);
    crate::estop::engage(dir, None, Utc::now()).unwrap();
    assert_eq!(post(dir, "/v1/backlog/claim-next", json!({"worker_id": "w"})).status, 503);
    assert_eq!(post(dir, &path("release"), json!({"force": true})).status, 200);
}
