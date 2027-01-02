// Owner device keys across daemon launches, through the real listener and descriptor.
use crate::api::{Api, adopt_previous_bearer};
use fw_contract::environment::RuntimeEnvironment;
use std::path::Path;
use fw_contract::{PAIRING_APPROVE, PAIRING_DEVICE, PAIRING_DISCONNECT, PAIRING_SESSIONS};

const DESCRIPTOR: &str = "local-api.json";

struct Launch {
    server: LoopbackServer,
    bearer: String,
    _api: Api,
}

/// Start a daemon's listeners on `dir`. A build without device keys skips the adoption.
fn launch(dir: &Path, has_device_keys: bool) -> Launch {
    if has_device_keys {
        adopt_previous_bearer(dir, DESCRIPTOR, RuntimeEnvironment::Production);
    }
    let (api, server, _) = Api::bind_with_listeners(dir, DESCRIPTOR, false, Some(0), None, || {}).unwrap();
    let descriptor: Value = serde_json::from_slice(&std::fs::read(dir.join(DESCRIPTOR)).unwrap()).unwrap();
    Launch {
        server: server.unwrap().with_rw_options(dir.to_owned(), dir.join("skills")),
        bearer: descriptor["token"].as_str().unwrap().to_owned(),
        _api: api,
    }
}

impl Launch {
    fn call(&self, method: &str, path: &str, token: &str, body: &str) -> (u16, Value) {
        let mut socket = TcpStream::connect(self.server.local_addr().unwrap()).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            socket,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len(),
        ).unwrap();
        let (status, providers) = (status(), providers());
        assert!(self.server.serve_one(&Snapshot { status: &status.into(), providers: &providers }).unwrap());
        let mut raw = String::new();
        socket.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    /// Status of an ordinary owner route for this token.
    fn reads(&self, token: &str) -> u16 {
        self.call("GET", "/v1/cores", token, "").0
    }

    fn exchange(&self, token: &str, client: &str) -> (u16, Value) {
        let body = json!({ "client_id": client, "name": "Phone" }).to_string();
        self.call("POST", PAIRING_DEVICE, token, &body)
    }

    fn disconnect(&self, token: &str, id: &str) -> (u16, Value) {
        self.call("POST", PAIRING_DISCONNECT, token, &json!({ "session_id": id }).to_string())
    }

    fn devices(&self, token: &str) -> Vec<Value> {
        let (status, body) = self.call("GET", PAIRING_SESSIONS, token, "");
        assert_eq!(status, 200, "{body}");
        body["devices"].as_array().unwrap().clone()
    }
}

#[test]
fn a_phone_paired_before_the_update_stays_paired_until_it_is_revoked() {
    let temp = crate::storage::tests::TempDir::new("device-restart-http");
    let dir = temp.path();
    let phone = launch(dir, false).bearer;

    let updated = launch(dir, true);
    assert_ne!(phone, updated.bearer, "the descriptor secret is still per launch");
    assert_eq!((updated.reads(&phone), updated.reads(&updated.bearer)), (200, 200));
    let (status, issued) = updated.exchange(&phone, "phone-0001");
    assert_eq!(status, 200, "{issued}");
    let key = issued["token"].as_str().unwrap().to_owned();
    let id = issued["device"]["device_id"].as_str().unwrap().to_owned();
    assert_eq!(updated.reads(&key), 200);
    let last_bearer = updated.bearer.clone();
    drop(updated);

    // The next update: no bearer of a launch with device keys outlives that launch.
    let next = launch(dir, true);
    assert_eq!((next.reads(&key), next.reads(&next.bearer), next.reads(&last_bearer)), (200, 200, 401));
    // Another phone paired before the first update can still exchange the old bearer.
    let (status, tablet) = next.exchange(&phone, "tablet-0001");
    assert_eq!(status, 200, "{tablet}");
    let tablet = tablet["token"].as_str().unwrap().to_owned();
    let mut fixed: Vec<_> = next.devices(&next.bearer).into_iter()
        .map(|d| (d["name"].as_str().unwrap().to_owned(), d["fixed_expiry"].as_bool().unwrap())).collect();
    fixed.sort();
    assert_eq!(fixed, [
        ("Phone".into(), false), ("Phone".into(), false), ("Phones paired before this update".into(), true),
    ]);

    assert_eq!(next.disconnect(&next.bearer, &id), (200, json!({ "disconnected": true })));
    let taken_over = next.devices(&next.bearer).into_iter()
        .find(|d| d["name"] == "Phones paired before this update").unwrap();
    let taken_over = taken_over["device_id"].as_str().unwrap();
    assert_eq!(next.disconnect(&next.bearer, taken_over).0, 200);
    assert_eq!((next.reads(&key), next.reads(&phone), next.reads(&tablet)), (401, 401, 200));
    drop(next);

    let last = launch(dir, true);
    assert_eq!((last.reads(&key), last.reads(&phone), last.reads(&tablet)), (401, 401, 200));
    assert_eq!(last.exchange(&phone, "phone-0001").0, 401);
}

#[test]
fn a_device_key_cannot_create_keys_approve_pairings_or_see_other_devices() {
    let temp = crate::storage::tests::TempDir::new("device-scope-http");
    let daemon = launch(temp.path(), true);
    let issue = |client: &str| {
        let (status, body) = daemon.exchange(&daemon.bearer, client);
        assert_eq!(status, 200, "{body}");
        let id = body["device"]["device_id"].as_str().unwrap().to_owned();
        (body["token"].as_str().unwrap().to_owned(), id)
    };
    let ((phone, phone_id), (tablet, tablet_id)) = (issue("phone-0001"), issue("tablet-0001"));

    let (status, body) = daemon.exchange(&phone, "another-0001");
    assert_eq!((status, &body["error"]["code"]), (403, &json!("pairing_scope")));
    let approve = json!({ "grant_id": "x" }).to_string();
    assert_eq!(daemon.call("POST", PAIRING_APPROVE, &phone, &approve).0, 401);
    let seen = daemon.devices(&phone);
    assert_eq!((seen.len(), &seen[0]["device_id"]), (1, &json!(phone_id)));
    assert_eq!(daemon.disconnect(&phone, &tablet_id).0, 403);

    // Pairing the same phone again replaces its key instead of adding a device.
    let (renewed, _) = issue("phone-0001");
    assert_eq!((daemon.reads(&phone), daemon.reads(&renewed)), (401, 200));
    assert_eq!(daemon.devices(&daemon.bearer).len(), 2);

    // Without an ID a device ends its own access.
    let (status, body) = daemon.call("POST", PAIRING_DISCONNECT, &tablet, "{}");
    assert_eq!((status, body), (200, json!({ "disconnected": true })));
    assert_eq!((daemon.reads(&tablet), daemon.reads(&renewed)), (401, 200));
}

#[test]
fn an_open_stream_ends_when_its_device_is_revoked() {
    use crate::auth_store::{StreamSession, device_credentials as devices};
    let temp = crate::storage::tests::TempDir::new("device-stream");
    let (dir, now) = (temp.path(), chrono::Utc::now().timestamp() as u64);
    let daemon = bearer();
    let env = daemon.environment;
    let devices::Issued::Granted(key, device) = devices::issue(dir, env, "phone-0001", "Phone", now).unwrap()
    else { panic!("device refused") };
    let caller = daemon.for_device(Some(dir), &key, now).unwrap();
    let open = || StreamSession::for_caller(dir, env, &caller.browser).unwrap();
    assert!(!open().revoked());
    assert!(devices::revoke(dir, env, &device.id, now).unwrap());
    assert!(open().revoked() && daemon.for_device(Some(dir), &key, now).is_none());
    assert!(StreamSession::for_caller(dir, env, &daemon.browser).is_none());
}
