use super::*;

pub const POLICY_SCHEMA: u8 = 3;

/// Provider-family default `(auto_clear_threshold_tokens, auto_compact_threshold_tokens)` pairs.
/// Every pair guarantees `clear + MIN_CLEAR_COMPACT_HEADROOM_TOKENS <= compact`.
pub fn provider_default_thresholds(model: &str) -> Option<(u64, u64)> {
    if model.starts_with("claude-") {
        Some((CLAUDE_DEFAULT_CLEAR_TOKENS, CLAUDE_DEFAULT_COMPACT_TOKENS))
    } else if model.starts_with("gpt-")
        || model.starts_with("codex")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
    {
        Some((CODEX_DEFAULT_CLEAR_TOKENS, CODEX_DEFAULT_COMPACT_TOKENS))
    } else if model.starts_with("gemini-") {
        Some((
            ANTIGRAVITY_DEFAULT_CLEAR_TOKENS,
            ANTIGRAVITY_DEFAULT_COMPACT_TOKENS,
        ))
    } else {
        None
    }
}

fn migrate_token_pair(
    compact: Option<u64>,
    clear: Option<u64>,
) -> (Option<u64>, Option<u64>, bool) {
    let (Some(c), Some(cl)) = (compact, clear) else {
        return (compact, clear, false);
    };
    if cl.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) <= c {
        return (Some(c), Some(cl), false);
    }
    let max_clear = MAX_THRESHOLD_TOKENS - MIN_CLEAR_COMPACT_HEADROOM_TOKENS;
    let new_clear = c.min(cl).clamp(MIN_THRESHOLD_TOKENS, max_clear);
    let new_compact = c
        .max(cl)
        .max(new_clear + MIN_CLEAR_COMPACT_HEADROOM_TOKENS)
        .min(MAX_THRESHOLD_TOKENS);
    (Some(new_compact), Some(new_clear), true)
}

/// Deterministically upgrade a legacy saved `ContextPolicy` (v1/v2 where `clear > compact`
/// from the old 85% compact / 95% clear defaults) to the v3 clear-first invariant
/// (`clear + 40_000 <= compact` and `clear_pct < compact_pct`).
///
/// Idempotent: already-valid v3 policies are returned unchanged with `changed == false`.
pub fn migrate_legacy_policy(mut policy: ContextPolicy) -> (ContextPolicy, bool) {
    let mut changed = false;

    if let Some(clear_pct) = policy.auto_clear_threshold_pct
        && clear_pct >= policy.auto_compact_threshold_pct
    {
        if policy.auto_compact_threshold_pct == DEFAULT_AUTO_COMPACT_THRESHOLD_PCT
            && clear_pct == AUTO_CLEAR_AT_95_THRESHOLD_PCT
        {
            policy.auto_clear_threshold_pct = Some(DEFAULT_AUTO_CLEAR_THRESHOLD_PCT);
        } else {
            let new_compact = clear_pct.clamp(
                MIN_AUTO_COMPACT_THRESHOLD_PCT,
                MAX_AUTO_COMPACT_THRESHOLD_PCT,
            );
            let max_clear = new_compact.saturating_sub(1);
            let new_clear = policy
                .auto_compact_threshold_pct
                .min(new_compact.saturating_sub(15))
                .clamp(MIN_AUTO_CLEAR_THRESHOLD_PCT, max_clear);
            policy.auto_compact_threshold_pct = new_compact;
            policy.auto_clear_threshold_pct = Some(new_clear);
        }
        changed = true;
    }

    if let Some(rearm) = policy.compact_rearm_pct
        && rearm >= policy.auto_compact_threshold_pct
    {
        policy.compact_rearm_pct = Some(
            policy
                .auto_compact_threshold_pct
                .saturating_sub(25)
                .clamp(
                    MIN_COMPACT_REARM_PCT,
                    policy.auto_compact_threshold_pct.saturating_sub(1),
                ),
        );
        changed = true;
    }

    let (new_compact, new_clear, pair_changed) = migrate_token_pair(
        policy.auto_compact_threshold_tokens,
        policy.auto_clear_threshold_tokens,
    );
    if pair_changed {
        policy.auto_compact_threshold_tokens = new_compact;
        policy.auto_clear_threshold_tokens = new_clear;
        changed = true;
    }

    for ov in &mut policy.threshold_overrides {
        let eff_compact = ov
            .auto_compact_threshold_tokens
            .or(policy.auto_compact_threshold_tokens);
        let eff_clear = ov
            .auto_clear_threshold_tokens
            .or(policy.auto_clear_threshold_tokens);
        let (Some(c), Some(cl)) = (eff_compact, eff_clear) else {
            continue;
        };
        if cl.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) <= c {
            continue;
        }
        let (mc, mcl, _) = migrate_token_pair(Some(c), Some(cl));
        ov.auto_compact_threshold_tokens = mc;
        ov.auto_clear_threshold_tokens = mcl;
        changed = true;
    }

    if policy.schema_version < POLICY_SCHEMA {
        policy.schema_version = POLICY_SCHEMA;
        changed = true;
    }

    (policy, changed)
}

/// Validate a candidate `ContextPolicy` write using both `ContextPolicy::validate()`
/// and the shared `fw_core::context_precedence` check.
pub fn validate_policy_write(
    policy: &ContextPolicy,
    state_dir: Option<&std::path::Path>,
    host_home: Option<&std::path::Path>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    policy.validate().map_err(str::to_owned)?;
    let value = serde_json::to_value(policy).map_err(|e| e.to_string())?;
    let paths = state_dir.map(|dir| {
        fw_core::context_precedence::ContextPrecedencePaths::discover(
            dir.parent(),
            Some(dir),
            host_home,
            true,
        )
    });
    let report =
        fw_core::context_precedence::validate_orbis_policy_write(&value, paths.as_ref(), now);
    if let Some(msg) = report.blocking_message() {
        return Err(msg);
    }
    Ok(())
}
