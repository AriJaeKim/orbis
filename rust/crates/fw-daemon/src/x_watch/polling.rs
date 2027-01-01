fn write_patch(fw_dir: &Path, body: &[u8], env: &EnvLookup, now: DateTime<Utc>) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return error(413, "payload_too_large");
    }
    let patch: Patch = match serde_json::from_slice(body) {
        Ok(patch) => patch,
        Err(_) => return error(400, "invalid_json"),
    };
    let _guard = match lock(&fw_dir.join(LOCK_FILE)) {
        Ok(Some(guard)) => guard,
        Ok(None) => return error(409, "x_watch_busy"),
        Err(_) => return error(503, "x_watch_unavailable"),
    };
    let mut config = match load(fw_dir) {
        Ok(config) => config.unwrap_or_default(),
        Err(code) => return error(503, code),
    };
    if let Err(response) = apply_patch(fw_dir, &mut config, patch, now) {
        return response;
    }
    match save(fw_dir, &config) {
        Ok(()) => json_response(200, &view(fw_dir, Some(&config), env)),
        Err(code) => error(503, code),
    }
}

fn respond_with(head: &Head<'_>, fw_dir: Option<&Path>, env: &EnvLookup) -> Response {
    let Some(fw_dir) = fw_dir else {
        return error(503, "x_watch_unavailable");
    };
    if head.query.is_some() {
        return error(400, "unknown_query_parameter");
    }
    match head.method {
        "GET" | "HEAD" => match load(fw_dir) {
            Ok(config) => json_response(200, &view(fw_dir, config.as_ref(), env)),
            Err(code) => error(503, code),
        },
        "PATCH" => write_patch(fw_dir, head.body, env, Utc::now()),
        _ => error_with_allow(405, "method_not_allowed", Some(ALLOW)),
    }
}

/// `GET|HEAD|PATCH /v1/x-watch`.
pub(crate) fn respond(head: &Head<'_>, fw_dir: Option<&Path>) -> Response {
    respond_with(head, fw_dir, &process_env)
}

// ---- polling ----

struct Fetched {
    handle: String,
    kind: &'static str,
    url: String,
    items: Result<Vec<FeedItem>, String>,
}

/// What a tick fetches for one account, without holding the config lock.
fn plan(account: &Account, env: &EnvLookup) -> Vec<(&'static str, String, Option<String>)> {
    let s = &account.source_options;
    let mut out = Vec::new();
    match x_source(s, env) {
        XSource::Api { url, token } => out.push((KIND_X, url, Some(token))),
        XSource::Feed(url) => out.push((KIND_X, url, None)),
        XSource::Unavailable(_) => {}
    }
    for (kind, url) in [
        (KIND_GITHUB_ATOM, &s.github_atom_url),
        (KIND_GITHUB_STARRED, &s.github_starred_url),
    ] {
        if let Some(url) = url.as_deref().filter(|u| !u.is_empty()) {
            out.push((kind, url.to_owned(), None));
        }
    }
    out
}

fn fetch_one(
    fetcher: &dyn Fetch,
    handle: &str,
    kind: &'static str,
    raw: &str,
    bearer: Option<&str>,
) -> Result<Vec<FeedItem>, String> {
    let url = validate_url(raw).map_err(str::to_owned)?;
    let json_source = kind == KIND_GITHUB_STARRED || bearer.is_some();
    let accept = if json_source {
        ACCEPT_JSON
    } else {
        ACCEPT_FEED
    };
    let body = fetcher.get(&url, accept, bearer)?;
    let parsed = match (kind, bearer.is_some()) {
        (KIND_GITHUB_STARRED, _) => parse_github_starred(&body),
        (KIND_X, true) => parse_x_timeline(&body, handle),
        _ => parse_feed(&body),
    };
    parsed.ok_or_else(|| "parse_failed".to_owned())
}

/// The seen-list key for an item, and whether it belongs in `seen_status_ids`.
fn seen_key(kind: &str, item: &FeedItem) -> (String, bool) {
    if kind == KIND_X
        && let Some(id) = status_id(item)
    {
        return (id, true);
    }
    (format!("{kind}:{}", item.id), false)
}

fn push_bounded(list: &mut Vec<String>, key: String) {
    list.push(key);
    if list.len() > MAX_SEEN_IDS {
        let excess = list.len() - MAX_SEEN_IDS;
        list.drain(..excess);
    }
}

fn baselined(account: &Account, kind: &str, url: &str) -> bool {
    account
        .last_result
        .as_ref()
        .and_then(|r| r.get(kind))
        .is_some_and(|r| r["baselined"] == true && r["url"] == url)
}

/// Merge fetched items into `config`. Returns the wakes to deliver after the commit.
fn merge(config: &mut Config, fetched: Vec<Fetched>, now: DateTime<Utc>) -> Vec<Delivery> {
    let stamp = now.to_rfc3339();
    let mut deliveries = Vec::new();
    let mut checked = HashSet::new();
    for f in fetched {
        let Some(account) = config
            .accounts
            .iter_mut()
            .find(|a| a.enabled && a.handle == f.handle)
        else {
            continue;
        };
        checked.insert(f.handle.clone());
        let was_baselined = baselined(account, f.kind, &f.url);
        let mut result = json!({"url": f.url, "checked_at": stamp, "baselined": was_baselined});
        match f.items {
            Err(code) => {
                result["ok"] = json!(false);
                result["error"] = json!(code);
                result["new_count"] = Value::Null;
            }
            Ok(items) => {
                let status_seen = account.seen_status_ids.get_or_insert_default();
                let mut status_set: HashSet<String> = status_seen.iter().cloned().collect();
                let feed_seen = account.seen_feed_ids.get_or_insert_default();
                let mut feed_set: HashSet<String> = feed_seen.iter().cloned().collect();
                let mut new_count = 0_u64;
                // Feeds list newest first; deliver oldest first.
                for item in items.into_iter().rev() {
                    let (key, status_list) = seen_key(f.kind, &item);
                    let fresh = if status_list {
                        status_set.insert(key.clone())
                    } else {
                        feed_set.insert(key.clone())
                    };
                    if !fresh {
                        continue;
                    }
                    if was_baselined {
                        new_count += 1;
                        deliveries.push(Delivery {
                            handle: f.handle.clone(),
                            kind: f.kind.to_owned(),
                            item,
                        });
                    } else if status_list {
                        push_bounded(status_seen, key);
                    } else {
                        push_bounded(feed_seen, key);
                    }
                }
                result["ok"] = json!(true);
                result["error"] = Value::Null;
                result["new_count"] = json!(new_count);
                result["baselined"] = json!(true);
            }
        }
        account
            .last_result
            .get_or_insert_default()
            .insert(f.kind.to_owned(), result);
    }
    for account in config.accounts.iter_mut() {
        if checked.contains(&account.handle) {
            account.last_checked_at = Some(stamp.clone());
        }
    }
    deliveries
}

/// Counts from one tick, for tests and logs.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TickReport {
    pub fetched: usize,
    pub delivered: usize,
    pub failed: usize,
}

/// One poll over every due account. A pending batch takes priority over any network I/O.
fn run_tick(
    fw_dir: &Path,
    fetcher: &dyn Fetch,
    env: &EnvLookup,
    deliver: &mut dyn FnMut(&PendingWakes) -> bool,
    now: DateTime<Utc>,
) -> TickReport {
    let mut report = TickReport::default();
    // No config means nothing to watch; a blank profile gets no files.
    let Ok(Some(config)) = load(fw_dir) else {
        return report;
    };
    let mut fetched = Vec::new();
    let retry = config.pending_wakes.is_some();
    for account in config
        .accounts
        .iter()
        .filter(|a| !retry && is_due(&config, a, now))
    {
        for (kind, url, bearer) in plan(account, env) {
            let items = fetch_one(fetcher, &account.handle, kind, &url, bearer.as_deref());
            fetched.push(Fetched {
                handle: account.handle.clone(),
                kind,
                url,
                items,
            });
        }
    }
    if fetched.is_empty() && !retry {
        return report;
    }
    report.fetched = fetched.len();
    let Ok(Some(_guard)) = lock(&fw_dir.join(LOCK_FILE)) else {
        return report;
    };
    // Reload under the lock so a concurrent PATCH is never overwritten.
    let Ok(Some(config)) = load(fw_dir) else {
        return report;
    };
    // An in-flight response must not re-baseline a removed or replaced URL.
    fetched.retain(|f| {
        config.accounts.iter().any(|a| {
            a.enabled
                && a.handle == f.handle
                && plan(a, env)
                    .iter()
                    .any(|(kind, url, _)| *kind == f.kind && *url == f.url)
        })
    });
    outbox::commit(fw_dir, config, fetched, deliver, now, &mut report);
    report
}

/// Background poller owned by the primary daemon.
pub(crate) struct XWatcher {
    fw_dir: PathBuf,
    fetcher: Arc<dyn Fetch>,
    running: AtomicBool,
    last_tick: Mutex<Option<Instant>>,
}

struct TickSlot(Arc<XWatcher>);

impl Drop for TickSlot {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

impl XWatcher {
    pub(crate) fn new(fw_dir: PathBuf, fetcher: Arc<dyn Fetch>) -> Arc<Self> {
        Arc::new(Self {
            fw_dir,
            fetcher,
            running: AtomicBool::new(false),
            last_tick: Mutex::new(None),
        })
    }

    pub(crate) fn fw_dir(&self) -> &Path {
        &self.fw_dir
    }

    /// Start a worker when `TICK_CHECK_INTERVAL` has passed and none is running.
    /// Never blocks the caller; per-account intervals decide what is fetched.
    /// The worker holds `permit` until it ends.
    pub(crate) fn spawn_tick_if_due(
        self: &Arc<Self>,
        inbox: &Arc<WakeInbox>,
        permit: impl Send + 'static,
    ) -> bool {
        {
            let mut last = self
                .last_tick
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last.is_some_and(|at| at.elapsed() < TICK_CHECK_INTERVAL) {
                return false;
            }
            // No config means nothing to watch; avoid spawning a throwaway OS thread every 60s.
            if matches!(
                regular_exists_no_follow(&config_path(&self.fw_dir)),
                Ok(false)
            ) {
                *last = Some(Instant::now());
                return false;
            }
            if self.running.swap(true, Ordering::AcqRel) {
                return false;
            }
            *last = Some(Instant::now());
        }
        let slot = (TickSlot(Arc::clone(self)), permit);
        let inbox = Arc::clone(inbox);
        thread::Builder::new()
            .name("fw-x-watch-tick".into())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let now = Utc::now();
                    let mut deliver = |batch: &PendingWakes| batch.submit(&inbox);
                    run_tick(
                        &slot.0.0.fw_dir,
                        slot.0.0.fetcher.as_ref(),
                        &process_env,
                        &mut deliver,
                        now,
                    );
                }));
                drop(slot);
            })
            .is_ok()
    }
}
