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
const BLOCKED: &str = "compact_blocked";

pub(super) fn evaluate(ctx: &Context<'_>) -> Option<Reply> {
    if !ctx.options.pre_compact {
        return None;
    }
    let written = write_snapshot(ctx.event, ctx.config, ctx.env_hint, ctx.now)
        .ok()
        .flatten();
    let mut state = SessionState::open(ctx).ok()?;
    if let Some(written) = &written {
        state.record(written);
    }
    // Spend the block before using it: if this save fails, the compaction proceeds.
    let block = written.is_some() && !state.data.contains_key(BLOCKED) && may_block(ctx);
    if block {
        state.data.insert(BLOCKED.into(), json!(true));
    }
    state.save().ok()?;
    let path = written.filter(|_| block)?.path;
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
    let window = ctx
        .event
        .get("context_window")
        .and_then(|w| w.get("context_window_size"))
        .and_then(Value::as_u64)
        .unwrap_or(ctx.options.context_window_tokens as u64);
    ctx.sample()
        .is_some_and(|sample| has_headroom(&sample, window))
}

/// Rows added since the last response count at one token per byte, an upper bound, so a large
/// unsent tool result cannot pass as headroom.
fn has_headroom(sample: &ContextSample, window: u64) -> bool {
    let worst = u128::from(sample.tokens) + u128::from(sample.unsent_bytes);
    sample.claude && !sample.after_error && worst * 100 <= u128::from(window) * BLOCK_MAX_WINDOW_PCT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headroom_needs_a_known_window_and_a_clean_claude_sample() {
        let sample = ContextSample {
            tokens: 150_000,
            unsent_bytes: 10_000,
            claude: true,
            after_error: false,
        };
        assert!(has_headroom(&sample, 200_000));
        assert!(!has_headroom(&sample, 0), "unknown window");
        assert!(!has_headroom(&sample, 170_000), "near the limit");
        for unsafe_sample in [
            ContextSample {
                unsent_bytes: 40_000,
                ..sample
            },
            ContextSample {
                claude: false,
                ..sample
            },
            ContextSample {
                after_error: true,
                ..sample
            },
        ] {
            assert!(!has_headroom(&unsafe_sample, 200_000));
        }
    }
}
