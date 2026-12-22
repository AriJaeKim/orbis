//! `PreCompact`: write a verified snapshot, and optionally block one proactive compaction.
//!
//! Claude Code reports `trigger: "auto"` both for proactive compaction and for recovery from a
//! context-limit error, and blocking the second kind fails the user's request. The event does
//! not tell them apart, so a block needs proof of headroom from the transcript.

use super::lifecycle::{Context, Reply, SessionState};
use super::write_snapshot;
use crate::token_guard::ContextSample;
use serde_json::{json, Value};

/// Share of the window that must be enough for everything in context before a block is allowed.
const BLOCK_MAX_WINDOW_PCT: u128 = 90;
/// Standard Claude context window used to cap fallback settings when the event omits a window.
const STANDARD_CLAUDE_WINDOW: u64 = 200_000;
/// Extended 1M Claude context window ceiling.
const EXTENDED_CLAUDE_WINDOW: u64 = 1_000_000;
const DISABLE_1M_CONTEXT_ENV: &str = "CLAUDE_CODE_DISABLE_1M_CONTEXT";
const BLOCKED: &str = "compact_blocked";

pub(super) fn evaluate(ctx: &Context<'_>) -> Option<Reply> {
    if !ctx.options.pre_compact {
        return None;
    }
    let written = write_snapshot(ctx.event, ctx.config, ctx.env_hint, ctx.now)
        .ok()
        .flatten()?;
    let mut state = SessionState::open(ctx).ok()?;
    state.record(&written);
    // Spend the block before using it: if this save fails, the compaction proceeds.
    let block = !state.data.contains_key(BLOCKED) && may_block(ctx);
    if block {
        state.data.insert(BLOCKED.into(), json!(true));
    }
    state.save().ok()?;
    let path = block.then_some(written.path)?;
    Some(Reply::block(&format!(
        "Compaction held once so the current step can finish. Snapshot saved to {}. \
         The next automatic compaction in this session will proceed.",
        path.display()
    )))
}

fn may_block(ctx: &Context<'_>) -> bool {
    if !ctx.options.block_once || ctx.event.get("trigger").and_then(Value::as_str) != Some("auto") {
        return false;
    }
    let event_window = ctx
        .event
        .get("context_window")
        .and_then(|w| w.get("context_window_size"))
        .and_then(Value::as_u64);
    let Some(sample) = ctx.sample() else {
        return false;
    };
    let Some(window) = effective_window(
        event_window,
        ctx.options.context_window_tokens as u64,
        sample.model.as_deref(),
        disable_1m_context(),
    ) else {
        return false;
    };
    has_headroom(&sample, window)
}

/// True when Claude Code's 1M context opt-out env var is active.
fn disable_1m_context() -> bool {
    let Some(raw) = std::env::var_os(DISABLE_1M_CONTEXT_ENV) else {
        return false;
    };
    match raw.to_str() {
        Some(value) => is_env_flag_enabled(value),
        None => !raw.is_empty(),
    }
}

fn is_env_flag_enabled(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
}

/// Resolve the context window to test headroom against.
///
/// An explicit event window is authoritative. When falling back to `context_window_tokens`
/// above 200K, bound the window by the sampled model (and cap at 200K whenever
/// `CLAUDE_CODE_DISABLE_1M_CONTEXT` is active) so a global 1M setting never authorizes
/// blocking a 200K session or an unrecognized model.
fn effective_window(
    event_window: Option<u64>,
    config_window: u64,
    model: Option<&str>,
    disable_1m: bool,
) -> Option<u64> {
    if let Some(window) = event_window.filter(|&w| w > 0) {
        return Some(window);
    }
    if config_window == 0 {
        return None;
    }
    if config_window <= STANDARD_CLAUDE_WINDOW {
        return Some(config_window);
    }
    let model_cap = known_claude_model_window(model?)?;
    let cap = if disable_1m {
        model_cap.min(STANDARD_CLAUDE_WINDOW)
    } else {
        model_cap
    };
    Some(config_window.min(cap))
}

/// Known context-window ceiling for a Claude model ID, or `None` if unrecognized.
///
/// Plain 4.6 model IDs (without `[1m]`) compact at 200K in Claude Code, so only explicit
/// `[1m]` tags and native-1M model families grant a 1M ceiling.
fn known_claude_model_window(model: &str) -> Option<u64> {
    let lower = model.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    let name = tail
        .strip_prefix("anthropic.")
        .or_else(|| tail.split_once(".anthropic.").map(|(_, rest)| rest))
        .unwrap_or(tail);
    if !name.starts_with("claude-")
        || name.starts_with("claude-2")
        || name.starts_with("claude-instant")
    {
        return None;
    }
    if name.ends_with("[1m]") {
        return Some(EXTENDED_CLAUDE_WINDOW);
    }
    for prefix in [
        "claude-opus-4-7",
        "claude-opus-4.7",
        "claude-sonnet-4-7",
        "claude-sonnet-4.7",
        "claude-opus-4-8",
        "claude-opus-4.8",
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-haiku-5-5",
        "claude-haiku-5.5",
        "claude-fable-5-2",
        "claude-fable-5.2",
    ] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with(['-', '.', '@', ':']) {
                return Some(EXTENDED_CLAUDE_WINDOW);
            }
        }
    }
    if name.contains("haiku")
        || name.starts_with("claude-3-")
        || name.starts_with("claude-3.")
        || name.starts_with("claude-opus-4")
        || name.starts_with("claude-sonnet-4")
    {
        return Some(STANDARD_CLAUDE_WINDOW);
    }
    None
}

/// Rows added since the last response count at one token per byte, an upper bound, so a large
/// unsent tool result cannot pass as headroom.
fn has_headroom(sample: &ContextSample, window: u64) -> bool {
    let worst = u128::from(sample.tokens) + u128::from(sample.unsent_bytes);
    sample.claude
        && !sample.after_error
        && !sample.partial_tail
        && window > 0
        && worst * 100 <= u128::from(window) * BLOCK_MAX_WINDOW_PCT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headroom_needs_a_known_window_and_a_clean_claude_sample() {
        let sample = ContextSample {
            tokens: 150_000,
            input_tokens: 145_000,
            unsent_bytes: 10_000,
            claude: true,
            attributed: true,
            after_error: false,
            partial_tail: false,
            model: Some("claude-opus-4-6".to_owned()),
        };
        assert!(has_headroom(&sample, 200_000));
        assert!(!has_headroom(&sample, 0), "unknown window");
        assert!(!has_headroom(&sample, 170_000), "near the limit");
        for unsafe_sample in [
            ContextSample {
                unsent_bytes: 40_000,
                ..sample.clone()
            },
            ContextSample {
                claude: false,
                ..sample.clone()
            },
            ContextSample {
                after_error: true,
                ..sample.clone()
            },
            ContextSample {
                partial_tail: true,
                ..sample.clone()
            },
        ] {
            assert!(!has_headroom(&unsafe_sample, 200_000));
        }
    }

    #[test]
    fn fallback_window_bounds_large_config_by_model() {
        // Explicit event window always wins, even when 1M fallback is disabled.
        assert_eq!(
            effective_window(Some(1_000_000), 200_000, Some("model"), true),
            Some(1_000_000)
        );
        assert_eq!(
            effective_window(Some(200_000), 1_000_000, Some("claude-opus-5-6"), false),
            Some(200_000)
        );
        // 200K or lower config works without recognizing the model name.
        assert_eq!(
            effective_window(None, 200_000, Some("model"), false),
            Some(200_000)
        );
        // >200K config is capped to 200K for 200K models (including plain 4.6) and rejected for unknown models.
        for model in [
            "claude-opus-4-6",
            "claude-opus-4.6",
            "claude-sonnet-4-6",
            "claude-sonnet-4.6",
            "claude-sonnet-4-5-20250929",
            "claude-haiku-4-5-20251001",
        ] {
            assert_eq!(
                effective_window(None, 1_000_000, Some(model), false),
                Some(200_000),
                "{model}"
            );
        }
        assert_eq!(effective_window(None, 1_000_000, Some("model"), false), None);
        assert_eq!(effective_window(None, 1_000_000, None, false), None);
        // Native-1M models and explicit [1m] tags allow up to 1M unless disabled via env.
        for model in [
            "claude-opus-4-6[1m]",
            "claude-sonnet-4-6[1m]",
            "claude-sonnet-4-5-20250929[1m]",
            "claude-opus-4-7",
            "claude-sonnet-4-7",
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-5-5",
            "claude-opus-5-6",
            "claude-haiku-5-5",
            "claude-fable-5-2",
        ] {
            assert_eq!(
                effective_window(None, 2_000_000, Some(model), false),
                Some(1_000_000),
                "enabled: {model}"
            );
            assert_eq!(
                effective_window(None, 1_000_000, Some(model), true),
                Some(200_000),
                "disabled: {model}"
            );
        }
        assert_eq!(effective_window(None, 1_000_000, Some("model"), true), None);
    }

    #[test]
    fn disable_1m_env_flag_treats_blank_zero_and_false_as_inactive() {
        for off in ["", "   ", "0", " 0 ", "false", "FALSE", "False"] {
            assert!(!is_env_flag_enabled(off), "{off:?}");
        }
        for on in ["1", "true", "TRUE", "yes"] {
            assert!(is_env_flag_enabled(on), "{on:?}");
        }
    }
}
