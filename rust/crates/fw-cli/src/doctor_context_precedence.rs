#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use chrono::Utc;
use fw_core::context_precedence::{
    ContextPrecedencePaths, PrecedenceState, evaluate_from_paths,
};

use super::{Check, CheckState, DoctorInputs};

fn resolve_host_home() -> (Option<PathBuf>, bool) {
    if let Some(explicit) = std::env::var_os("FW_DOCTOR_HOST_HOME").filter(|v| !v.is_empty()) {
        return (Some(PathBuf::from(explicit)), true);
    }
    (std::env::home_dir(), false)
}

fn fix_for(state: PrecedenceState, reason: &str) -> Option<&'static str> {
    match (state, reason) {
        (PrecedenceState::Ok, _) => None,
        (_, "clear_compact_headroom_violated") => Some(
            "Set clear_limit + 40,000 <= compact_backstop (e.g., Claude 120K/175K, Codex 100K/160K, Antigravity 150K/190K+) across provider configs and Orbis policy.",
        ),
        (_, "clear_compact_pct_inverted") => Some(
            "Set auto_clear_threshold_pct below auto_compact_threshold_pct in the Orbis policy or the thread override that lowered it.",
        ),
        (_, "clear_cannot_fire_t3_compact_no_schedule" | "clear_cannot_fire" | "clear_cannot_fire_missing_token_limit") => Some(
            "Disable t3_compact or add a bounded compact_schedule and positive token_limit so auto-clear can fire ahead of compaction.",
        ),
        (_, "compact_backstop_ge_window") => Some(
            "Lower the compact backstop strictly below the model context window while preserving >= 40,000 tokens of headroom above clear.",
        ),
        (_, "handoff_snapshot_not_registered") => Some(
            "Register fw-hook-shim --module handoff_snapshot in your client hook config (run `fleet-watch hooks install --apply`) or disable modules.handoff_snapshot.",
        ),
        (_, "compaction_without_verified_snapshot") => Some(
            "Verify handoff_snapshot hooks and bookmark storage are healthy so a verified snapshot precedes any backstop compaction.",
        ),
        (_, "thread_over_clear_limit_no_receipt") => Some(
            "Inspect active threads over the clear threshold; clear and save a verified handoff bookmark once work is idle.",
        ),
        (_, "delegated_child_compacted_repeatedly") => Some(
            "Shorten delegated child tasks or lower the clear threshold so child runs finish or hand off before compacting repeatedly.",
        ),
        (PrecedenceState::Unknown, _) => Some(
            "Configure an explicit readable native compaction limit and token metric \
             (e.g., CLAUDE_CODE_AUTO_COMPACT_WINDOW or model_auto_compact_token_limit) \
             so clear-before-compact headroom can be verified.",
        ),
        _ => Some(
            "Review context_precedence findings and align clear + 40,000 <= compact across Orbis and provider settings.",
        ),
    }
}

pub(super) fn check_context_precedence(root: Option<&Path>, inputs: &DoctorInputs) -> Check {
    let (host_home, explicit_home) = resolve_host_home();
    let state_dir = root.map(|r| r.join("daemon"));
    let paths = ContextPrecedencePaths::discover(
        root,
        state_dir.as_deref(),
        host_home.as_deref(),
        explicit_home,
    );
    let report = evaluate_from_paths(&paths, inputs.now.with_timezone(&Utc));
    let state = match report.state {
        PrecedenceState::Ok => CheckState::Ok,
        PrecedenceState::Warn => CheckState::Warn,
        PrecedenceState::Blocked => CheckState::Blocked,
        PrecedenceState::Unknown => CheckState::Unknown,
    };
    let mut check = Check::new("context_precedence", state, report.reason.clone());
    if let Some(instruction) = fix_for(report.state, &report.reason) {
        check = check.fix(instruction);
    }
    check.details(report.to_json())
}
