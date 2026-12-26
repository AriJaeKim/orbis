//! One pending batch is part of the config transaction. Only the config lock
//! holder submits it, and only a durable inbox commit advances the seen lists.
use super::*;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Delivery {
    pub handle: String,
    pub kind: String,
    pub item: FeedItem,
}

impl Delivery {
    fn valid(&self, config: &Config) -> bool {
        valid_handle(&self.handle)
            && config.accounts.iter().any(|a| a.handle == self.handle)
            && matches!(
                self.kind.as_str(),
                KIND_X | KIND_GITHUB_ATOM | KIND_GITHUB_STARRED
            )
            && self.item.valid()
    }

    /// A batch saved by an older version can hold links that are no longer accepted, so the
    /// links are filtered here too. Rejecting the batch would block every later alert.
    pub(super) fn payload(&self) -> Value {
        let mut payload = json!({
            "source": "x_watch",
            "account": self.handle,
            "source_kind": self.kind,
            "id": feed::public_id(&self.item.id),
            "title": self.item.title,
            "url": self.item.link.as_deref().and_then(feed::public_link),
        });
        if let Some(summary) = &self.item.summary {
            payload["summary"] = json!(summary);
        }
        if !self.item.media_urls.is_empty() {
            payload["media_urls"] = json!(self.item.media_urls);
        }
        payload
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingWakes {
    pub id: String,
    pub thread_id: String,
    pub emitted_at: String,
    pub items: Vec<Delivery>,
}

impl PendingWakes {
    pub(super) fn submit(&self, inbox: &WakeInbox) -> bool {
        inbox.push_account_batch(
            &self.id,
            &self.thread_id,
            &self.emitted_at,
            self.items.iter().map(Delivery::payload).collect(),
        )
    }

}

/// The same batch with every alert still raw, so one that cannot be read does not hide the rest.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWakes {
    id: String,
    thread_id: String,
    emitted_at: String,
    items: Vec<Value>,
}

impl RawWakes {
    /// Without these, no part of the batch can be delivered or acknowledged.
    fn envelope_valid(&self) -> bool {
        self.id.len() == 32
            && self.id.bytes().all(|b| b.is_ascii_hexdigit())
            && crate::threads::validate_id(&self.thread_id).is_ok()
            && parse_time(Some(&self.emitted_at)).is_some()
            && !self.items.is_empty()
            && self.items.len() <= MAX_ACCOUNTS * 3 * feed::MAX_ITEMS_PER_FETCH
    }
}

/// The batch as it is on disk. One that cannot be read must not make the whole config unreadable.
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum SavedWakes {
    Batch(PendingWakes),
    Unreadable(Value),
}

impl SavedWakes {
    /// The part that can be delivered, and the raw part that never can. Each alert is checked
    /// alone.
    fn split(self, config: &Config) -> (Option<PendingWakes>, Option<Self>) {
        let raw = json!(self);
        let mut batch = match serde_json::from_value::<RawWakes>(raw.clone()) {
            Ok(batch) if batch.envelope_valid() => batch,
            _ => return (None, Some(Self::Unreadable(raw))),
        };
        let mut items = Vec::new();
        batch.items.retain(|item| match serde_json::from_value::<Delivery>(item.clone()) {
            Ok(delivery) if delivery.valid(config) => {
                items.push(delivery);
                false
            }
            _ => true,
        });
        let bad = (!batch.items.is_empty()).then(|| Self::Unreadable(json!(batch)));
        let RawWakes { id, thread_id, emitted_at, .. } = batch;
        let good = (!items.is_empty()).then_some(PendingWakes { id, thread_id, emitted_at, items });
        (good, bad)
    }

    /// A batch without a list of alerts counts as one, because its real size is unknown.
    fn count(&self) -> usize {
        match self {
            Self::Batch(batch) => batch.items.len(),
            Self::Unreadable(raw) => raw.get("items").and_then(Value::as_array).map_or(1, Vec::len),
        }
        .max(1)
    }
}

/// Keep `bad` for the operator. The oldest batches drop first.
fn quarantine(fw_dir: &Path, bad: &SavedWakes, now: DateTime<Utc>) -> Result<(), &'static str> {
    const FAILED: &str = "x_watch_quarantine_unavailable";
    let path = fw_dir.join(QUARANTINE_FILE);
    let mut batches = Vec::new();
    if regular_exists_no_follow(&path).map_err(|_| FAILED)? {
        // A damaged file holds nothing that can be kept, and must not stop later alerts.
        let old = read(&path, MAX_CONFIG_BYTES).ok();
        let old = old.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(Value::Array(old)) = old.and_then(|mut v| v.get_mut("batches").map(Value::take)) {
            batches = old;
        }
    }
    let bad = json!(bad);
    // A failed config save repeats this step with the same batch.
    if batches.last().is_some_and(|last| last["batch"] == bad) {
        return Ok(());
    }
    batches.push(json!({"quarantined_at": now.to_rfc3339(), "batch": bad}));
    loop {
        batches.drain(..batches.len().saturating_sub(MAX_QUARANTINED_BATCHES));
        let bytes = json!({"schema_version": SCHEMA_VERSION, "batches": batches}).to_string();
        if bytes.len() <= MAX_CONFIG_BYTES {
            return save_quarantine(fw_dir, bytes.as_bytes()).map_err(|()| FAILED);
        }
        if batches.len() == 1 {
            return Err(FAILED);
        }
        batches.remove(0);
    }
}

/// Called under the config lock, including on the first tick after restart.
/// A failed final save leaves the same batch ID to be replayed, even if the
/// source has dropped those items or the thread has acknowledged the wakes.
pub(super) fn commit(
    fw_dir: &Path,
    mut config: Config,
    fetched: Vec<Fetched>,
    deliver: &mut dyn FnMut(&PendingWakes) -> bool,
    now: DateTime<Utc>,
    report: &mut TickReport,
) {
    if config.pending_wakes.is_none() {
        if fetched.is_empty() {
            return;
        }
        let items = merge(&mut config, fetched, now);
        if !items.is_empty() {
            let Ok(id) = crate::storage::nonce() else {
                report.failed = items.len();
                return;
            };
            config.pending_wakes = Some(SavedWakes::Batch(PendingWakes {
                id,
                thread_id: target_thread(&config),
                emitted_at: now.to_rfc3339(),
                items,
            }));
        }
        let mut saved = save(fw_dir, &config);
        if saved == Err(CONFIG_TOO_LARGE) && let Some(SavedWakes::Batch(batch)) = config.pending_wakes.as_mut() {
            // A full backlog may not fit with post bodies. The alerts matter more.
            for delivery in &mut batch.items {
                delivery.item.summary = None;
                delivery.item.media_urls.clear();
            }
            saved = save(fw_dir, &config);
        }
        if let Err(code) = saved {
            eprintln!("account watch commit failed: {code}");
            report.failed = config.pending_wakes.as_ref().map_or(0, SavedWakes::count);
            return;
        }
    }
    let Some(pending) = config.pending_wakes.take() else {
        return;
    };
    let (batch, bad) = pending.split(&config);
    if let Some(bad) = bad {
        // Polling waits for the pending batch, so alerts that can never be sent must leave it.
        report.failed = bad.count();
        config.pending_wakes = batch.clone().map(SavedWakes::Batch);
        if let Err(code) = quarantine(fw_dir, &bad, now).and_then(|()| save(fw_dir, &config)) {
            eprintln!("account watch could not set aside {} invalid alerts: {code}", report.failed);
            return;
        }
        eprintln!("account watch moved {} invalid alerts to {QUARANTINE_FILE}", report.failed);
        config.pending_wakes = None;
    }
    let Some(batch) = batch else {
        return;
    };
    if !deliver(&batch) {
        report.failed += batch.items.len();
        return;
    }
    report.delivered = batch.items.len();
    for delivery in batch.items {
        let account = config
            .accounts
            .iter_mut()
            .find(|a| a.handle == delivery.handle)
            .expect("validated account");
        let (key, status) = seen_key(&delivery.kind, &delivery.item);
        let list = if status {
            &mut account.seen_status_ids
        } else {
            &mut account.seen_feed_ids
        };
        push_bounded(list.get_or_insert_default(), key);
    }
    if let Err(code) = save(fw_dir, &config) {
        eprintln!("account watch acknowledgement pending: {code}");
    }
}
