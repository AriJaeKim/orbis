//! Event replay (T1-T9) and open-request re-delivery (O1-O14) on `/v1/events/stream`.
use fw_auth::auth_store::{self, AuthResult, owner};
use fw_daemon::{
    approval_inbox::{
        APPROVAL_INBOX_FILE_NAME, ApprovalCategory, ApprovalInboxStore, ApprovalRisk,
        MAX_PENDING_APPROVALS, NewApproval,
    },
    http::{BearerToken, LoopbackServer, Snapshot},
    modular_choices::ModularChoicesStore,
    sse::{
        BusConfig, DEFAULT_REPLAY_CAPACITY, DEFAULT_REPLAY_MAX_BYTES, EventBus, EventSubscription,
        LastEventId, LiveEvent, OPEN_REQUESTS_MAX_BYTES, OPEN_REQUESTS_REFRESH, RecvOutcome,
        SSE_STREAM_PATH, SequencedEvent, StreamConfig, StreamExit, StreamResetReason,
        serve_sse_stream,
    },
    web_host_routes::WebHostConfig,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const EMPTY: &str = concat!(
    "event: open_requests\ndata: {\"type\":\"open_requests\",",
    "\"approvals\":{\"status\":\"ok\",\"truncated\":false,\"items\":[]},",
    "\"secrets\":{\"status\":\"ok\",\"truncated\":false,\"items\":[]}}\n\n",
);

/// Stands in for the operating system's owner check.
struct Person;
impl owner::OwnerVerifier for Person {
    fn confirm(&self, _: &owner::ConfirmRequest<'_>) -> Result<owner::VerifiedOwner, owner::ConfirmError> {
        Ok(owner::VerifiedOwner {
            principal: [7; auth_store::DIGEST_BYTES],
            username: "owner".into(),
            password: zeroize::Zeroizing::new("typed in the test dialog".into()),
        })
    }
}

struct Daemon {
    addr: SocketAddr,
    bus: EventBus,
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    pump: Option<thread::JoinHandle<()>>,
    owner: std::sync::OnceLock<String>,
}

impl Daemon {
    fn start(config: BusConfig) -> Self {
        Self::with_dir(config, |server, dir| {
            server.with_modular_choices(ModularChoicesStore::new(dir))
        })
    }

    fn with_dir(config: BusConfig, attach: fn(LoopbackServer, &Path) -> LoopbackServer) -> Self {
        Self::with_token(config, Some(BearerToken::new(TOKEN).unwrap()), attach)
    }

    fn with_token(
        config: BusConfig,
        token: Option<BearerToken>,
        attach: fn(LoopbackServer, &Path) -> LoopbackServer,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fw-sse-replay-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let bus = EventBus::with_config(config).unwrap();
        let stream = StreamConfig {
            heartbeat_interval: None,
            write_timeout: Duration::from_secs(2),
        };
        let server = LoopbackServer::bind_with_events(0, token, bus.clone(), stream).unwrap();
        let index = dir.join("index.html");
        fs::write(&index, "<!doctype html>").unwrap();
        let web = WebHostConfig::new().with_web_ui_index_path(index).with_core_dir(&dir);
        let server = attach(server.with_web_host(web), &dir);
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let pump = thread::spawn(move || {
            let empty = json!({});
            let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
            while !stopped.load(Ordering::Acquire) {
                if !server.serve_one(&snap).unwrap() {
                    thread::sleep(Duration::from_millis(2));
                }
            }
        });
        Self { addr, bus, dir, stop, pump: Some(pump), owner: Default::default() }
    }

    fn inbox(&self) -> ApprovalInboxStore {
        ApprovalInboxStore::new(&self.dir)
    }

    fn approve(&self, title: &str, now_ms: i64) -> String {
        let new = NewApproval {
            category: ApprovalCategory::PolicyChange,
            risk: ApprovalRisk::Low,
            title: title.into(),
            summary: "canary-summary".into(),
            requested_by: "canary-requester".into(),
        };
        self.inbox().enqueue_approval(new, now_ms).unwrap().id
    }

    fn send(&self, method: &str, target: &str, headers: &str, body: &str) -> (String, String) {
        self.send_as(&format!("Authorization: Bearer {TOKEN}\r\n"), method, target, headers, body)
    }

    /// The owner's headers. The first call turns login on.
    fn owner(&self) -> &str {
        self.owner.get_or_init(|| self.enroll())
    }

    fn enroll(&self) -> String {
        let (origin, environment) = (format!("http://{}", self.addr), Default::default());
        let gate = owner::LocalOwnerGate::new().unwrap();
        let code = gate.confirm_init(&Person, &self.dir, environment, &origin).unwrap();
        let (username, password) = ("owner", "typed in the test dialog");
        owner::init_confirmed(&gate, owner::InitBinding {
            root: &self.dir, environment, origin: &origin, username, password, confirmation_code: &code,
        })
        .unwrap();
        let now_s = now_ms() as u64 / 1_000;
        let granted = auth_store::login(&self.dir, environment, "127.0.0.1", now_s, username, password, false).unwrap();
        let AuthResult::Granted(session) = granted else { panic!("login refused") };
        format!("Cookie: fw_session={session}\r\nOrigin: {origin}\r\n")
    }

    fn send_as(&self, who: &str, method: &str, target: &str, headers: &str, body: &str) -> (String, String) {
        let mut stream = TcpStream::connect(self.addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            stream,
            "{method} {target} HTTP/1.1\r\nHost: {}\r\n{who}{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.addr,
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        (head.into(), body.into())
    }

    fn secret(&self, label: &str) -> String {
        // The daemon refuses a prompt that no owner could answer.
        self.owner();
        let body = json!({"label": label, "hint": "canary-hint", "delivery": "token", "wait": false});
        let (head, body) = self.send("POST", "/v1/secrets/request", "", &body.to_string());
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["claim"].as_str().unwrap().len(), 64);
        body["request_id"].as_str().unwrap().to_owned()
    }

    fn open(&self, query: &str, header: Option<&str>) -> Frames {
        let mut stream = TcpStream::connect(self.addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let header = header.map_or(String::new(), |id| format!("Last-Event-ID: {id}\r\n"));
        write!(
            stream,
            "GET {SSE_STREAM_PATH}{query} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n{header}\r\n"
        )
        .unwrap();
        let mut frames = Frames(BufReader::new(stream));
        let head = frames.until("\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert_eq!(frames.next(), "retry: 3000\n\n");
        frames
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.bus.close();
        self.stop.store(true, Ordering::Release);
        let joined = self.pump.take().unwrap().join();
        let _ = fs::remove_dir_all(&self.dir);
        if !thread::panicking() {
            joined.unwrap();
        }
    }
}

struct Frames(BufReader<TcpStream>);

impl Frames {
    /// Read through the first line equal to `end`. `None` on EOF or a read timeout.
    fn until(&mut self, end: &str) -> Option<String> {
        let mut text = String::new();
        loop {
            let start = text.len();
            match self.0.read_line(&mut text) {
                Ok(n) if n > 0 => {}
                _ => return None,
            }
            if &text[start..] == end {
                return Some(text);
            }
        }
    }

    fn next(&mut self) -> String {
        self.until("\n").expect("expected a frame")
    }

    fn open_requests(&mut self) -> Value {
        let frame = self.next();
        assert!(frame.starts_with("event: open_requests\ndata: "), "{frame}");
        data(&frame)
    }
}

fn data(frame: &str) -> Value {
    serde_json::from_str(frame.split_once("data: ").unwrap().1).unwrap()
}

fn ids(section: &Value, key: &str) -> Vec<String> {
    let items = section["items"].as_array().unwrap();
    items.iter().map(|item| item[key].as_str().unwrap().to_owned()).collect()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn ring(replay_capacity: usize, replay_max_bytes: usize) -> BusConfig {
    BusConfig { replay_capacity, replay_max_bytes, ..BusConfig::default() }
}

fn delegate(bus: &EventBus, task: &str) -> SequencedEvent {
    bus.publish(LiveEvent::DelegateStateChanged {
        task_id: task.into(),
        state: "working".into(),
        summary: None,
    })
}

fn reading(bus: &EventBus, updated_at: &str) -> SequencedEvent {
    bus.publish(LiveEvent::LocalReadingUpdated {
        snapshot: json!({"updated_at": updated_at}),
        updated_at: None,
    })
}

fn resume(bus: &EventBus, seq: u64) -> EventSubscription {
    bus.subscribe(Some(LastEventId::with_epoch(bus.epoch(), seq))).unwrap()
}

fn drain(sub: &mut EventSubscription) -> Vec<u64> {
    let mut seen = Vec::new();
    while let Some(RecvOutcome::Event(event)) = sub.try_recv() {
        seen.push(event.id);
    }
    seen
}

// ---- Replay ring and resume cursor ----

#[test]
fn t1_count_bound_resumes_at_the_eviction_edge_and_resets_below_it() {
    assert_eq!((DEFAULT_REPLAY_CAPACITY, DEFAULT_REPLAY_MAX_BYTES), (512, 384 * 1024));
    let bus = EventBus::with_config(ring(3, usize::MAX)).unwrap();
    for i in 1..=5 {
        delegate(&bus, &format!("t{i}"));
    }
    assert_eq!(bus.replay_len(), 3);
    let mut edge = resume(&bus, 2);
    assert_eq!(edge.stream_reset_reason(), None);
    assert_eq!(drain(&mut edge), [3, 4, 5]);
    let mut gap = resume(&bus, 1);
    assert_eq!(gap.stream_reset_reason(), Some(StreamResetReason::ReplayEvicted));
    assert_eq!(drain(&mut gap), [3, 4, 5]);
}

#[test]
fn t2_byte_bound_evicts_oldest_first_using_encoded_sizes() {
    let probe = EventBus::new();
    let size = delegate(&probe, "same").to_sse_frame().len();
    // Room for two frames and a half, so the count bound never applies.
    let bus = EventBus::with_config(ring(100, size * 5 / 2)).unwrap();
    for _ in 1..=5 {
        delegate(&bus, "same");
    }
    assert_eq!(bus.replay_len(), 2);
    assert_eq!(resume(&bus, 3).stream_reset_reason(), None);
    assert_eq!(resume(&bus, 2).stream_reset_reason(), Some(StreamResetReason::ReplayEvicted));
}

#[test]
fn t3_oversized_event_empties_the_ring_instead_of_hiding_a_gap() {
    let bus = EventBus::with_config(ring(100, 1024)).unwrap();
    delegate(&bus, "before");
    delegate(&bus, &"x".repeat(100));
    bus.publish(LiveEvent::ThreadMessageDelta {
        thread_id: "t".into(),
        message_id: "m".into(),
        delta: "x".repeat(2048),
        done: false,
    });
    assert_eq!(bus.replay_len(), 0);
    assert_eq!(resume(&bus, 2).stream_reset_reason(), Some(StreamResetReason::ReplayEvicted));
    assert_eq!(resume(&bus, 3).stream_reset_reason(), None);
    delegate(&bus, "after");
    let mut sub = resume(&bus, 3);
    assert_eq!(sub.stream_reset_reason(), None);
    assert_eq!(drain(&mut sub), [4]);
}

#[test]
fn t4_adjacent_readings_coalesce_without_forcing_a_resync() {
    let bus = EventBus::with_config(ring(3, usize::MAX)).unwrap();
    delegate(&bus, "before");
    for second in 10..40 {
        reading(&bus, &format!("2026-12-01T00:00:{second}Z"));
    }
    assert_eq!(bus.replay_len(), 2);
    let mut sub = resume(&bus, 0);
    assert_eq!(sub.stream_reset_reason(), None);
    assert_eq!(drain(&mut sub), [1, 31]);
    // A cursor at a replaced reading resumes too.
    let mut middle = resume(&bus, 12);
    assert_eq!(middle.stream_reset_reason(), None);
    assert_eq!(drain(&mut middle), [31]);
}

#[test]
fn t5_older_and_undated_readings_are_kept_and_the_latest_is_held_once() {
    let bus = EventBus::new();
    reading(&bus, "2026-12-01T00:00:05Z");
    reading(&bus, "2026-12-01T00:00:04Z"); // older
    reading(&bus, "not a time"); // undated
    reading(&bus, "2026-12-01T00:00:06Z"); // follows an undated one
    delegate(&bus, "barrier");
    reading(&bus, "2026-12-01T00:00:07Z");
    // The older and undated readings and the barrier stay; 06 and then 07 replace
    // the held reading even across other events.
    assert_eq!(bus.replay_len(), 4);
    // 02:00:07+02:00 is the same instant as 00:00:07Z, so it replaces.
    reading(&bus, "2026-12-01T02:00:07+02:00");
    assert_eq!(drain(&mut resume(&bus, 0)), [2, 3, 5, 7]);
}

#[test]
fn t6_recovery_frames_say_whether_events_were_lost() {
    let daemon = Daemon::start(ring(1, usize::MAX));
    let epoch = daemon.bus.epoch().to_owned();
    delegate(&daemon.bus, "one");
    delegate(&daemon.bus, "two");
    for (cursor, reason) in [
        ("other-1".to_owned(), "epoch_mismatch"),
        (format!("{epoch}-99"), "sequence_ahead"),
        (format!("{epoch}-0"), "replay_evicted"),
    ] {
        let mut frames = daemon.open("", Some(&cursor));
        assert_eq!(
            frames.next(),
            format!("event: stream_reset\ndata: {{\"reason\":\"{reason}\"}}\n\n")
        );
        let recovery = frames.next();
        assert!(recovery.starts_with("event: resnapshot_required\ndata: "), "{recovery}");
        assert_eq!(
            data(&recovery),
            json!({
                "reason": reason,
                "oldest_available_cursor": format!("{epoch}-2"),
                "current_cursor": format!("{epoch}-2"),
                "replay_truncated": true,
            })
        );
    }

    // A slow reader loses its connection, not the events.
    let bus = EventBus::with_config(BusConfig {
        subscriber_queue_capacity: 1,
        ..BusConfig::default()
    })
    .unwrap();
    let sub = bus.subscribe(None).unwrap();
    for i in 0..3 {
        delegate(&bus, &format!("lag-{i}"));
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (socket, _) = listener.accept().unwrap();
    assert_eq!(serve_sse_stream(socket, sub, StreamConfig::default(), None), StreamExit::Lagged);
    let mut text = String::new();
    client.read_to_string(&mut text).unwrap();
    let recovery = data(text.split_once("event: resnapshot_required\n").unwrap().1);
    assert_eq!(recovery["reason"], "subscriber_lagged");
    assert_eq!(recovery["replay_truncated"], false);
}

#[test]
fn t7_since_resumes_like_the_header_and_the_header_wins() {
    let daemon = Daemon::start(BusConfig::default());
    let epoch = daemon.bus.epoch().to_owned();
    for i in 1..=3 {
        delegate(&daemon.bus, &format!("t{i}"));
    }
    let since = format!("?since={epoch}-1");
    for (query, header, expected) in [
        (since.as_str(), None, 2),
        ("", Some(format!("{epoch}-1")), 2),
        (since.as_str(), Some(format!("{epoch}-2")), 3),
        ("?since=garbage", Some(format!("{epoch}-2")), 3),
    ] {
        let mut frames = daemon.open(query, header.as_deref());
        assert_eq!(frames.next(), EMPTY);
        let first = frames.next();
        assert!(first.contains(&format!("id: {epoch}-{expected}\n")), "{query}: {first}");
    }
}

#[test]
fn t8_unreadable_since_gets_a_recoverable_reset() {
    let daemon = Daemon::start(BusConfig::default());
    let epoch = daemon.bus.epoch().to_owned();
    delegate(&daemon.bus, "one");
    let long = format!("?since={}", "9".repeat(400));
    let encoded = format!("?since={epoch}%2D1");
    for query in ["?since=", "?since=garbage", "?since=a-b-c", "?since=1=2", &encoded, &long] {
        let mut frames = daemon.open(query, None);
        assert_eq!(
            frames.next(),
            "event: stream_reset\ndata: {\"reason\":\"epoch_mismatch\"}\n\n",
            "{query}"
        );
    }
}

#[test]
fn t9_unknown_or_repeated_keys_are_rejected_without_using_a_slot() {
    let daemon = Daemon::start(BusConfig::default());
    for (query, code) in [
        ("?cursor=1", "invalid_query"),
        ("?since", "invalid_query"),
        ("?Since=1", "invalid_query"),
        ("?since=a-1&x=1", "invalid_query"),
        ("?since=a-1&", "invalid_query"),
        ("?since=a-1&since=a-2", "duplicate_query_parameter"),
    ] {
        let target = format!("{SSE_STREAM_PATH}{query}");
        let (head, body) = daemon.send("GET", &target, "", "");
        assert!(head.starts_with("HTTP/1.1 400"), "{query}: {head}");
        assert!(body.contains(code), "{query}: {body}");
        // A header does not excuse a bad query.
        let (head, _) = daemon.send("GET", &target, "Last-Event-ID: a-1\r\n", "");
        assert!(head.starts_with("HTTP/1.1 400"), "{query}: {head}");
        let (head, body) = daemon.send("HEAD", &target, "", "");
        assert!(head.starts_with("HTTP/1.1 400") && body.is_empty(), "{query}: {head}");
    }
    assert_eq!(daemon.bus.subscriber_count(), 0);
    for query in ["", "?", "?since=a-1"] {
        let (head, body) = daemon.send("HEAD", &format!("{SSE_STREAM_PATH}{query}"), "", "");
        assert!(head.starts_with("HTTP/1.1 200") && body.is_empty(), "{query}: {head}");
    }
    // An empty query is no query: the stream starts live, without a reset.
    assert_eq!(daemon.open("?", None).next(), EMPTY);
}

// ---- Open-request re-delivery ----

#[test]
fn o1_every_connection_starts_with_the_open_set_even_when_empty() {
    let daemon = Daemon::start(BusConfig::default());
    assert_eq!(daemon.open("", None).next(), EMPTY);
    assert_eq!(daemon.open("", None).next(), EMPTY);
}

#[test]
fn o2_frame_follows_the_reset_pair_and_precedes_replay() {
    let daemon = Daemon::start(ring(1, usize::MAX));
    let epoch = daemon.bus.epoch().to_owned();
    delegate(&daemon.bus, "one");
    delegate(&daemon.bus, "two");
    let mut frames = daemon.open(&format!("?since={epoch}-0"), None);
    let names: Vec<_> = (0..4)
        .map(|_| {
            let frame = frames.next();
            let name = frame.lines().find_map(|line| line.strip_prefix("event: "));
            name.unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        names,
        ["stream_reset", "resnapshot_required", "open_requests", "delegate_state_changed"]
    );
}

#[test]
fn o3_frames_carry_references_only() {
    let daemon = Daemon::start(BusConfig::default());
    let approval = daemon.approve("canary-title", now_ms());
    let secret = daemon.secret("canary-label");
    let frame = daemon.open("", None).next();
    assert!(!frame.contains("canary"), "{frame}");
    let payload = data(&frame);
    let keys = |value: &Value| {
        let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&payload), ["approvals", "secrets", "type"]);
    assert_eq!(keys(&payload["approvals"]), ["items", "status", "truncated"]);
    let item = &payload["approvals"]["items"][0];
    assert_eq!(keys(item), ["id", "requested_at_ms", "revision"]);
    assert_eq!(item["id"], approval);
    assert_eq!(item["revision"], daemon.inbox().get(&approval).unwrap().revision);
    let item = &payload["secrets"]["items"][0];
    assert_eq!(keys(item), ["created_at", "expires_at", "request_id"]);
    assert_eq!(item["request_id"], secret);
}

#[test]
fn o4_both_lists_are_oldest_first() {
    let daemon = Daemon::start(BusConfig::default());
    let now = now_ms();
    let newest = daemon.approve("a", now);
    let oldest = daemon.approve("b", now - 2000);
    let mut tied = [daemon.approve("c", now - 1000), daemon.approve("d", now - 1000)];
    tied.sort();
    let secrets: Vec<_> = ["a", "b", "c"].iter().map(|label| daemon.secret(label)).collect();
    let payload = daemon.open("", None).open_requests();
    let expected = [oldest, tied[0].clone(), tied[1].clone(), newest];
    assert_eq!(ids(&payload["approvals"], "id"), expected);
    assert_eq!(ids(&payload["secrets"], "request_id"), secrets);
}

#[test]
fn o5_a_change_is_sent_once_within_the_refresh_interval() {
    let daemon = Daemon::start(BusConfig::default());
    let mut frames = daemon.open("", None);
    assert_eq!(frames.next(), EMPTY);
    let started = Instant::now();
    let approval = daemon.approve("new", now_ms());
    assert_eq!(ids(&frames.open_requests()["approvals"], "id"), [approval]);
    assert!(started.elapsed() < OPEN_REQUESTS_REFRESH + Duration::from_secs(2));
    // The set is unchanged after this, so two more refreshes stay silent.
    let quiet = OPEN_REQUESTS_REFRESH * 2 + Duration::from_millis(500);
    frames.0.get_ref().set_read_timeout(Some(quiet)).unwrap();
    assert_eq!(frames.until("\n"), None);
}

#[test]
fn o6_a_closed_secret_request_leaves_the_set() {
    let daemon = Daemon::start(BusConfig::default());
    let first = daemon.secret("first");
    let second = daemon.secret("second");
    let mut frames = daemon.open("", None);
    assert_eq!(ids(&frames.open_requests()["secrets"], "request_id"), [&first, &second].map(String::from));
    let cancel = format!("/v1/secrets/{first}/cancel");
    let (head, _) = daemon.send("POST", &cancel, "", "{}");
    assert!(head.starts_with("HTTP/1.1 403"), "only the owner cancels: {head}");
    let (head, _) = daemon.send_as(daemon.owner(), "POST", &cancel, "", "{}");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(ids(&frames.open_requests()["secrets"], "request_id"), [second]);
}

#[test]
fn o7_a_decided_approval_leaves_the_set() {
    let daemon = Daemon::start(BusConfig::default());
    let id = daemon.approve("decide", now_ms());
    let mut frames = daemon.open("", None);
    assert_eq!(ids(&frames.open_requests()["approvals"], "id"), std::slice::from_ref(&id));
    let decision = json!({
        "decision": "reject", "revision": daemon.inbox().get(&id).unwrap().revision,
        "actor": "tester", "attemptId": "attempt-1",
    });
    let input = serde_json::from_value(decision).unwrap();
    daemon.inbox().decide_approval(&id, &input, now_ms()).unwrap();
    assert_eq!(frames.next(), EMPTY);
}

#[test]
fn o8_an_unreadable_inbox_is_unavailable_and_recovers() {
    let daemon = Daemon::start(BusConfig::default());
    let secret = daemon.secret("still here");
    let path = daemon.dir.join(APPROVAL_INBOX_FILE_NAME);
    fs::write(&path, "{broken").unwrap();
    let mut frames = daemon.open("", None);
    let payload = frames.open_requests();
    assert_eq!(payload["approvals"], json!({"status": "unavailable", "truncated": false, "items": []}));
    assert_eq!(payload["secrets"]["status"], "ok");
    assert_eq!(ids(&payload["secrets"], "request_id"), [secret]);
    assert_eq!(fs::read_to_string(&path).unwrap(), "{broken", "never repaired");
    fs::remove_file(&path).unwrap();
    assert_eq!(frames.open_requests()["approvals"]["status"], "ok");
}

#[test]
fn o9_frames_never_touch_the_cursor_or_the_ring() {
    let daemon = Daemon::start(BusConfig::default());
    daemon.approve("one", now_ms());
    let frame = daemon.open("", None).next();
    assert!(!frame.contains("id: ") && !frame.contains("transport"), "{frame}");
    assert_eq!((daemon.bus.latest_id(), daemon.bus.replay_len()), (0, 0));
    let mut frames = daemon.open("", None);
    frames.next();
    delegate(&daemon.bus, "first");
    assert!(frames.next().contains(&format!("id: {}-1\n", daemon.bus.epoch())));
}

#[test]
fn o10_an_oversized_set_drops_the_newest_approvals_and_keeps_every_secret() {
    let daemon = Daemon::start(BusConfig::default());
    let base = now_ms() - 10_000;
    daemon.approve("template", base);
    let path = daemon.dir.join(APPROVAL_INBOX_FILE_NAME);
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let template = file["items"][0].clone();
    // The store caps fields by characters, so four-byte characters give the widest references.
    let wide = "\u{1F512}".repeat(56);
    file["items"] = (0..MAX_PENDING_APPROVALS)
        .map(|i| {
            let mut item = template.clone();
            item["id"] = json!(format!("apr-{i:04}{wide}"));
            item["revision"] = json!(wide);
            item["requested_at_ms"] = json!(base + i as i64);
            item
        })
        .collect();
    fs::write(&path, file.to_string()).unwrap();
    assert_eq!(daemon.inbox().list_pending().unwrap().len(), MAX_PENDING_APPROVALS);
    let secrets: Vec<_> = (0..4).map(|i| daemon.secret(&format!("s{i}"))).collect();

    let frame = daemon.open("", None).next();
    assert!(frame.len() <= OPEN_REQUESTS_MAX_BYTES, "{}", frame.len());
    assert!(frame.len() > OPEN_REQUESTS_MAX_BYTES - 1024, "{}", frame.len());
    let payload = data(&frame);
    assert_eq!(payload["approvals"]["truncated"], true);
    let kept = ids(&payload["approvals"], "id");
    assert!(!kept.is_empty() && kept.len() < MAX_PENDING_APPROVALS);
    for (i, id) in kept.iter().enumerate() {
        assert!(id.starts_with(&format!("apr-{i:04}")), "{id}");
    }
    assert_eq!(payload["secrets"]["truncated"], false);
    assert_eq!(ids(&payload["secrets"], "request_id"), secrets);
}

#[test]
fn o11_every_open_stream_gets_the_change() {
    let daemon = Daemon::start(BusConfig::default());
    let mut streams = [daemon.open("", None), daemon.open("", None), daemon.open("", None)];
    for frames in &mut streams {
        assert_eq!(frames.next(), EMPTY);
    }
    let id = daemon.approve("shared", now_ms());
    for frames in &mut streams {
        assert_eq!(ids(&frames.open_requests()["approvals"], "id"), std::slice::from_ref(&id));
    }
}

#[test]
fn o12_only_an_authorized_get_receives_references() {
    let daemon = Daemon::start(BusConfig::default());
    let id = daemon.approve("private", now_ms());
    for request in [
        format!("GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
        format!("GET {SSE_STREAM_PATH}?since=a-1 HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer wrong\r\n\r\n"),
    ] {
        let mut stream = TcpStream::connect(daemon.addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 401"), "{out}");
        assert!(!out.contains(&id) && !out.contains("open_requests"), "{out}");
    }
    let (head, body) = daemon.send("HEAD", SSE_STREAM_PATH, "", "");
    assert!(head.starts_with("HTTP/1.1 200") && body.is_empty(), "{head}");
}

#[test]
fn o13_references_match_the_canonical_routes() {
    let attached = Daemon::with_dir(BusConfig::default(), |server, dir| {
        server.with_rag_policy(fw_daemon::dynamic_rag::RagPolicyStore::new(dir))
    });
    for daemon in [Daemon::start(BusConfig::default()), attached] {
        let approval = daemon.approve("canonical", now_ms());
        let secret = daemon.secret("canonical");
        let payload = daemon.open("", None).open_requests();
        assert_eq!(ids(&payload["approvals"], "id"), std::slice::from_ref(&approval));
        assert_eq!(ids(&payload["secrets"], "request_id"), std::slice::from_ref(&secret));
        let (_, approvals) = daemon.send("GET", "/v1/approvals", "", "");
        assert!(approvals.contains(&approval), "{approvals}");
        let (_, secrets) = daemon.send_as(daemon.owner(), "GET", "/v1/secrets/pending", "", "");
        assert!(secrets.contains(&secret), "{secrets}");
    }
    // Without a state directory there is no inbox to read.
    let bare = Daemon::with_dir(BusConfig::default(), |server, _| server);
    let payload = bare.open("", None).open_requests();
    assert_eq!(payload["approvals"]["status"], "unavailable");
    assert_eq!(payload["secrets"]["status"], "ok");
}

#[test]
fn o14_a_server_without_a_bearer_never_sends_references() {
    let daemon = Daemon::with_token(BusConfig::default(), None, |server, dir| {
        server.with_modular_choices(ModularChoicesStore::new(dir))
    });
    daemon.approve("before", now_ms());
    let mut frames = daemon.open("", None);
    delegate(&daemon.bus, "live");
    // References would come first on a new connection.
    let first = frames.next();
    assert!(first.contains("event: delegate_state_changed\n"), "{first}");
    // A change would follow within one refresh.
    daemon.approve("after", now_ms());
    let quiet = OPEN_REQUESTS_REFRESH + Duration::from_millis(500);
    frames.0.get_ref().set_read_timeout(Some(quiet)).unwrap();
    assert_eq!(frames.until("\n"), None);
}
