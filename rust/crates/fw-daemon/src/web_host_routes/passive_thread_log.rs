//! Opt-in thread logging for ordinary chat prompts (`log_in_thread: true`).
//!
//! `record_in_thread` replaces the request's provider, model and history with
//! the stored thread's. Ordinary chat sends keep their own routing, but still
//! need the turn saved on the server, or a failed or interrupted send leaves
//! the thread showing no messages. The prompt route starts this logger only
//! after the request passed validation and owns the thread's prompt slot; it
//! saves the user's prompt before the provider runs, then saves either the
//! reply or a short note, before the slot is released.

use super::{Response, ThreadStore, WebHostConfig, append_thread_prompt_message};
use crate::harness_api::redact_text;
use crate::threads::ThreadRecord;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::sync::Mutex;

/// Thread message role used for failure and stop notes.
const NOTE_ROLE: &str = "system";
/// Error code for a prompt the user stopped.
const INTERRUPTED_CODE: &str = "prompt_interrupted";

/// A prompt whose turn is being saved in its thread.
pub(super) struct PassiveThreadLog<'a> {
    store: &'a Mutex<ThreadStore>,
    thread_id: String,
    /// Creation stamp of the thread the prompt was saved in, so the outcome is
    /// never written into a thread deleted and recreated under the same id.
    created_at: String,
    /// Latest clear of the thread when the prompt was saved, so an outcome
    /// still in flight is never written into history the user cleared since.
    clear_generation: Option<String>,
    /// Tool calls the turn made, saved with its reply or note.
    pub(super) tool_calls: Option<Value>,
}

/// Text as it is stored in the thread: credentials redacted, then bounded.
pub(crate) fn stored_text(text: &str) -> String {
    super::generated_media::bounded_content(redact_text(text))
}

/// Only ordinary chats are logged: not archived, not a role thread (Main
/// Console, project feeds) and not the Main Console id.
fn is_ordinary_chat(thread: &ThreadRecord) -> bool {
    !thread.archived && thread.role.is_none() && !crate::threads::is_main_console_id(&thread.id)
}

/// Identifies the thread's latest clear. The audit is bounded, so its length
/// can stay the same across a clear; the handoff message id cannot.
fn clear_generation(thread: &ThreadRecord) -> Option<String> {
    thread.clear_events.last().map(|event| event.handoff_message_id.clone())
}

impl<'a> PassiveThreadLog<'a> {
    /// Saves the user's prompt in `thread_id` and starts logging, when the
    /// thread is an ordinary chat. The caller has already validated the
    /// request and holds the thread's prompt slot.
    pub(super) fn begin(
        thread_id: Option<&str>,
        prompt: &str,
        config: Option<&'a WebHostConfig>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let thread_id = thread_id?;
        if crate::threads::is_main_console_id(thread_id) {
            return None;
        }
        let config = config?;
        if config.scheduled_turn {
            return None;
        }
        let store = config.prompt_threads.as_deref()?;
        let prompt = stored_text(prompt);
        if prompt.trim().is_empty() {
            return None;
        }
        let threads = store.lock().ok()?;
        let thread = threads.get_thread(thread_id).ok()?;
        if !is_ordinary_chat(&thread) {
            return None;
        }
        // The thread may already hold this prompt (saved as its first message).
        let already_saved = thread.messages.last()
            .is_some_and(|m| m.role == "user" && m.content.trim() == prompt.trim());
        if !already_saved {
            append_thread_prompt_message(&threads, thread_id, "user", &prompt, now).ok()?;
        }
        let clear_generation = clear_generation(&thread);
        Some(Self { store, thread_id: thread_id.to_owned(), created_at: thread.created_at, clear_generation,
            tool_calls: None })
    }

    /// Saves the outcome of the prompt, stamped with the completion time.
    pub(super) fn finish(self, response: &Response) -> Option<String> {
        let body: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        let code = body["error"]["code"].as_str().unwrap_or_default();
        // A confirmation is still the same user turn. Leaving the prompt last
        // lets begin() reuse it when the user chooses to continue inline.
        if response.status == 409 && code == "auto_delegate_requires_confirmation" {
            return None;
        }
        let (role, content) = if (200..300).contains(&response.status) {
            let reply = body["reply"].as_str().filter(|r| !r.trim().is_empty())?;
            ("assistant", reply.to_owned())
        } else if code == INTERRUPTED_CODE {
            (NOTE_ROLE, "Prompt stopped.".to_owned())
        } else {
            (NOTE_ROLE, failure_note(&body, code, response.status))
        };
        let mut fields = serde_json::Map::new();
        if role == "assistant" {
            for key in ["provider", "model", "effort", "usage"] {
                if let Some(value) = body.get(key) {
                    fields.insert(key.to_owned(), value.clone());
                }
            }
        }
        crate::threads::attach_tool_calls(&mut fields, self.tool_calls.as_ref());
        let metadata = (role == "assistant" || !fields.is_empty()).then_some(Value::Object(fields));
        self.append(role, &redact_text(&content), metadata, Utc::now())
    }

    fn append(&self, role: &str, content: &str, metadata: Option<Value>, now: DateTime<Utc>) -> Option<String> {
        if content.trim().is_empty() {
            return None;
        }
        let Ok(threads) = self.store.lock() else { return None };
        // The thread may have been archived, deleted, replaced or cleared while the provider ran.
        match threads.get_thread(&self.thread_id) {
            Ok(thread)
                if thread.created_at == self.created_at
                    && clear_generation(&thread) == self.clear_generation
                    && is_ordinary_chat(&thread) => {}
            _ => return None,
        }
        match super::prompt_inputs::append_prompt_with_metadata(
            &threads, &self.thread_id, role, content, metadata, now,
        ) {
            Ok(message) => Some(message.id),
            Err(error) => {
                eprintln!("warning: failed to save prompt outcome in thread: {error}");
                None
            }
        }
    }
}

fn failure_note(body: &Value, code: &str, status: u16) -> String {
    let detail = body["error"]["message"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or_else(|| (!code.is_empty()).then_some(code))
        .unwrap_or("unknown error");
    format!("Prompt failed: {detail} (HTTP {status})")
}

#[cfg(test)]
mod tests {
    use super::super::{
        PROMPT_INTERRUPT, PROMPT_INTERRUPTED, PromptError, PromptExecutionOutput, PromptExecutor,
        ResolvedPromptRequest, Snapshot, respond_api_prompt_with_all_stores,
    };
    use super::*;
    use crate::threads::{NewThread, ThreadPatch};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    fn synthetic_secret() -> String {
        ["sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat()
    }

    enum Reply {
        Ok(&'static str),
        Fail(fn() -> PromptError),
        /// The user stops the prompt while the provider is running.
        Stopped,
        Wait(Mutex<std::sync::mpsc::Receiver<()>>),
    }

    impl PromptExecutor for Reply {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            let reply = match self {
                Self::Ok(reply) => reply.to_string(),
                Self::Fail(make) => return Err(make()),
                Self::Wait(rx) => {
                    rx.lock().unwrap().recv_timeout(std::time::Duration::from_secs(10)).unwrap();
                    "saved".into()
                }
                Self::Stopped => {
                    PROMPT_INTERRUPT.with_borrow(|signal| {
                        signal.as_ref().unwrap().store(PROMPT_INTERRUPTED, Ordering::Release);
                    });
                    "late reply".to_owned()
                }
            };
            Ok(PromptExecutionOutput {
                reply,
                provider: request.provider.clone(),
                model: request.model.clone().unwrap_or_default(),
                latency_ms: Some(1),
            })
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-14T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn setup(label: &str, executor: Reply) -> (Arc<Mutex<ThreadStore>>, WebHostConfig) {
        let root = crate::storage::tests::temp_root(&format!("fw-passive-log-{label}"));
        let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
        store.lock().unwrap().create_thread(NewThread {
            id: Some("thr_chat".into()),
            title: "hello".into(),
            provider: "claude".into(),
            model: "claude-sonnet-4-5".into(),
            project_id: None,
        }, now()).unwrap();
        let config = WebHostConfig::new()
            .with_prompt_threads(Arc::clone(&store))
            .with_prompt_executor(Arc::new(executor));
        (store, config)
    }

    fn send_raw(config: &WebHostConfig, body: &[u8]) -> Response {
        let status = json!({});
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot { status: &status.into(), providers: &providers };
        respond_api_prompt_with_all_stores(None, body, &snap, Some(config), None, None, None, None, now())
    }

    fn send(config: &WebHostConfig, body: Value) -> Response {
        send_raw(config, &serde_json::to_vec(&body).unwrap())
    }

    fn logged(prompt: &str) -> Value {
        json!({"prompt":prompt,"thread_id":"thr_chat","log_in_thread":true,"provider":"claude"})
    }

    fn thread(store: &Mutex<ThreadStore>) -> ThreadRecord {
        store.lock().unwrap().get_thread("thr_chat").unwrap()
    }

    fn turns(record: &ThreadRecord) -> Vec<(String, String)> {
        record.messages.iter().map(|m| (m.role.clone(), m.content.clone())).collect()
    }

    fn pair(role: &str, content: &str) -> (String, String) {
        (role.to_owned(), content.to_owned())
    }

    #[test]
    fn durable_turn_accepted_before_provider_finishes() {
        use crate::http::{BearerToken, LoopbackServer};
        use super::super::{durable_turn::Journal, tests::send_loopback_request};
        let (tx, rx) = std::sync::mpsc::channel();
        let (store, mut config) = setup("async", Reply::Wait(Mutex::new(rx)));
        let journal = Arc::new(Journal::open(store.lock().unwrap().state_dir()).unwrap());
        config.journal = Some(journal.clone());
        let token = "0123456789abcdef0123456789abcdef";
        let server = LoopbackServer::bind(0, Some(BearerToken::new(token).unwrap())).unwrap().with_web_host(config);
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}) };
        let body = json!({"prompt":"hello","provider":"claude","thread_id":"thr_chat","prompt_id":"p1","async":true}).to_string();
        let request = format!("POST /v1/prompt HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len());
        let raw = send_loopback_request(&server,&snap,request.as_bytes());
        assert!(raw.starts_with("HTTP/1.1 202 Accepted"), "{raw}");
        assert_eq!(serde_json::from_str::<Value>(raw.split_once("\r\n\r\n").unwrap().1).unwrap(),
            json!({"ok":true,"accepted":true,"thread_id":"thr_chat","prompt_id":"p1"}));
        assert_eq!(turns(&thread(&store)),vec![pair("user","hello")]);
        // The receipt is durable before launch: `accepted`, then `running` once dispatched.
        let open = |journal: &Journal| super::super::durable_turn::open_status(&journal.lookup("p1").unwrap()["status"]);
        assert!(open(&journal));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while journal.lookup("p1").unwrap()["status"] != "running" {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // The same request again replays the receipt and starts nothing.
        let raw = send_loopback_request(&server,&snap,request.as_bytes());
        assert!(raw.starts_with("HTTP/1.1 202 Accepted"), "{raw}");
        let replay: Value = serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!((&replay["replayed"], &replay["phase"], &replay["ok"]), (&json!(true), &json!("running"), &json!(true)));
        // The same id with other content is a conflict, not a busy thread.
        let other = body.replace("hello", "jello");
        let raw = send_loopback_request(&server,&snap,request.replace(&body, &other).as_bytes());
        assert!(raw.starts_with("HTTP/1.1 409") && raw.contains("prompt_id_conflict"), "{raw}");
        assert_eq!(turns(&thread(&store)),vec![pair("user","hello")]);
        tx.send(()).unwrap();
        while open(&journal) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut reader = WebHostConfig::new();
        reader.journal = Some(journal);
        let trace = super::super::respond_prompt_trace(Some("id=p1"), Some(&reader));
        let payload: Value = serde_json::from_slice(&trace.body).unwrap();
        assert_eq!(payload["status"], "completed");
        assert_eq!(payload["turn"]["reply_id"], thread(&store).messages[1].id);
        assert_eq!(payload["done"], true);
        assert_eq!(turns(&thread(&store)),vec![pair("user","hello"),pair("assistant","saved")]);
    }

    #[test]
    fn successful_prompt_saves_user_and_reply() {
        let (store, config) = setup("ok", Reply::Ok("hi there"));
        let response = send(&config, logged("hello"));
        assert_eq!(response.status, 200);
        assert_eq!(turns(&thread(&store)), vec![pair("user", "hello"), pair("assistant", "hi there")]);
        let saved = thread(&store);
        assert!(saved.messages[0].metadata.is_none());
        assert_eq!(saved.messages[1].metadata.as_ref().unwrap()["provider"], "claude");
    }

    #[test]
    fn confirmed_inline_retry_records_one_user_turn_and_no_failure_note() {
        let (store, config) = setup("confirm", Reply::Ok("done"));
        let text = "Send email";
        let log = PassiveThreadLog::begin(Some("thr_chat"), text, Some(&config), now()).unwrap();
        log.finish(&crate::http::error(409, "auto_delegate_requires_confirmation"));
        let mut request = logged(text);
        request["delegate_mode"] = json!("off");
        assert_eq!(send(&config, request).status, 200);
        assert_eq!(turns(&thread(&store)), vec![pair("user", text), pair("assistant", "done")]);
    }

    #[test]
    fn inline_photos_persist_daemon_ids_without_local_paths_or_image_bytes() {
        let (store, config) = setup("photos", Reply::Ok("seen"));
        let uploads = store.lock().unwrap().state_dir().join("uploads");
        std::fs::create_dir_all(&uploads).unwrap();
        let id = "att-one.png";
        std::fs::write(uploads.join(id), b"fixture").unwrap();
        let mut body = logged("look");
        body["attachments"] = json!([
            {"upload_id":id,"name":"untrusted)](/escape.png"},
            {"saved_path":"att-forged.png"},
            {"data_url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}
        ]);
        let result = send(&config.with_uploads_dir(&uploads), body);
        assert_eq!(result.status, 200, "{}", String::from_utf8_lossy(&result.body));
        let saved = thread(&store);
        let text = &saved.messages[0].content;
        assert!(text.starts_with("look\n\n![Attached image](/v1/uploads/att-one.png)"));
        assert_eq!(text.matches("![Attached image](/v1/uploads/att-").count(), 2);
        let orphan = uploads.join("att-orphan.png");
        std::fs::write(&orphan, b"stale").unwrap();
        for path in [uploads.join(id), orphan.clone()] {
            std::fs::File::options().write(true).open(path).unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        }
        super::super::expire_uploads(&uploads, &store, &[]);
        assert!(uploads.join(id).is_file());
        assert!(!orphan.exists());
        assert!(!text.contains("base64") && !text.contains("forged") && !text.contains("escape"));
    }

    #[test]
    fn failed_prompt_keeps_user_prompt_and_saves_failure() {
        let (store, config) = setup("fail", Reply::Fail(|| PromptError::Unavailable("provider offline".into())));
        let response = send(&config, logged("hello"));
        assert!(response.status >= 400);
        let saved = turns(&thread(&store));
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0], pair("user", "hello"));
        assert_eq!(saved[1].0, "system");
        assert!(saved[1].1.starts_with("Prompt failed: "), "{}", saved[1].1);
        assert!(saved[1].1.ends_with(&format!("(HTTP {})", response.status)), "{}", saved[1].1);
    }

    #[test]
    fn stopped_prompt_saves_a_stop_note() {
        let (store, config) = setup("stopped", Reply::Stopped);
        let response = send(&config, logged("hello"));
        assert_eq!(response.status, 409);
        assert_eq!(turns(&thread(&store)), vec![pair("user", "hello"), pair("system", "Prompt stopped.")]);
        assert!(!config.is_thread_prompt_active("thr_chat"), "the prompt slot is released afterwards");
    }

    #[test]
    fn rejected_requests_leave_the_thread_untouched() {
        let (store, config) = setup("rejected", Reply::Ok("hi there"));
        // Malformed JSON, an unknown field and a bad permission mode are all 400s.
        let bad_json = br#"{"prompt":"hello","thread_id":"thr_chat","log_in_thread":true"#;
        assert_eq!(send_raw(&config, bad_json).status, 400);
        let mut unknown = logged("hello");
        unknown["not_a_field"] = json!(1);
        assert_eq!(send(&config, unknown).status, 400);
        let mut bad_mode = logged("hello");
        bad_mode["permission_mode"] = json!("nope");
        assert_eq!(send(&config, bad_mode).status, 400);
        // A body over the size limit is a 413.
        let huge = logged(&"x".repeat(super::super::MAX_PROMPT_BODY_BYTES + 1));
        assert_eq!(send(&config, huge).status, 413);
        assert!(thread(&store).messages.is_empty());
    }

    #[test]
    fn secrets_are_redacted_before_they_are_saved() {
        let secret = synthetic_secret();
        let (store, config) = setup("redact", Reply::Fail(|| PromptError::Backend(format!("token {} rejected", synthetic_secret()))));
        send(&config, logged(&format!("use {secret} please")));
        let saved = thread(&store);
        assert_eq!(saved.messages.len(), 2);
        for message in &saved.messages {
            assert!(!message.content.contains(&secret), "{}", message.content);
        }
        assert!(saved.messages[0].content.starts_with("use "), "{}", saved.messages[0].content);
    }

    #[test]
    fn prompt_already_saved_as_first_message_is_not_duplicated() {
        let (store, config) = setup("dedupe", Reply::Ok("hi there"));
        append_thread_prompt_message(&store.lock().unwrap(), "thr_chat", "user", "hello", now()).unwrap();
        send(&config, logged("hello"));
        assert_eq!(turns(&thread(&store)), vec![pair("user", "hello"), pair("assistant", "hi there")]);
    }

    #[test]
    fn redacted_first_message_is_not_duplicated() {
        let (store, config) = setup("dedupe-redacted", Reply::Ok("hi there"));
        let prompt = format!("use {} please", synthetic_secret());
        append_thread_prompt_message(&store.lock().unwrap(), "thr_chat", "user", &stored_text(&prompt), now()).unwrap();
        send(&config, logged(&prompt));
        assert_eq!(thread(&store).messages.len(), 2);
    }

    #[test]
    fn prompt_without_opt_in_is_not_logged() {
        let (store, config) = setup("optout", Reply::Ok("hi there"));
        let response = send(&config, json!({"prompt":"hello","thread_id":"thr_chat","provider":"claude"}));
        assert_eq!(response.status, 200);
        assert!(thread(&store).messages.is_empty());
    }

    #[test]
    fn busy_thread_is_not_logged_twice() {
        let (store, config) = setup("busy", Reply::Ok("hi there"));
        let _active = config.begin_thread_prompt("thr_chat").unwrap();
        let response = send(&config, logged("hello"));
        assert_eq!(response.status, 409);
        assert!(thread(&store).messages.is_empty());
    }

    #[test]
    fn archived_thread_is_not_logged() {
        let (store, config) = setup("archived", Reply::Ok("hi there"));
        store.lock().unwrap().patch_thread("thr_chat", ThreadPatch {
            archived: Some(true), ..Default::default()
        }).unwrap();
        send(&config, logged("hello"));
        assert!(thread(&store).messages.is_empty());
    }

    #[test]
    fn role_threads_and_main_console_are_not_logged() {
        let (store, config) = setup("roles", Reply::Ok("hi there"));
        let feed = store.lock().unwrap().ensure_project_thread("proj-a", None).unwrap();
        assert!(feed.role.is_some());
        send(&config, json!({"prompt":"hello","thread_id":feed.id,"log_in_thread":true,"provider":"claude"}));
        assert!(store.lock().unwrap().get_thread(&feed.id).unwrap().messages.is_empty());

        let main = crate::threads::MAIN_CONSOLE_THREAD_ID;
        assert!(PassiveThreadLog::begin(Some(main), "hello", Some(&config), now()).is_none());
    }

    #[test]
    fn outcome_is_dropped_when_the_thread_was_archived_meanwhile() {
        let (store, config) = setup("archived-later", Reply::Ok("hi there"));
        let log = PassiveThreadLog::begin(Some("thr_chat"), "hello", Some(&config), now()).unwrap();
        store.lock().unwrap().patch_thread("thr_chat", ThreadPatch {
            archived: Some(true), ..Default::default()
        }).unwrap();
        log.finish(&Response { status: 200, headers: Vec::new(), body: br#"{"reply":"hi there"}"#.to_vec() });
        assert_eq!(turns(&thread(&store)), vec![pair("user", "hello")]);
    }

    #[test]
    fn outcome_is_dropped_when_the_thread_was_cleared_meanwhile() {
        let (store, config) = setup("cleared-later", Reply::Ok("hi there"));
        let log = PassiveThreadLog::begin(Some("thr_chat"), "hello", Some(&config), now()).unwrap();
        let tail = thread(&store).messages.last().unwrap().id.clone();
        store.lock().unwrap().clear_with_handoff("thr_chat", &tail, "Earlier: said hello.", now()).unwrap();
        let cleared = turns(&thread(&store));
        log.finish(&Response { status: 200, headers: Vec::new(), body: br#"{"reply":"hi there"}"#.to_vec() });
        assert_eq!(turns(&thread(&store)), cleared, "the late reply must not land after the clear");
        assert!(!cleared.iter().any(|(_, content)| content == "hi there"));
    }

    #[test]
    fn failure_note_prefers_message_then_code() {
        let with_message = json!({"error":{"code":"prompt_backend_error","message":"Model crashed"}});
        assert_eq!(failure_note(&with_message, "prompt_backend_error", 502), "Prompt failed: Model crashed (HTTP 502)");
        let code_only = json!({"error":{"code":"prompt_timeout"}});
        assert_eq!(failure_note(&code_only, "prompt_timeout", 504), "Prompt failed: prompt_timeout (HTTP 504)");
    }
}
