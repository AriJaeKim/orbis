//! The account watch config submits one batch at a time while holding its lock.
//! Keep the last commit ID even after prompt acknowledgement and history eviction.
use super::*;

pub(super) const FILE: &str = "account-wake-events.json";

/// Internal delivery state. Never put it in the post payload or the public inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AccountDispatch {
    Worker { id: String, sequences: Vec<u64> },
    NotificationPending { digest: String },
    AwaitingConfirmation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    pub last_batch: String,
    pub events: Vec<RetainedEvent>,
}

#[derive(Serialize)]
struct Pending<'a> {
    last_batch: &'a str,
    events: Vec<&'a RetainedEvent>,
}

pub(super) fn encode(state: &InboxState) -> std::io::Result<Vec<u8>> {
    let last_batch = state
        .last_account_batch
        .as_deref()
        .ok_or_else(|| crate::storage::invalid("missing account batch"))?;
    let events = state.events.iter().filter(|row| is_account(row)).collect();
    Ok(serde_json::to_vec(&Pending { last_batch, events })?)
}

pub(super) fn is_account(row: &RetainedEvent) -> bool {
    row.event.kind == KIND_ACCOUNT_WATCH_ITEM
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_payload(value: &Value) -> bool {
    value["source"] == "x_watch"
        && value["account"].as_str().is_some_and(|s| !s.is_empty())
        && value["id"].as_str().is_some_and(|s| !s.is_empty())
        && value["source_kind"].is_string()
        && value["title"].is_string()
        && (value["url"].is_null() || value["url"].is_string())
        && valid_context(value)
}

/// Rows saved before posts carried a body have neither field.
fn valid_context(value: &Value) -> bool {
    let summary = value.get("summary").is_none_or(|summary| {
        summary.as_str().is_some_and(crate::x_watch::valid_summary)
    });
    let media = value.get("media_urls").is_none_or(|urls| {
        urls.as_array().is_some_and(|urls| {
            urls.iter().all(Value::is_string)
                && crate::x_watch::valid_media(urls.iter().map(|url| url.as_str().unwrap_or_default()))
        })
    });
    summary && media
}

pub(super) fn valid_row(row: &RetainedEvent) -> bool {
    is_account(row) && valid_payload(&row.event.payload)
        && match &row.account_dispatch {
            Some(AccountDispatch::Worker { id, sequences }) => {
                crate::threads::validate_id(id).is_ok()
                    && sequences.len() <= crate::web_host_routes::MAX_QUEUED_WAKE_NOTICES_PER_PROMPT
                    && sequences.windows(2).all(|pair| pair[0] < pair[1])
                    && sequences.contains(&row.event.sequence)
            }
            Some(AccountDispatch::NotificationPending { digest }) => {
                digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
            }
            _ => true,
        }
}

pub(super) fn apply_prompt_ack(state: &mut InboxState, sequences: &HashSet<u64>) {
    for record in &mut state.events {
        if sequences.contains(&record.event.sequence) {
            record.applied_to_prompt = true;
            record.account_dispatch = None;
        }
    }
    for msg in &mut state.messages {
        // A prompt may contain only a truncated notice. Only an explicit
        // mailbox acknowledgement completes delivery.
        if sequences.contains(&msg.seq) && msg.state == MessageState::Queued {
            msg.state = MessageState::Delivered;
        }
    }
    state.trim_history();
}

/// Convert a wake inbox event into the canonical [`crate::queued_run_order::QueuedRun`]
/// used for fair cross-lane delivery ordering in prompt assembly and ML pre-flight checks.
pub(crate) fn wake_queued_run(
    position: usize,
    wake: &InboxEvent,
) -> crate::queued_run_order::QueuedRun {
    let requested_at_ms = chrono::DateTime::parse_from_rfc3339(&wake.emitted_at)
        .map_or(0, |time| time.timestamp_millis());
    let lane = if matches!(
        wake.kind.as_str(),
        KIND_DELEGATE_COMPLETION | KIND_DELEGATE_COMPLETION_BATCH
    ) {
        crate::queued_run_order::Lane::DelegatedCompletion
    } else {
        crate::queued_run_order::Lane::Wake
    };
    crate::queued_run_order::QueuedRun {
        id: wake.sequence.to_string(),
        ordinal: position as u64,
        queue_position: None,
        requested_at_ms,
        lane,
    }
}

/// Summary of unapplied `account_watch_item` wakes waiting for one target thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingAccountThread {
    pub thread_id: String,
    pub first_sequence: u64,
    pub last_sequence: u64,
    pub count: usize,
}

impl WakeInbox {
    /// The caller holds the thread prompt lock and has just refreshed this batch.
    pub(crate) fn account_dispatch(&self, first: &InboxEvent) -> Option<AccountDispatch> {
        self.lock_state().events.iter()
            .find(|row| row.event == *first && !row.applied_to_prompt)
            .and_then(|row| row.account_dispatch.clone())
    }

    /// Ordinary turns must be able to consume a policy hold even on Auto threads.
    pub(crate) fn has_account_hold(&self, thread_id: &str) -> bool {
        self.ready_state().events.iter().any(|row| {
            !row.applied_to_prompt && row.event.thread_id == thread_id
                && matches!(row.account_dispatch, Some(AccountDispatch::AwaitingConfirmation
                    | AccountDispatch::NotificationPending { .. }))
        })
    }

    /// Commit the association before launch. Compare against the disk snapshot so
    /// an evicted or consumed post cannot be claimed by a stale drain.
    pub(crate) fn set_account_dispatch(
        &self,
        batch: &[InboxEvent],
        dispatch: Option<AccountDispatch>,
    ) -> std::io::Result<()> {
        let Some(first) = batch.first() else {
            return Err(crate::storage::invalid("empty account batch"));
        };
        self.update(&mut self.lock_state(), |state| {
            let pending = state.events.iter().filter(|row| {
                !row.applied_to_prompt && is_account(row)
                    && row.event.thread_id == first.thread_id
            });
            if !pending.take(batch.len()).map(|row| &row.event).eq(batch) {
                return Err(crate::storage::invalid("account batch changed"));
            }
            for row in &mut state.events {
                if batch.iter().any(|event| event.sequence == row.event.sequence) {
                    row.account_dispatch.clone_from(&dispatch);
                }
            }
            Ok(())
        })?
    }

    /// Threads with unapplied `account_watch_item` wakes, ordered oldest-first by sequence.
    pub(crate) fn pending_account_watch_threads(&self) -> Vec<PendingAccountThread> {
        let state = self.ready_state();
        let mut by_thread: BTreeMap<String, PendingAccountThread> = BTreeMap::new();
        for row in &state.events {
            if row.applied_to_prompt || !is_account(row) {
                continue;
            }
            let seq = row.event.sequence;
            by_thread
                .entry(row.event.thread_id.clone())
                .and_modify(|entry| {
                    entry.first_sequence = entry.first_sequence.min(seq);
                    entry.last_sequence = entry.last_sequence.max(seq);
                    entry.count += 1;
                })
                .or_insert_with(|| PendingAccountThread {
                    thread_id: row.event.thread_id.clone(),
                    first_sequence: seq,
                    last_sequence: seq,
                    count: 1,
                });
        }
        let mut threads: Vec<PendingAccountThread> = by_thread.into_values().collect();
        threads.sort_by(|a, b| {
            a.first_sequence
                .cmp(&b.first_sequence)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
        threads
    }

    /// Re-read durable state from disk (bypassing the stamp cache) and return all unapplied
    /// `account_watch_item` events for `thread_id` in ascending sequence order.
    pub(crate) fn pending_account_watch_for_thread_fresh(
        &self,
        thread_id: &str,
    ) -> std::io::Result<Vec<InboxEvent>> {
        if self.unavailable {
            return Err(crate::storage::invalid("account wake outbox unavailable"));
        }
        let mut state = self.lock_state();
        state.disk_stamps = None;
        self.refresh_if_changed(&mut state)?;
        if state.account_unavailable {
            return Err(crate::storage::invalid("account wake outbox unavailable"));
        }
        let mut events: Vec<InboxEvent> = state
            .events
            .iter()
            .filter(|row| {
                !row.applied_to_prompt && is_account(row) && row.event.thread_id == thread_id
            })
            .map(|row| row.event.clone())
            .collect();
        events.sort_by_key(|event| event.sequence);
        Ok(events)
    }

    /// Durably acknowledge any pending wakes for `thread_id` already recorded on a
    /// completed assistant reply, then verify durability via a fresh disk read so
    /// failed persistence fails closed instead of redelivering already-applied wakes.
    pub(crate) fn reconcile_applied_wakes(
        &self,
        thread_id: &str,
        recorded: &HashSet<u64>,
    ) -> Result<(), (u16, &'static str)> {
        if recorded.is_empty() {
            return Ok(());
        }
        let mut state = self.lock_state();
        state.disk_stamps = None;
        if self.refresh_if_changed(&mut state).is_err()
            || state.account_unavailable
            || state.pr_unavailable
            || state.mailbox_unavailable
        {
            return Err((503, "wake_refresh_failed"));
        }
        let mut pending_seqs = HashSet::new();
        let mut has_account = false;
        let mut has_pr = false;
        let mut has_mailbox = false;
        for row in &state.events {
            if !row.applied_to_prompt
                && row.event.thread_id == thread_id
                && recorded.contains(&row.event.sequence)
            {
                pending_seqs.insert(row.event.sequence);
                if row.event.kind == KIND_ACCOUNT_WATCH_ITEM {
                    has_account = true;
                } else if row.event.kind == KIND_PR_UPDATE {
                    has_pr = true;
                }
            }
        }
        for msg in &state.messages {
            if !msg.to.starts_with("t3:")
                && msg.state == MessageState::Queued
                && mailbox::wake_thread_id(&msg.to) == thread_id
                && recorded.contains(&msg.seq)
            {
                pending_seqs.insert(msg.seq);
                has_mailbox = true;
            }
        }
        if pending_seqs.is_empty() {
            return Ok(());
        }
        self.update(&mut state, |staged| apply_prompt_ack(staged, &pending_seqs))
            .map_err(|_| (503, "wake_reconcile_failed"))?;
        if self.unavailable {
            return Err((503, "wake_reconcile_failed"));
        }
        state.disk_stamps = None;
        self.refresh_if_changed(&mut state)
            .map_err(|_| (503, "wake_refresh_failed"))?;
        if (has_account && state.account_unavailable)
            || (has_pr && state.pr_unavailable)
            || (has_mailbox && state.mailbox_unavailable)
        {
            return Err((503, "wake_refresh_failed"));
        }
        let still_pending = state.events.iter().any(|row| {
            !row.applied_to_prompt
                && row.event.thread_id == thread_id
                && pending_seqs.contains(&row.event.sequence)
        }) || state.messages.iter().any(|msg| {
            !msg.to.starts_with("t3:")
                && msg.state == MessageState::Queued
                && mailbox::wake_thread_id(&msg.to) == thread_id
                && pending_seqs.contains(&msg.seq)
        });
        if still_pending {
            return Err((500, "wake_reconcile_failed"));
        }
        Ok(())
    }

    /// Mailbox messages share the wake budget. User steers have their own budget
    /// and interleaving them cannot change the relative order of these two lanes.
    pub(crate) fn prompt_window(
        &self,
        thread_id: &str,
        provider: &str,
        model: Option<&str>,
        ml_isolation: bool,
    ) -> Vec<InboxEvent> {
        let wakes = self.pending_for_target(thread_id, provider, model, ml_isolation);
        let runs: Vec<_> = wakes
            .iter()
            .enumerate()
            .map(|(position, wake)| wake_queued_run(position, wake))
            .collect();
        crate::queued_run_order::queued_runs_in_delivery_order(&runs)
            .into_iter()
            .take(crate::web_host_routes::MAX_QUEUED_WAKE_NOTICES_PER_PROMPT)
            .map(|run| wakes[run.ordinal as usize].clone())
            .collect()
    }

    pub(crate) fn has_pending_ml_account_watch(
        &self, thread_id: &str, provider: &str, model: Option<&str>, ml_isolation: bool,
    ) -> bool {
        self.prompt_window(thread_id, provider, model, ml_isolation).iter().any(|ev| {
            ev.kind == KIND_ACCOUNT_WATCH_ITEM
                && crate::web_host_routes::account_watch_payload_has_ml(&ev.payload)
        })
    }

    /// A partial batch cannot be visible. The cursor may advance on a failed
    /// sidecar write, but the same batch ID remains safe to resubmit.
    pub(crate) fn push_account_batch(
        &self,
        id: &str,
        thread: &str,
        stamp: &str,
        items: Vec<Value>,
    ) -> bool {
        if self.disk.is_none()
            || !valid_id(id)
            || crate::threads::validate_id(thread).is_err()
            || items.is_empty()
            || !items.iter().all(valid_payload)
        {
            return false;
        }
        self.update(&mut self.lock_state(), |state| {
            if state.last_account_batch.as_deref() == Some(id) {
                return true;
            }
            // Preserve the existing newest-window rule for an oversized feed.
            // If reservations would shrink that window, retry the entire batch.
            if items.len().min(durable::MAX_PENDING_ACCOUNT_EVENTS) > durable::account_slots(&state.events) {
                return false;
            }
            for payload in items {
                state.append(
                    thread,
                    KIND_ACCOUNT_WATCH_ITEM,
                    payload,
                    stamp.to_owned(),
                    Vec::new(),
                );
            }
            state.last_account_batch = Some(id.to_owned());
            state.trim_history();
            true
        })
        .unwrap_or_else(|e| {
            eprintln!("account wake persistence failed: {e}");
            false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn overflow_preserves_claims_and_holds_and_retries_a_full_batch_after_restart() {
        let tmp = TempDir::new("fw-account-reserved");
        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let submit = |inbox: &WakeInbox, id: &str, thread: &str, n: usize| {
            let items = (0..n).map(|i| json!({
                "account": "example", "source": "x_watch", "source_kind": "github_atom",
                "id": i.to_string(), "title": "post", "url": null,
            })).collect();
            inbox.push_account_batch(id, thread, "2026-12-12T00:00:00Z", items)
        };
        let nonce = || crate::storage::nonce().unwrap();
        let reservations = [
            ("worker", AccountDispatch::Worker { id: "del123".into(), sequences: vec![1, 2] }),
            ("review", AccountDispatch::NotificationPending { digest: "a".repeat(64) }),
            ("held", AccountDispatch::AwaitingConfirmation),
        ];
        for (thread, dispatch) in &reservations {
            assert!(submit(&inbox, &nonce(), thread, 2));
            let batch = inbox.pending_for_prompt(thread);
            inbox.set_account_dispatch(&batch, Some(dispatch.clone())).unwrap();
        }
        let free = durable::MAX_PENDING_ACCOUNT_EVENTS - 6;
        assert!(submit(&inbox, &nonce(), "other", free));
        assert!(submit(&inbox, &nonce(), "new", 1));
        let reopened = WakeInbox::open(tmp.path()).unwrap();
        for (thread, dispatch) in &reservations {
            let rows = reopened.pending_account_watch_for_thread_fresh(thread).unwrap();
            assert_eq!(rows.len(), 2);
            for row in rows {
                assert_eq!(reopened.account_dispatch(&row).as_ref(), Some(dispatch));
            }
        }
        assert!(reopened.pending_for_prompt("worker").is_empty());
        assert_eq!(reopened.pending_for_prompt("other")[0].payload["id"], "1");
        for thread in ["other", "new"] {
            let rows = reopened.pending_for_prompt(thread);
            reopened.set_account_dispatch(&rows, Some(AccountDispatch::AwaitingConfirmation)).unwrap();
        }
        let id = nonce();
        let cursor = reopened.latest_sequence();
        assert!(!submit(&reopened, &id, "retry", 2));
        let restored = WakeInbox::open(tmp.path()).unwrap();
        assert_eq!(restored.latest_sequence(), cursor);
        assert!(restored.pending_for_prompt("retry").is_empty());
        let held = restored.pending_for_prompt("held");
        restored.mark_applied_to_prompt(&HashSet::from([held[0].sequence]));
        assert!(!submit(&restored, &id, "retry", 2));
        restored.mark_applied_to_prompt(&HashSet::from([held[1].sequence]));
        assert!(submit(&restored, &id, "retry", 2));
        let restored = WakeInbox::open(tmp.path()).unwrap();
        assert!(submit(&restored, &id, "retry", 2));
        assert_eq!(restored.pending_for_prompt("retry").len(), 2);
    }

    #[test]
    fn batch_over_history_limit_survives_restart_and_replay_after_eviction() {
        let tmp = TempDir::new("fw-account-pressure");
        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let id = crate::storage::nonce().unwrap();
        let submit = |inbox: &WakeInbox| {
            let items = (0..=MAX_INBOX_EVENTS)
                .map(|i| {
                    json!({
                        "account": "example", "source": "x_watch", "source_kind": "github_atom",
                        "id": i.to_string(), "title": "example", "url": null,
                    })
                })
                .collect();
            assert!(inbox.push_account_batch(&id, "thread", "2026-12-12T00:00:00Z", items));
        };
        submit(&inbox);
        let reopened = WakeInbox::open(tmp.path()).unwrap();
        let pending = reopened.pending_for_prompt("thread");
        let dropped = MAX_INBOX_EVENTS + 1 - durable::MAX_PENDING_ACCOUNT_EVENTS;
        assert_eq!(pending.len(), durable::MAX_PENDING_ACCOUNT_EVENTS);
        assert_eq!(pending[0].payload["id"], dropped.to_string());
        assert_eq!(reopened.poll(None, 0, 1).discarded_through, dropped as u64);
        reopened.mark_applied_to_prompt(&pending.iter().map(|e| e.sequence).collect());
        reopened
            .update(&mut reopened.lock_state(), |state| {
                for _ in 0..MAX_INBOX_EVENTS {
                    state.append("other", "transient", Value::Null, String::new(), Vec::new());
                }
                state.trim_history();
            })
            .unwrap();
        let restored = WakeInbox::open(tmp.path()).unwrap();
        assert!(restored.events_for("thread").is_empty());
        let cursor = restored.latest_sequence();
        submit(&restored);
        assert_eq!(restored.latest_sequence(), cursor);
        assert!(restored.pending_for_prompt("thread").is_empty());
    }

    #[test]
    fn rows_with_and_without_post_context_survive_a_restart() {
        let tmp = TempDir::new("fw-account-context");
        let row = |extra: Value| {
            let mut row = json!({
                "account": "example", "source": "x_watch", "source_kind": "github_atom",
                "id": "a1", "title": "Post", "url": "https://example.com/a1",
            });
            row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            row
        };
        let media = |url: &str| row(json!({"media_urls": [url]}));
        let rows = vec![
            row(json!({})),
            row(json!({"summary": "Body text", "media_urls": ["https://example.com/a.png"]})),
        ];
        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let push = |rows| {
            let id = crate::storage::nonce().unwrap();
            inbox.push_account_batch(&id, "thread", "2026-12-12T00:00:00Z", rows)
        };
        assert!(push(rows.clone()));
        for bad in [
            row(json!({"summary": 1})),
            row(json!({"summary": "x".repeat(1025)})),
            row(json!({"summary": "a\nb"})),
            row(json!({"media_urls": "https://example.com/a.png"})),
            row(json!({"media_urls": [1]})),
            row(json!({"media_urls": vec!["https://example.com/a.png"; 5]})),
            media("javascript:alert(1)"),
            media("file:///etc/passwd"),
            media(&format!("https://example.com/{}", "a".repeat(1024))),
        ] {
            assert!(!push(vec![bad.clone()]), "{bad}");
        }
        let restored = WakeInbox::open(tmp.path()).unwrap().pending_for_prompt("thread");
        assert_eq!(restored.into_iter().map(|e| e.payload).collect::<Vec<_>>(), rows);
    }

    #[test]
    fn unavailable_account_sidecar_does_not_block_completions() {
        let tmp = TempDir::new("fw-account-isolated");
        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let path = tmp.path().join(FILE);
        std::fs::File::create(&path).unwrap().set_len(32 * 1024 * 1024 + 1).unwrap();
        inbox.complete_delegate("parent", "run", json!({
            "run_id": "run", "parent_thread_id": "parent"
        }), "now".into()).unwrap();
        let reopened = WakeInbox::open(tmp.path()).unwrap();
        assert_eq!(reopened.pending_for_prompt("parent").len(), 1);
        assert_eq!(std::fs::metadata(path).unwrap().len(), 32 * 1024 * 1024 + 1);
    }

    #[test]
    fn open_peer_observes_new_and_acknowledged_account_alerts_without_reopen() {
        let tmp = TempDir::new("fw-account-peer-refresh");
        let writer = WakeInbox::open(tmp.path()).unwrap();
        let reader = WakeInbox::open(tmp.path()).unwrap();
        assert!(reader.pending_for_prompt("thread").is_empty());
        let id = crate::storage::nonce().unwrap();
        assert!(writer.push_account_batch(
            &id,
            "thread",
            "2026-12-12T00:00:00Z",
            vec![json!({
                "account": "example", "source": "x_watch", "source_kind": "github_atom",
                "id": "a1", "title": "new alert", "url": null,
            })],
        ));
        let seen = reader.pending_for_prompt("thread");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].payload["id"], "a1");
        writer.mark_applied_to_prompt(&seen.iter().map(|e| e.sequence).collect());
        assert!(reader.pending_for_prompt("thread").is_empty());
    }

    #[test]
    fn loads_prod_schema_account_sidecar_alongside_large_completion_outbox() {
        let tmp = TempDir::new("fw-account-prod-schema");
        let completion_events: Vec<Value> = (835..=1351_u64)
            .map(|seq| {
                let run_id = format!("del_run_{seq}");
                json!({
                    "event": {
                        "sequence": seq,
                        "thread_id": "thr_parent_prod",
                        "kind": KIND_DELEGATE_COMPLETION,
                        "emitted_at": "2026-12-20T03:00:00Z",
                        "payload": {
                            "run_id": run_id,
                            "parent_thread_id": "thr_parent_prod",
                            "state": "completed"
                        }
                    },
                    "applied_to_prompt": false,
                    "completed_batch_runs": [format!("del_run_{seq}")]
                })
            })
            .collect();
        let account_events: Vec<Value> = (1352..=1387_u64)
            .map(|seq| {
                json!({
                    "event": {
                        "sequence": seq,
                        "thread_id": "link-investigation-triage",
                        "kind": KIND_ACCOUNT_WATCH_ITEM,
                        "emitted_at": "2026-12-20T12:40:49.154404800+00:00",
                        "payload": {
                            "source": "x_watch",
                            "account": if seq % 2 == 0 { "dextune" } else { "gaoyy9" },
                            "source_kind": "x_post",
                            "id": format!("https://x.com/dextune/status/{seq}"),
                            "title": format!("Tracked post #{seq}"),
                            "url": format!("https://x.com/dextune/status/{seq}")
                        }
                    },
                    "applied_to_prompt": false,
                    "completed_batch_runs": []
                })
            })
            .collect();
        std::fs::write(
            tmp.path().join("completion-outbox.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "sequence": 1387,
                "discarded_through": 834,
                "events": completion_events,
                "batches": []
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            tmp.path().join(FILE),
            serde_json::to_vec(&json!({
                "last_batch": "20cf2268d3d6e517df47d5d28908748f",
                "events": account_events
            }))
            .unwrap(),
        )
        .unwrap();

        let inbox = WakeInbox::open(tmp.path()).unwrap();
        let page = inbox.poll(Some("link-investigation-triage"), 0, DEFAULT_POLL_LIMIT);
        assert_eq!(page.events.len(), 36);
        assert_eq!(page.latest_sequence, 1387);
        assert_eq!(page.discarded_through, 834);
        assert_eq!(page.next_since, 1387);
        assert!(!page.has_more);
        assert_eq!(page.events[0].sequence, 1352);
        assert_eq!(page.events[35].sequence, 1387);

        let pending_threads = inbox.pending_account_watch_threads();
        assert_eq!(
            pending_threads,
            vec![PendingAccountThread {
                thread_id: "link-investigation-triage".into(),
                first_sequence: 1352,
                last_sequence: 1387,
                count: 36,
            }]
        );
        let fresh = inbox
            .pending_account_watch_for_thread_fresh("link-investigation-triage")
            .unwrap();
        assert_eq!(fresh.len(), 36);
    }
}
