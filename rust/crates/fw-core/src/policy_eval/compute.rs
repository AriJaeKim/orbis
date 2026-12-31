//! Schedule compute policy. Availability is supplied by the host, never by a
//! schedule author. Replaying a snapshot does not probe providers or read time.
use serde::{Deserialize, Serialize};

pub const LOCAL_RAM_CEILING_PCT: u8 = 85;
pub const RESCUE_STALL_COUNT: u32 = 1;
pub const REPLAN_STALL_COUNT: u32 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Observe,
    Dedup,
    Audit,
    #[default]
    Triage,
    #[serde(alias = "Build")]
    Build,
}

/// Supported dispatch providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Claude,
    Codex,
    #[serde(alias = "gemini", alias = "agy")]
    Antigravity,
    Bonsai,
    Qwen4,
}

impl ProviderKind {
    /// Canonical lowercase provider identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Bonsai => "bonsai",
            Self::Qwen4 => "qwen4",
        }
    }

    /// Returns `true` for providers that enforce a weekly quota window in addition
    /// to their 5-hour session window. Local unmetered providers (`bonsai`) have no
    /// weekly quota.
    #[must_use]
    pub const fn has_weekly_quota(self) -> bool {
        match self {
            Self::Claude | Self::Codex | Self::Antigravity => true,
            Self::Bonsai | Self::Qwen4 => false,
        }
    }

    pub const ALL: [Self; 5] = [Self::Claude, Self::Codex, Self::Antigravity, Self::Bonsai, Self::Qwen4];
}

/// Observe, dedup and audit declare a self-contained, text-only tick.
/// Unclassified work requires a tool-capable CLI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ComputeContext {
    pub phase: Phase,
    pub stall_count: u32,
    #[serde(alias = "merge_conflict")]
    pub conflict: bool,
    pub high_risk: bool,
    pub blind_review: bool,
    /// Required by blind-review admission. Never infer authorship from a routing pin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_provider: Option<ProviderKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComputeInput {
    pub context: ComputeContext,
    pub ram_used_pct: Option<u8>,
    /// Healthy, permitted and idle, including the Colab budget check.
    pub qwen_ready: bool,
    pub colab_ready: bool,
    pub fast_cloud_ready: bool,
    pub astra_ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Build,
    HighRisk,
    Conflict,
    BlindReview,
    PreStall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "route", content = "trigger")]
pub enum ComputeDecision {
    LocalQwen,
    Colab,
    FastCloud,
    Astra(Trigger),
    AstraUnavailable(Trigger),
    NoProvider,
    ReplanRequired,
}

impl ComputeContext {
    #[must_use]
    pub fn trigger(self) -> Option<Trigger> {
        if self.phase == Phase::Build {
            Some(Trigger::Build)
        } else if self.high_risk {
            Some(Trigger::HighRisk)
        } else if self.conflict {
            Some(Trigger::Conflict)
        } else if self.blind_review {
            Some(Trigger::BlindReview)
        } else if self.stall_count == RESCUE_STALL_COUNT {
            Some(Trigger::PreStall)
        } else {
            None
        }
    }

    /// Also used before probing loopback servers or deferring on cloud quota.
    #[must_use]
    pub fn permits_loopback(self) -> bool {
        self.stall_count < REPLAN_STALL_COUNT
            && self.trigger().is_none()
            && matches!(self.phase, Phase::Observe | Phase::Dedup | Phase::Audit)
    }
}

/// No implicit downgrade of hard work, or upgrade to Astra on cloud failure.
#[must_use]
pub fn evaluate(input: ComputeInput) -> ComputeDecision {
    use ComputeDecision::*;
    let ctx = input.context;
    if ctx.stall_count >= REPLAN_STALL_COUNT {
        return ReplanRequired;
    }
    if let Some(trigger) = ctx.trigger() {
        return if input.astra_ready {
            Astra(trigger)
        } else {
            AstraUnavailable(trigger)
        };
    }
    if ctx.permits_loopback() {
        if input.qwen_ready
            && input
                .ram_used_pct
                .is_some_and(|pct| pct < LOCAL_RAM_CEILING_PCT)
        {
            return LocalQwen;
        }
        if input.colab_ready {
            return Colab;
        }
    }
    if input.fast_cloud_ready {
        FastCloud
    } else {
        NoProvider
    }
}

#[cfg(test)]
mod tests {
    use super::{ComputeDecision::*, *};

    fn ready(phase: Phase) -> ComputeInput {
        ComputeInput {
            context: ComputeContext {
                phase,
                ..Default::default()
            },
            ram_used_pct: Some(LOCAL_RAM_CEILING_PCT - 1),
            qwen_ready: true,
            colab_ready: true,
            fast_cloud_ready: true,
            astra_ready: true,
        }
    }

    #[test]
    fn text_ticks_prefer_idle_qwen_then_colab_then_fast_cloud() {
        for phase in [Phase::Observe, Phase::Dedup, Phase::Audit] {
            let mut input = ready(phase);
            assert_eq!(evaluate(input), LocalQwen);
            for pct in [Some(LOCAL_RAM_CEILING_PCT), None] {
                assert_eq!(
                    evaluate(ComputeInput {
                        ram_used_pct: pct,
                        ..input
                    }),
                    Colab
                );
            }
            input.qwen_ready = false;
            assert_eq!(evaluate(input), Colab);
            input.colab_ready = false;
            assert_eq!(evaluate(input), FastCloud);
            input.fast_cloud_ready = false;
            assert_eq!(evaluate(input), NoProvider);
        }
        assert_eq!(evaluate(ready(Phase::Triage)), FastCloud);
    }

    #[test]
    fn triggers_replay_and_never_downgrade_or_override_the_breaker() {
        for (fields, reason) in [
            (r#"{"phase":"Build"}"#, Trigger::Build),
            (r#"{"phase":"observe","high_risk":true}"#, Trigger::HighRisk),
            (r#"{"phase":"audit","stall_count":1}"#, Trigger::PreStall),
            (r#"{"merge_conflict":true}"#, Trigger::Conflict),
            (r#"{"blind_review":true}"#, Trigger::BlindReview),
        ] {
            let mut input = ready(Phase::Triage);
            input.context = serde_json::from_str(fields).unwrap();
            let replay = serde_json::from_slice(&serde_json::to_vec(&input).unwrap()).unwrap();
            assert_eq!(evaluate(input), Astra(reason));
            assert_eq!(
                serde_json::to_vec(&evaluate(input)).unwrap(),
                serde_json::to_vec(&evaluate(replay)).unwrap()
            );
            input.astra_ready = false;
            assert_eq!(evaluate(input), AstraUnavailable(reason));
            for count in [REPLAN_STALL_COUNT, u32::MAX] {
                input.context.stall_count = count;
                assert_eq!(evaluate(input), ReplanRequired);
            }
        }
    }
}
