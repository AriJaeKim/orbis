//! Read-only fleet activity. A linked session can only read the local projection.
use super::LiveServices;
use crate::{
    harness_api::redact_text,
    host_label,
    http::{Response, SCHEMA_VERSION, error, json_response},
    runner::SessionService,
    t3_chat, tailnet_dispatch,
    toggles::{FleetCapability, FleetSharingConfig, ToggleStore},
    web_host_routes::WebHostConfig,
    workload_balancer::{PeerEndpoint, WorkloadBalancer},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

pub(crate) const PATH: &str = "/v1/fleet/threads";
pub(crate) const LOCAL_PATH: &str = "/v1/fleet/threads?local_only=1";
const TTL: Duration = Duration::from_secs(5);
const MAX_WORKERS: usize = crate::workload_balancer::MAX_CONFIGURED_PEERS;
// One shared wait budget, independent of the number of linked machines.
const UI_WAIT: Duration = Duration::from_millis(2100);
const MAX_ROWS: usize = 128;
const MAX_RECENT: usize = 24;
const TEXT_CHARS: usize = 180;

#[derive(Clone, Deserialize, Serialize)]
struct Thread {
    host_id: String,
    host_name: String,
    is_local: bool,
    thread_id: String,
    title: String,
    status: String,
    provider: Option<String>,
    model: Option<String>,
    current_activity: Option<String>,
    updated_at: String,
    source: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Host {
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    peer_id: Option<String>,
    host_id: String,
    host_name: String,
    is_local: bool,
    status: String,
    threads: Option<Vec<Thread>>,
    // Keep the existing activity feed and its counts active-only.
    #[serde(default)]
    recent: Vec<Thread>,
    #[serde(default)]
    partial: bool,
}

fn label(text: &str) -> String {
    redact_text(text).chars().take(TEXT_CHARS).collect()
}

impl Host {
    fn new(name: &str, local: bool, status: &str) -> Self {
        Self {
            peer_id: (!local).then(|| name.into()),
            host_id: name.into(),
            host_name: host_label::short(name).unwrap_or(name).into(),
            is_local: local,
            status: status.into(),
            threads: None,
            recent: Vec::new(),
            partial: false,
        }
    }

    /// Keep the open rows, then the newest recent ones.
    fn fill(&mut self, mut rows: Vec<Thread>) {
        rows.sort_by(|a, b| {
            (a.status == "recent")
                .cmp(&(b.status == "recent"))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        let active = rows.partition_point(|row| row.status != "recent");
        self.partial |= active > MAX_ROWS;
        rows.truncate(MAX_ROWS.min(active + MAX_RECENT));
        self.stamp(rows);
    }

    fn stamp(&mut self, mut rows: Vec<Thread>) {
        for row in &mut rows {
            row.host_id.clone_from(&self.host_id);
            row.host_name.clone_from(&self.host_name);
            row.is_local = self.is_local;
            row.title = label(&row.title);
            row.provider = row.provider.as_deref().map(label);
            row.model = row.model.as_deref().map(label);
            row.current_activity = row.current_activity.as_deref().map(label);
        }
        let (recent, active) = rows.into_iter().partition(|r| r.status == "recent");
        self.recent = recent;
        self.threads = Some(active);
    }
}

fn status(raw: &str) -> Option<&'static str> {
    match raw {
        "running" | "working" => Some("running"),
        "starting" | "preparing" => Some("starting"),
        "queued" | "pending" => Some("queued"),
        "waiting" | "waiting_for_input" => Some("waiting"),
        _ => None,
    }
}

impl Thread {
    fn new(source: &str, id: &str, title: &str, state: &str, updated: &str) -> Self {
        Self {
            host_id: String::new(),
            host_name: String::new(),
            is_local: true,
            thread_id: id.into(),
            title: title.into(),
            status: state.into(),
            provider: None,
            model: None,
            current_activity: None,
            updated_at: updated.into(),
            source: source.into(),
        }
    }
}

// Use the chat reader's visibility predicate and snapshot, but select open runs before
// limiting. A page of recently updated idle chats must not hide a long-running job.
fn t3_rows(db: &rusqlite::Connection) -> rusqlite::Result<Vec<Thread>> {
    // json_extract returns objects as serialized text and numbers as SQL numbers.
    // Only JSON strings are suitable labels, otherwise try the next source.
    let text = |table: &str, path: &str| {
        format!(
            "CASE json_type({table}.payload_json,'{path}') WHEN 'text' THEN json_extract({table}.payload_json,'{path}') END"
        )
    };
    let sql = format!(
        "WITH visible AS (SELECT t.thread_id,t.title,t.updated_at,t.payload_json,p.title AS project
          {active}), open_runs AS (
             SELECT run_id,thread_id,provider,status,payload_json,
                    row_number() OVER (PARTITION BY thread_id ORDER BY status='queued', ordinal DESC) AS priority
             FROM orchestration_v2_projection_runs
             WHERE status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
               AND completed_at IS NULL)
         SELECT t.thread_id,t.title,t.updated_at,coalesce(r.status,'recent'),r.provider,
         coalesce({executed}, {selected}, {default_model}),
         coalesce({activity}, {summary},
                  (SELECT CASE i.type
                    WHEN 'command_execution' THEN 'Running a command'
                    WHEN 'file_change' THEN 'Editing files'
                    WHEN 'dynamic_tool' THEN 'Using a tool'
                    WHEN 'subagent' THEN 'Delegating work'
                    WHEN 'assistant_message' THEN 'Writing a reply'
                    WHEN 'compaction' THEN 'Summarizing context'
                    END FROM orchestration_v2_projection_turn_items i
                    WHERE i.run_id=r.run_id AND i.status IN ('pending','running','waiting')
                    ORDER BY i.ordinal DESC LIMIT 1),t.project)
         FROM visible t LEFT JOIN open_runs r ON r.thread_id=t.thread_id AND r.priority=1
         ORDER BY r.status IS NULL,t.updated_at DESC,t.thread_id LIMIT ?1",
        active = t3_chat::ACTIVE,
        executed = text("r", "$.executedModel"),
        selected = text("r", "$.modelSelection.model"),
        default_model = text("t", "$.modelSelection.model"),
        activity = text("r", "$.currentActivity"),
        summary = text("r", "$.summary"),
    );
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([MAX_ROWS as i64 + 1])?;
    let mut result = Vec::new();
    while let Some(r) = rows.next()? {
        let raw: String = r.get(3)?;
        let state = status(&raw).unwrap_or("recent");
        let mut row = Thread::new(
            "t3",
            &r.get::<_, String>(0)?,
            &r.get::<_, String>(1)?,
            state,
            &r.get::<_, String>(2)?,
        );
        row.provider = r.get(4)?;
        row.model = r.get(5)?;
        row.current_activity = r.get(6)?;
        result.push(row);
    }
    Ok(result)
}

fn local(
    sessions: Option<&SessionService>,
    live: Option<&LiveServices>,
    web: Option<&WebHostConfig>,
) -> Host {
    let mut host = Host::new(host_label::local().unwrap_or("localhost"), true, "online");
    let mut rows = Vec::new();
    if let Some(dir) = live.and_then(|s| s.bridge_userdata.as_deref()) {
        match dir.join("statev2.sqlite").try_exists() {
            Ok(false) => {}
            Ok(true) => match t3_chat::open(dir).and_then(|db| t3_rows(&db)) {
                Ok(t3) => rows.extend(t3),
                Err(_) => host.partial = true,
            },
            Err(_) => host.partial = true,
        }
    }
    if let Some(svc) = sessions {
        if let Ok(store) = svc.read_store() {
            match store.list_summaries(None, Some(false)) {
                Ok(threads) => {
                    for thread in threads {
                        let state = if web.is_some_and(|w| w.has_held_prompt(&thread.id)) {
                            "waiting"
                        } else if web.is_some_and(|w| w.is_thread_prompt_active(&thread.id)) {
                            "running"
                        } else {
                            match store.has_active_thread_prompt_lock(&thread.id) {
                                Ok(true) => "running",
                                Ok(false) => "recent",
                                Err(_) => {
                                    host.partial = true;
                                    continue;
                                }
                            }
                        };
                        let mut row = Thread::new(
                            "daemon",
                            &thread.id,
                            &thread.title,
                            state,
                            &thread.updated_at,
                        );
                        row.provider = Some(thread.provider);
                        row.model = Some(thread.model);
                        row.current_activity = Some(thread.title);
                        rows.push(row);
                    }
                }
                Err(_) => host.partial = true,
            }
            match store.delegate_index() {
                Ok(index) => {
                    for run in index
                        .after(None)
                        .filter(|r| !r.state.is_terminal())
                        .take(MAX_ROWS + 1)
                    {
                        let mut row = Thread::new(
                            "delegate",
                            &run.id,
                            run.title.as_deref().unwrap_or("Delegate"),
                            status(run.state.as_str()).unwrap_or("running"),
                            &run.updated_at,
                        );
                        row.provider = Some(run.provider.clone());
                        row.model = Some(run.model.clone());
                        row.current_activity = run.summary.clone().or_else(|| run.title.clone());
                        rows.push(row);
                    }
                }
                Err(_) => host.partial = true,
            }
        } else {
            host.partial = true;
        }
    }
    host.fill(rows);
    host
}

/// Adds opted-in external threads. Linked machines never see them, because an older peer
/// rejects a host with a source it does not know.
fn add_external(host: &mut Host, dir: &std::path::Path) {
    let read = crate::web_host_routes::connectors_routes::external_threads(dir, MAX_ROWS);
    let (threads, complete) = read.unwrap_or_default();
    host.partial |= !complete;
    let mut rows = host.threads.take().unwrap_or_default();
    rows.append(&mut host.recent);
    for thread in threads {
        let id = label(&format!("{}:{}", thread.connector_id, thread.external_id));
        let state = status(&thread.status).unwrap_or("recent");
        let mut row = Thread::new("connector", &id, &thread.title, state, &thread.updated_at);
        row.provider = Some(thread.provider);
        row.model = Some(thread.model);
        rows.push(row);
    }
    host.fill(rows);
}

#[derive(Deserialize)]
struct Reply {
    schema_version: u8,
    hosts: [Host; 1],
}

fn remote(name: &str, response: Option<(u16, Vec<u8>)>) -> Host {
    let unavailable = || Host::new(name, false, "unreachable");
    match response {
        Some((401 | 403, _)) => Host::new(name, false, "unauthorized"),
        Some((200, body)) => {
            let Ok(Reply {
                schema_version: SCHEMA_VERSION,
                hosts: [host],
            }) = serde_json::from_slice(&body)
            else {
                return unavailable();
            };
            let Some(mut rows) = host.threads else {
                return unavailable();
            };
            if host
                .recent
                .iter()
                .any(|r| r.status != "recent" || r.source == "delegate")
                || rows
                    .iter()
                    .any(|r| status(&r.status) != Some(r.status.as_str()))
            {
                return unavailable();
            }
            rows.extend(host.recent);
            if !host.is_local
                || host.status != "online"
                || rows.len() > MAX_ROWS
                || rows.iter().any(|r| {
                    !r.is_local
                        || r.host_id != host.host_id
                        || !matches!(r.source.as_str(), "daemon" | "t3" | "delegate")
                        || r.thread_id.is_empty()
                        || r.thread_id.len() > 256
                        || r.updated_at.len() > 64
                })
            {
                return unavailable();
            }
            let mut result = Host::new(name, false, "online");
            result.partial = host.partial;
            result.stamp(rows);
            result
        }
        _ => unavailable(),
    }
}

// Cache by authenticated endpoint (including its session), never just the display name.
// Each endpoint has one worker. Waiters share results and never hold the lock during I/O.
#[derive(Default)]
struct State {
    workers: Vec<PeerEndpoint>,
    entries: BTreeMap<String, Entry>,
}

struct Entry {
    endpoint: PeerEndpoint,
    sample: Option<(Instant, Host)>,
}

#[derive(Default)]
pub(crate) struct Cache {
    state: Mutex<State>,
    changed: Condvar,
}

struct WorkerGuard<'a>(&'a Cache, &'a PeerEndpoint);

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.workers.retain(|peer| peer != self.1);
        self.0.changed.notify_all();
    }
}

impl Cache {
    fn read(
        self: &Arc<Self>,
        peers: Vec<PeerEndpoint>,
        fetch: impl Fn(&PeerEndpoint, &str) -> Option<(u16, Vec<u8>)> + Send + Sync + 'static,
    ) -> Vec<Host> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.retain(|_, entry| {
            peers.contains(&entry.endpoint)
                && entry.sample.as_ref().is_some_and(|(at, _)| at.elapsed() < TTL)
        });
        let fetch = Arc::new(fetch);
        for peer in &peers {
            if state.entries.contains_key(&peer.name) {
                continue;
            }
            // Reserve the row for this session even if its worker is already running.
            // A late completion from a previous session must not overwrite it.
            state.entries.insert(peer.name.clone(), Entry {
                endpoint: peer.clone(),
                sample: None,
            });
            if state.workers.len() >= MAX_WORKERS || state.workers.contains(peer) {
                continue;
            }
            let cache = self.clone();
            let fetch = fetch.clone();
            let endpoint = peer.clone();
            let worker = std::thread::Builder::new()
                .name("fleet-threads".into())
                .spawn(move || {
                    let _guard = WorkerGuard(&cache, &endpoint);
                    let host = remote(&endpoint.name, fetch(&endpoint, LOCAL_PATH));
                    let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = state.entries.get_mut(&endpoint.name)
                        && entry.endpoint == endpoint
                    {
                        entry.sample = Some((Instant::now(), host));
                    }
                });
            if worker.is_ok() {
                state.workers.push(peer.clone());
            }
        }
        let (state, _) = self
            .changed
            .wait_timeout_while(state, UI_WAIT, |s| {
                peers.iter().any(|p| s.workers.contains(p))
            })
            .unwrap_or_else(|e| e.into_inner());
        peers
            .iter()
            .map(|peer| {
                state
                    .entries
                    .get(&peer.name)
                    .filter(|entry| entry.endpoint == *peer)
                    .and_then(|entry| entry.sample.as_ref())
                    .map(|(_, host)| host.clone())
                    .unwrap_or_else(|| Host::new(&peer.name, false, "pending"))
            })
            .collect()
    }
}

pub(crate) fn respond(
    query: Option<&str>,
    sessions: Option<&SessionService>,
    live: Option<&LiveServices>,
    web: Option<&WebHostConfig>,
    balancer: Option<&WorkloadBalancer>,
    toggles: Option<&ToggleStore>,
) -> Response {
    if !matches!(query, None | Some("local_only=1")) {
        return error(400, "invalid_query");
    }
    let mut hosts = vec![local(sessions, live, web)];
    if query.is_none()
        && let Some(dir) = live.and_then(|s| s.daemon_dir.as_deref())
    {
        add_external(&mut hosts[0], dir);
    }
    let mut links_available = true;
    if query.is_none()
        && let Some(b) = balancer
    {
        let sharing = FleetSharingConfig::from_store(toggles);
        if let Some(links) = b.sync_links() {
            let (allowed, denied): (Vec<_>, Vec<_>) = links.into_values().partition(|p| {
                p.session.is_some()
                    && sharing.effective(
                        &[&p.name, host_label::short(&p.name).unwrap_or(""), &p.ip],
                        FleetCapability::Services,
                    )
            });
            let store = toggles.cloned();
            hosts.extend(b.fleet_threads.read(allowed, move |p, path| {
                tailnet_dispatch::request::<()>(store.as_ref()?, p, path, None, || Some(()))
            }));
            hosts.extend(
                denied
                    .iter()
                    .map(|p| Host::new(&p.name, false, "unauthorized")),
            );
        } else {
            links_available = false;
        }
    }
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "hosts": hosts, "links_available": links_available}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{BearerToken, Snapshot, route_with_auth},
        storage::tests::TempDir,
        threads::{NewDelegate, NewThread, ThreadStore},
        workload_balancer::PeerConfig,
    };
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn peer(name: &str) -> PeerEndpoint {
        PeerEndpoint {
            name: name.into(),
            ip: "100.64.0.2".into(),
            config: PeerConfig { port: 8444 },
            session: Some(Arc::new(BearerToken::new(&"b".repeat(48)).unwrap())),
        }
    }

    fn reply() -> Vec<u8> {
        let mut host = Host::new("local", true, "online");
        host.stamp(vec![Thread::new("t3", "item", "Review", "running", "now")]);
        serde_json::to_vec(&json!({"schema_version":1, "hosts":[host]})).unwrap()
    }

    #[test]
    fn aggregate_local_and_linked_peers_with_unknown_failures() {
        let mut hosts = vec![local(None, None, None)];
        hosts.extend(Arc::new(Cache::default()).read(
            ["alpha.example", "beta", "gone", "denied"].map(peer).into(),
            |p, path| {
                assert_eq!(path, "/v1/fleet/threads?local_only=1");
                match p.name.as_str() {
                    "gone" => None,
                    "denied" => Some((401, vec![])),
                    _ => Some((200, reply())),
                }
            },
        ));
        assert!(hosts[0].is_local);
        for host in &hosts[1..3] {
            let row = &host.threads.as_ref().unwrap()[0];
            assert!(!row.is_local);
            assert_eq!(row.host_id, host.host_id);
            assert_eq!(row.host_name, host.host_name);
        }
        assert_eq!(hosts[1].host_name, "alpha");
        assert_eq!(hosts[3].status, "unreachable");
        assert_eq!(hosts[4].status, "unauthorized");
        for host in &hosts[3..] {
            assert_eq!(json!(host)["threads"], Value::Null);
        }
    }

    #[test]
    fn four_slow_peers_do_not_block_a_healthy_fifth() {
        let cache = Arc::new(Cache::default());
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let wait = gate.clone();
        let hosts = cache.read(
            ["a", "b", "c", "d", "healthy"].map(peer).into(),
            move |p, _| {
                if p.name == "healthy" {
                    return Some((200, reply()));
                }
                let _wait = wait
                    .1
                    .wait_timeout_while(wait.0.lock().unwrap(), UI_WAIT * 3, |released| !*released)
                    .unwrap();
                None
            },
        );
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        assert_eq!(hosts[4].status, "online");
        assert_eq!(hosts[4].threads.as_ref().unwrap().len(), 1);
        for host in &hosts[..4] {
            assert_eq!(host.status, "pending");
            assert_eq!(json!(host)["threads"], Value::Null);
        }
    }

    include!("fleet_threads/tests/refresh.rs");

    #[test]
    fn a_panicking_worker_releases_its_slot_for_the_next_read() {
        let cache = Arc::new(Cache::default());
        let hosts = cache.read(vec![peer("a")], |_, _| panic!("failed fetch"));
        assert_eq!(hosts[0].status, "pending");
        assert_eq!(cache.state.lock().unwrap().workers.len(), 0);
        let retry = cache.read(vec![peer("a")], |_, _| Some((200, reply())));
        assert_eq!(retry[0].status, "online");
    }

    #[test]
    fn ttl_caches_success_and_failure_but_expires_after_five_seconds() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = Arc::new(Cache::default());
        let read = || {
            let calls = calls.clone();
            cache.read(vec![peer("a"), peer("b")], move |p, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                (p.name == "a").then(|| (200, reply()))
            })
        };
        read();
        assert_eq!(read()[0].status, "online");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(TTL, Duration::from_secs(5));
        let mut state = cache.state.lock().unwrap();
        state.entries.get_mut("a").unwrap().sample.as_mut().unwrap().0 -= TTL;
        drop(state);
        read();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn rejects_forwarded_hosts_and_scrubs_peer_labels() {
        let mut data: Value = serde_json::from_slice(&reply()).unwrap();
        let check = |data: &Value| remote("linked", Some((200, serde_json::to_vec(data).unwrap())));
        data["hosts"][0]["threads"][0]["title"] = json!("api_key=not-a-public-value");
        let host = check(&data);
        assert!(
            !host.threads.unwrap()[0]
                .title
                .contains("not-a-public-value")
        );
        data["hosts"][0]["threads"][0]["is_local"] = json!(false);
        assert!(check(&data).threads.is_none());
        data["hosts"][0]["threads"][0]["is_local"] = json!(true);
        let extra = data["hosts"][0].clone();
        data["hosts"].as_array_mut().unwrap().push(extra);
        assert!(check(&data).threads.is_none());
    }

    #[test]
    fn same_name_relinked_to_a_new_session_never_reuses_cached_activity() {
        let cache = Arc::new(Cache::default());
        assert_eq!(
            cache.read(vec![peer("desk")], |_, _| Some((200, reply())))[0].status,
            "online"
        );
        let mut replacement = peer("desk");
        replacement.session = Some(Arc::new(BearerToken::new(&"c".repeat(48)).unwrap()));
        let hosts = cache.read(vec![replacement], |_, _| Some((403, vec![])));
        assert_eq!(hosts[0].status, "unauthorized");
        assert!(hosts[0].threads.is_none());
    }

    #[test]
    fn local_only_never_consults_linked_hosts() {
        let dir = TempDir::new("fleet-local");
        let balancer = WorkloadBalancer::new(dir.path().into());
        balancer.simulated_named_link("alpha", "100.64.0.1");
        let res = respond(
            Some("local_only=1"),
            None,
            None,
            None,
            Some(&balancer),
            None,
        );
        assert_eq!(res.status, 200);
        let data: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(data["hosts"].as_array().unwrap().len(), 1);
        assert!(
            balancer
                .fleet_threads
                .state
                .lock()
                .unwrap()
                .entries
                .is_empty()
        );
        assert_eq!(
            respond(
                Some("local_only=0"),
                None,
                None,
                None,
                Some(&balancer),
                None
            )
            .status,
            400
        );
        let res = respond(None, None, None, None, Some(&balancer), None);
        let data: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(data["hosts"][1]["status"], "unauthorized");
        assert_eq!(data["hosts"][1]["threads"], Value::Null);
    }

    #[test]
    fn bearer_required_and_read_only() {
        let snap = Snapshot {
            status: &json!({}).into(),
            providers: &json!({}),
        };
        let token = "a".repeat(48);
        let bearer = BearerToken::new(&token).unwrap();
        let request = |method: &str, auth: &str| {
            let raw = format!("{method} {PATH} HTTP/1.1\r\nHost: localhost\r\n{auth}\r\n");
            route_with_auth(raw.as_bytes(), &snap, Some(&bearer)).status
        };
        let auth = format!("Authorization: Bearer {token}\r\n");
        assert_eq!(request("GET", ""), 401);
        assert_eq!(request("GET", &auth), 200);
        assert_eq!(request("POST", &auth), 405);
    }

    #[test]
    fn active_native_prompt_and_delegate_use_local_metadata() {
        let dir = TempDir::new("fleet-native");
        let store = ThreadStore::open(dir.path()).unwrap();
        let now = chrono::Utc::now();
        let parent = store
            .create_thread(
                NewThread {
                    id: Some("work".into()),
                    title: "Ship feature".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let _lock = store.try_lock_thread_prompt(&parent.id).unwrap().unwrap();
        store
            .create_delegate(
                NewDelegate {
                    id: Some("worker".into()),
                    parent_thread_id: parent.id,
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();
        let svc = SessionService::without_runner(store);
        let rows = local(Some(&svc), None, None).threads.unwrap();
        assert!(
            rows.iter()
                .any(|r| r.source == "delegate" && r.thread_id == "worker")
        );
        assert!(
            rows.iter().any(|r| r.source == "daemon"
                && r.status == "running"
                && r.title == "Ship feature")
        );
    }

    #[test]
    fn missing_t3_database_is_not_partial() {
        let dir = TempDir::new("fleet-no-t3");
        let mut live = LiveServices::new();
        live.bridge_userdata = Some(dir.path().into());
        let host = local(None, Some(&live), None);
        assert!(!host.partial);
        assert!(host.threads.unwrap().is_empty());
        assert!(!dir.path().join("statev2.sqlite").exists());
    }

    #[test]
    fn corrupt_t3_database_is_partial() {
        let dir = TempDir::new("fleet-bad-t3");
        std::fs::write(dir.path().join("statev2.sqlite"), b"not sqlite").unwrap();
        let mut live = LiveServices::new();
        live.bridge_userdata = Some(dir.path().into());
        assert!(local(None, Some(&live), None).partial);
    }

    #[test]
    fn t3_open_runs_prefer_running_over_queued_and_skip_archived() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(r#"
          CREATE TABLE projection_projects(project_id,title,deleted_at,archived_at);
          CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,title,updated_at,payload_json,deleted_at,archived_at);
          CREATE TABLE orchestration_v2_projection_runs(thread_id,ordinal,status,provider,payload_json,completed_at,run_id);
          CREATE TABLE orchestration_v2_projection_turn_items(run_id,type,status,ordinal);
          INSERT INTO orchestration_v2_projection_turn_items VALUES (1,'file_change','running',2);
          INSERT INTO projection_projects VALUES(1,'Workspace',NULL,NULL);
          INSERT INTO orchestration_v2_projection_threads VALUES ('a',1,'Test','today','{}',NULL,NULL),('b',1,'Old','today','{}',NULL,1),('c',1,'Idle','tomorrow','{}',NULL,NULL);
          INSERT INTO orchestration_v2_projection_runs VALUES
          ('a',1,'running','codex','{"executedModel":3,"modelSelection":{"model":"active"},"currentActivity":{"id":2},"summary":false}',NULL,1),
          ('a',2,'queued','codex','{}',NULL,2), ('a',3,'completed','codex','{}',1,3), ('b',1,'running','codex','{}',NULL,4);
        "#).unwrap();
        let rows = t3_rows(&db).unwrap();
        assert_eq!(rows.len(), 2);
        let mut host = Host::new("test", true, "online");
        host.stamp(rows.clone());
        let payload = serde_json::to_vec(&json!({"schema_version":1,"hosts":[host]})).unwrap();
        let peer = remote("peer-pc.example", Some((200, payload)));
        assert_eq!(peer.threads.unwrap().len(), 1);
        assert_eq!(peer.peer_id.as_deref(), Some("peer-pc.example"));
        assert_eq!(peer.recent[0].thread_id, "c");
        assert_eq!(peer.recent[0].host_name, "peer-pc");
        assert!(!peer.recent[0].is_local);
        assert_eq!(rows[0].model.as_deref(), Some("active"));
        assert_eq!(rows[0].current_activity.as_deref(), Some("Editing files"));
    }
}
