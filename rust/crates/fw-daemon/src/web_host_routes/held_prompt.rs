//! Prompts held for usage-limit recovery and their resume path.

use super::{prompt_provider_selection::PromptTarget, *};

mod durable;
pub(super) use durable::FailedTurn;

pub(super) const MAX_HELD_PROMPTS: usize = 256;
/// Nothing was held because [`MAX_HELD_PROMPTS`] prompts already wait.
pub(super) const HELD_PROMPT_CAPACITY: &str = "held_prompt_capacity";

static NEXT_HELD_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn next_held_gen() -> u64 {
    NEXT_HELD_GEN.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone)]
pub(crate) struct HeldPrompt {
    pub(super) candidate: crate::usage_limit_recovery::LimitRecoveryCandidate,
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) project: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) delegate_mode: Option<&'static str>,
    pub(super) max_agents: Option<String>,
    /// Permission the interrupted turn ran with. The resumed turn never gets more.
    pub(super) agy_mode: HeadlessMode,
    pub(super) permission_mode: Option<ClaudePermissionMode>,
    /// Outage budget this prompt draws on. `None` for a usage limit.
    pub(super) outage_scope: Option<String>,
    pub(super) in_flight_gen: Option<u64>,
}

struct InFlightHeldGuard<'a> {
    config: &'a WebHostConfig,
    id: String,
    generation: Option<u64>,
}

impl InFlightHeldGuard<'_> {
    fn disarm(&mut self) {
        self.generation = None;
    }
}

impl Drop for InFlightHeldGuard<'_> {
    fn drop(&mut self) {
        if let Some(generation) = self.generation {
            self.config.release_in_flight_held_prompt(&self.id, generation);
        }
    }
}

impl HeldPrompt {
    /// Give the resumed turn the interrupted turn's permission. A limit set on the
    /// thread, by managed policy, or by `FW_CLAUDE_PERMISSION_MODE` since then can only lower it.
    pub(super) fn restore_permission(&self, target: &mut PromptTarget) {
        target.agy_mode = self.agy_mode.limit(target.agy_mode.access);
        target.permission_mode = match (self.permission_mode, target.permission_mode) {
            (Some(held), Some(current)) => {
                Some(if held.access() <= current.access() { held } else { current })
            }
            (held, current) => held.or(current),
        };
    }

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
        // ESTOP can engage after the tick reserves a prompt but before this worker runs.
        if config.prompt_threads.as_ref().is_some_and(|threads| {
            threads.lock().map_or(true, |store| crate::estop::active(store.state_dir()))
        }) {
            if self.outage_scope.is_some() && let Some(outages) = &config.outages {
                outages.release_probe(&self.route());
            }
            let id = self.candidate.id.clone();
            if let Err(code) = config.restore_held_prompt(self) {
                eprintln!("warning: thread {id} is no longer held for recovery: {code}");
            }
            return;
        }
        let mut in_flight = InFlightHeldGuard {
            config,
            id: self.candidate.id.clone(),
            generation: self.in_flight_gen,
        };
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
        let error = serde_json::from_slice::<Value>(&response.body)
            .ok()
            .and_then(|body| body["error"]["code"].as_str().map(str::to_owned));
        let outages = config.outages.as_ref().filter(|_| self.outage_scope.is_some());
        if let Some(outages) = outages {
            outages.release_probe(&self.route());
        }
        if response.status == 409
            && matches!(
                error.as_deref(),
                Some("thread_prompt_already_running" | "restore_already_in_flight")
            )
        {
            in_flight.disarm();
            let id = self.candidate.id.clone();
            if let Err(code) = config.restore_held_prompt(self) {
                eprintln!("warning: thread {id} is no longer held for recovery: {code}");
            }
        } else if let Some(outages) = outages
            && error.as_deref() != Some("provider_outage")
        {
            outages.clear_owner(crate::provider_outage::Owner::Thread(&self.candidate.id));
        }
        drop(in_flight);
        turn.finish(&response);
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

    pub(super) fn make_held(thread: &ThreadRecord, latest_msg_id: &str, reset_ms: i64) -> HeldPrompt {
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
            agy_mode: HeadlessMode::resolve(None, false, None),
            permission_mode: None,
            outage_scope: None,
            in_flight_gen: None,
        }
    }

    #[test]
    fn estop_and_409_preserve_held_prompt_until_locked_resume() {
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
        cfg.restore_held_prompt(held.clone()).unwrap();

        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        let sessions = crate::runner::SessionService::without_runner(ThreadStore::open(&dir).unwrap());
        let server = crate::http::LoopbackServer::bind(0, None).unwrap().with_web_host(cfg.clone());
        crate::estop::engage(&dir, None, now).unwrap();
        server.tick_usage_limit_recovery(&snap, &sessions, now);
        let queued = || cfg.held_prompts.as_ref().unwrap().lock().unwrap()[&thread.id].in_flight_gen.is_none();
        assert!(queued());
        assert_eq!(sessions.get_thread(&thread.id).unwrap().messages.len(), 1);
        crate::estop::clear(&dir).unwrap();

        // Also cover ESTOP engaging between reservation and execution.
        let (reserved, lock) = cfg.take_due_prompt(&prod_store, &status, now).unwrap();
        crate::estop::engage(&dir, None, now).unwrap();
        reserved.resume_with_lock(&snap, &cfg, now, Some(lock));
        assert!(queued());
        assert_eq!(sessions.get_thread(&thread.id).unwrap().messages.len(), 1);
        crate::estop::clear(&dir).unwrap();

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

    #[test]
    fn restore_already_in_flight_requeues_held_prompt_and_skips_while_locked() {
        use crate::context_policy::ContextPolicy;
        use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};

        let dir = crate::storage::tests::temp_root("fw-held-prompt-restore-lock");
        let now = Utc::now();
        let reset_ms = now.timestamp_millis() - 1_000;

        let prod_store = Arc::new(Mutex::new(ThreadStore::open(&dir).unwrap()));
        let peer_store = ThreadStore::open(&dir).unwrap();
        prod_store
            .lock()
            .unwrap()
            .set_context_policy(ContextPolicy {
                auto_clear_enabled: false,
                auto_compact_enabled: false,
                auto_restore_enabled: true,
                ..Default::default()
            })
            .unwrap();
        let thread = prod_store
            .lock()
            .unwrap()
            .create_thread(
                crate::threads::NewThread {
                    id: Some("thr-limit-restore".into()),
                    title: "Limit recovery restore".into(),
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
        let key = ThreadKey::parse(&thread.id).unwrap();
        let save: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":"saved before limit"})).unwrap();
        let saved = prod_store
            .lock()
            .unwrap()
            .save_bookmark(&key, save.into(), now)
            .unwrap();

        let cfg = WebHostConfig::default()
            .with_usage_limit_recovery()
            .with_prompt_executor(Arc::new(OkExec))
            .with_prompt_threads(Arc::clone(&prod_store));
        let held = make_held(&thread, &msg.id, reset_ms);
        cfg.restore_held_prompt(held.clone()).unwrap();

        let status = json!({});
        let providers = json!({"codex":{"enabled":true,"models":["gpt-5.4"]}});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. While a peer holds `.restore.lock`, `take_due_prompt` skips the held prompt
        //    without spinning or dequeueing it.
        let restore_lock = peer_store
            .try_lock_thread_restore(&thread.id)
            .unwrap()
            .expect("peer acquires restore lock");
        assert!(cfg.take_due_prompt(&prod_store, &status, now).is_none());

        // 2. If `resume_with_lock` races with `.restore.lock` and hits 409
        //    `restore_already_in_flight`, it must requeue the held prompt instead of dropping it.
        cfg.held_prompts
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .remove(&thread.id);
        let prompt_lock = prod_store
            .lock()
            .unwrap()
            .try_lock_thread_prompt(&thread.id)
            .unwrap()
            .expect("prompt lock available while only restore lock is held");
        held.resume_with_lock(&snap, &cfg, now, Some(prompt_lock));
        assert!(
            cfg.held_prompts
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .contains_key(&thread.id),
            "409 restore_already_in_flight must requeue the held prompt"
        );
        assert_eq!(
            prod_store
                .lock()
                .unwrap()
                .get_thread(&thread.id)
                .unwrap()
                .messages
                .len(),
            1
        );
        drop(restore_lock);

        // 3. Once `.restore.lock` is released, the requeued prompt resumes and confirms restore.
        let (dequeued, prompt_lock) = cfg
            .take_due_prompt(&prod_store, &status, now)
            .expect("take_due_prompt acquires due prompt once restore lock is released");
        dequeued.resume_with_lock(&snap, &cfg, now, Some(prompt_lock));
        let guard = prod_store.lock().unwrap();
        let updated = guard.get_thread(&thread.id).unwrap();
        assert_eq!(updated.messages.len(), 3);
        assert_eq!(updated.messages[1].content, RESUME_TEXT);
        assert_eq!(updated.messages[2].content, "resumed-ok");
        assert_eq!(
            guard
                .thread_profile(&key)
                .unwrap()
                .runtime
                .last_restore_sha
                .as_deref(),
            Some(saved.bookmark.content_sha256.as_str())
        );
        assert!(
            !cfg.held_prompts
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .contains_key(&thread.id)
        );
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_held_queue_reserves_in_flight_slot_across_restore_contention() {
        use crate::context_policy::ContextPolicy;
        use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};

        let dir = crate::storage::tests::temp_root("fw-held-prompt-capacity-reserve");
        let now = Utc::now();
        let prod_store = Arc::new(Mutex::new(ThreadStore::open(&dir).unwrap()));
        let peer_store = ThreadStore::open(&dir).unwrap();
        let policy = ContextPolicy {
            auto_clear_enabled: false,
            auto_compact_enabled: false,
            auto_restore_enabled: true,
            ..Default::default()
        };
        prod_store.lock().unwrap().set_context_policy(policy).unwrap();
        let thread = prod_store
            .lock()
            .unwrap()
            .create_thread(
                crate::threads::NewThread {
                    id: Some("thr-cap-reserve".into()),
                    title: "Capacity test".into(),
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
                    content: "original prompt".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
        let key = ThreadKey::parse(&thread.id).unwrap();
        let save: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":"Pending bookmark"})).unwrap();
        prod_store.lock().unwrap().save_bookmark(&key, save.into(), now).unwrap();

        let cfg = WebHostConfig::default()
            .with_usage_limit_recovery()
            .with_prompt_executor(Arc::new(OkExec))
            .with_prompt_threads(Arc::clone(&prod_store));
        let due_ms = (now - chrono::Duration::seconds(60)).timestamp_millis();
        let future_ms = (now + chrono::Duration::hours(1)).timestamp_millis();
        cfg.restore_held_prompt(make_held(&thread, &msg.id, due_ms)).unwrap();
        for i in 1..MAX_HELD_PROMPTS {
            let mut filler = make_held(&thread, &msg.id, future_ms);
            filler.candidate.id = format!("filler-{i}");
            cfg.restore_held_prompt(filler).unwrap();
        }
        assert_eq!(cfg.held_prompts.as_ref().unwrap().lock().unwrap().len(), MAX_HELD_PROMPTS);

        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot { status: &status, providers: &providers };

        // Dequeue reserves the slot while in flight so a 257th prompt cannot steal it.
        let (dequeued, prompt_lock) =
            cfg.take_due_prompt(&prod_store, &status, now).expect("due prompt dequeued");
        let stale_gen = dequeued.in_flight_gen.expect("in_flight_gen assigned");
        let mut overflow = make_held(&thread, &msg.id, future_ms);
        overflow.candidate.id = "overflow-257".into();
        assert_eq!(cfg.restore_held_prompt(overflow.clone()), Err(HELD_PROMPT_CAPACITY));
        assert!(!cfg.held_prompts.as_ref().unwrap().lock().unwrap().contains_key("overflow-257"));

        // Peer acquires restore lock; resume hits 409 and requeues into its reserved slot.
        let restore_lock = peer_store.try_lock_thread_restore(&thread.id).unwrap().unwrap();
        dequeued.resume_with_lock(&snap, &cfg, now, Some(prompt_lock));
        {
            let map = cfg.held_prompts.as_ref().unwrap().lock().unwrap();
            assert_eq!(map.len(), MAX_HELD_PROMPTS);
            assert!(map.get(&thread.id).expect("original prompt preserved").in_flight_gen.is_none());
        }
        drop(restore_lock);

        // Once restore lock is released, worker B reserves a newer generation; a stale guard
        // from worker A dropping now must not release worker B's reservation.
        let (retry, prompt_lock) =
            cfg.take_due_prompt(&prod_store, &status, now).expect("requeued prompt picked up");
        assert_ne!(retry.in_flight_gen, Some(stale_gen));
        let stale_guard = InFlightHeldGuard {
            config: &cfg,
            id: thread.id.clone(),
            generation: Some(stale_gen),
        };
        drop(stale_guard);
        assert_eq!(cfg.restore_held_prompt(overflow), Err(HELD_PROMPT_CAPACITY));
        {
            let map = cfg.held_prompts.as_ref().unwrap().lock().unwrap();
            assert_eq!(map.len(), MAX_HELD_PROMPTS);
            assert!(!map.contains_key("overflow-257"));
            assert_eq!(map.get(&thread.id).unwrap().in_flight_gen, retry.in_flight_gen);
        }
        retry.resume_with_lock(&snap, &cfg, now, Some(prompt_lock));
        assert_eq!(cfg.held_prompts.as_ref().unwrap().lock().unwrap().len(), MAX_HELD_PROMPTS - 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_permission_takes_stricter_claude_permission_mode() {
        let now = Utc::now();
        let thread = ThreadRecord {
            id: "thr-claude-held".into(),
            title: "Claude held".into(),
            provider: "claude".into(),
            model: "claude-sonnet-5-5".into(),
            created_at: now.to_rfc3339(),
            updated_at: now.to_rfc3339(),
            messages: Vec::new(),
            clear_events: Vec::new(),
            project_id: None,
            role: None,
            pending_title: false,
            pinned: false,
            starred: false,
            archived: false,
            settled: false,
            permission_ceiling: None,
            effort: None,
        };
        let cases = [
            // Tightened before resume: current (AcceptEdits) is stricter than held (BypassPermissions).
            (
                Some(ClaudePermissionMode::BypassPermissions),
                Some(ClaudePermissionMode::AcceptEdits),
                Some(ClaudePermissionMode::AcceptEdits),
            ),
            // Loosened before resume: held (Default) stays stricter than current (DontAsk).
            (
                Some(ClaudePermissionMode::Default),
                Some(ClaudePermissionMode::DontAsk),
                Some(ClaudePermissionMode::Default),
            ),
            // Equal modes preserve the mode.
            (
                Some(ClaudePermissionMode::AcceptEdits),
                Some(ClaudePermissionMode::AcceptEdits),
                Some(ClaudePermissionMode::AcceptEdits),
            ),
            // Held clamp persists when current default is unset.
            (
                Some(ClaudePermissionMode::AcceptEdits),
                None,
                Some(ClaudePermissionMode::AcceptEdits),
            ),
            // Newly applied current clamp applies when held had no Claude clamp.
            (
                None,
                Some(ClaudePermissionMode::Default),
                Some(ClaudePermissionMode::Default),
            ),
            // Unset on both sides remains None.
            (None, None, None),
        ];
        for (held_mode, current_mode, expected) in cases {
            let mut held = make_held(&thread, "msg-1", now.timestamp_millis());
            held.permission_mode = held_mode;
            let mut target = PromptTarget {
                provider: "claude".into(),
                resolved_model: None,
                effort: None,
                permission_mode: current_mode,
                agy_mode: HeadlessMode::resolve(None, false, None),
            };
            held.restore_permission(&mut target);
            assert_eq!(
                target.permission_mode, expected,
                "held={held_mode:?} current={current_mode:?}"
            );
        }
    }
}
