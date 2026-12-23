use super::*;

const POLICY: RatchetPolicy = RatchetPolicy {
    min_heldout_delta: 0.01,
    budget_cap_usd: 1.0,
    heldout_floor: None,
};
const BASE: SplitScores = SplitScores {
    search: 0.5,
    heldout: 0.5,
};

fn cases(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

#[test]
fn experiment_eval_keeps_only_when_search_and_heldout_both_improve() {
    let keep = ratchet(
        BASE,
        SplitScores {
            search: 0.6,
            heldout: 0.52,
        },
        0.0,
        0.1,
        POLICY,
    )
    .unwrap();
    assert_eq!(keep.verdict, Verdict::Keep);
    // Search improves but held-out regresses: overfit to search, discard.
    let overfit = ratchet(
        BASE,
        SplitScores {
            search: 0.9,
            heldout: 0.49,
        },
        0.0,
        0.1,
        POLICY,
    )
    .unwrap();
    assert_eq!(overfit.verdict, Verdict::Discard);
    // Held-out improves below the required delta.
    let small = ratchet(
        BASE,
        SplitScores {
            search: 0.6,
            heldout: 0.505,
        },
        0.0,
        0.1,
        POLICY,
    )
    .unwrap();
    assert_eq!(small.verdict, Verdict::Discard);
    // Held-out improves but search does not strictly improve.
    let flat = ratchet(
        BASE,
        SplitScores {
            search: 0.5,
            heldout: 0.7,
        },
        0.0,
        0.1,
        POLICY,
    )
    .unwrap();
    assert_eq!(flat.verdict, Verdict::Discard);
}

#[test]
fn zero_delta_still_needs_improvement_and_decimal_charges_respect_the_cap() {
    let policy = RatchetPolicy {
        min_heldout_delta: 0.0,
        budget_cap_usd: 0.3,
        heldout_floor: None,
    };
    let flat = SplitScores {
        search: 0.7,
        heldout: BASE.heldout,
    };
    assert_eq!(
        ratchet(BASE, flat, 0.1, 0.2, policy).unwrap().verdict,
        Verdict::Discard
    );
    let improved = SplitScores {
        heldout: 0.6,
        ..flat
    };
    let exact = RatchetPolicy {
        min_heldout_delta: 0.1,
        ..policy
    };
    assert_eq!(
        ratchet(BASE, improved, 0.1, 0.2, exact).unwrap().verdict,
        Verdict::Keep
    );
    assert_eq!(
        ratchet(BASE, improved, 0.1, 0.200000001, exact)
            .unwrap()
            .verdict,
        Verdict::BudgetStop
    );
    assert!(accumulate_cost(0.0, 0.0000000001).is_err());
}

#[test]
fn experiment_eval_budget_stop_blocks_promotion() {
    let out = ratchet(
        BASE,
        SplitScores {
            search: 0.9,
            heldout: 0.9,
        },
        0.95,
        0.1,
        POLICY,
    )
    .unwrap();
    assert_eq!(out.verdict, Verdict::BudgetStop);
    assert!((out.cumulative_cost_usd - 1.05).abs() < f64::EPSILON * 4.0);
    // Exactly at the cap is still within budget.
    let at_cap = ratchet(
        BASE,
        SplitScores {
            search: 0.9,
            heldout: 0.9,
        },
        0.5,
        0.5,
        POLICY,
    )
    .unwrap();
    assert_eq!(at_cap.verdict, Verdict::Keep);
}

#[test]
fn experiment_eval_rejects_invalid_costs_and_scores() {
    let cand = SplitScores {
        search: 0.6,
        heldout: 0.6,
    };
    assert_eq!(
        ratchet(BASE, cand, 0.0, -0.1, POLICY),
        Err(EvalError::InvalidCost)
    );
    assert_eq!(
        ratchet(BASE, cand, 0.0, f64::NAN, POLICY),
        Err(EvalError::InvalidCost)
    );
    assert_eq!(
        accumulate_cost(f64::MAX, f64::MAX),
        Err(EvalError::CostOverflow)
    );
    let nan = SplitScores {
        search: f64::NAN,
        heldout: 0.6,
    };
    assert_eq!(
        ratchet(BASE, nan, 0.0, 0.1, POLICY),
        Err(EvalError::NonFiniteScore)
    );
    assert_eq!(
        validate_case_scores(&cases(&[("a", f64::INFINITY)])),
        Err(EvalError::NonFiniteScore)
    );
    assert_eq!(
        validate_case_scores(&cases(&[("a/b", 0.1)])),
        Err(EvalError::InvalidCaseId)
    );
}

#[test]
fn experiment_eval_split_is_strict_and_frozen() {
    let scores = cases(&[("q1", 1.0), ("q2", 0.0), ("q3", 0.5), ("q4", 0.25)]);
    let heldout = vec!["q2".to_string(), "q4".to_string()];
    let split = split_scores(&scores, &heldout).unwrap();
    assert!((split.search - 0.75).abs() < f64::EPSILON);
    assert!((split.heldout - 0.125).abs() < f64::EPSILON);
    let missing = vec!["q9".to_string()];
    assert_eq!(
        split_scores(&scores, &missing),
        Err(EvalError::MissingHeldoutCase)
    );
    let all: Vec<String> = scores.keys().cloned().collect();
    assert_eq!(
        split_scores(&scores, &all),
        Err(EvalError::EmptySearchSplit)
    );
    assert_eq!(
        split_scores(&scores, &[]),
        Err(EvalError::EmptyHeldoutSplit)
    );
}

#[test]
fn experiment_eval_freeze_heldout_is_deterministic_and_bounded() {
    let ids: BTreeSet<String> = (0..10).map(|i| format!("case-{i}")).collect();
    let first = freeze_heldout(&ids, 0.7).unwrap();
    let second = freeze_heldout(&ids, 0.7).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.len(), 3);
    assert!(first.iter().all(|id| ids.contains(id)));
    let two: BTreeSet<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
    assert_eq!(freeze_heldout(&two, 0.99).unwrap().len(), 1);
    let one: BTreeSet<String> = ["a"].iter().map(|s| s.to_string()).collect();
    assert_eq!(freeze_heldout(&one, 0.5), Err(EvalError::EmptyHeldoutSplit));
    assert_eq!(freeze_heldout(&ids, 1.0), Err(EvalError::InvalidSplitRatio));
}

#[test]
fn experiment_eval_requires_matching_case_sets() {
    let a = cases(&[("q1", 0.1), ("q2", 0.2)]);
    let b = cases(&[("q1", 0.3), ("q3", 0.2)]);
    assert_eq!(require_same_cases(&a, &b), Err(EvalError::CaseSetMismatch));
    assert_eq!(require_same_cases(&a, &a), Ok(()));
}

#[test]
fn split_means_do_not_depend_on_which_case_has_which_score() {
    // Summed in the given order these round to 0.6000000000000001 and 0.6 before dividing.
    assert_ne!((0.1 + 0.2) + 0.3, (0.3 + 0.2) + 0.1);
    let heldout = ["h1", "h2", "h3"].map(String::from);
    let scores = |a: f64, b: f64, c: f64| {
        let all = cases(&[
            ("s1", a),
            ("s2", b),
            ("s3", c),
            ("h1", c),
            ("h2", b),
            ("h3", a),
        ]);
        split_scores(&all, &heldout).unwrap()
    };
    let first = scores(0.1, 0.2, 0.3);
    assert_eq!(first.search.to_bits(), first.heldout.to_bits());
    for other in [
        scores(0.3, 0.2, 0.1),
        scores(0.2, 0.3, 0.1),
        scores(0.3, 0.1, 0.2),
    ] {
        assert_eq!(other, first);
    }
}

#[test]
fn heldout_floor_blocks_a_keep_but_not_a_budget_stop() {
    let better = SplitScores {
        search: 0.6,
        heldout: 0.6,
    };
    let verdict = |score, min_score, cost| {
        let policy = RatchetPolicy {
            heldout_floor: Some(FloorCheck { score, min_score }),
            ..POLICY
        };
        ratchet(BASE, better, 0.0, cost, policy).map(|outcome| outcome.verdict)
    };
    assert_eq!(verdict(0.4, 0.4, 0.1), Ok(Verdict::Keep));
    assert_eq!(verdict(0.39, 0.4, 0.1), Ok(Verdict::Discard));
    assert_eq!(verdict(0.39, 0.4, 2.0), Ok(Verdict::BudgetStop));
    assert_eq!(verdict(0.4, f64::NAN, 0.1), Err(EvalError::InvalidPolicy));
    assert_eq!(verdict(f64::NAN, 0.4, 0.1), Err(EvalError::NonFiniteScore));
}
