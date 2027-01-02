//! Self-Healing CI foundation: deterministic failure classification and restart-safe
//! retry/repair budget tracking.
//!
//! # Safety invariants
//! - CI logs are strictly untrusted data: bounded scan, control-character and prompt-injection
//!   stripping, and fixed-vocabulary classification summaries.
//! - `FailureClass::Unknown` always escalates to a human operator.
//! - Retry and repair budgets persist atomically across daemon restarts and automatically
//!   cancel/reset per-head state when a PR's head SHA advances.
//! - **Merge prohibition**: no code path in `ci_heal` may ever invoke `gh pr merge` or
//!   `neon_merge.py` without `--dry-run`.
#![forbid(unsafe_code)]

pub mod budget;
pub mod classify;
pub mod distill;
pub mod metamorphic;
pub mod repair;

pub use budget::{
    ActiveAttempt, AttemptKind, BudgetDecision, BudgetError, BudgetLimits, BudgetStore,
    DEFAULT_MAX_REPAIRS_PER_PR, DEFAULT_MAX_RERUNS_PER_JOB_PER_SHA, DenialReason,
    HeadAdvanceReport, PrBudgetState,
};
pub use classify::{
    Classification, FailureClass, RecommendedAction, SanitizedLog, classify_log,
    sanitize_untrusted_log,
};
pub use metamorphic::{
    AnchorValidationError, DEFAULT_MAX_REPAIR_DIFF_LINES, DEFAULT_MAX_REPAIR_FILES,
    DiagnosticAnchor, Ltl3Verdict, MetamorphicCheckInput, MetamorphicReport, MetamorphicViolation,
    MonitorState, OscillationMonitor, TrackedRepoTree, parse_anchor_path, post_repair_state_hash,
    state_hash_from_diff, validate_anchor, validate_anchors, verify_metamorphic_repair,
};
pub use repair::{
    MAX_OPEN_PRS_CAP, RepairDenialReason, RepairDraftOutcome, RepairGateContext,
    RepairPolicyViolation, RepairRequest, draft_repair_packet, draft_repair_packet_guarded,
    validate_repair_diff, validate_repair_with_metamorphic_gate,
};
