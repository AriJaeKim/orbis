//! T3 cards, replies and checks against a fixture database and loopback server.
//!
//! Row shapes copy T3's, but every value here is made up.
use super::*;
use crate::{
    http::{BearerToken, parse_head},
    live_routes::{LocalServiceStatus, ServiceProbeBackend},
    native_harness::SecretValue,
    storage::tests::TempDir,
    t3_chat::ws::{Failure, human::HumanSession, loopback_tests::*},
    test_owner,
};
use fw_auth::{auth_store, browser::Browser};
use fw_contract::{
    environment::RuntimeEnvironment,
    payload::{ApprovalBody, ApprovalCheckInput, ApprovalOutcome, ApprovalReceipt, ApprovalRespondInput},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Barrier,
        atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering::SeqCst},
        mpsc,
    },
    time::{Duration, Instant},
};

const ENV: RuntimeEnvironment = RuntimeEnvironment::Production;
const BEARER: &str = "0123456789abcdef0123456789abcdef";
const NOW_S: u64 = 1_000;
/// Longer than any login lasts.
const LONG_AFTER_S: u64 = NOW_S + 365 * 24 * 60 * 60;
const CREATED: &str = "2026-12-01T00:00:00.000Z";
const THREAD: &str = "mcp:launch:fixture";
const REQUEST: &str = "runtime-request:codex%3Afixture-1";
const ATTEMPT: &str = "11111111-2222-4333-8444-555555555555";
const OTHER_ATTEMPT: &str = "66666666-7777-4888-9999-aaaaaaaaaaaa";

pub(crate) struct PortProbe(pub(crate) u16, pub(crate) bool);
impl ServiceProbeBackend for PortProbe {
    fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
        [("t3_code".into(), LocalServiceStatus { up: self.1, port: self.0, latency_ms: None })].into()
    }
}

type Change = Box<dyn FnOnce() + Send>;
type MakeChange = fn(&Fixture) -> Change;

/// Stands in for a reviewed T3 session issuer and counts what it hands out.
#[derive(Default)]
pub(crate) struct Sessions {
    pub(crate) acquired: AtomicUsize,
    revoked: Arc<AtomicUsize>,
    expired: AtomicBool,
    failure: Mutex<Option<Failure>>,
    /// Runs once while a session is being issued, after the claim and before the last check.
    during: Mutex<Option<Change>>,
}
impl RpcSessions for Sessions {
    fn acquire(&self, owner: &OwnerContext<'_>, target: &Runtime<'_>) -> Result<RpcLease, Failure> {
        assert_eq!(owner.environment, ENV);
        assert_eq!(crate::t3_chat::runtime_digest(target.dir, target.port), Some(target.digest));
        self.acquired.fetch_add(1, SeqCst);
        if let Some(change) = self.during.lock().unwrap().take() {
            change();
        }
        if let Some(failure) = self.failure.lock().unwrap().take() {
            return Err(failure);
        }
        let revoked = self.revoked.clone();
        let lifetime = if self.expired.load(SeqCst) { Duration::ZERO } else { Duration::from_secs(60) };
        Ok(RpcLease {
            session: SecretValue::new("t3-session").unwrap(),
            expires: Instant::now() + lifetime,
            _revocation: RevocationHandle::new(move || {
                revoked.fetch_add(1, SeqCst);
            }),
        })
    }
}

struct Fixture {
    state: TempDir,
    userdata: TempDir,
    shared: TempDir,
    login: String,
    sessions: Arc<Sessions>,
    service: Arc<T3Pending>,
    port: AtomicU16,
    now_s: Arc<AtomicU64>,
    halted: Arc<AtomicBool>,
}

impl Fixture {
    /// An enrolled owner and an empty T3 database.
    fn new() -> Self {
        let state = TempDir::new("t3-owner");
        let userdata = TempDir::new("t3-userdata");
        let shared = TempDir::new("t3-claims");
        database(userdata.path());
        write_runtime(userdata.path(), 1, 1);
        let sessions = Arc::new(Sessions::default());
        Self {
            login: test_owner::enrolled(state.path(), ENV, NOW_S),
            service: Arc::new(T3Pending::with(sessions.clone(), Some(shared.path().into()))),
            state,
            userdata,
            shared,
            sessions,
            port: AtomicU16::new(1),
            now_s: Arc::new(AtomicU64::new(NOW_S)),
            halted: Arc::default(),
        }
    }

    fn with_approval() -> Self {
        let it = Self::new();
        ask(it.userdata.path(), "command", live_capability(true), approval_item());
        it
    }

    fn with_questions(questions: Value) -> Self {
        let it = Self::new();
        ask(it.userdata.path(), "user_input", live_capability(false), json!({"questions":questions}));
        it
    }

    fn db(&self) -> Connection {
        Connection::open(self.userdata.path().join("statev2.sqlite")).unwrap()
    }

    fn live(&self) -> LiveServices {
        services(self.userdata.path(), self.port.load(SeqCst))
    }

    /// Put a fresh loopback T3 behind this installation.
    fn connect(&self, steps: Vec<Step>) -> Served {
        let (port, served) = serve(steps);
        write_runtime(self.userdata.path(), port, 1);
        self.port.store(port, SeqCst);
        served
    }

    fn as_owner<T>(&self, run: impl FnOnce(&OwnerContext<'_>) -> T) -> T {
        let (now_s, halted) = (|| self.now_s.load(SeqCst), || self.halted.load(SeqCst));
        run(&OwnerContext {
            auth_root: self.state.path(),
            state_dir: self.state.path(),
            environment: ENV,
            session: self.proof(),
            now_s: &now_s,
            halted: &halted,
        })
    }

    fn proof(&self) -> auth_store::owner::OwnerSession {
        test_owner::proof(self.state.path(), ENV, &self.login, NOW_S).unwrap()
    }

    fn human(&self) -> HumanSession {
        let mut token = BearerToken::new(BEARER).unwrap();
        token.browser = Browser::Session(Sha256::digest(&self.login).into());
        let cookie = format!("{}={}", token.session_cookie(), self.login);
        let raw = format!("POST / HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n");
        HumanSession::verify(&parse_head(raw.as_bytes()).unwrap(), Some(&token), &self.proof()).unwrap()
    }

    fn list(&self) -> ApprovalSection {
        self.as_owner(|owner| list(&self.service, owner, &self.live()))
    }

    /// The only card.
    fn card(&self) -> ApprovalCard {
        let mut section = self.list();
        assert_eq!((section.status, section.items.len()), (ApprovalAvailability::Ok, 1));
        section.items.remove(0)
    }

    fn reply_with(&self, service: &T3Pending, id: &str, input: &ApprovalRespondInput) -> Result<ApprovalReceipt, BridgeError> {
        self.as_owner(|owner| reply(service, owner, self.human(), &self.live(), id, input))
    }

    fn reply(&self, id: &str, input: &ApprovalRespondInput) -> Result<ApprovalReceipt, BridgeError> {
        self.reply_with(&self.service, id, input)
    }

    /// The refusal of a reply that must not have been sent.
    fn refusal(&self, id: &str, input: &ApprovalRespondInput) -> BridgeError {
        self.reply(id, input).err().expect("the reply was accepted")
    }

    fn check(&self, card: &ApprovalCard, attempt: &str) -> ApprovalOutcome {
        let input = ApprovalCheckInput {
            revision: card.revision.clone(),
            action_sha256: card.action_sha256.clone(),
            attempt_id: attempt.into(),
        };
        self.as_owner(|owner| check(&self.service, owner, &self.live(), &card.id, &input)).unwrap().status
    }

    fn acquired(&self) -> usize {
        self.sessions.acquired.load(SeqCst)
    }

    fn claims(&self) -> PathBuf {
        journal::claims(self.shared.path(), "fixture-installation")
    }

    fn close(&self, status: &str) {
        close(self.userdata.path(), status);
    }
}

pub(crate) fn services(userdata: &Path, port: u16) -> LiveServices {
    let mut live = LiveServices::new().with_service_prober(Arc::new(PortProbe(port, true)));
    live.bridge_userdata = Some(userdata.into());
    live
}

/// The columns this bridge reads, with T3's names.
pub(crate) fn database(dir: &Path) {
    std::fs::write(dir.join("environment-id"), "fixture-installation\n").unwrap();
    Connection::open(dir.join("statev2.sqlite")).unwrap().execute_batch(&format!("
        CREATE TABLE effect_sql_migrations(migration_id INTEGER);
        CREATE TABLE projection_projects(project_id TEXT, title TEXT, deleted_at TEXT, archived_at TEXT);
        CREATE TABLE orchestration_v2_projection_threads(
            thread_id TEXT, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT);
        CREATE TABLE orchestration_v2_projection_runs(run_id TEXT, thread_id TEXT, status TEXT, completed_at TEXT);
        CREATE TABLE orchestration_v2_projection_nodes(node_id TEXT, thread_id TEXT, run_id TEXT);
        CREATE TABLE orchestration_v2_projection_runtime_requests(runtime_request_id TEXT, thread_id TEXT,
            node_id TEXT, kind TEXT, status TEXT, created_at TEXT, resolved_at TEXT, payload_json TEXT);
        CREATE TABLE orchestration_v2_projection_turn_items(turn_item_id TEXT, thread_id TEXT, run_id TEXT,
            node_id TEXT, type TEXT, status TEXT, payload_json TEXT);
        INSERT INTO effect_sql_migrations VALUES ({});
        INSERT INTO projection_projects VALUES ('project-1', 'Fixture project', NULL, NULL);
        INSERT INTO orchestration_v2_projection_threads VALUES ('{THREAD}', 'project-1', 'Fixture thread', NULL, NULL);
        INSERT INTO orchestration_v2_projection_runs VALUES ('run-1', '{THREAD}', 'waiting', NULL);",
        projection::PROVEN_MIGRATION)).unwrap();
}

fn live_capability(feedback: bool) -> Value {
    if feedback {
        json!({"type":"live", "providerSessionId":"session-1", "supportsFeedback":true})
    } else {
        json!({"type":"live", "providerSessionId":"session-1"})
    }
}

pub(crate) fn approval_item() -> Value {
    json!({"prompt":"git push origin dev", "reason":"Publishes the branch.", "requestKind":"command",
        "options":[{"decision":"accept", "label":"Allow"}, {"decision":"decline", "label":"Deny"}]})
}

/// Add an approval that waits for an answer.
pub(crate) fn ask_approval(dir: &Path) {
    ask(dir, "command", live_capability(true), approval_item());
}

fn ask(dir: &Path, kind: &str, capability: Value, content: Value) {
    ask_as(dir, REQUEST, "1", kind, capability, content);
}

fn ask_as(dir: &Path, request: &str, n: &str, kind: &str, capability: Value, content: Value) {
    let (node, item, native) = (format!("node-{n}"), format!("item-{n}"), format!("native-{n}"));
    let item_type = if kind == "command" { "approval_request" } else { "user_input_request" };
    let payload = json!({"createdAt":CREATED, "id":request, "kind":kind, "nodeId":node, "providerTurnId":"turn-1",
        "nativeRequestRef":{"driver":"codex", "nativeId":native, "strength":"strong"}, "resolvedAt":null,
        "responseCapability":capability, "status":"pending"});
    let mut body = json!({"id":item, "threadId":THREAD, "runId":"run-1", "nodeId":node, "type":item_type,
        "requestId":request, "providerThreadId":"provider-1", "providerTurnId":"turn-1", "nativeItemRef":{},
        "parentItemId":null, "ordinal":1, "status":"waiting", "title":null, "startedAt":CREATED,
        "completedAt":null, "updatedAt":CREATED});
    body.as_object_mut().unwrap().extend(content.as_object().unwrap().clone());
    let db = Connection::open(dir.join("statev2.sqlite")).unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_nodes VALUES (?1, ?2, 'run-1')", [&node, THREAD]).unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_runtime_requests VALUES (?1, ?2, ?3, ?4, 'pending', ?5, NULL, ?6)",
        params![request, THREAD, node, kind, CREATED, payload.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES (?1, ?2, 'run-1', ?3, ?4, 'waiting', ?5)",
        params![item, THREAD, node, item_type, body.to_string()],
    )
    .unwrap();
}

/// Close every request the way T3 does.
fn close(dir: &Path, status: &str) {
    let db = Connection::open(dir.join("statev2.sqlite")).unwrap();
    db.execute(
        "UPDATE orchestration_v2_projection_runtime_requests SET status = ?1, resolved_at = ?2,
         payload_json = json_set(payload_json, '$.status', ?1, '$.resolvedAt', ?2, '$.decision', 'accept')",
        [status, CREATED],
    )
    .unwrap();
}

fn option(label: &str) -> Value {
    json!({"label":label, "description":"About this."})
}

fn question(id: &str, options: &[&str], extra: Value) -> Value {
    let options: Vec<_> = options.iter().map(|label| option(label)).collect();
    let mut out = json!({"id":id, "header":"Choice", "question":format!("What about {id}?"), "options":options});
    out.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    out
}

pub(crate) fn accept() -> Value {
    json!({"kind":"approval", "decision":"accept"})
}

pub(crate) fn input(card: &ApprovalCard, attempt: &str, reply: Value) -> ApprovalRespondInput {
    serde_json::from_value(json!({"revision":card.revision, "action_sha256":card.action_sha256,
        "attemptId":attempt, "reply":reply}))
    .unwrap()
}

/// T3 taking one reply. The command arrives on the channel.
pub(crate) fn accepting() -> (Vec<Step>, mpsc::Receiver<Value>) {
    let (sent, received) = mpsc::channel();
    let take = move |command: &Value| sent.send(command.clone()).unwrap();
    (vec![issue("ticket"), socket_with(take, vec![RECEIPT.into()], false)], received)
}

/// A server that upgrades one socket and must get no command on it.
fn never_commanded() -> Vec<Step> {
    vec![issue("ticket"), socket_with(|_| panic!("a command was sent"), vec![], false)]
}

fn reply_sql(it: &Fixture, sql: &str) {
    assert_ne!(it.db().execute(sql, []).unwrap(), 0, "{sql}");
}

#[test]
fn a_card_shows_what_t3_asked_and_nothing_else() {
    let it = Fixture::with_approval();
    let card = it.card();
    assert!(valid_id(&card.id));
    assert_eq!(serde_json::to_value(&card).unwrap(), json!({
        "id":card.id, "revision":card.revision, "action_sha256":card.action_sha256, "thread_id":THREAD,
        "run_id":"run-1", "project_id":"project-1", "requested_by":"codex", "requested_at":CREATED,
        "state":"pending", "body":{"kind":"approval", "title":"Run a command", "action":"git push origin dev",
            "target":"Fixture project / Fixture thread", "scope":"This request only",
            "effect":"Publishes the branch.", "allowed":["accept", "decline"]}}));

    let it = Fixture::with_questions(json!([
        question("branch", &["dev", "staging"], json!({"allowCustomAnswer":true})),
        question("checks", &["lint", "test"], json!({"multiSelect":true, "required":false})),
        question("note", &[], json!({})),
    ]));
    let ApprovalBody::Question { questions } = it.card().body else { panic!("not a question") };
    let shape: Vec<_> = questions
        .iter()
        .map(|q| (q.mode, q.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), q.allow_text, q.required))
        .collect();
    assert_eq!(shape, [
        (ApprovalInputMode::Single, vec!["dev", "staging"], true, true),
        (ApprovalInputMode::Multiple, vec!["lint", "test"], false, false),
        (ApprovalInputMode::Text, vec![], true, true),
    ]);
    assert_eq!((it.acquired(), it.claims().exists()), (0, false));
}

#[test]
fn rows_with_a_broken_link_never_become_cards() {
    const REQUESTS: &str = "UPDATE orchestration_v2_projection_runtime_requests SET ";
    const ITEMS: &str = "UPDATE orchestration_v2_projection_turn_items SET ";
    for (table, change) in [
        (REQUESTS, "node_id = 'other'"),
        (REQUESTS, "kind = 'user_input'"),
        (REQUESTS, "kind = 'unknown'"),
        (REQUESTS, "created_at = '2026-12-02T00:00:00.000Z'"),
        (REQUESTS, "created_at = 'yesterday'"),
        (REQUESTS, "payload_json = json_set(payload_json, '$.id', 'runtime-request:other')"),
        (REQUESTS, "payload_json = json_set(payload_json, '$.nodeId', 'other')"),
        (REQUESTS, "payload_json = json_set(payload_json, '$.status', 'resolved')"),
        (REQUESTS, "payload_json = json_set(payload_json, '$.surprise', 1)"),
        (REQUESTS, "payload_json = json_set(payload_json, '$.responseCapability.type', 'later')"),
        (REQUESTS, "payload_json = '{\"id\":1,' || substr(payload_json, 2)"),
        (REQUESTS, "payload_json = '{'"),
        (ITEMS, "thread_id = 'other'"),
        (ITEMS, "run_id = 'other'"),
        (ITEMS, "node_id = 'other'"),
        (ITEMS, "status = 'completed'"),
        (ITEMS, "type = 'user_input_request'"),
        (ITEMS, "payload_json = json_set(payload_json, '$.requestId', 'other')"),
        (ITEMS, "payload_json = json_set(payload_json, '$.threadId', 'other')"),
        (ITEMS, "payload_json = json_set(payload_json, '$.runId', 'other')"),
        (ITEMS, "payload_json = json_set(payload_json, '$.surprise', 1)"),
        (ITEMS, "payload_json = json_set(payload_json, '$.requestKind', 'patch')"),
        (ITEMS, "payload_json = json_set(payload_json, '$.prompt', printf('%.*c', 70000, 'x'))"),
        ("INSERT INTO orchestration_v2_projection_turn_items ",
            "SELECT 'item-2', thread_id, run_id, node_id, type, status, payload_json FROM orchestration_v2_projection_turn_items"),
        ("UPDATE orchestration_v2_projection_runs SET ", "completed_at = 'done'"),
    ] {
        // Listing needs no login of its own, so skip the slow enrollment.
        let dir = TempDir::new("t3-links");
        database(dir.path());
        write_runtime(dir.path(), 1, 1);
        ask_approval(dir.path());
        let service = T3Pending::with(Arc::new(Sessions::default()), Some(dir.path().join("claims")));
        let count = || cards(&service, &services(dir.path(), 1)).map(|s| (s.status, s.items.len()));
        assert_eq!(count(), Ok((ApprovalAvailability::Ok, 1)));
        let db = Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute(&format!("{table}{change}"), []).unwrap();
        assert!(!matches!(count(), Ok((_, 1..)) | Ok((ApprovalAvailability::Ok, _))), "{table}{change}");
    }
}

#[test]
fn closed_archived_and_deleted_requests_are_simply_absent() {
    for sql in [
        "UPDATE orchestration_v2_projection_runtime_requests SET status = 'resolved', resolved_at = 'now'",
        "UPDATE orchestration_v2_projection_runtime_requests SET thread_id = 'gone'",
        "UPDATE orchestration_v2_projection_threads SET archived_at = 'now'",
        "UPDATE orchestration_v2_projection_threads SET deleted_at = 'now'",
        "UPDATE projection_projects SET archived_at = 'now'",
        "UPDATE projection_projects SET deleted_at = 'now'",
    ] {
        let dir = TempDir::new("t3-absent");
        database(dir.path());
        write_runtime(dir.path(), 1, 1);
        ask_approval(dir.path());
        Connection::open(dir.path().join("statev2.sqlite")).unwrap().execute(sql, []).unwrap();
        let section = cards(&T3Pending::with(Arc::new(Sessions::default()), None), &services(dir.path(), 1));
        assert_eq!(section.map(|s| (s.status, s.items.len())), Ok((ApprovalAvailability::Ok, 0)), "{sql}");
    }
}

#[test]
fn an_unreadable_t3_is_reported_and_never_shown_as_empty() {
    let status = |change: &dyn Fn(&Path)| {
        let dir = TempDir::new("t3-unreadable");
        database(dir.path());
        write_runtime(dir.path(), 1, 1);
        change(dir.path());
        cards(&T3Pending::with(Arc::new(Sessions::default()), None), &services(dir.path(), 1)).err()
    };
    let sql = |dir: &Path, sql: &str| {
        Connection::open(dir.join("statev2.sqlite")).unwrap().execute_batch(sql).unwrap();
    };
    assert_eq!(status(&|_| ()), None);
    let unsupported = Some(ApprovalAvailability::Unsupported);
    assert_eq!(status(&|d| sql(d, "DROP TABLE orchestration_v2_projection_runtime_requests")), unsupported);
    assert_eq!(status(&|d| sql(d, "ALTER TABLE orchestration_v2_projection_nodes DROP COLUMN run_id")), unsupported);
    assert_eq!(status(&|d| sql(d, "DROP TABLE effect_sql_migrations")), unsupported);
    assert_eq!(status(&|d| std::fs::remove_file(d.join("environment-id")).unwrap()), unsupported);
    let unavailable = Some(ApprovalAvailability::Unavailable);
    assert_eq!(status(&|d| std::fs::remove_file(d.join("statev2.sqlite")).unwrap()), unavailable);
    assert_eq!(status(&|d| std::fs::write(d.join("statev2.sqlite"), "not a database, at all").unwrap()), unavailable);
    assert_eq!(status(&|d| write_runtime(d, 2, 1)), unavailable);
    let mut live = LiveServices::new().with_service_prober(Arc::new(PortProbe(1, false)));
    live.bridge_userdata = Some(PathBuf::from("unused"));
    let offline = cards(&T3Pending::new(), &live);
    assert_eq!(offline.err(), Some(ApprovalAvailability::Offline));
}

#[test]
fn requests_that_are_not_fully_understood_can_be_read_but_not_answered() {
    let command = |content: Value| ("command", live_capability(false), content);
    let ask_user = |questions: Value| ("user_input", live_capability(false), json!({"questions":questions}));
    let edited = |key: &str, value: Value| {
        let mut item = approval_item();
        item[key] = value;
        command(item)
    };
    let mut silent = approval_item();
    silent.as_object_mut().unwrap().remove("options");
    let key = format!("sk-ant-{}", "a".repeat(40));
    let twice = json!([option("dev"), option("dev")]);
    for (name, (kind, capability, content)) in [
        ("no list of decisions", command(silent)),
        ("only wider decisions", edited("options", json!([{"decision":"acceptForSession", "label":"Always"}]))),
        ("a repeated decision",
            edited("options", json!([{"decision":"accept", "label":"Yes"}, {"decision":"accept", "label":"No"}]))),
        ("an unknown override", edited("fullAccessOverride", json!("later"))),
        ("a hidden character", edited("prompt", json!("git push\u{202e} origin"))),
        ("a credential in the command", edited("prompt", json!(format!("login {key}")))),
        ("an empty command", edited("prompt", json!(" "))),
        ("the next chat message answers",
            ("user_input", json!({"type":"message"}), json!({"questions":[question("a", &["b"], json!({}))]}))),
        ("two options with one answer", ask_user(json!([question("a", &[], json!({"options":twice}))]))),
        ("two questions with one ID", ask_user(json!([question("a", &["b"], json!({})), question("a", &["b"], json!({}))]))),
        ("several answers without options", ask_user(json!([question("a", &[], json!({"multiSelect":true}))]))),
        ("a typed password", ask_user(json!([question("password", &[], json!({}))]))),
    ] {
        let it = Fixture::new();
        ask(it.userdata.path(), kind, capability, content);
        let card = it.card();
        assert_eq!(card.state, ApprovalCardState::Unavailable, "{name}");
        let shown = serde_json::to_string(&card).unwrap();
        assert!(!shown.contains(&key) && !shown.contains('\u{202e}'), "{name}: {shown}");
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::ReviewInT3, "{name}");
        assert_eq!(it.acquired(), 0, "{name}");
    }

    let it = Fixture::with_approval();
    it.db().execute("UPDATE effect_sql_migrations SET migration_id = migration_id + 1", []).unwrap();
    assert_eq!(it.card().state, ApprovalCardState::Unavailable, "another T3 schema version");
}

/// T3 keeps answers in the thread, so a secret must be typed in T3's own card.
#[test]
fn a_question_that_wants_a_secret_offers_no_input() {
    for (id, extra) in [("api key", json!({})), ("otp", json!({"options":[option("Skip")], "allowCustomAnswer":true}))] {
        let it = Fixture::with_questions(json!([question("branch", &["dev"], json!({})), question(id, &[], extra)]));
        let card = it.card();
        let ApprovalBody::Secret { hint, .. } = &card.body else { panic!("{id} is not a secret card") };
        assert!(hint.contains(id));
        let text = json!({"kind":"question", "answers":[{"kind":"text", "question_id":"q-0", "text":"typed"}]});
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, text)), BridgeError::ReviewInT3);
    }
    // Choosing between fixed options is not typing a secret.
    let it = Fixture::with_questions(json!([question("token", &["Rotate it", "Keep it"], json!({}))]));
    assert_eq!(it.card().state, ApprovalCardState::Pending);
}

#[test]
fn card_ids_are_opaque_and_upstream_ids_are_bounded() {
    let hex = "0123456789abcdef".repeat(3);
    assert!(valid_id(&format!("t3r-{hex}")));
    for bad in ["", "t3r-", REQUEST, &hex, &format!("apr-{hex}"), &format!("t3r-{hex}0"), &format!("t3r-{}", &hex[1..]),
        &format!("t3r-{}", hex.to_uppercase()), &format!("T3R-{hex}"), &format!("t3r-{hex}%30")] {
        assert!(!valid_id(bad), "{bad}");
    }
    for (request, shown) in [
        (format!("runtime-request:{}", "a".repeat(2048 - 16)), true),
        (format!("runtime-request:{}", "a".repeat(2049 - 16)), false),
        (String::new(), false),
        ("runtime-request:a b".into(), false),
        ("runtime-request:a\u{e9}".into(), false),
        ("runtime-request:a%3Ab".into(), true),
    ] {
        let it = Fixture::new();
        ask_as(it.userdata.path(), &request, "1", "command", live_capability(true), approval_item());
        assert_eq!(it.list().items.len(), usize::from(shown), "{} bytes", request.len());
        if !shown {
            continue;
        }
        let card = it.card();
        let (steps, sent) = accepting();
        let served = it.connect(steps);
        // A new port is a new runtime, so the owner has to review again.
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::Stale);
        it.reply(&card.id, &input(&it.card(), ATTEMPT, accept())).unwrap();
        finish(served);
        assert_eq!(sent.recv().unwrap()["requestId"], request);
    }
}

#[test]
fn a_long_list_is_cut_and_says_so() {
    let it = Fixture::new();
    for n in 0..=projection::MAX_ROWS {
        let request = format!("runtime-request:{n}");
        ask_as(it.userdata.path(), &request, &n.to_string(), "command", live_capability(true), approval_item());
    }
    let section = it.list();
    assert!(section.truncated);
    assert_eq!((section.status, section.items.len()), (ApprovalAvailability::Ok, projection::MAX_ROWS));
}

#[test]
fn a_reply_sends_one_exact_command_and_keeps_no_text() {
    let it = Fixture::with_approval();
    let (steps, sent) = accepting();
    let served = it.connect(steps);
    let card = it.card();
    let reply = json!({"kind":"approval", "decision":"decline", "feedback":"Use the staging branch."});
    let receipt = it.reply(&card.id, &input(&card, ATTEMPT, reply)).unwrap();
    assert_eq!(serde_json::to_value(&receipt).unwrap(), json!({"schema_version":1, "ok":true, "id":card.id,
        "revision":card.revision, "action_sha256":card.action_sha256, "attemptId":ATTEMPT, "status":"recorded",
        "sequence":"42"}));
    assert_eq!(finish(served), [BOUND.to_owned(), upgrade("ticket")]);

    let mut command = sent.recv().unwrap();
    let id = command["commandId"].take();
    let root = id.as_str().unwrap().strip_prefix("orbis:").unwrap();
    assert!(lower_hex(root, 64), "{root}");
    assert_eq!(command, json!({"type":"runtime-request.respond", "commandId":null, "threadId":THREAD,
        "requestId":REQUEST, "decision":"decline", "feedback":"Use the staging branch.", "createdBy":"user",
        "creationSource":"web"}));
    assert_eq!((it.acquired(), it.sessions.revoked.load(SeqCst)), (1, 1));

    assert_eq!(it.card().state, ApprovalCardState::Recorded);
    assert_eq!(it.check(&card, ATTEMPT), ApprovalOutcome::Recorded);
    assert!(it.claims().join("execution-journal.json").exists());
    for file in std::fs::read_dir(it.claims()).unwrap().map(Result::unwrap) {
        let Ok(bytes) = std::fs::read(file.path()) else { continue };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        for private in ["staging", THREAD, "fixture-1", "run-1", "t3-session", "ticket", ATTEMPT, &it.login] {
            assert!(!text.contains(private), "{private} is in {:?}", file.file_name());
        }
    }
}

#[test]
fn answers_use_t3s_own_ids_values_and_order() {
    let valued = json!([{"label":"Development", "description":"", "value":"dev"}, option("staging")]);
    let it = Fixture::with_questions(json!([
        question("branch", &[], json!({"options":valued})),
        question("checks", &["lint", "test", "build"], json!({"multiSelect":true})),
        question("note", &[], json!({})),
        question("other", &["a"], json!({"allowCustomAnswer":true})),
        question("skipped", &["a"], json!({"required":false})),
    ]));
    let (steps, sent) = accepting();
    let served = it.connect(steps);
    let card = it.card();
    let ApprovalBody::Question { questions: q } = &card.body else { panic!("not a question") };
    let reply = json!({"kind":"question", "answers":[
        {"kind":"text", "question_id":q[3].id, "text":"Something else"},
        {"kind":"multiple", "question_id":q[1].id, "option_ids":[q[1].options[2].id, q[1].options[0].id]},
        {"kind":"single", "question_id":q[0].id, "option_id":q[0].options[0].id},
        {"kind":"text", "question_id":q[2].id, "text":"Line one\nline two"},
    ]});
    let receipt = it.reply(&card.id, &input(&card, ATTEMPT, reply)).unwrap();
    assert_eq!(receipt.status, ApprovalOutcome::Recorded);
    finish(served);
    let command = sent.recv().unwrap();
    assert_eq!(command["answers"], json!({"branch":"dev", "checks":["lint", "build"],
        "note":"Line one\nline two", "other":"Something else"}));
    assert!(command.get("feedback").is_none() && command.get("decision").is_none());
}

#[test]
fn a_reply_that_does_not_fit_the_card_reserves_and_sends_nothing() {
    let approval = Fixture::with_approval();
    let decide = |decision: &str, feedback: Value| json!({"kind":"approval", "decision":decision, "feedback":feedback});
    let text = |id: &str, text: &str| json!({"kind":"text", "question_id":id, "text":text});
    let one = |answer: Value| json!({"kind":"question", "answers":[answer]});
    let card = approval.card();
    for reply in [
        // T3 did not offer to cancel.
        decide("cancel", Value::Null),
        decide("accept", json!("")),
        decide("accept", json!("x".repeat(501))),
        decide("accept", json!("two\nlines")),
        decide("accept", json!("hidden\u{200b}")),
        one(text("q", "yes")),
    ] {
        assert_eq!(approval.refusal(&card.id, &input(&card, ATTEMPT, reply.clone())), BridgeError::Invalid, "{reply}");
    }

    let it = Fixture::with_questions(json!([
        question("branch", &["dev", "staging"], json!({})),
        question("checks", &["lint", "test"], json!({"multiSelect":true, "required":false})),
        question("note", &[], json!({"required":false})),
    ]));
    let card = it.card();
    let ApprovalBody::Question { questions: q } = &card.body else { panic!("not a question") };
    let single = |question: &str, option: &str| json!({"kind":"single", "question_id":question, "option_id":option});
    let many = |options: &[&str]| json!({"kind":"multiple", "question_id":q[1].id, "option_ids":options});
    let dev = single(&q[0].id, &q[0].options[0].id);
    let lint = q[1].options[0].id.as_str();
    for (name, answers) in [
        ("none", vec![]),
        ("the required one is missing", vec![many(&[lint])]),
        ("one question twice", vec![dev.clone(), dev.clone()]),
        ("T3's question ID", vec![single("branch", &q[0].options[0].id)]),
        ("a label as the option", vec![single(&q[0].id, "dev")]),
        ("another question's option", vec![single(&q[0].id, lint)]),
        ("one option where several are allowed", vec![dev.clone(), single(&q[1].id, lint)]),
        ("no options", vec![dev.clone(), many(&[])]),
        ("one option twice", vec![dev.clone(), many(&[lint, lint])]),
        ("an unknown option", vec![dev.clone(), many(&[lint, "o-0"])]),
        ("text where it is not allowed", vec![text(&q[0].id, "main")]),
        ("blank text", vec![dev.clone(), text(&q[2].id, " ")]),
        ("long text", vec![dev.clone(), text(&q[2].id, &"x".repeat(2_001))]),
        ("hidden text", vec![dev.clone(), text(&q[2].id, "a\u{202e}b")]),
    ] {
        let reply = json!({"kind":"question", "answers":answers});
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, reply)), BridgeError::Invalid, "{name}");
    }
    assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::Invalid);

    for attempt in ["", "1", "11111111-2222-1333-8444-555555555555", "11111111-2222-4333-C444-555555555555"] {
        assert_eq!(it.refusal(&card.id, &input(&card, attempt, one(dev.clone()))), BridgeError::Invalid, "{attempt}");
    }
    let mut upper = input(&card, ATTEMPT, one(dev));
    upper.revision = "A".repeat(64);
    assert_eq!(it.refusal(&card.id, &upper), BridgeError::Invalid);
    for it in [&approval, &it] {
        assert_eq!((it.acquired(), it.card().state), (0, ApprovalCardState::Pending));
    }
}

/// Bodies are typed before they reach the bridge, so these never become a reply.
#[test]
fn unknown_or_mixed_fields_are_not_a_reply() {
    for reply in [
        json!({"kind":"approval", "decision":"acceptForSession"}),
        json!({"kind":"approval", "decision":"accept_for_session"}),
        json!({"kind":"approval", "decision":"accept", "answers":[]}),
        json!({"kind":"approval", "decision":"accept", "secret":"typed"}),
        json!({"kind":"question", "answers":[], "feedback":"typed"}),
        json!({"kind":"question", "answers":{"q":"a"}}),
        json!({"kind":"secret", "value":"typed"}),
        json!({"decision":"accept"}),
    ] {
        let body = json!({"revision":"", "action_sha256":"", "attemptId":"", "reply":reply});
        assert!(serde_json::from_value::<ApprovalRespondInput>(body).is_err(), "{reply}");
    }
    let labelled = json!({"revision":"", "action_sha256":"", "attemptId":"", "reply":accept(), "createdBy":"user"});
    assert!(serde_json::from_value::<ApprovalRespondInput>(labelled).is_err());
}

#[test]
fn a_card_that_changed_after_review_is_refused() {
    for (sql, expected) in [
        ("UPDATE orchestration_v2_projection_turn_items SET payload_json = json_set(payload_json, '$.prompt', 'rm -r build')",
            BridgeError::Stale),
        // Only the hidden label changed. The owner still has to look again.
        ("UPDATE orchestration_v2_projection_turn_items SET payload_json = json_set(payload_json, '$.options[0].label', 'Go')",
            BridgeError::Stale),
        // The same request ID for another occurrence is another card.
        ("UPDATE orchestration_v2_projection_runtime_requests SET payload_json =
            json_set(payload_json, '$.nativeRequestRef.nativeId', 'native-2')", BridgeError::NotFound),
        ("UPDATE orchestration_v2_projection_runs SET completed_at = 'done'", BridgeError::NotFound),
        ("DELETE FROM orchestration_v2_projection_runtime_requests", BridgeError::NotFound),
    ] {
        let it = Fixture::with_approval();
        let card = it.card();
        reply_sql(&it, sql);
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), expected, "{sql}");
        assert_eq!(it.acquired(), 0);
    }
    let it = Fixture::with_approval();
    let card = it.card();
    write_runtime(it.userdata.path(), 1, 2);
    assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::Stale, "T3 restarted");
    assert_eq!(it.refusal(REQUEST, &input(&card, ATTEMPT, accept())), BridgeError::NotFound);
}

/// Each change happens after the claim and before the frame.
#[test]
fn a_change_during_the_request_sends_no_command_and_frees_the_card() {
    let cases: Vec<(&str, BridgeError, MakeChange)> = vec![
        ("logout", BridgeError::Revoked, |it| {
            let (root, login) = (it.state.path().to_owned(), it.login.clone());
            Box::new(move || {
                auth_store::session(&root, ENV, "127.0.0.1", NOW_S, Some(&login), true).unwrap();
            })
        }),
        ("login expired", BridgeError::Revoked, |it| {
            let now_s = it.now_s.clone();
            Box::new(move || now_s.store(LONG_AFTER_S, SeqCst))
        }),
        ("login store lost", BridgeError::Revoked, |it| {
            let store = it.state.path().join("auth").join("auth.enc");
            Box::new(move || std::fs::remove_file(store).unwrap())
        }),
        ("daemon stopping", BridgeError::Stopped, |it| {
            let halted = it.halted.clone();
            Box::new(move || halted.store(true, SeqCst))
        }),
        ("ESTOP", BridgeError::Stopped, |it| {
            let root = it.state.path().to_owned();
            Box::new(move || crate::estop::engage(&root, None, chrono::Utc::now()).unwrap())
        }),
        ("thread handoff", BridgeError::NotOwned, |it| {
            let root = it.state.path().to_owned();
            Box::new(move || crate::t3_handoff::tests::start_drain(&root, THREAD))
        }),
        ("another writer", BridgeError::NotWriter, |it| {
            let service = it.service.clone();
            Box::new(move || *service.writer.lock().unwrap() = None)
        }),
        ("T3 restarted", BridgeError::Stale, |it| {
            let (dir, port) = (it.userdata.path().to_owned(), it.port.load(SeqCst));
            Box::new(move || write_runtime(&dir, port, 2))
        }),
        ("answered in T3", BridgeError::Stale, |it| {
            let dir = it.userdata.path().to_owned();
            Box::new(move || close(&dir, "resolved"))
        }),
        ("another command", BridgeError::Stale, |it| {
            let db = it.db();
            Box::new(move || {
                db.execute("UPDATE orchestration_v2_projection_turn_items
                    SET payload_json = json_set(payload_json, '$.prompt', 'rm -r build')", []).unwrap();
            })
        }),
        ("T3 session expired", BridgeError::RpcUnavailable, |it| {
            let sessions = it.sessions.clone();
            Box::new(move || sessions.expired.store(true, SeqCst))
        }),
    ];
    for (name, expected, change) in cases {
        let it = Fixture::with_approval();
        let served = it.connect(never_commanded());
        let card = it.card();
        *it.sessions.during.lock().unwrap() = Some(change(&it));
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), expected, "{name}");
        let log = finish(served);
        assert_eq!(log[1], format!("{} without a command", upgrade("ticket")), "{name}");
        assert_eq!((it.acquired(), it.sessions.revoked.load(SeqCst)), (1, 1), "{name}");
        let states = journal::states(&it.claims(), std::slice::from_ref(&card.id)).unwrap();
        assert!(states.is_empty(), "{name} left a claim");
    }
}

#[test]
fn nothing_starts_while_orbis_may_not_send() {
    let refused = |expected: BridgeError, change: &dyn Fn(&Fixture)| {
        let it = Fixture::with_approval();
        let card = it.card();
        change(&it);
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), expected);
        assert_eq!(it.acquired(), 0);
    };
    refused(BridgeError::Stopped, &|it| it.halted.store(true, SeqCst));
    refused(BridgeError::Stopped, &|it| crate::estop::engage(it.state.path(), None, chrono::Utc::now()).unwrap());
    refused(BridgeError::NotOwned, &|it| crate::t3_handoff::tests::start_drain(it.state.path(), THREAD));
    refused(BridgeError::Busy, &|it| it.service.in_flight.store(2, SeqCst));
    refused(BridgeError::T3Unavailable, &|it| it.port.store(2, SeqCst));
}

#[test]
fn the_shipping_service_shows_cards_but_cannot_reply() {
    let it = Fixture::with_approval();
    let pinned = it.card();
    let shipping = T3Pending::with(Arc::new(session::Unissued), Some(it.shared.path().into()));
    let section = it.as_owner(|owner| list(&shipping, owner, &it.live()));
    assert_eq!(section.items[0].state, ApprovalCardState::Unavailable);
    let refused = it.reply_with(&shipping, &pinned.id, &input(&pinned, ATTEMPT, accept()));
    assert_eq!(refused.err(), Some(BridgeError::RpcUnavailable));
    assert!(!it.claims().exists(), "a reply that cannot be sent must not reserve the card");
}

#[test]
fn many_tabs_send_one_command() {
    let it = Fixture::with_approval();
    let (steps, sent) = accepting();
    let served = it.connect(steps);
    let card = it.card();
    let tabs = 6;
    let start = Barrier::new(tabs);
    let results: Vec<_> = std::thread::scope(|scope| {
        let tabs: Vec<_> = (0..tabs)
            .map(|n| {
                let (it, card, start) = (&it, &card, &start);
                scope.spawn(move || {
                    // Half repeat the first attempt. Half are other attempts at the same card.
                    let attempt = if n % 2 == 0 { ATTEMPT } else { OTHER_ATTEMPT };
                    let input = input(card, attempt, accept());
                    start.wait();
                    it.reply(&card.id, &input).map(|receipt| (receipt.status, receipt.sequence))
                })
            })
            .collect();
        tabs.into_iter().map(|tab| tab.join().unwrap()).collect()
    });
    finish(served);
    assert_eq!(sent.iter().count(), 1);
    assert_eq!(results.iter().filter(|r| matches!(r, Ok((_, Some(_))))).count(), 1, "{results:?}");
    for result in &results {
        assert!(matches!(result, Ok((ApprovalOutcome::Recorded | ApprovalOutcome::Sending, _))
            | Err(BridgeError::Conflict | BridgeError::Busy)), "{result:?}");
    }
    assert_eq!(it.acquired(), 1);
}

#[test]
fn a_repeat_returns_the_first_result_and_a_different_reply_conflicts() {
    let it = Fixture::with_approval();
    let (steps, _sent) = accepting();
    let served = it.connect(steps);
    let card = it.card();
    it.reply(&card.id, &input(&card, ATTEMPT, accept())).unwrap();
    finish(served);
    let decline = json!({"kind":"approval", "decision":"decline"});
    let repeat = || {
        let same = it.reply(&card.id, &input(&card, ATTEMPT, accept())).unwrap();
        assert_eq!((same.status, same.sequence), (ApprovalOutcome::Recorded, None));
        assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, decline.clone())), BridgeError::Conflict);
        assert_eq!(it.refusal(&card.id, &input(&card, OTHER_ATTEMPT, accept())), BridgeError::Conflict);
        assert_eq!(it.check(&card, OTHER_ATTEMPT), ApprovalOutcome::Unknown);
    };
    repeat();
    // T3 closing the request does not turn the first result into something else.
    it.close("resolved");
    repeat();
    assert_eq!(it.check(&card, ATTEMPT), ApprovalOutcome::Recorded);
    assert_eq!(it.acquired(), 1);
}

#[test]
fn only_one_orbis_on_this_computer_sends_replies() {
    let it = Fixture::with_approval();
    let card = it.card();
    // The first daemon takes the lock and keeps it after a refused reply.
    *it.sessions.failure.lock().unwrap() = Some(Failure::Unavailable);
    assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::RpcUnavailable);
    let sessions = Arc::new(Sessions::default());
    let second = T3Pending::with(sessions.clone(), Some(it.shared.path().into()));
    let refused = it.reply_with(&second, &card.id, &input(&card, ATTEMPT, accept()));
    assert_eq!((refused.err(), sessions.acquired.load(SeqCst)), (Some(BridgeError::NotWriter), 0));
    // Another installation of T3 has its own lock.
    std::fs::write(it.userdata.path().join("environment-id"), "another-installation").unwrap();
    let other = it.card();
    assert_ne!(other.id, card.id);
    *sessions.failure.lock().unwrap() = Some(Failure::Refused);
    let refused = it.reply_with(&second, &other.id, &input(&other, ATTEMPT, accept()));
    assert_eq!((refused.err(), sessions.acquired.load(SeqCst)), (Some(BridgeError::Refused), 1));
}

#[test]
fn a_command_without_a_clear_result_is_never_sent_again() {
    let it = Fixture::with_approval();
    let (steps, sent) = accepting();
    let mut steps = steps.into_iter();
    let ticket = steps.next().unwrap();
    drop(steps);
    let closes = socket_with(|_| (), vec![], false);
    let served = it.connect(vec![ticket, closes]);
    let card = it.card();
    let first = it.reply(&card.id, &input(&card, ATTEMPT, accept())).unwrap();
    assert_eq!((first.status, first.sequence), (ApprovalOutcome::Unconfirmed, None));
    finish(served);
    assert_eq!(sent.iter().count(), 0);

    // A new daemon finds the same claim.
    *it.service.writer.lock().unwrap() = None;
    let restarted = T3Pending::with(it.sessions.clone(), Some(it.shared.path().into()));
    let again = it.reply_with(&restarted, &card.id, &input(&card, ATTEMPT, accept())).unwrap();
    assert_eq!(again.status, ApprovalOutcome::Unconfirmed);
    let other = it.reply_with(&restarted, &card.id, &input(&card, OTHER_ATTEMPT, accept()));
    assert_eq!(other.err(), Some(BridgeError::Conflict));
    assert_eq!(it.card().state, ApprovalCardState::Unconfirmed);
    // T3 closing the request does not say whose reply it took.
    it.close("resolved");
    assert_eq!(it.check(&card, ATTEMPT), ApprovalOutcome::Unconfirmed);
    assert_eq!((it.acquired(), it.sessions.revoked.load(SeqCst)), (1, 1));
}

#[test]
fn a_reply_that_t3_refused_can_be_tried_again() {
    let it = Fixture::with_approval();
    let served = it.connect(vec![http(403, "{}".into())]);
    let card = it.card();
    assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::Refused);
    assert_eq!(finish(served), [BOUND]);
    assert_eq!(it.card().state, ApprovalCardState::Pending);
    let (steps, sent) = accepting();
    let served = it.connect(steps);
    let card = it.card();
    assert_eq!(it.reply(&card.id, &input(&card, ATTEMPT, accept())).unwrap().status, ApprovalOutcome::Recorded);
    finish(served);
    assert_eq!(sent.iter().count(), 1);
}

#[test]
fn an_unreadable_claim_journal_stops_replies_and_checks() {
    let it = Fixture::with_approval();
    let card = it.card();
    *it.sessions.failure.lock().unwrap() = Some(Failure::Unavailable);
    assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::RpcUnavailable);
    std::fs::write(it.claims().join("execution-journal.json"), "{").unwrap();
    assert_eq!(it.refusal(&card.id, &input(&card, ATTEMPT, accept())), BridgeError::StateUnavailable);
    assert_eq!(it.card().state, ApprovalCardState::Unavailable);
    let lookup = ApprovalCheckInput {
        revision: card.revision.clone(),
        action_sha256: card.action_sha256.clone(),
        attempt_id: ATTEMPT.into(),
    };
    let checked = it.as_owner(|owner| check(&it.service, owner, &it.live(), &card.id, &lookup));
    assert_eq!(checked.err(), Some(BridgeError::StateUnavailable));
    assert_eq!(it.acquired(), 1);
}

#[test]
fn a_check_reports_only_what_is_known_and_contacts_nothing() {
    let it = Fixture::with_approval();
    let served = it.connect(vec![]);
    let card = it.card();
    assert_eq!(it.check(&card, ATTEMPT), ApprovalOutcome::Unknown);
    it.close("cancelled");
    assert_eq!(it.check(&card, ATTEMPT), ApprovalOutcome::ResolvedElsewhere);
    // An archived thread's request is still closed.
    reply_sql(&it, "UPDATE orchestration_v2_projection_threads SET archived_at = 'now'");
    assert_eq!(it.check(&card, ATTEMPT), ApprovalOutcome::ResolvedElsewhere);
    // A row that vanished proves nothing.
    reply_sql(&it, "DELETE FROM orchestration_v2_projection_runtime_requests");
    assert_eq!(it.check(&card, ATTEMPT), ApprovalOutcome::Unknown);
    assert_eq!((finish(served).len(), it.acquired()), (0, 0));
    assert!(it.service.writer.lock().unwrap().is_none(), "a check must not take the writer lock");
}
