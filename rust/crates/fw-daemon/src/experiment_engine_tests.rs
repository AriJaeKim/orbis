use super::*;
use crate::storage::tests::temp_root;
use std::fs;

fn now() -> DateTime<Utc> {
    DateTime::UNIX_EPOCH
}

fn setup() -> (ExperimentStore, Experiment) {
    let store = ExperimentStore::new(temp_root("experiment-store"));
    store.put_settings(0, true, now()).unwrap();
    let exp = store
        .create(
            ExperimentFields {
                id: Some("climb".into()),
                enabled: Some(true),
                heldout_cases: Some(vec!["hold".into()]),
                max_epochs: Some(3),
                budget_cap_usd: Some(0.3),
                ..Default::default()
            },
            now(),
        )
        .unwrap();
    (store, exp)
}

fn fixture(exp: &Experiment, search: f64, heldout: f64) -> EpochResult {
    let scores = |a, b| BTreeMap::from([("search".into(), a), ("hold".into(), b)]);
    EpochResult {
        expected_revision: exp.revision,
        source: ScoreSource::DryRunFixture,
        cost_usd: 0.1,
        candidate_params: Map::from_iter([("weight".into(), json!(search))]),
        baseline_case_scores: exp.history.is_empty().then(|| scores(0.5, 0.5)),
        candidate_case_scores: scores(search, heldout),
    }
}

#[test]
fn ratchet_survives_reload_and_charges_discards() {
    let (store, exp) = setup();
    let (first, record) = store
        .record_epoch(&exp.id, fixture(&exp, 0.8, 0.49), now())
        .unwrap();
    assert_eq!(record.verdict, Verdict::Discard);
    assert_eq!(first.baseline.as_ref().unwrap().epoch, None);
    let (second, record) = store
        .record_epoch(&exp.id, fixture(&first, 0.6, 0.6), now())
        .unwrap();
    assert_eq!(record.verdict, Verdict::Keep);
    let store = ExperimentStore::new(&store.state_dir);
    let (third, record) = store
        .record_epoch(&exp.id, fixture(&second, 0.55, 0.9), now())
        .unwrap();
    assert_eq!(record.verdict, Verdict::Discard);
    assert_eq!(record.baseline_search_score, 0.6);
    assert_eq!(third.spent_usd, 0.3);
    assert_eq!(third.baseline, second.baseline);
    assert_eq!(third.baseline.as_ref().unwrap().params["weight"], 0.6);
    assert_eq!(&third.history[..2], second.history.as_slice());
    assert_eq!(
        store
            .record_epoch(&exp.id, fixture(&third, 0.9, 0.9), now())
            .unwrap_err(),
        ExperimentError::Conflict("max_epochs_reached")
    );
    assert_eq!(store.get(&exp.id, now()).unwrap(), third);
}

#[test]
fn mismatched_cases_missing_inputs_and_fixture_mixing_never_commit() {
    let (store, exp) = setup();
    let mut first = fixture(&exp, 0.6, 0.6);
    first.baseline_case_scores = None;
    assert!(store.record_epoch(&exp.id, first, now()).is_err());
    let (exp, _) = store
        .record_epoch(&exp.id, fixture(&exp, 0.6, 0.6), now())
        .unwrap();
    let before = fs::read(&store.file_path).unwrap();
    let next = || fixture(&exp, 0.7, 0.7);
    let mut swapped = next();
    swapped.candidate_case_scores.remove("search");
    swapped.candidate_case_scores.insert("easier".into(), 1.0);
    let mut mixed = next();
    mixed.source = ScoreSource::EvalRun;
    let mut missing = next();
    missing.candidate_case_scores.remove("hold");
    let mut replaced = next();
    replaced.baseline_case_scores = Some(next().candidate_case_scores);
    let mut stale = next();
    stale.expected_revision -= 1;
    for input in [swapped, mixed, missing, replaced, stale] {
        assert!(store.record_epoch(&exp.id, input, now()).is_err());
    }
    for patch in [
        json!({"eval_suite":"different"}),
        json!({"search_split_ratio":0.1}),
        json!({"heldout_cases":[]}),
    ] {
        assert!(
            store
                .update(
                    &exp.id,
                    exp.revision,
                    serde_json::from_value(patch).unwrap(),
                    now()
                )
                .is_err()
        );
    }
    assert_eq!(fs::read(&store.file_path).unwrap(), before);
}

#[test]
fn revision_overflow_and_inconsistent_spend_preserve_original_bytes() {
    let (store, exp) = setup();
    store
        .record_epoch(&exp.id, fixture(&exp, 0.7, 0.7), now())
        .unwrap();
    let mut doc = store.load(now()).unwrap();
    doc.last_revision = u64::MAX;
    doc.settings.revision = u64::MAX;
    let bytes = serde_json::to_vec(&doc).unwrap();
    fs::write(&store.file_path, &bytes).unwrap();
    assert_eq!(
        store.put_settings(u64::MAX, false, now()).unwrap_err(),
        ExperimentError::Conflict("revision_overflow")
    );
    assert_eq!(
        store
            .update(
                &exp.id,
                doc.experiments[1].revision,
                Default::default(),
                now()
            )
            .unwrap_err(),
        ExperimentError::Conflict("revision_overflow")
    );
    assert_eq!(fs::read(&store.file_path).unwrap(), bytes);
    doc.experiments[1].spent_usd = 0.0;
    let corrupt = serde_json::to_vec(&doc).unwrap();
    fs::write(&store.file_path, &corrupt).unwrap();
    assert_eq!(
        store
            .delete(&exp.id, doc.experiments[1].revision, now())
            .unwrap_err()
            .status_and_code()
            .0,
        503
    );
    assert_eq!(fs::read(&store.file_path).unwrap(), corrupt);
}

#[test]
fn recreated_id_rejects_old_revision_and_sidecar_contention_cannot_write() {
    let (store, exp) = setup();
    store.delete(&exp.id, exp.revision, now()).unwrap();
    let fresh = store
        .create(
            ExperimentFields {
                id: Some(exp.id.clone()),
                ..Default::default()
            },
            now(),
        )
        .unwrap();
    assert!(matches!(
        store.delete(&exp.id, exp.revision, now()),
        Err(ExperimentError::RevisionConflict { .. })
    ));
    assert_eq!(
        store
            .record_epoch(&fresh.id, fixture(&fresh, 0.6, 0.7), now())
            .unwrap_err(),
        ExperimentError::Disabled("experiment_disabled")
    );
    let _lock =
        fw_core::storage::lock_sidecar(&store.lock_path, STORE_LOCK_WAIT, STORE_LOCK_POLL).unwrap();
    assert_eq!(
        store
            .delete(&fresh.id, fresh.revision, now())
            .unwrap_err()
            .status_and_code()
            .0,
        503
    );
    assert_eq!(store.get(&fresh.id, now()).unwrap(), fresh);
}

#[test]
fn concurrent_epoch_submissions_commit_once() {
    let (store, exp) = setup();
    let submit = || store.record_epoch(&exp.id, fixture(&exp, 0.6, 0.6), now());
    std::thread::scope(|scope| {
        let a = scope.spawn(submit);
        let b = scope.spawn(submit);
        let results = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(ExperimentError::RevisionConflict { .. })))
                .count(),
            1
        );
    });
    let persisted = store.get(&exp.id, now()).unwrap();
    assert_eq!(persisted.history.len(), 1);
    assert_eq!(persisted.spent_usd, 0.1);
}
