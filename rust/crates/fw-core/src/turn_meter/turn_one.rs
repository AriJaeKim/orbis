//! Matched first-turn observations. Only the caller can verify that the off
//! run disabled all injections and used the same task, model and harness.
#[derive(Debug, Clone, Copy, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Counters {
    pub tokens: Option<u64>,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchedTurn {
    pub verified_off: Counters,
    pub baseline: Counters,
    pub candidate: Counters,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Reduction {
    pub token_ratio: f64,
    pub byte_ratio: f64,
    /// Both metrics meet 80%, compared before floating-point conversion.
    pub passes: bool,
}

/// 1 - sum(C - O) / sum(B - O), independently for tokens and bytes.
/// Never discard incomplete rows or average per-row ratios. Retain signed
/// deltas so a regression or a candidate below the off run remains visible.
pub fn reduction(turns: &[MatchedTurn]) -> Option<Reduction> {
    let measure = |counter: fn(Counters) -> Option<u64>| {
        let (mut base, mut candidate) = (0_i128, 0_i128);
        for row in turns {
            let off = i128::from(counter(row.verified_off)?);
            base = base.checked_add(i128::from(counter(row.baseline)?) - off)?;
            candidate = candidate.checked_add(i128::from(counter(row.candidate)?) - off)?;
        }
        if base <= 0 {
            return None;
        }
        Some((1.0 - candidate as f64 / base as f64, candidate <= base / 5))
    };
    let (token_ratio, tokens_pass) = measure(|c| c.tokens)?;
    let (byte_ratio, bytes_pass) = measure(|c| c.bytes)?;
    Some(Reduction {
        token_ratio,
        byte_ratio,
        passes: tokens_pass && bytes_pass,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(tokens: u64, bytes: u64) -> Counters {
        Counters {
            tokens: Some(tokens),
            bytes: Some(bytes),
        }
    }

    const SAMPLE: MatchedTurn = MatchedTurn {
        verified_off: Counters {
            tokens: Some(100),
            bytes: Some(300),
        },
        baseline: Counters {
            tokens: Some(110),
            bytes: Some(420),
        },
        candidate: Counters {
            tokens: Some(110),
            bytes: Some(306),
        },
    };

    #[test]
    fn weighted_reduction_and_exact_threshold() {
        let other = MatchedTurn {
            verified_off: counts(10, 20),
            baseline: counts(100, 100),
            candidate: counts(20, 34),
        };
        assert_eq!(
            reduction(&[SAMPLE, other]),
            Some(Reduction {
                token_ratio: 0.8,
                byte_ratio: 0.9,
                passes: true
            })
        );
        let mut large = MatchedTurn {
            verified_off: counts(0, 0),
            baseline: counts(u64::MAX, 5),
            candidate: counts(u64::MAX / 5, 1),
        };
        assert!(reduction(&[large]).unwrap().passes);
        large.candidate.tokens = Some(u64::MAX / 5 + 1);
        assert!(!reduction(&[large]).unwrap().passes);
    }

    #[test]
    fn incomplete_or_nonpositive_samples_fail_closed() {
        assert_eq!(reduction(&[]), None);
        for missing in [
            Counters {
                tokens: None,
                bytes: Some(1),
            },
            Counters {
                bytes: None,
                tokens: Some(1),
            },
        ] {
            for bad in [
                MatchedTurn {
                    verified_off: missing,
                    ..SAMPLE
                },
                MatchedTurn {
                    baseline: missing,
                    ..SAMPLE
                },
                MatchedTurn {
                    candidate: missing,
                    ..SAMPLE
                },
            ] {
                assert_eq!(reduction(&[SAMPLE, bad]), None);
            }
        }
        for baseline in [
            counts(100, 400),
            counts(99, 400),
            counts(101, 300),
            counts(101, 299),
        ] {
            assert_eq!(reduction(&[MatchedTurn { baseline, ..SAMPLE }]), None);
        }
    }
}
