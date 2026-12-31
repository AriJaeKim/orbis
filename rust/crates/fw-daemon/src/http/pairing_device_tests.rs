use super::*;
use fw_contract::capabilities::TokenScope;

fn exchange(root: Option<&Path>, daemon: Option<&BearerToken>, headers: &str, body: &str) -> (u16, String) {
    let raw = request("POST", DEVICE, headers, body);
    code(&respond(&raw, &Caller { root, ..caller(Path::new(""), daemon) }))
}

#[test]
fn only_the_daemon_bearer_can_be_exchanged_for_a_device_key() {
    let root = temp_root("pairing-device-refusals");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let good = json!({ "client_id": "phone-0001", "name": "Phone" }).to_string();
    let owner = format!("{JSON}{}", bearer(DAEMON_TOKEN));
    let refused = |headers: &str, body: &str| exchange(Some(&root), Some(&daemon), headers, body);

    let (paired_token, _) = pair(&root, &daemon, true);
    let scoped = daemon.mint_scoped(&[TokenScope::UiRead], 60, NOW).unwrap();
    let cookie = format!("Cookie: {}={}\r\n", daemon.session_cookie(), daemon.legacy_browser_cookie());
    for headers in [String::new(), bearer(&"x".repeat(43)), bearer(&paired_token), bearer(&scoped), cookie] {
        assert_eq!(refused(&format!("{JSON}{headers}"), &good), (401, "unauthorized".into()), "{headers}");
    }
    // A web page cannot ask, even with the right bearer.
    assert_eq!(refused(&format!("{owner}{}", origin(APP)), &good), (403, "origin_mismatch".into()));

    for (body, expected) in [
        (json!({ "client_id": "short", "name": "Phone" }), "invalid_device"),
        (json!({ "client_id": "../../etc/x", "name": "Phone" }), "invalid_device"),
        (json!({ "client_id": "phone-0001", "name": " " }), "invalid_device"),
        (json!({ "client_id": "phone-0001", "name": "a\nb" }), "invalid_device"),
        (json!({ "client_id": "phone-0001", "name": "n".repeat(65) }), "invalid_device"),
        (json!({ "client_id": "phone-0001" }), "invalid_json"),
        (json!({ "client_id": "phone-0001", "name": "Phone", "admin": true }), "invalid_json"),
    ] {
        assert_eq!(refused(&owner, &body.to_string()), (400, expected.into()), "{body}");
    }
    assert_eq!(exchange(None, Some(&daemon), &owner, &good), (503, "pairing_remember_unavailable".into()));
    assert_eq!(exchange(Some(&root), None, &owner, &good), (409, "daemon_has_no_token".into()));
    let get = respond(&request("GET", DEVICE, &owner, ""), &caller(&root, Some(&daemon)));
    assert_eq!(get.status, 405);
    let listed = device_credentials::list(&root, daemon.environment, NOW).unwrap();
    assert!(listed.is_empty(), "no refusal creates a device");
}

#[test]
fn device_scope_is_bound_to_its_environment_and_the_list_is_capped() {
    let root = temp_root("pairing-device-cap");
    let daemon = BearerToken::new(DAEMON_TOKEN).unwrap();
    let owner = format!("{JSON}{}", bearer(DAEMON_TOKEN));
    let issue = |n: usize| {
        let body = json!({ "client_id": format!("phone-{n:04}"), "name": "Phone" }).to_string();
        respond(&request("POST", DEVICE, &owner, &body), &caller(&root, Some(&daemon)))
    };
    let first = issue(0);
    assert_eq!(first.status, 200);
    let key = value(&first)["token"].as_str().unwrap().to_owned();
    // A phone on the tailnet sends no Origin and is not on loopback.
    let raw = request("GET", "/v1/status", &bearer(&key), "");
    let scoped = scope_of(&root, &daemon, &raw, "100.64.0.7").unwrap().expect("device scope");
    let head = parse_head(&raw).unwrap();
    assert!(authorized(&head, &scoped, false) && !authorized(&head, &daemon, false));
    let staging = BearerToken { environment: fw_contract::environment::RuntimeEnvironment::Staging, ..daemon.clone() };
    assert!(scope_of(&root, &staging, &raw, "100.64.0.7").unwrap().is_none());

    for n in 1..device_credentials::MAX_DEVICES {
        assert_eq!(issue(n).status, 200);
    }
    assert_eq!(code(&issue(99)), (409, "too_many_devices".into()));
    assert_eq!(issue(0).status, 200, "a known phone can still renew its key");
}
