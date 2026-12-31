//! `PostToolUse`: near the clear threshold, save a snapshot and ask for a clean finish.

use super::lifecycle::{event_name, Context, Reply, SessionState};
use super::{resolve_target, write_snapshot};
use serde_json::{json, Value};

const NUDGED_AT: &str = "nudged_at";

pub(super) fn evaluate(ctx: &Context<'_>) -> Option<Reply> {
    if !ctx.options.nudge {
        return None;
    }
    let (_, thread) = resolve_target(ctx.event, ctx.config, ctx.env_hint)?;
    let limit = ctx.options.clear_limit(thread.as_deref())?;
    let tokens = context_tokens(ctx)?;
    let near = u128::from(tokens) * 100 >= u128::from(limit) * ctx.options.nudge_pct as u128;
    if !near && !SessionState::exists(ctx) {
        return None;
    }
    // The lock also stops parallel tool calls from nudging twice.
    let mut state = SessionState::open(ctx).ok()?;
    if !near {
        // A clear or compaction ended the episode, so the next crossing nudges at once.
        if state.data.shift_remove(NUDGED_AT).is_some() {
            let _ = state.save();
        }
        return None;
    }
    if let Some(at) = state.data.get(NUDGED_AT) {
        let elapsed = ctx.now - at.as_f64()?;
        if (0.0..ctx.options.nudge_cooldown_s as f64).contains(&elapsed) {
            return None;
        }
    }
    let written = write_snapshot(ctx.event, ctx.config, ctx.env_hint, ctx.now)
        .ok()
        .flatten();
    if let Some(written) = &written {
        state.record(written);
    }
    state.data.insert(NUDGED_AT.into(), json!(ctx.now));
    // Without a stored timestamp every later tool call would nudge again.
    state.save().ok()?;
    let mut text = format!(
        "Context is at {tokens} tokens, {}% of the {limit}-token clear threshold. \
         Finish the current step cleanly, then stop at a safe point. Do not start new large work.",
        u128::from(tokens) * 100 / u128::from(limit)
    );
    if let Some(written) = written {
        text.push_str(&format!(" Snapshot saved to {}.", written.path.display()));
    }
    Some(Reply::context(event_name(ctx.event), &text))
}

/// Prefer a count the host supplies; otherwise read the session transcript.
fn context_tokens(ctx: &Context<'_>) -> Option<u64> {
    ["context_tokens", "active_context_tokens"]
        .iter()
        .find_map(|key| ctx.event.get(*key).and_then(Value::as_u64))
        .or_else(|| ctx.sample().map(|sample| sample.tokens))
}
