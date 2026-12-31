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
        eval_inputs_sha256: None,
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

#[test]
fn evaluation_inputs_stay_pinned_to_the_first_epoch() {
    let digest = |c: &str| Some(c.repeat(64));
    let with = |exp: &Experiment, score, inputs| EpochResult {
        eval_inputs_sha256: inputs,
        ..fixture(exp, score, score)
    };
    let (store, exp) = setup();
    let send = |input| store.record_epoch("climb", input, now());
    for bad in ["", "abc", &"A".repeat(64), &"g".repeat(64)] {
        assert_eq!(
            send(with(&exp, 0.6, Some(bad.to_string()))).unwrap_err(),
            ExperimentError::Invalid("invalid_eval_inputs_sha256")
        );
    }
    let (exp, _) = send(with(&exp, 0.6, digest("a"))).unwrap();
    assert_eq!(exp.eval_inputs_sha256, digest("a"));
    let before = fs::read(&store.file_path).unwrap();
    for changed in [digest("b"), None] {
        assert_eq!(
            send(with(&exp, 0.7, changed)).unwrap_err(),
            ExperimentError::Conflict("eval_inputs_mismatch")
        );
    }
    assert_eq!(fs::read(&store.file_path).unwrap(), before);
    let (exp, _) = send(with(&exp, 0.7, digest("a"))).unwrap();
    assert_eq!(exp.history.len(), 2);

    // Unpinned history cannot be pinned later: its earlier inputs are unknown.
    let (store, exp) = setup();
    let (exp, _) = store
        .record_epoch(&exp.id, fixture(&exp, 0.6, 0.6), now())
        .unwrap();
    assert!(
        !fs::read_to_string(&store.file_path)
            .unwrap()
            .contains("eval_inputs_sha256")
    );
    assert_eq!(
        store
            .record_epoch(&exp.id, with(&exp, 0.7, digest("a")), now())
            .unwrap_err(),
        ExperimentError::Conflict("eval_inputs_mismatch")
    );
}

#[test]
fn heldout_case_floor_gates_keeps_and_freezes_with_history() {
    let (store, exp) = setup();
    let edit = |exp: &Experiment, floor: Value| {
        let fields = serde_json::from_value(json!({"heldout_case_floor": floor})).unwrap();
        store.update(&exp.id, exp.revision, fields, now())
    };
    assert_eq!(
        edit(&exp, json!({"case_id":"search","min_score":0.6})).unwrap_err(),
        ExperimentError::Invalid("floor_case_not_heldout")
    );
    let exp = edit(&exp, json!({"case_id":"hold","min_score":0.9})).unwrap();
    let exp = edit(&exp, json!({"case_id":"","min_score":0})).unwrap();
    assert_eq!(exp.heldout_case_floor, None);
    let exp = edit(&exp, json!({"case_id":"hold","min_score":0.6})).unwrap();

    // Both means improve, but the floored case stays below its minimum.
    let (exp, record) = store
        .record_epoch(&exp.id, fixture(&exp, 0.8, 0.59), now())
        .unwrap();
    assert_eq!(record.verdict, Verdict::Discard);
    assert_eq!(record.heldout_floor_score, Some(0.59));
    let (exp, record) = store
        .record_epoch(&exp.id, fixture(&exp, 0.8, 0.6), now())
        .unwrap();
    assert_eq!(record.verdict, Verdict::Keep);
    assert_eq!(
        edit(&exp, json!({"case_id":"hold","min_score":0.1})).unwrap_err(),
        ExperimentError::Conflict("heldout_frozen")
    );
    let reloaded = ExperimentStore::new(&store.state_dir);
    assert_eq!(reloaded.get(&exp.id, now()).unwrap(), exp);

    // A stored floor that no longer explains the verdicts is refused.
    let mut doc = store.load(now()).unwrap();
    let saved = doc.experiments.iter_mut().find(|e| e.id == exp.id).unwrap();
    saved.heldout_case_floor.as_mut().unwrap().min_score = 0.1;
    fs::write(&store.file_path, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert!(store.get(&exp.id, now()).is_err());
}

#[test]
fn heldout_floor_case_is_checked_against_an_automatic_split() {
    let (store, exp) = setup();
    let fields =
        json!({"heldout_cases": [], "heldout_case_floor": {"case_id":"absent","min_score":0.1}});
    let exp = store
        .update(
            &exp.id,
            exp.revision,
            serde_json::from_value(fields).unwrap(),
            now(),
        )
        .unwrap();
    assert_eq!(
        store
            .record_epoch(&exp.id, fixture(&exp, 0.6, 0.6), now())
            .unwrap_err(),
        ExperimentError::Invalid("floor_case_not_heldout")
    );
    assert!(store.get(&exp.id, now()).unwrap().history.is_empty());
}
