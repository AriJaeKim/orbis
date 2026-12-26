impl WakeRouter {
    pub(crate) fn open_with(
        config: WakeConfig,
        dir: &Path,
        delivery: DeliveryOps,
    ) -> io::Result<Option<Arc<Self>>> {
        if !config.enabled {
            return Ok(None);
        }
        let state_dir = std::path::absolute(dir)?;
        let dir = VerifiedDir::strict(&state_dir)?;
        let state = match dir.bounded_read(STATE_FILE, MAX_STATE_BYTES) {
            Ok(data) => serde_json::from_slice::<State>(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e),
        };
        if state.version != STATE_VERSION
            || state.events.len() > MAX_EVENTS
            || state
                .channels
                .values()
                .any(|cursor| cursor.recent.len() > RECENT_ENTRIES)
            || state.repos.values().any(|repo| repo.len() > MAX_OPEN_PRS)
            || state.sequence > u64::MAX / 2
        {
            return Err(io::Error::other("invalid wake router state"));
        }
        Ok(Some(Arc::new(Self {
            config,
            dir,
            state_dir,
            delivery,
            state: Mutex::new(state),
            issues: Mutex::new(Vec::new()),
            running: AtomicBool::new(false),
        })))
    }

    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub(crate) fn start(self: &Arc<Self>) -> io::Result<bool> {
        if self.running.swap(true, Ordering::AcqRel) {
            return Ok(false);
        }
        let slot = PollSlot(Arc::clone(self));
        thread::Builder::new()
            .name("fw-wake-poll".into())
            .spawn(move || {
                slot.0.poll();
                drop(slot);
            })?;
        Ok(true)
    }

    fn poll(&self) {
        self.poll_with(read_channel, fetch_prs);
    }

    fn poll_with(
        &self,
        channel_reader: impl Fn(&Path) -> io::Result<String>,
        pr_fetcher: impl Fn(&str) -> io::Result<Vec<GithubPr>>,
    ) {
        let mut next = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut issues = Vec::new();
        next.channels
            .retain(|id, _| self.config.channels.contains_key(id));
        next.repos
            .retain(|id, _| self.config.repositories.contains_key(id));
        let now_ms = Utc::now().timestamp_millis();
        for (channel, path) in &self.config.channels {
            match channel_reader(path) {
                Ok(data) => next.update_channel(channel, &data, &self.config, now_ms),
                Err(_) => issues.push(format!("channel_unavailable:{channel}")),
            }
        }
        for (repo, targets) in &self.config.repositories {
            let valid = match pr_fetcher(repo) {
                Ok(prs) => next.update_prs(repo, targets, prs),
                Err(_) => false,
            };
            if !valid {
                issues.push(format!("github_poll_failed:{repo}"));
            }
        }
        match serde_json::to_vec(&next) {
            Ok(data)
                if data.len() <= MAX_STATE_BYTES
                    && self.dir.atomic_replace(STATE_FILE, &data).is_ok() =>
            {
                *self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
            }
            _ => issues.push("state_write_failed".into()),
        }
        *self
            .issues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = issues;
    }

    /// Report only a status/code from the delivery boundary. Raw errors and
    /// credentials are never stored in the router or emitted in its status.
    pub(crate) fn delivery_feedback(
        &self,
        feedback: WakeDeliveryFeedback,
        now_ms: i64,
    ) -> Result<(), &'static str> {
        let (target, provider, reason, clear) = match feedback {
            WakeDeliveryFeedback::Failed {
                target,
                provider,
                http_status,
                code,
            } => (
                target,
                provider,
                auth_billing_failure(http_status, code.as_deref()),
                false,
            ),
            WakeDeliveryFeedback::Cleared { target, provider } => (target, provider, None, true),
        };
        if !self
            .config
            .subscribers
            .get(&target)
            .and_then(|subscriber| subscriber.provider.as_deref())
            .is_some_and(|configured| configured.eq_ignore_ascii_case(&provider))
        {
            return Err("unknown_wake_delivery_scope");
        }
        if !clear && reason.is_none() {
            return Ok(());
        }
        (self.delivery.report)(&self.state_dir, &target, &provider, reason, now_ms)
            .map_err(|_| "delivery_ledger_unavailable")
    }

    pub(crate) fn status(&self) -> Value {
        self.status_at(Utc::now().timestamp_millis())
    }

    fn status_at(&self, now_ms: i64) -> Value {
        let running = self.running.load(Ordering::Acquire);
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let issues = self
            .issues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Null means the holds could not be read, not that there are none.
        let holds = (self.delivery.active_holds)(&self.state_dir, now_ms).ok();
        let issues: Vec<&str> = issues
            .iter()
            .map(String::as_str)
            .chain(holds.is_none().then_some("delivery_ledger_unavailable"))
            .collect();
        let holds = holds.map(|holds| {
            let scoped = holds.into_iter().filter_map(|hold| {
                let provider = self
                    .config
                    .subscribers
                    .get(&hold.target)?
                    .provider
                    .as_deref()?;
                (provider_name(provider) == hold.provider).then_some((
                    hold.target,
                    (provider, hold.reason, hold.until_ms.saturating_sub(now_ms)),
                ))
            });
            scoped.collect::<BTreeMap<_, _>>()
        });
        let delivery_holds = holds.as_ref().map(|holds| {
            let rows = holds.iter().map(|(target, (provider, reason, remaining_ms))| {
                serde_json::json!({"target": target, "provider": provider, "reason": reason, "remaining_ms": remaining_ms})
            });
            rows.collect::<Vec<_>>()
        });
        let events: Vec<_> = state
            .events
            .iter()
            .cloned()
            .filter_map(|mut event| {
                if !event.human_originated {
                    event
                        .recipients
                        .retain(|target| !holds.as_ref().is_some_and(|h| h.contains_key(target)));
                }
                (!event.recipients.is_empty()).then_some(event)
            })
            .collect();
        serde_json::json!({
            "schema_version": STATE_VERSION,
            "running": running,
            "latest_sequence": state.sequence,
            "discarded_through": state.events.front().map_or(state.sequence, |event| event.sequence - 1),
            "events": events,
            "issues": issues,
            "bot_loop_holds": state.bot_loops.active_holds(now_ms),
            "delivery_holds": delivery_holds,
        })
    }
}
