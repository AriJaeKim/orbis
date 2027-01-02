use super::make_req;
use crate::feature_requests::*;
use crate::settings_handle::BlockingReason;
use crate::storage::tests::temp_root;
use std::fs;

struct MockDispatchSink {
    calls: Mutex<Vec<String>>,
    fail_next: Mutex<Option<String>>,
    thread_prefix: String,
}

impl MockDispatchSink {
    fn new(thread_prefix: &str) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail_next: Mutex::new(None),
            thread_prefix: thread_prefix.to_owned(),
        }
    }

    fn set_fail_next(&self, err: Option<&str>) {
        *self.fail_next.lock().unwrap() = err.map(str::to_owned);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl DispatchSink for MockDispatchSink {
    fn dispatch(&self, record: &FeatureRequestRecord) -> Result<DispatchReceipt, String> {
        self.calls.lock().unwrap().push(record.id.clone());
        if let Some(err) = self.fail_next.lock().unwrap().take() {
            return Err(err);
        }
        Ok(DispatchReceipt {
            target_thread_id: Some(format!("{}_{}", self.thread_prefix, record.id)),
        })
    }
}

#[test]
fn estop_between_tick_admission_and_claim_leaves_queue_untouched() {
    let dir = crate::storage::tests::TempDir::new("estop-claim");
    let store = FeatureRequestStore::new(dir.path());
    let request = store.create(make_req("proj-1", "Queued"), 100).unwrap();
    let before = std::fs::read(store.path()).unwrap();
    assert!(!crate::estop::active(dir.path()));
    crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
    assert!(store.claim_next_queued(101, &HashSet::new()).unwrap().is_none());
    assert_eq!(std::fs::read(store.path()).unwrap(), before);
    crate::estop::clear(dir.path()).unwrap();
    assert_eq!(store.claim_next_queued(102, &HashSet::new()).unwrap().unwrap().id, request.id);
}

#[test]
fn estop_keeps_feature_requests_queued_without_toggles() {
    let dir = crate::storage::tests::TempDir::new("estop-feature");
    let store = Arc::new(FeatureRequestStore::new(dir.path()));
    let sink = Arc::new(MockDispatchSink::new("thr"));
    let dispatcher = FeatureRequestDispatcher::new(store.clone(), None, sink.clone());
    let request = store.create(make_req("proj-1", "Queued"), 100).unwrap();
    crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
    assert!(dispatcher.tick(101).is_none());
    assert!(sink.calls().is_empty());
    assert_eq!(store.list(None, None).unwrap().items[0].status, FeatureRequestStatus::Queued);
    crate::estop::clear(dir.path()).unwrap();
    assert_eq!(dispatcher.tick(102).unwrap().id, request.id);
    assert_eq!(sink.calls(), [request.id]);
}

#[test]
fn dispatcher_picks_highest_priority_first_and_transitions_queued_to_dispatched() {
    let dir = temp_root("fw-fr-dispatch-prio");
    let store = Arc::new(FeatureRequestStore::new(&dir));
    let sink = Arc::new(MockDispatchSink::new("thr"));
    let dispatcher = FeatureRequestDispatcher::new(Arc::clone(&store), None, sink.clone());

    let low = store
        .create(
            CreateFeatureRequest {
                id: Some("fr_low".into()),
                priority: Some(FeatureRequestPriority::Low),
                ..make_req("proj-1", "Low priority")
            },
            100,
        )
        .unwrap();
    let normal = store
        .create(
            CreateFeatureRequest {
                id: Some("fr_norm".into()),
                priority: Some(FeatureRequestPriority::Normal),
                ..make_req("proj-1", "Normal priority")
            },
            101,
        )
        .unwrap();
    let high = store
        .create(
            CreateFeatureRequest {
                id: Some("fr_high".into()),
                priority: Some(FeatureRequestPriority::High),
                ..make_req("proj-1", "High priority")
            },
            102,
        )
        .unwrap();

    let d1 = dispatcher.tick(1_000).expect("high dispatched");
    assert_eq!(d1.id, high.id);
    assert_eq!(d1.status, FeatureRequestStatus::Dispatched);
    assert_eq!(d1.target_thread_id.as_deref(), Some("thr_fr_high"));

    let d2 = dispatcher.tick(2_000).expect("normal dispatched");
    assert_eq!(d2.id, normal.id);
    assert_eq!(d2.status, FeatureRequestStatus::Dispatched);

    let d3 = dispatcher.tick(3_000).expect("low dispatched");
    assert_eq!(d3.id, low.id);
    assert_eq!(d3.status, FeatureRequestStatus::Dispatched);

    assert!(dispatcher.tick(4_000).is_none());
    assert_eq!(sink.calls(), vec!["fr_high", "fr_norm", "fr_low"]);

    let status = dispatcher.status();
    assert!(status.enabled);
    assert!(!status.in_flight);
    assert_eq!(status.dispatched_count, 3);
    assert_eq!(status.last_tick_at, Some(4_000));
    assert_eq!(status.last_error, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dispatcher_skips_items_with_unmet_depends_on_until_done() {
    let dir = temp_root("fw-fr-dispatch-deps");
    let store = Arc::new(FeatureRequestStore::new(&dir));
    let sink = Arc::new(MockDispatchSink::new("thr"));
    let dispatcher = FeatureRequestDispatcher::new(Arc::clone(&store), None, sink);

    let dep_a = store
        .create(
            CreateFeatureRequest {
                id: Some("fr_dep_a".into()),
                priority: Some(FeatureRequestPriority::Low),
                ..make_req("proj-dag", "Dependency A")
            },
            100,
        )
        .unwrap();
    let blocked_b = store
        .create(
            CreateFeatureRequest {
                id: Some("fr_blocked_b".into()),
                priority: Some(FeatureRequestPriority::High),
                depends_on: vec![dep_a.id.clone()],
                ..make_req("proj-dag", "Blocked B")
            },
            101,
        )
        .unwrap();

    // Even though blocked_b is High priority, dep_a must run first.
    let d1 = dispatcher.tick(1_000).expect("dep_a dispatched");
    assert_eq!(d1.id, dep_a.id);

    // While dep_a is only Dispatched (not Done), blocked_b remains Queued.
    assert!(dispatcher.tick(2_000).is_none());
    let listed = store.list(None, None).unwrap();
    let b_rec = listed.items.iter().find(|r| r.id == blocked_b.id).unwrap();
    assert_eq!(b_rec.status, FeatureRequestStatus::Queued);

    // Mark dep_a Done -> blocked_b becomes eligible.
    store
        .update(
            &dep_a.id,
            FeatureRequestPatch {
                status: Some(FeatureRequestStatus::Done),
                ..FeatureRequestPatch::default()
            },
            2_500,
        )
        .unwrap();

    let d2 = dispatcher.tick(3_000).expect("blocked_b dispatched");
    assert_eq!(d2.id, blocked_b.id);
    assert_eq!(d2.status, FeatureRequestStatus::Dispatched);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn settings_handle_dispatcher_respects_auto_dispatch_toggle_false() {
    let dir = temp_root("fw-fr-dispatch-toggle");
    let store = Arc::new(FeatureRequestStore::new(&dir));
    let toggles = ToggleStore::new(&dir);
    toggles
        .apply_patch(
            &crate::toggles::TogglePatch {
                auto_dispatch_feature_requests: Some(false),
                ..crate::toggles::TogglePatch::default()
            },
            100,
        )
        .unwrap();

    let sink = Arc::new(MockDispatchSink::new("thr"));
    let dispatcher =
        FeatureRequestDispatcher::new(Arc::clone(&store), Some(toggles.clone()), sink.clone());

    store
        .create(
            CreateFeatureRequest {
                id: Some("fr_gated".into()),
                priority: Some(FeatureRequestPriority::High),
                ..make_req("proj-1", "Gated request")
            },
            101,
        )
        .unwrap();

    assert!(dispatcher.tick(1_000).is_none());
    assert!(sink.calls().is_empty());
    let status = dispatcher.status();
    assert!(!status.enabled);
    let runtime = status.runtime.unwrap();
    assert_eq!(runtime.requested, Some(false));
    assert!(!runtime.effective);
    assert_eq!(runtime.persisted_revision, Some(1));
    assert_eq!(status.dispatched_count, 0);
    assert_eq!(
        store.list(None, None).unwrap().items[0].status,
        FeatureRequestStatus::Queued
    );

    // Enable auto_dispatch_feature_requests -> next tick dispatches it.
    toggles
        .apply_patch(
            &crate::toggles::TogglePatch {
                auto_dispatch_feature_requests: Some(true),
                ..crate::toggles::TogglePatch::default()
            },
            1_500,
        )
        .unwrap();
    let dispatched = dispatcher.tick(2_000).expect("dispatched once enabled");
    assert_eq!(dispatched.id, "fr_gated");
    assert_eq!(dispatched.status, FeatureRequestStatus::Dispatched);
    let status = dispatcher.status();
    assert!(status.enabled);
    let runtime = status.runtime.unwrap();
    assert_eq!(runtime.requested, Some(true));
    assert!(runtime.effective);
    assert_eq!(runtime.persisted_revision, Some(2));
    assert_eq!(runtime.last_evaluation_at, 2_000);
    assert_eq!(runtime.blocking_reason, BlockingReason::None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dispatcher_rolls_back_to_queued_on_transient_sink_error_with_backoff() {
    let dir = temp_root("fw-fr-dispatch-retry");
    let store = Arc::new(FeatureRequestStore::new(&dir));
    let sink = Arc::new(MockDispatchSink::new("thr"));
    sink.set_fail_next(Some("upstream_timeout"));
    let dispatcher = FeatureRequestDispatcher::new(Arc::clone(&store), None, sink.clone());

    store
        .create(
            CreateFeatureRequest {
                id: Some("fr_retry".into()),
                priority: Some(FeatureRequestPriority::High),
                ..make_req("proj-1", "Transient failure test")
            },
            100,
        )
        .unwrap();

    // First tick fails transiently -> item stays Queued, error recorded.
    assert!(dispatcher.tick(1_000).is_none());
    assert_eq!(
        store.list(None, None).unwrap().items[0].status,
        FeatureRequestStatus::Queued
    );
    let st1 = dispatcher.status();
    assert!(!st1.in_flight);
    assert_eq!(st1.dispatched_count, 0);
    assert_eq!(st1.last_error.as_deref(), Some("upstream_timeout"));

    // Immediate tick before backoff elapses skips the item.
    assert!(dispatcher.tick(2_000).is_none());
    assert_eq!(sink.calls().len(), 1);

    // After DEFAULT_FR_RETRY_BASE_BACKOFF (15s), retry succeeds.
    let retry_at = 1_000
        + i64::try_from(DEFAULT_FR_RETRY_BASE_BACKOFF.as_millis()).unwrap();
    let ok = dispatcher.tick(retry_at).expect("retry succeeds");
    assert_eq!(ok.id, "fr_retry");
    assert_eq!(ok.status, FeatureRequestStatus::Dispatched);
    assert_eq!(sink.calls().len(), 2);

    let st2 = dispatcher.status();
    assert_eq!(st2.dispatched_count, 1);
    assert_eq!(st2.last_error, None);

    let _ = fs::remove_dir_all(&dir);
}
