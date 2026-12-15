//! Opt-in thread logging for ordinary chat prompts (`log_in_thread: true`).
//!
//! `record_in_thread` replaces the request's provider, model and history with
//! the stored thread's. Ordinary chat sends keep their own routing, but still
//! need the turn saved on the server, or a failed or interrupted send leaves
//! the thread showing no messages. This logger saves the user's prompt before
//! the provider runs, then saves either the reply or a short failure note.

use super::{
    PromptRequest, Response, ThreadStore, WebHostConfig, append_thread_prompt_message,
    is_valid_thread_output_id,
};
use crate::threads::StoreError;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::sync::Mutex;

/// Thread message role used for failure notes.
const FAILURE_ROLE: &str = "system";
/// Error code the route returns when another prompt already owns the thread;
/// that request never ran, so nothing more is logged for it.
const ALREADY_RUNNING_CODE: &str = "thread_prompt_already_running";
/// Error code for a prompt the user stopped.
const INTERRUPTED_CODE: &str = "prompt_interrupted";

/// A prompt whose turn is being saved in its thread.
pub(super) struct PassiveThreadLog<'a> {
    store: &'a Mutex<ThreadStore>,
    thread_id: String,
    prompt: String,
    user_logged: bool,
}

impl<'a> PassiveThreadLog<'a> {
    /// Starts logging when `body` opts in and names an ordinary chat thread
    /// that no other prompt is using. Saves the user's prompt right away.
    pub(super) fn begin(
        body: &[u8],
        config: Option<&'a WebHostConfig>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let req: PromptRequest = serde_json::from_slice(body).ok()?;
        if !req.log_in_thread
            || req.record_in_thread
            || req.ad_hoc == Some(true)
            || req.save_to_backlog == Some(true)
            || req.prompt.trim().is_empty()
        {
            return None;
        }
        let thread_id = req.thread_id.as_deref().map(str::trim).filter(|id| !id.is_empty())?;
        if !is_valid_thread_output_id(thread_id) || crate::threads::is_main_console_id(thread_id) {
            return None;
        }
        let config = config?;
        if config.scheduled_turn || config.is_thread_prompt_active(thread_id) {
            return None;
        }
        let store = config.prompt_threads.as_deref()?;
        let mut log = Self {
            store,
            thread_id: thread_id.to_owned(),
            prompt: req.prompt,
            user_logged: false,
        };
        match log.log_user(now) {
            Ok(()) | Err(StoreError::NotFound(_)) => Some(log),
            Err(_) => None,
        }
    }

    /// Saves the outcome of the prompt.
    pub(super) fn finish(mut self, response: &Response, now: DateTime<Utc>) {
        let body: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        let code = body["error"]["code"].as_str().unwrap_or_default();
        if code == ALREADY_RUNNING_CODE {
            return;
        }
        // A thread created just before the prompt may only now be visible.
        if !self.user_logged && self.log_user(now).is_err() {
            return;
        }
        let (role, content) = if (200..300).contains(&response.status) {
            match body["reply"].as_str().filter(|r| !r.trim().is_empty()) {
                Some(reply) => ("assistant", reply.to_owned()),
                None => return,
            }
        } else if code == INTERRUPTED_CODE {
            (FAILURE_ROLE, "Prompt stopped.".to_owned())
        } else {
            (FAILURE_ROLE, failure_note(&body, code, response.status))
        };
        self.append(role, &content, now);
    }

    fn log_user(&mut self, now: DateTime<Utc>) -> Result<(), StoreError> {
        let threads = self.store.lock().map_err(|_| StoreError::Io(std::io::Error::other("thread store lock poisoned")))?;
        let thread = threads.get_thread(&self.thread_id)?;
        if thread.archived || thread.role.is_some() {
            return Err(StoreError::InvalidInput("thread is not an ordinary chat".into()));
        }
        // The thread may already hold this prompt (sent as its first message).
        let already_saved = thread.messages.last()
            .is_some_and(|m| m.role == "user" && m.content.trim() == self.prompt.trim());
        if !already_saved {
            append_thread_prompt_message(&threads, &self.thread_id, "user", &self.prompt, now)?;
        }
        self.user_logged = true;
        Ok(())
    }

    fn append(&self, role: &str, content: &str, now: DateTime<Utc>) {
        let Ok(threads) = self.store.lock() else { return };
        if let Err(error) = append_thread_prompt_message(&threads, &self.thread_id, role, content, now) {
            eprintln!("warning: failed to save prompt outcome in thread: {error}");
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
        PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest, Snapshot,
        respond_api_prompt_with_all_stores,
    };
    use super::*;
    use crate::threads::{NewThread, ThreadRecord};
    use serde_json::json;
    use std::sync::Arc;

    struct Reply(Result<&'static str, fn() -> PromptError>);

    impl PromptExecutor for Reply {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            let reply = self.0.map_err(|make| make())?;
            Ok(PromptExecutionOutput {
                reply: reply.to_owned(),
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

    fn send(config: &WebHostConfig, body: Value) -> Response {
        let status = json!({});
        let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
        let snap = Snapshot { status: &status, providers: &providers };
        let body = serde_json::to_vec(&body).unwrap();
        respond_api_prompt_with_all_stores(None, &body, &snap, Some(config), None, None, None, None, now())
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
    fn successful_prompt_saves_user_and_reply() {
        let (store, config) = setup("ok", Reply(Ok("hi there")));
        let response = send(&config, json!({"prompt":"hello","thread_id":"thr_chat","log_in_thread":true,"provider":"claude"}));
        assert_eq!(response.status, 200);
        assert_eq!(turns(&thread(&store)), vec![pair("user", "hello"), pair("assistant", "hi there")]);
    }

    #[test]
    fn failed_prompt_keeps_user_prompt_and_saves_failure() {
        let (store, config) = setup("fail", Reply(Err(|| PromptError::Unavailable("provider offline".into()))));
        let response = send(&config, json!({"prompt":"hello","thread_id":"thr_chat","log_in_thread":true,"provider":"claude"}));
        assert!(response.status >= 400);
        let saved = turns(&thread(&store));
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0], pair("user", "hello"));
        assert_eq!(saved[1].0, "system");
        assert!(saved[1].1.starts_with("Prompt failed: "), "{}", saved[1].1);
        assert!(saved[1].1.ends_with(&format!("(HTTP {})", response.status)), "{}", saved[1].1);
    }

    #[test]
    fn prompt_already_saved_as_first_message_is_not_duplicated() {
        let (store, config) = setup("dedupe", Reply(Ok("hi there")));
        append_thread_prompt_message(&store.lock().unwrap(), "thr_chat", "user", "hello", now()).unwrap();
        send(&config, json!({"prompt":"hello","thread_id":"thr_chat","log_in_thread":true,"provider":"claude"}));
        assert_eq!(turns(&thread(&store)), vec![pair("user", "hello"), pair("assistant", "hi there")]);
    }

    #[test]
    fn prompt_without_opt_in_is_not_logged() {
        let (store, config) = setup("optout", Reply(Ok("hi there")));
        let response = send(&config, json!({"prompt":"hello","thread_id":"thr_chat","provider":"claude"}));
        assert_eq!(response.status, 200);
        assert!(thread(&store).messages.is_empty());
    }

    #[test]
    fn busy_thread_is_not_logged_twice() {
        let (store, config) = setup("busy", Reply(Ok("hi there")));
        let _active = config.begin_thread_prompt("thr_chat").unwrap();
        let response = send(&config, json!({"prompt":"hello","thread_id":"thr_chat","log_in_thread":true,"provider":"claude"}));
        assert_eq!(response.status, 409);
        assert!(thread(&store).messages.is_empty());
    }

    #[test]
    fn failure_note_prefers_message_then_code() {
        let with_message = json!({"error":{"code":"prompt_backend_error","message":"Model crashed"}});
        assert_eq!(failure_note(&with_message, "prompt_backend_error", 502), "Prompt failed: Model crashed (HTTP 502)");
        let code_only = json!({"error":{"code":"prompt_timeout"}});
        assert_eq!(failure_note(&code_only, "prompt_timeout", 504), "Prompt failed: prompt_timeout (HTTP 504)");
    }
}
