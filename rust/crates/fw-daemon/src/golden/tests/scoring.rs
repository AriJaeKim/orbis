use super::*;
use crate::golden::{
    provenance::Build,
    rank::Output,
    runner::{compare, deadline, measure},
    suite::{Manifest, Suite},
};
use std::time::Duration;

fn build() -> Build {
    Build {
        trust: "local_unverified",
        commit: None,
        manifest: None,
        worker: "a".repeat(64),
        cli: "b".repeat(64),
    }
}
fn suite(mode: Mode) -> Suite {
    let b = bundle();
    let m: Manifest = serde_json::from_slice(&b.manifest).unwrap();
    Suite::verify(
        m,
        if mode == Mode::Search {
            &b.search
        } else {
            &b.cases
        },
        mode,
    )
    .unwrap()
}
fn output(refs: &[&str]) -> Output {
    Output {
        hits: refs.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn missing_oracle_wrong_answer_and_abstention_are_distinct() {
    let mut case: crate::golden::schema::Trace = serde_json::from_value(vector()).unwrap();
    let answer = output(&["d-000001"]);
    assert_eq!(measure(&case, &answer, 1).unwrap().1, Some(0.0));
    assert_eq!(
        measure(&case, &output(&["d-000001", "d-000002"]), 2)
            .unwrap()
            .1,
        Some(0.5)
    );
    case.expected.as_mut().unwrap().relevant.clear();
    assert_eq!(measure(&case, &answer, 1).unwrap().1, Some(0.0));
    assert_eq!(measure(&case, &output(&[]), 1).unwrap().1, Some(1.0));
    case.expected = None;
    assert_eq!(measure(&case, &output(&[]), 1).unwrap().1, None);
    assert!(measure(&case, &answer, 0).is_err());
    for refs in [vec!["d-000001", "d-000001"], vec!["d-000003"]] {
        assert!(measure(&case, &output(&refs), 2).is_err());
    }
}

#[test]
fn comparison_repeats_both_sides_and_binds_parameters_without_clock_or_id() {
    let suite = suite(Mode::Search);
    let p = Params::default();
    let test = |candidate: &Params| {
        let mut calls = 0;
        let bytes = compare(&suite, [&p, candidate], &build(), deadline(), |req, _| {
            calls += 1;
            Ok(rank::run(req.inputs, req.params))
        })
        .unwrap();
        assert_eq!(calls, 8);
        let text = String::from_utf8(bytes).unwrap();
        for secret in [
            "d-000",
            "c-000",
            "epoch_payload",
            "verdict",
            "experiment_id",
            "policy_sha256",
        ] {
            assert!(!text.contains(secret));
        }
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let a = test(&p);
    let b = test(&p);
    assert_eq!(a["comparison_sha256"], b["comparison_sha256"]);
    assert_ne!(a["run_id"], b["run_id"]);
    assert_eq!(a["recordable"], false);
    assert_eq!(a["kind"], "standalone");
    assert_eq!(a["source"], "dry_run_fixture");
    let held = &a["split_metrics"]["heldout"];
    assert_eq!(held["status"], "not_run");
    assert_eq!(held["scheduled"], 1);
    for key in [
        "evaluable",
        "stable",
        "unknown",
        "baseline_mean",
        "candidate_mean",
        "metrics",
        "delta",
    ] {
        assert_eq!(held.get(key), Some(&Value::Null));
    }
    let changed = test(&Params {
        search_limit: 1,
        ..p
    });
    assert_ne!(changed["comparison_sha256"], a["comparison_sha256"]);
    assert_eq!(
        changed["split_metrics"]["search"]["delta"],
        canonical::bits(-0.5)
    );
}

#[test]
fn evaluation_and_reordered_repeat_veto() {
    let suite = suite(Mode::Evaluate);
    let p = Params::default();
    let bytes = compare(&suite, [&p, &p], &build(), deadline(), |req, _| {
        Ok(rank::run(req.inputs, req.params))
    })
    .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        v["split_metrics"]["heldout"]["baseline_mean"],
        canonical::bits(0.5)
    );
    assert_eq!(v["coverage"]["evaluable"], 3);
    let mut flip = false;
    assert_eq!(
        compare(&suite, [&p, &p], &build(), deadline(), |req, _| {
            let mut out = rank::run(req.inputs, req.params);
            flip = !flip;
            if flip {
                out.hits.reverse();
            }
            Ok(out)
        }),
        Err(HELD)
    );
    assert_eq!(
        compare(
            &suite,
            [&p, &p],
            &build(),
            std::time::Instant::now() - Duration::from_secs(1),
            |_, _| panic!()
        ),
        Err(HELD)
    );
    assert_eq!(
        compare(&suite, [&p, &p], &build(), deadline(), |_, _| Err(HELD)),
        Err(HELD)
    );
}

#[test]
fn partial_schedule_is_held() {
    let mut suite = suite(Mode::Search);
    suite.cases.pop_first();
    let p = Params::default();
    assert_eq!(
        compare(&suite, [&p, &p], &build(), deadline(), |r, _| Ok(
            rank::run(r.inputs, r.params)
        )),
        Err(HELD)
    );
}

#[test]
fn search_sums_unrounded_scores_in_id_order() {
    let mut suite = suite(Mode::Search);
    let b = seal_development(&rows(4), 0.5, None, Some(vec!["c-000004".into()]), 1, 0).unwrap();
    suite.manifest = serde_json::from_slice(&b.manifest).unwrap();
    suite.cases = crate::golden::suite::decode(&b.search).unwrap();
    let p = Params::default();
    let mut index = 0;
    let raw = compare(&suite, [&p, &p], &build(), deadline(), |_, _| {
        index += 1;
        Ok(if index <= limits::REPEAT_COUNT {
            output(&["d-000002"])
        } else {
            output(&[])
        })
    })
    .unwrap();
    let receipt: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        receipt["split_metrics"]["search"]["delta"],
        canonical::bits(-1.0 / 3.0)
    );
}

#[test]
fn cutoff_excludes_a_relevant_sixth_hit() {
    let mut case: crate::golden::schema::Trace = serde_json::from_value(vector()).unwrap();
    let mut hits = vec![];
    for n in 1..=limits::RECALL_K {
        let mut doc = case.inputs.docs[0].clone();
        doc.alias = format!("d-{:06}", n + 10);
        hits.push(doc.alias.clone());
        case.inputs.docs.push(doc);
    }
    hits.push("d-000002".into());
    assert_eq!(
        measure(&case, &Output { hits }, limits::RECALL_K + 1)
            .unwrap()
            .1,
        Some(0.0)
    );
}
