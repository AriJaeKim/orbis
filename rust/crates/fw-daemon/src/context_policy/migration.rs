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

fn max_compact_for_window(context_window_k_tokens: Option<u32>) -> u64 {
    context_window_k_tokens.map_or(MAX_THRESHOLD_TOKENS, |k| {
        (u64::from(k) * TOKENS_PER_K)
            .saturating_sub(1)
            .min(MAX_THRESHOLD_TOKENS)
    })
}

fn migrate_token_pair(
    compact: Option<u64>,
    clear: Option<u64>,
    max_compact: u64,
    implied_compact: Option<u64>,
) -> (Option<u64>, Option<u64>, bool) {
    match (compact, clear) {
        (Some(c), Some(cl)) => {
            if cl.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) <= c && c <= max_compact {
                return (Some(c), Some(cl), false);
            }
            if max_compact < MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS {
                return (None, None, true);
            }
            let max_clear = max_compact - MIN_CLEAR_COMPACT_HEADROOM_TOKENS;
            let raw_clear = c.min(cl).clamp(MIN_THRESHOLD_TOKENS, max_clear);
            let new_compact = c
                .max(cl)
                .max(raw_clear + MIN_CLEAR_COMPACT_HEADROOM_TOKENS)
                .min(max_compact);
            let new_clear = raw_clear.min(new_compact - MIN_CLEAR_COMPACT_HEADROOM_TOKENS);
            (Some(new_compact), Some(new_clear), true)
        }
        (Some(c), None) if c > max_compact => {
            if max_compact < MIN_THRESHOLD_TOKENS {
                (None, None, true)
            } else {
                (Some(max_compact), None, true)
            }
        }
        (None, Some(cl)) => {
            let cap = implied_compact.map(|ic| ic.min(max_compact));
            if let Some(target_compact) = cap {
                if cl.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) > target_compact {
                    let bounded = if target_compact
                        >= MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS
                    {
                        Some(target_compact - MIN_CLEAR_COMPACT_HEADROOM_TOKENS)
                    } else if max_compact >= MIN_THRESHOLD_TOKENS {
                        Some(cl.min(max_compact))
                    } else {
                        None
                    };
                    return (None, bounded, bounded != Some(cl));
                }
            } else if cl > max_compact {
                let bounded = (max_compact >= MIN_THRESHOLD_TOKENS).then_some(max_compact);
                return (None, bounded, true);
            }
            (None, Some(cl), false)
        }
        _ => (compact, clear, false),
    }
}

fn implied_compact_for_window(context_window_k_tokens: Option<u32>, compact_pct: u8) -> Option<u64> {
    let max_compact = max_compact_for_window(context_window_k_tokens);
    context_window_k_tokens.map(|k| {
        (u64::from(k) * TOKENS_PER_K * u64::from(compact_pct))
            .div_ceil(100)
            .min(max_compact)
    })
}

/// Deterministically upgrade a legacy saved `ContextPolicy` (v1/v2 where `clear > compact`
/// from the old 85% compact / 95% clear defaults) to the v3 clear-first invariant
/// (`clear + 40_000 <= compact` and `clear_pct < compact_pct`), bounded by `context_window_k_tokens`.
///
/// Idempotent: already-valid v3 policies are returned unchanged with `changed == false`.
pub fn migrate_legacy_policy(mut policy: ContextPolicy) -> (ContextPolicy, bool) {
    let mut changed = false;

    if let Some(clear_pct) = policy.auto_clear_threshold_pct
        && (clear_pct >= policy.auto_compact_threshold_pct
            || clear_pct > MAX_AUTO_CLEAR_THRESHOLD_PCT)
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
            let max_clear = new_compact
                .saturating_sub(1)
                .min(MAX_AUTO_CLEAR_THRESHOLD_PCT);
            let new_clear = policy
                .auto_compact_threshold_pct
                .min(new_compact.saturating_sub(25))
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

    let max_compact = max_compact_for_window(policy.context_window_k_tokens);
    let implied_compact = implied_compact_for_window(
        policy.context_window_k_tokens,
        policy.auto_compact_threshold_pct,
    );
    let (new_compact, new_clear, pair_changed) = migrate_token_pair(
        policy.auto_compact_threshold_tokens,
        policy.auto_clear_threshold_tokens,
        max_compact,
        implied_compact,
    );
    if pair_changed {
        policy.auto_compact_threshold_tokens = new_compact;
        policy.auto_clear_threshold_tokens = new_clear;
        changed = true;
    }

    let mut migrated_overrides = Vec::with_capacity(policy.threshold_overrides.len());
    for mut ov in std::mem::take(&mut policy.threshold_overrides) {
        let eff_compact = ov
            .auto_compact_threshold_tokens
            .or(policy.auto_compact_threshold_tokens);
        let eff_clear = ov
            .auto_clear_threshold_tokens
            .or(policy.auto_clear_threshold_tokens);
        let (mc, mcl, ov_changed) =
            migrate_token_pair(eff_compact, eff_clear, max_compact, implied_compact);
        if ov_changed {
            changed = true;
            if mc.is_none() && mcl.is_none() {
                // 40K headroom cannot fit within the configured window: drop this override.
                continue;
            }
            ov.auto_compact_threshold_tokens = mc;
            ov.auto_clear_threshold_tokens = mcl;
        }
        migrated_overrides.push(ov);
    }
    policy.threshold_overrides = migrated_overrides;

    if policy.schema_version < POLICY_SCHEMA {
        policy.schema_version = POLICY_SCHEMA;
        changed = true;
    }

    (policy, changed)
}

/// Migrate legacy persisted per-thread `ThreadOverrides` (pre-flip clear/compact token or
/// percentage ordering, including one-sided overrides) on load so existing thread profiles
/// do not fail with `409 invalid_effective_policy`.
pub(crate) fn migrate_legacy_overrides(
    overrides: &mut fw_contract::thread_profile::ThreadOverrides,
    global: &ContextPolicy,
) -> bool {
    let mut changed = false;
    let max_compact = max_compact_for_window(global.context_window_k_tokens);

    // 1. Percentage overrides (both two-sided and one-sided).
    match (
        overrides.auto_compact_threshold_pct,
        overrides.auto_clear_threshold_pct,
    ) {
        (Some(cp), Some(cl)) if cl >= cp || cl > MAX_AUTO_CLEAR_THRESHOLD_PCT => {
            if cp == DEFAULT_AUTO_COMPACT_THRESHOLD_PCT && cl == AUTO_CLEAR_AT_95_THRESHOLD_PCT {
                overrides.auto_clear_threshold_pct = Some(DEFAULT_AUTO_CLEAR_THRESHOLD_PCT);
            } else {
                let new_compact = cl.clamp(
                    MIN_AUTO_COMPACT_THRESHOLD_PCT,
                    MAX_AUTO_COMPACT_THRESHOLD_PCT,
                );
                let max_clear = new_compact
                    .saturating_sub(1)
                    .min(MAX_AUTO_CLEAR_THRESHOLD_PCT);
                let new_clear = cp
                    .min(new_compact.saturating_sub(25))
                    .clamp(MIN_AUTO_CLEAR_THRESHOLD_PCT, max_clear);
                overrides.auto_compact_threshold_pct = Some(new_compact);
                overrides.auto_clear_threshold_pct = Some(new_clear);
                if let Some(rearm) = overrides.compact_rearm_pct
                    && rearm >= new_compact
                {
                    overrides.compact_rearm_pct = Some(
                        new_compact
                            .saturating_sub(25)
                            .clamp(MIN_COMPACT_REARM_PCT, new_compact.saturating_sub(1)),
                    );
                }
            }
            changed = true;
        }
        (None, Some(cl))
            if cl >= global.auto_compact_threshold_pct || cl > MAX_AUTO_CLEAR_THRESHOLD_PCT =>
        {
            let eff_compact = global.auto_compact_threshold_pct;
            let new_clear = if eff_compact == DEFAULT_AUTO_COMPACT_THRESHOLD_PCT
                && cl == AUTO_CLEAR_AT_95_THRESHOLD_PCT
            {
                DEFAULT_AUTO_CLEAR_THRESHOLD_PCT
            } else {
                eff_compact.saturating_sub(25).clamp(
                    MIN_AUTO_CLEAR_THRESHOLD_PCT,
                    eff_compact
                        .saturating_sub(1)
                        .min(MAX_AUTO_CLEAR_THRESHOLD_PCT),
                )
            };
            overrides.auto_clear_threshold_pct = Some(new_clear);
            changed = true;
        }
        _ => {}
    }

    let eff_compact_pct = overrides
        .auto_compact_threshold_pct
        .unwrap_or(global.auto_compact_threshold_pct);
    let implied_compact =
        implied_compact_for_window(global.context_window_k_tokens, eff_compact_pct);

    // 2. Token overrides (both two-sided and one-sided).
    match (
        overrides.auto_compact_threshold_tokens,
        overrides.auto_clear_threshold_tokens,
    ) {
        (Some(c), Some(cl)) => {
            let (mc, mcl, pair_changed) =
                migrate_token_pair(Some(c), Some(cl), max_compact, implied_compact);
            if pair_changed {
                overrides.auto_compact_threshold_tokens = mc;
                overrides.auto_clear_threshold_tokens = mcl;
                changed = true;
            }
        }
        (None, Some(cl)) => {
            if let Some(gc) = global.auto_compact_threshold_tokens {
                let (mc, mcl, pair_changed) =
                    migrate_token_pair(Some(gc), Some(cl), max_compact, implied_compact);
                if pair_changed {
                    overrides.auto_compact_threshold_tokens = mc;
                    overrides.auto_clear_threshold_tokens = mcl;
                    changed = true;
                }
            } else {
                let (_, mcl, pair_changed) =
                    migrate_token_pair(None, Some(cl), max_compact, implied_compact);
                if pair_changed {
                    overrides.auto_clear_threshold_tokens = mcl;
                    changed = true;
                }
            }
        }
        (Some(c), None) if c > max_compact => {
            overrides.auto_compact_threshold_tokens =
                (max_compact >= MIN_THRESHOLD_TOKENS).then_some(max_compact);
            changed = true;
        }
        _ => {}
    }

    changed
}

/// Resolve host home for `context_precedence` policy write & startup checks.
/// Honors `FW_DOCTOR_HOST_HOME` (`explicit_home = true`) when set; otherwise uses
/// `std::env::home_dir()` with `explicit_home = false` so `CLAUDE_CONFIG_DIR` / `CODEX_HOME`
/// work in production.
pub(crate) fn resolve_policy_write_host_home() -> (Option<std::path::PathBuf>, bool) {
    if let Some(explicit) = std::env::var_os("FW_DOCTOR_HOST_HOME").filter(|v| !v.is_empty()) {
        return (Some(std::path::PathBuf::from(explicit)), true);
    }
    (std::env::home_dir(), false)
}

/// Validate a candidate `ContextPolicy` write using both `ContextPolicy::validate()`
/// and the shared `fw_core::context_precedence` check (scoped to Orbis policy findings
/// and direct cross-provider threshold conflicts).
pub fn validate_policy_write(
    policy: &ContextPolicy,
    state_dir: Option<&std::path::Path>,
    host_home: Option<&std::path::Path>,
    explicit_home: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    policy.validate().map_err(str::to_owned)?;
    let value = serde_json::to_value(policy).map_err(|e| e.to_string())?;
    let paths = state_dir.map(|dir| {
        // Staging state lives one level deeper but shares the installed skill configuration.
        fw_core::context_precedence::ContextPrecedencePaths::discover(
            crate::runtime::resolve_skill_dir_for_state_dir(dir).as_deref(),
            Some(dir),
            host_home,
            explicit_home,
        )
    });
    let report =
        fw_core::context_precedence::validate_orbis_policy_write(&value, paths.as_ref(), now);
    if let Some(msg) = report.blocking_message() {
        return Err(msg);
    }
    Ok(())
}
