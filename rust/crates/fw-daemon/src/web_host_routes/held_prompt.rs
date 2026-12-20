//! Prompts held for usage-limit recovery and their resume path.

use super::*;

pub(super) const MAX_HELD_PROMPTS: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct HeldPrompt {
    pub(super) candidate: crate::usage_limit_recovery::LimitRecoveryCandidate,
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) project: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) delegate_mode: Option<&'static str>,
    pub(super) max_agents: Option<String>,
}

impl HeldPrompt {
    pub(super) fn matches_thread(&self, thread: &ThreadRecord) -> bool {
        !thread.archived
            && thread.messages.last().map(|message| &message.id) == self.candidate.latest_run_id.as_ref()
            && thread.provider == self.provider
            && thread.model == self.model
            && thread.project_id == self.project
    }

    pub(crate) fn resume_with_lock(
        self,
        snap: &Snapshot<'_>,
        config: &WebHostConfig,
        now: DateTime<Utc>,
        prompt_lock: Option<crate::storage::FileLock>,
    ) {
        let body = json!({
            "prompt": crate::usage_limit_recovery::RESUME_TEXT,
            "thread_id": self.candidate.id,
            "record_in_thread": true,
            "effort": self.effort,
            "delegate_mode": self.delegate_mode,
            "max_agents": self.max_agents,
        });
        let mut turn = PromptTurn::default();
        let response = respond_api_prompt_inner(
            None, body.to_string().as_bytes(), snap, Some(config), None, None, None, None,
            now, Some(&self), prompt_lock, &mut turn,
        );
        turn.finish(&response);
        if response.status == 409
            && serde_json::from_slice::<Value>(&response.body)
                .is_ok_and(|v| v["error"]["code"] == "thread_prompt_already_running")
        {
            config.restore_held_prompt(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_limit_recovery::{
        LimitRecoveryCandidate, LimitRecoveryState, RESUME_TEXT,
    };

    struct OkExec;
    impl PromptExecutor for OkExec {
        fn execute(
            &self,
            request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            Ok(PromptExecutionOutput {
                reply: "resumed-ok".into(),
                provider: request.provider.clone(),
                model: request.model.clone().unwrap_or_default(),
                latency_ms: None,
            })
        }
    }

    fn make_held(thread: &ThreadRecord, latest_msg_id: &str, reset_ms: i64) -> HeldPrompt {
        HeldPrompt {
            candidate: LimitRecoveryCandidate {
                id: thread.id.clone(),
                status: "failed".into(),
                last_error_class: Some("usage_limit".into()),
                usage_limit_reset_at_ms: Some(reset_ms),
                latest_run_id: Some(latest_msg_id.into()),
                latest_run_completed_at_ms: Some(reset_ms - 60_000),
                updated_at_ms: reset_ms - 60_000,
                archived: false,
                settled_override: None,
                has_pending_runtime_request: false,
                limit_recovery: Some(LimitRecoveryState {
                    run_id: latest_msg_id.into(),
                    reset_at_ms: reset_ms,
                    auto_resume: true,
                    snooze: false,
                    request_id: None,
                }),
                snoozed_until_ms: None,
            },
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            project: thread.project_id.clone(),
            effort: None,
            delegate_mode: None,
            max_agents: None,
        }
    }

    #[test]
    fn take_due_prompt_transfers_prompt_lock_and_409_requeues_held_prompt() {
        let dir = crate::storage::tests::temp_root("fw-held-prompt-lock");
        let now = Utc::now();
        let reset_ms = now.timestamp_millis() - 1_000;

        let prod_store = Arc::new(Mutex::new(ThreadStore::open(&dir).unwrap()));
        let dev_store = ThreadStore::open(&dir).unwrap();
        let thread = prod_store
            .lock()
            .unwrap()
            .create_thread(
                crate::threads::NewThread {
                    id: Some("thr-limit".into()),
                    title: "Limit recovery".into(),
                    provider: "codex".into(),
                    model: "gpt-5.4".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let (msg, _) = prod_store
            .lock()
            .unwrap()
            .append_message(
                &thread.id,
                crate::threads::NewMessage {
                    id: None,
                    role: "user".into(),
                    content: "work".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();

        let cfg = WebHostConfig::default()
            .with_usage_limit_recovery()
            .with_prompt_executor(Arc::new(OkExec))
            .with_prompt_threads(Arc::clone(&prod_store));
        let held = make_held(&thread, &msg.id, reset_ms);
        cfg.restore_held_prompt(held.clone());

        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. If a peer DEV daemon holds the prompt lock, `take_due_prompt` skips it
        //    and leaves it queued; direct `resume_with_lock(..., None)` getting 409
        //    also requeues the held prompt instead of discarding it.
        let dev_lock = dev_store
            .try_lock_thread_prompt(&thread.id)
            .unwrap()
            .expect("DEV acquires prompt lock");
        assert!(cfg.take_due_prompt(&prod_store, &status, now).is_none());

        // Simulate the race where a held prompt was dequeued without the lock and hit 409.
        cfg.held_prompts
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .remove(&thread.id);
        held.resume_with_lock(&snap, &cfg, now, None);
        assert!(
            cfg.held_prompts
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .contains_key(&thread.id),
            "409 thread_prompt_already_running must requeue the held prompt"
        );
        drop(dev_lock);

        // 2. Once DEV releases the lock, `take_due_prompt` acquires and returns the
        //    OS lock so DEV cannot steal it between dequeue and `resume_with_lock`.
        let (dequeued, prompt_lock) = cfg
            .take_due_prompt(&prod_store, &status, now)
            .expect("take_due_prompt acquires due prompt and OS lock");
        assert!(
            dev_store.try_lock_thread_prompt(&thread.id).unwrap().is_none(),
            "DEV must be blocked from acquiring the prompt lock before resume_with_lock starts"
        );

        dequeued.resume_with_lock(&snap, &cfg, now, Some(prompt_lock));
        let updated = prod_store.lock().unwrap().get_thread(&thread.id).unwrap();
        assert_eq!(updated.messages.len(), 3);
        assert_eq!(updated.messages[1].content, RESUME_TEXT);
        assert_eq!(updated.messages[2].content, "resumed-ok");
        assert!(
            dev_store
                .try_lock_thread_prompt(&thread.id)
                .unwrap()
                .is_some(),
            "prompt lock must be released after resume finishes"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
