//! A cancel that arrives while a checkpoint handover is under way.
use super::*;
use crate::threads::{DelegateRun, StoreError};
use fw_contract::work::DelegateCheckpoint;

type CancelResult = Result<DelegateRun, ServiceError>;

/// Cancels `id` from inside its handover, right before the outcome is stored.
fn cancel_before_the_write(f: &Fixture, id: &str) -> mpsc::Receiver<CancelResult> {
    let (tx, rx) = mpsc::channel();
    let service = Arc::downgrade(&f.svc);
    let id = id.to_owned();
    f.svc.before_handover_write(move || {
        let service = service.upgrade().unwrap();
        let _ = tx.send(service.cancel_delegate(&id, Some("operator stop".into()), Utc::now()));
    });
    rx
}

#[test]
fn a_cancel_inside_the_handover_is_accepted_and_wins() {
    let f = fixture("ckpt-race-mid", Some(THRESHOLD));
    let note = "; cleanup: 2 processes still running after kill";
    for (id, checkpoint, survivors) in [
        // Right before `continued` is stored.
        ("continues", true, fw_meters::Survivors::None),
        // Right before the chain stops, on a missing checkpoint and on survivors.
        ("missing", false, fw_meters::Survivors::None),
        ("survived", true, fw_meters::Survivors::Some(2)),
    ] {
        f.start(id);
        let started = f.started();
        if checkpoint {
            f.checkpoint(id, 1);
        }
        let result = cancel_before_the_write(&f, id);
        f.runner
            .inner
            .finish_success_with_survivors(id, format!("CONTINUE: half done{note}"), survivors)
            .unwrap();
        // The request is taken while the handover still owns the run.
        let pending = result.try_recv().unwrap().unwrap();
        assert_eq!(pending.state, DelegateState::Working, "{id}");
        let run = f.settled(id);
        assert_eq!(run.state, DelegateState::Cancelled, "{id}");
        assert_eq!(run.summary, Some(format!("operator stop{note}")), "{id}");
        let view = run.checkpoint.unwrap();
        assert_eq!(view.relaunched_as, None, "{id}");
        assert_eq!(view.terminal_reason, None, "{id}");
        assert_eq!(view.latest_checkpoint_path, None, "{id}");
        assert_eq!(f.started(), started, "{id} must not start a fresh child");
        assert_eq!(f.svc.held_cancels(), 0, "{id}");
        assert_eq!(f.svc.tracked_launches(), 0, "{id}");
        let again = f.svc.cancel_delegate(id, None, Utc::now()).unwrap();
        assert_eq!(again.state, DelegateState::Cancelled);
    }
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_cancel_racing_a_handover_never_conflicts_or_gets_lost() {
    let f = fixture("ckpt-race-stress", Some(THRESHOLD));
    for round in 0..15 {
        let id = format!("run-{round}");
        f.start(&id);
        f.checkpoint(&id, 1);
        let barrier = std::sync::Barrier::new(2);
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                // Refused when the cancel came first.
                let _ = f.runner.inner.finish_success(&id, "CONTINUE: half done");
            });
            barrier.wait();
            std::thread::sleep(Duration::from_micros(round * 400));
            f.svc.cancel_delegate(&id, Some("operator stop".into()), Utc::now())
        });
        assert!(result.is_ok(), "round {round}: {result:?}");
        let mut run = f.settled(&id);
        if run.state == DelegateState::Continued {
            run = f.settled(&successor(&run));
        }
        assert_eq!(run.state, DelegateState::Cancelled, "round {round}: {run:?}");
        assert_eq!(f.svc.held_cancels(), 0, "round {round}");
    }
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_refused_cancel_leaves_no_reason_behind() {
    let f = fixture("ckpt-cancel-guard", Some(THRESHOLD));
    f.start("first");
    let service = Arc::downgrade(&f.svc);
    let (tx, rx) = mpsc::channel();
    f.svc.before_handover_write(move || {
        let service = service.upgrade().unwrap();
        let reason = "x".repeat(MAX_SUMMARY_BYTES + 1);
        let _ = tx.send(service.cancel_delegate("first", Some(reason), Utc::now()));
    });
    f.checkpoint("first", 1);
    f.hand_over("first");
    assert!(matches!(rx.try_recv().unwrap(), Err(ServiceError::InvalidInput(_))));
    assert_eq!(f.svc.held_cancels(), 0);

    f.runner.fail_cancel.store(true, Ordering::SeqCst);
    f.start("second");
    let err = f.svc.cancel_delegate("second", None, Utc::now()).unwrap_err();
    assert!(matches!(err, ServiceError::Runner(_)), "{err:?}");
    assert_eq!(f.svc.held_cancels(), 0);
    let _ = fs::remove_dir_all(f.root);
}

#[test]
fn a_looping_chain_is_an_error_not_a_hang() {
    let f = fixture("ckpt-loop", Some(THRESHOLD));
    let store = ThreadStore::open(&f.root).unwrap();
    let link = |id: &str, next: &str| {
        let view = DelegateCheckpoint {
            relaunched_as: Some(next.into()),
            ..Default::default()
        };
        let summary = Some("CONTINUE".into());
        store.transition_with_checkpoint(id, DelegateState::Continued, summary, Some(view), Utc::now())
    };
    for id in ["a", "b", "alone"] {
        f.start(id);
    }
    link("a", "b").unwrap();
    link("b", "a").unwrap();
    for id in ["a", "b"] {
        let err = f.svc.cancel_delegate(id, None, Utc::now()).unwrap_err();
        assert!(matches!(err, ServiceError::Conflict(_)), "{err:?}");
    }
    assert_eq!(f.svc.held_cancels(), 0);

    assert!(matches!(link("alone", "alone"), Err(StoreError::InvalidInput(_))));
    let path = f.root.join("sessions/delegates/alone.json");
    let original: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for field in ["continued_from", "relaunched_as"] {
        let mut stored = original.clone();
        stored["checkpoint"] = serde_json::json!({"relaunch_count": 1, field: "alone"});
        fs::write(&path, stored.to_string()).unwrap();
        assert!(
            matches!(
                store.get_delegate("alone"),
                Err(StoreError::Corrupt(msg)) if msg.contains("names its own run")
            ),
            "{field}: {:?}",
            store.get_delegate("alone")
        );
    }
    fs::write(&path, original.to_string()).unwrap();
    store.get_delegate("alone").unwrap();
    let _ = fs::remove_dir_all(f.root);
}
