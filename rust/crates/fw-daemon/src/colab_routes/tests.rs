use super::*;
use crate::http::{BearerToken, LoopbackServer, Snapshot, route_with_colab};
use chrono::Utc;
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn test_token() -> BearerToken {
    BearerToken::new(TEST_TOKEN).expect("valid test token")
}

fn empty_snap() -> (Value, Value) {
    (json!({}), json!({}))
}

fn req_bytes(method: &str, path: &str, auth: Option<&str>, body: &str) -> Vec<u8> {
    let mut s = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    if let Some(a) = auth {
        s.push_str(&format!("Authorization: {a}\r\n"));
    }
    if matches!(method, "POST" | "PUT" | "PATCH") || !body.is_empty() {
        s.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    s.push_str("\r\n");
    s.push_str(body);
    s.into_bytes()
}

fn parse_body(resp: &Response) -> Value {
    serde_json::from_slice(&resp.body).expect("response body is JSON")
}

fn header_value<'a>(resp: &'a Response, name: &str) -> Option<&'a str> {
    resp.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

struct MockColabController {
    dir: Option<crate::storage::tests::TempDir>,
    state: Mutex<ColabStatus>,
    start_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    last_start_req: Mutex<Option<ColabStartRequest>>,
    fail_status: Mutex<Option<ColabError>>,
    fail_start: Mutex<Option<ColabError>>,
}

impl MockColabController {
    fn new(initial: ColabStatus) -> Arc<Self> {
        Arc::new(Self {
            dir: Some(crate::storage::tests::TempDir::new("colab-controller")),
            state: Mutex::new(initial),
            start_calls: AtomicUsize::new(0),
            stop_calls: AtomicUsize::new(0),
            last_start_req: Mutex::new(None),
            fail_status: Mutex::new(None),
            fail_start: Mutex::new(None),
        })
    }

    fn stopped_with_headroom() -> Arc<Self> {
        Self::new(ColabStatus {
            fleet: None,
            status: ColabRuntimeState::Stopped,
            gpu_tier: Some(GpuTier::T4),
            model: Some("qwen3-32b".into()),
            settled_cu: Some(12.5),
            daily_settled_cu: Some(12.5),
            cap_cu: Some(50.0),
            daily_cu_cap: Some(25.0),
            idle_timeout_s: Some(1800),
            always_active: false,
            lock_held: false,
            per_runtime_cu_cap: None,
            last_error: None,
        })
    }
}

impl ColabController for MockColabController {
    fn state_dir(&self) -> Option<&Path> {
        self.dir.as_ref().map(|dir| dir.path())
    }

    fn status(&self) -> Result<ColabStatus, ColabError> {
        if let Some(err) = self.fail_status.lock().unwrap().clone() {
            return Err(err);
        }
        Ok(self.state.lock().unwrap().clone())
    }

    fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
        self.start_calls.fetch_add(1, Ordering::SeqCst);
        *self.last_start_req.lock().unwrap() = Some(req.clone());
        if let Some(err) = self.fail_start.lock().unwrap().clone() {
            return Err(err);
        }
        let mut st = self.state.lock().unwrap();
        st.status = ColabRuntimeState::Starting;
        if let Some(tier) = req.tier {
            st.gpu_tier = Some(tier);
        }
        Ok(st.clone())
    }

    fn stop(&self) -> Result<ColabStatus, ColabError> {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap();
        st.status = ColabRuntimeState::Stopped;
        Ok(st.clone())
    }

    fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
        let mut st = self.state.lock().unwrap();
        if let Some(always_active) = req.always_active {
            st.always_active = always_active;
        }
        if let Some(daily_cu_cap) = req.daily_cu_cap {
            st.daily_cu_cap = Some(daily_cu_cap);
        }
        Ok(st.clone())
    }
}

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(predicate(), "condition was not met before timeout");
}

#[test]
fn estop_missing_controller_directory_refuses_start() {
    let mut mock = MockColabController::stopped_with_headroom();
    Arc::get_mut(&mut mock).unwrap().dir = None;
    let ctrl: Arc<dyn ColabController> = mock.clone();
    let raw = req_bytes("POST", COLAB_START_PATH, Some(&format!("Bearer {TEST_TOKEN}")), "{}");
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let response = route_with_colab(&raw, &snap, Some(&ctrl), Some(&test_token()), Utc::now());
    assert_eq!(response.status, 503);
    assert_eq!(parse_body(&response)["error"]["code"], "estop_unavailable");
    assert_eq!(mock.start_calls.load(Ordering::SeqCst), 0);
}

mod background;
mod fleet;
mod lifecycle;
mod local;
mod settings_and_transport;
