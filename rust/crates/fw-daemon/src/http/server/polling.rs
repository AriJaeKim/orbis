impl LoopbackServer {
    /// Spawn at most one bounded background drain turn when a target thread has unapplied
    /// `account_watch_item` wakes waiting in `WakeInbox`.
    pub(crate) fn tick_account_watch_drain(
        &self,
        drainer: &Arc<crate::x_watch::AccountWatchDrainer>,
        snap: &Snapshot<'_>,
        sessions: &Arc<SessionService>,
        fw_dir: Option<&std::path::Path>,
        now: DateTime<Utc>,
    ) -> bool {
        if self.web_host.prompt_executor.is_none() {
            return false;
        }
        let inbox = sessions.wake_inbox();
        let Some((candidate, in_flight)) =
            drainer.try_claim_due_matching(&inbox, |tid| !self.web_host.has_held_prompt(tid))
        else {
            return false;
        };
        // The drainer checks its monotonic interval before scanning the inbox.
        // Only a due candidate needs the thread-store lock and on-disk ESTOP check.
        if sessions.check_estop().is_err() {
            return false;
        }
        let Ok(limit) = web_prompt_limit(self.toggles.as_ref()) else {
            return false;
        };
        let Some(slot) = try_acquire_slot(&self.active_web_prompts, limit) else {
            return false;
        };
        let store = sessions.thread_store();
        let Ok(shared_slot) = store
            .lock()
            .map_err(|_| ())
            .and_then(|guard| guard.try_lock_console_slot(limit).map_err(|_| ()))
            .and_then(|opt| opt.ok_or(()))
        else {
            return false;
        };
        let config = self
            .web_host
            .clone()
            .for_account_watch()
            .with_prompt_threads(Arc::clone(&store))
            .with_prompt_wake_inbox(Arc::clone(&inbox));
        let ctx = crate::x_watch::DrainContext {
            web: config,
            delegation: Some(crate::x_watch::DrainDelegation {
                sessions: Arc::clone(sessions),
                live: self.live_services.clone(),
                telemetry: self.resource_telemetry.clone(),
            }),
            fw_dir: fw_dir.map(std::path::Path::to_path_buf),
            auto_policy: self.auto_policy.clone(),
            provider_eval: self.provider_eval.clone(),
            status: snap.status.clone(),
            providers: snap.providers.clone(),
            now,
        };
        drainer.spawn_claimed(
            candidate.thread_id,
            in_flight,
            (slot, shared_slot),
            store,
            inbox,
            ctx,
            self.restart_control().map(|restart| restart.gate().clone()),
        )
    }

    pub fn serve_one(&self, snap: &Snapshot) -> io::Result<bool> {
        self.serve_one_with_sessions(snap, None)
    }
    /// Serve at most one pending connection with an optional [`SessionService`] attached.
    pub fn serve_one_with_sessions(
        &self,
        snap: &Snapshot,
        sessions: Option<&Arc<SessionService>>,
    ) -> io::Result<bool> {
        self.serve_one_with_services(snap, sessions.cloned(), None)
    }
    /// Serve at most one pending connection with optional [`SessionService`] and opt-in
    /// [`WorktreeService`] attached.
    pub fn serve_one_with_services(
        &self,
        snap: &Snapshot,
        sessions: Option<Arc<SessionService>>,
        worktrees: Option<&WorktreeService>,
    ) -> io::Result<bool> {
        let mut accepted = false;
        for tls in self.listeners() {
            if let Some(socket) = self.accept(tls)? {
                accepted = true;
                if let Some((request, _)) = self.read_head(socket, tls) {
                    self.serve_request(
                        request,
                        snap,
                        sessions.as_deref(),
                        sessions.clone(),
                        worktrees,
                        None,
                    );
                }
            }
        }
        Ok(accepted)
    }
}

impl LoopbackServer {
    pub(crate) fn announce_shutdown(&self) {
        if self.token.is_some()
            && let (Some(live), Some(b)) = (&self.live_services, &self.workload_balancer)
        {
            crate::t3_handoff::shutdown(live, b);
        }
        if self.events.subscriber_count() == 0 {
            return;
        }
        let peers = self
            .workload_balancer
            .as_ref()
            .map(|balancer| balancer.failover_origins())
            .unwrap_or_default();
        self.events.publish(crate::sse::LiveEvent::DaemonDraining {
            reason: "shutdown".into(),
            peers,
        });
        // Dispatch drop raises the hard stop flag. Let writers flush and unsubscribe first.
        let deadline = Instant::now() + Duration::from_millis(250);
        while self.events.subscriber_count() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn mark_shutdown(&self) -> bool {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.events.notify_all();
        self.secrets_prompt.notify_all();
        true
    }

    pub(super) fn signal_shutdown(&self) {
        if self.mark_shutdown() {
            for tls in self.listeners() {
                let listener = tls.map_or(&self.listener, |t| &t.socket);
                // Wake blocking accept on both Windows and Unix. A full backlog
                // is already readable, so never wait for it to drain.
                if let Ok(addr) = listener.local_addr() {
                    let _ = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(25));
                }
            }
        }
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        // Dispatch holds an Arc while accepting. No acceptors remain at final drop.
        self.mark_shutdown();
    }
}
