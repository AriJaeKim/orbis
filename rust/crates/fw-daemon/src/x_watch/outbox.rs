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

    fn valid(&self, config: &Config) -> bool {
        self.id.len() == 32
            && self.id.bytes().all(|b| b.is_ascii_hexdigit())
            && crate::threads::validate_id(&self.thread_id).is_ok()
            && parse_time(Some(&self.emitted_at)).is_some()
            && !self.items.is_empty()
            && self.items.len() <= MAX_ACCOUNTS * 3 * feed::MAX_ITEMS_PER_FETCH
            && self.items.iter().all(|d| {
                valid_handle(&d.handle)
                    && config.accounts.iter().any(|a| a.handle == d.handle)
                    && matches!(
                        d.kind.as_str(),
                        KIND_X | KIND_GITHUB_ATOM | KIND_GITHUB_STARRED
                    )
                    && d.item.valid()
            })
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
            config.pending_wakes = Some(PendingWakes {
                id,
                thread_id: target_thread(&config),
                emitted_at: now.to_rfc3339(),
                items,
            });
        }
        let mut saved = save(fw_dir, &config);
        if saved == Err(CONFIG_TOO_LARGE) && let Some(batch) = config.pending_wakes.as_mut() {
            // A full backlog may not fit with post bodies. The alerts matter more.
            for delivery in &mut batch.items {
                delivery.item.summary = None;
                delivery.item.media_urls.clear();
            }
            saved = save(fw_dir, &config);
        }
        if let Err(code) = saved {
            eprintln!("account watch commit failed: {code}");
            report.failed = config.pending_wakes.as_ref().map_or(0, |p| p.items.len());
            return;
        }
    }
    let Some(batch) = config.pending_wakes.take() else {
        return;
    };
    if !batch.valid(&config) || !deliver(&batch) {
        report.failed = batch.items.len();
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
