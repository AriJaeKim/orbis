//! Pure choice of how many streams a pace-aware provider may start.
#![forbid(unsafe_code)]

use crate::maximize_usage::GlidePathPosture;

/// How many streams slot refill may plan for one provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamConcurrency {
    /// One worker, started only while no other worker runs on the host.
    Serial,
    /// The normal pool target plus headroom scaling.
    Normal,
    /// The burn floor plus headroom scaling.
    Parallel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoPaceInput {
    /// RAM or CPU is inside the step-down band below its gate.
    pub host_constrained: bool,
    /// The burn toggle is on or a pre-reset burn is active.
    pub burn: bool,
    /// Weekly posture. None when the pace is unknown.
    pub posture: Option<GlidePathPosture>,
}

/// The first matching rule wins. An unknown pace is Normal, never Serial or Parallel.
#[must_use]
pub fn auto_concurrency(input: AutoPaceInput) -> StreamConcurrency {
    if input.host_constrained {
        return StreamConcurrency::Serial;
    }
    if input.burn {
        return StreamConcurrency::Parallel;
    }
    match input.posture {
        Some(GlidePathPosture::StepDown | GlidePathPosture::Hold) => StreamConcurrency::Serial,
        Some(GlidePathPosture::CatchUp) => StreamConcurrency::Parallel,
        Some(GlidePathPosture::Even) | None => StreamConcurrency::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_concurrency_follows_the_decision_table() {
        use GlidePathPosture::{CatchUp, Even, Hold, StepDown};
        use StreamConcurrency::{Normal, Parallel, Serial};
        for (posture, paced) in [
            (Some(CatchUp), Parallel),
            (Some(Even), Normal),
            (Some(StepDown), Serial),
            (Some(Hold), Serial),
            (None, Normal),
        ] {
            for (host_constrained, burn, expected) in [
                (false, false, paced),
                (false, true, Parallel),
                (true, false, Serial),
                (true, true, Serial),
            ] {
                let input = AutoPaceInput {
                    host_constrained,
                    burn,
                    posture,
                };
                assert_eq!(auto_concurrency(input), expected, "{input:?}");
            }
        }
    }
}
