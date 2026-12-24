use super::*;
use crate::web_host_routes::tests::StubPromptExecutor;

struct Fixture {
    config: WebHostConfig,
    store: Arc<Mutex<ThreadStore>>,
    executor: Arc<StubPromptExecutor>,
    accepted: Arc<Mutex<Vec<Value>>>,
    _root: crate::storage::tests::TempDir,
}

fn fixture(label: &str) -> Fixture {
    let root = crate::storage::tests::TempDir::new(label);
    let store = Arc::new(Mutex::new(ThreadStore::open(root.path()).unwrap()));
    let executor = Arc::new(StubPromptExecutor::new("reply"));
    let accepted = Arc::new(Mutex::new(Vec::new()));
    let mut config = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(executor.clone());
    config.journal = Some(Arc::new(durable_turn::Journal::open(root.path()).unwrap()));
    let sink = accepted.clone();
    config.accept_prompt = Some(Arc::new(move |response| {
        assert_eq!(response.status, 202);
        sink.lock().unwrap().push(serde_json::from_slice(&response.body).unwrap());
    }));
    Fixture { config, store, executor, accepted, _root: root }
}

impl Fixture {
    fn send(&self, body: &Value) -> (u16, Value) {
        let snap = Snapshot {
            status: &json!({}),
            providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
        };
        let response = respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&self.config), Utc::now());
        (response.status, serde_json::from_slice(&response.body).unwrap())
    }

    fn turns(&self, id: &str) -> Vec<(String, String)> {
        self.store.lock().unwrap().get_thread(id).unwrap()
            .messages.into_iter().map(|m| (m.role, m.content)).collect()
    }

    fn threads(&self) -> usize {
        self.store.lock().unwrap().list_metadata().unwrap()
            .iter().filter(|thread| thread.id.starts_with("thr_")).count()
    }

    fn runs(&self) -> usize {
        self.executor.recorded.lock().unwrap().len()
    }
}

fn prompt(create_thread: Value, extra: Value) -> Value {
    let mut body = json!({
        "prompt":"Plan the picnic", "provider":"claude", "model":"claude-sonnet-4-5", "create_thread":create_thread,
    });
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    body
}

fn pair(role: &str, content: &str) -> (String, String) {
    (role.into(), content.into())
}

#[test]
fn async_first_prompt_creates_its_thread_and_retries_reuse_it() {
    let f = fixture("create-async");
    let body = prompt(
        json!({"id":"thr_new","provider":"claude","model":"claude-sonnet-4-5"}),
        json!({"async":true,"prompt_id":"p1"}),
    );
    assert_eq!(f.send(&body).0, 200);
    assert_eq!(*f.accepted.lock().unwrap(),
        [json!({"ok":true,"accepted":true,"thread_id":"thr_new","prompt_id":"p1"})]);
    let expected = vec![pair("user", "Plan the picnic"), pair("assistant", "reply")];
    assert_eq!(f.turns("thr_new"), expected);
    // An omitted title follows the first message, as on POST /v1/threads.
    assert_eq!(f.store.lock().unwrap().get_thread("thr_new").unwrap().title, "Plan the picnic");

    let (_, replay) = f.send(&body);
    assert_eq!((&replay["replayed"], &replay["thread_id"]), (&json!(true), &json!("thr_new")));
    assert_eq!((f.runs(), f.threads(), f.accepted.lock().unwrap().len()), (1, 1, 1));
    assert_eq!(f.turns("thr_new"), expected);
}

#[test]
fn server_id_is_stable_for_one_request_id() {
    let f = fixture("create-derived");
    let body = prompt(json!({}), json!({"log_in_thread":true,"client_request_id":"send-1"}));
    let (status, first) = f.send(&body);
    assert_eq!(status, 200, "{first}");
    let id = first["thread_id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("thr_") && id.len() == "thr_".len() + DERIVED_ID_DIGITS, "{id}");
    let (_, replay) = f.send(&body);
    assert_eq!((&replay["replayed"], &replay["thread_id"]), (&json!(true), &json!(id)));
    assert_eq!((f.runs(), f.threads()), (1, 1));

    let other = prompt(json!({}), json!({"log_in_thread":true,"client_request_id":"send-2"}));
    assert_ne!(f.send(&other).1["thread_id"], json!(id));
    assert_eq!(f.threads(), 2);
}

#[test]
fn a_prompt_refused_before_it_is_recorded_takes_its_new_thread_along() {
    let mut f = fixture("create-resend");
    let body = prompt(json!({"id":"thr_new"}), json!({"async":true,"prompt_id":"p1"}));
    let executor = f.config.prompt_executor.take();
    assert_eq!(f.send(&body).0, 503);
    assert!(f.store.lock().unwrap().get_thread("thr_new").is_err());

    f.config.prompt_executor = executor;
    assert_eq!(f.send(&body).0, 200);
    assert_eq!(f.turns("thr_new"), [pair("user", "Plan the picnic"), pair("assistant", "reply")]);
    assert_eq!(f.threads(), 1);
}

#[test]
fn recorded_first_prompt_uses_the_new_threads_settings() {
    let f = fixture("create-recorded");
    let body = json!({
        "prompt":"Plan the picnic", "record_in_thread":true,
        "create_thread":{"id":"thr_new","provider":"claude","model":"claude-sonnet-4-5"},
    });
    let (status, reply) = f.send(&body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!((&reply["provider"], &reply["thread_id"]), (&json!("claude"), &json!("thr_new")));
    assert_eq!(f.turns("thr_new"), [pair("user", "Plan the picnic"), pair("assistant", "reply")]);
}

#[test]
fn unusable_requests_create_nothing() {
    let f = fixture("create-refused");
    let id = json!({"id":"thr_new"});
    for (create, extra, code) in [
        (id.clone(), json!({"thread_id":"thr_old"}), "create_thread_conflict"),
        (id.clone(), json!({"ad_hoc":true}), "create_thread_conflict"),
        (id.clone(), json!({"save_to_backlog":true}), "create_thread_conflict"),
        (id.clone(), json!({"delivery_mode":"steer"}), "create_thread_conflict"),
        (id.clone(), json!({"delivery_mode":"interrupt"}), "create_thread_conflict"),
        (id.clone(), json!({"target_node":"auto","read_only":true}), "create_thread_conflict"),
        (json!({"id":"thr_new","initial_message":"x"}), json!({"record_in_thread":true}), "create_thread_conflict"),
        (json!({"id":"sched-1"}), json!({}), "reserved_thread_id"),
        (json!({"id":"main-console"}), json!({}), "reserved_thread_id"),
        (json!({"id":"../up"}), json!({}), "invalid_thread_id"),
        (json!({}), json!({}), "create_thread_requires_request_id"),
        (json!({"id":"thr_new","role":"main"}), json!({}), "invalid_request"),
        (json!({"id":"thr_new","provider":"no such provider"}), json!({}), "invalid_request"),
    ] {
        let (status, reply) = f.send(&prompt(create, extra));
        assert_eq!((status, reply["error"]["code"].as_str().unwrap()), (400, code), "{reply}");
    }
    assert_eq!((f.runs(), f.threads()), (0, 0));
}

#[test]
fn a_refusal_keeps_a_thread_someone_else_wrote_to() {
    let f = fixture("create-discard");
    let create = |id: &str| {
        let mut req: PromptRequest = serde_json::from_value(prompt(json!({}), json!({}))).unwrap();
        req.thread_id = Some(id.into());
        create_missing(&mut req, Some("p1"), Some(&f.config), Utc::now()).ok().flatten().unwrap()
    };
    create("thr_untouched").discard();
    let written = create("thr_written");
    append_thread_prompt_message(&f.store.lock().unwrap(), "thr_written", "user", "Mine", Utc::now()).unwrap();
    written.discard();
    assert!(f.store.lock().unwrap().get_thread("thr_untouched").is_err());
    assert_eq!(f.turns("thr_written"), [pair("user", "Mine")]);
}

#[test]
fn an_unrelated_thread_is_a_conflict_and_stays_unchanged() {
    let f = fixture("create-collision");
    let first = prompt(json!({"id":"thr_new"}), json!({"async":true,"prompt_id":"p1"}));
    assert_eq!(f.send(&first).0, 200);
    let before = f.turns("thr_new");

    let mut other = prompt(json!({"id":"thr_new"}), json!({"async":true,"prompt_id":"p2"}));
    other["prompt"] = json!("Something else");
    let (status, reply) = f.send(&other);
    assert_eq!((status, &reply["error"]["code"]), (409, &json!("create_thread_exists")), "{reply}");
    assert_eq!((f.turns("thr_new"), f.runs()), (before, 1));
}

#[test]
fn an_image_prompt_is_saved_once_and_keeps_the_chosen_effort() {
    let mut f = fixture("create-image");
    f.config = f.config.with_uploads_dir(f._root.path().join("uploads"));
    for (id, create) in [
        ("thr_omitted", json!({"id":"thr_omitted","effort":"high"})),
        ("thr_repeated", json!({"id":"thr_repeated","effort":"high","initial_message":"Plan the picnic"})),
    ] {
        let body = prompt(create, json!({
            "log_in_thread":true, "prompt_id":id,
            "attachments":[{"data_url":"data:image/png;base64,iVBORw0KGgpzaG90"}],
        }));
        let (status, reply) = f.send(&body);
        assert_eq!(status, 200, "{reply}");
        let turns = f.turns(id);
        assert_eq!(turns.len(), 2, "{turns:?}");
        assert!(turns[0].1.starts_with("Plan the picnic\n\n![Attached image](/v1/uploads/"), "{turns:?}");
        let thread = f.store.lock().unwrap().get_thread(id).unwrap();
        assert!(thread.title.starts_with("Plan the picnic"), "{}", thread.title);
        assert_eq!(serde_json::to_value(&thread).unwrap()["effort"], "high");
    }
}
