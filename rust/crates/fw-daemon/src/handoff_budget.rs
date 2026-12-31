// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
// (https://github.com/pingdotgg/t3code). See NOTICE.

//! Portable cross-provider context handoff budget: how much prior-thread
//! history may be carried into a different provider's session.
//!
//! Pure functions over plain values; no I/O.
#![forbid(unsafe_code)]

/// Default handoff cap in tokens.
pub const DEFAULT_HANDOFF_TOKEN_CAP: u64 = 16_000;
/// Hard cap on handed-off history in UTF-8 bytes.
pub const HANDOFF_BYTE_CAP: u64 = 64_000;
/// Lower bound for a configured token cap.
pub const MIN_HANDOFF_TOKEN_CAP: u64 = 1_024;
/// Stored history is mostly prose and tool output, about four UTF-8 bytes per token.
pub const BYTES_PER_TOKEN: u64 = 4;
/// Estimated tokens for an image attachment without metadata.
pub const IMAGE_ATTACHMENT_TOKENS: u64 = 8_192;
/// Estimated tokens for a non-image attachment.
pub const FILE_ATTACHMENT_TOKENS: u64 = 4_096;
/// Context window assumed when neither the model nor usage reports one.
pub const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;
/// Minimum room reserved for the next turn of work.
pub const MIN_WORK_RESERVE: u64 = 16_000;
/// Divisor giving the window share reserved for work on an unmeasured session.
pub const WORK_RESERVE_WINDOW_DIVISOR: u64 = 4;
/// Divisor giving the largest share of a window that work may reserve.
pub const MAX_WORK_RESERVE_WINDOW_DIVISOR: u64 = 2;
/// Maximum characters of command output kept per handed-off item.
pub const HANDOFF_COMMAND_OUTPUT_CHARS: usize = 2_000;
/// Marker prefixed to truncated command output.
const TRUNCATED_MARKER: &str = "[truncated]\n";

/// Clamp a configured token cap into `[MIN_HANDOFF_TOKEN_CAP, HANDOFF_BYTE_CAP]`.
pub fn clamp_handoff_token_cap(value: u64) -> u64 {
    value.clamp(MIN_HANDOFF_TOKEN_CAP, HANDOFF_BYTE_CAP)
}

/// Parse an optional configured token cap (e.g. an environment value); invalid
/// or absent values give the default. The result is clamped.
pub fn handoff_token_cap(configured: Option<&str>) -> u64 {
    let value = configured
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_HANDOFF_TOKEN_CAP);
    clamp_handoff_token_cap(value)
}

/// Kind of an attachment for token estimation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    File,
}

/// Token allowance for attachments. Without image metadata the estimate is
/// 8k tokens; original-resolution/custom models may exceed this.
pub fn attachment_token_allowance(attachments: &[AttachmentKind]) -> u64 {
    attachments
        .iter()
        .map(|kind| match kind {
            AttachmentKind::Image => IMAGE_ATTACHMENT_TOKENS,
            AttachmentKind::File => FILE_ATTACHMENT_TOKENS,
        })
        .fold(0, u64::saturating_add)
}

/// Estimated tokens for text at about four UTF-8 bytes per token.
pub fn estimate_text_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(BYTES_PER_TOKEN)
}

/// Byte cap for a given token cap.
pub fn handoff_byte_cap(token_cap: u64) -> u64 {
    HANDOFF_BYTE_CAP.min(token_cap.saturating_mul(BYTES_PER_TOKEN))
}

/// Token usage snapshot of a native provider thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContextUsage {
    pub used_tokens: u64,
    pub max_tokens: Option<u64>,
    pub auto_compact_threshold: Option<u64>,
}

/// Native occupancy survives selection changes; the previous model window and
/// compaction threshold do not.
pub fn context_usage_for_handoff(
    same_native_thread: bool,
    same_selection: bool,
    reuse_telemetry: bool,
    previous_usage: Option<ContextUsage>,
    known_model_window: Option<u64>,
) -> Option<ContextUsage> {
    let previous = previous_usage?;
    if !same_native_thread {
        return None;
    }
    if same_selection {
        return Some(previous);
    }
    let reported_max = previous.max_tokens.filter(|max| *max > 0);
    let max_tokens = if reuse_telemetry {
        reported_max
    } else {
        known_model_window.or(reported_max)
    };
    Some(ContextUsage {
        used_tokens: previous.used_tokens,
        max_tokens,
        auto_compact_threshold: None,
    })
}

/// Inputs to [`handoff_budget`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffBudgetInput<'a> {
    pub token_cap: u64,
    pub user_text: &'a str,
    pub attachments: &'a [AttachmentKind],
    pub context_usage: Option<ContextUsage>,
    pub native_context_estimate: u64,
    pub model_context_window: Option<u64>,
}

/// Bytes of history that may be handed off. One UTF-8 byte per remaining token
/// keeps the native context window reservation pessimistic.
pub fn handoff_budget(input: &HandoffBudgetInput<'_>) -> u64 {
    budget_with_attachment_tokens(input, attachment_token_allowance(input.attachments))
}

/// [`handoff_budget`] with the attachment allowance already counted.
/// `input.attachments` is not read.
fn budget_with_attachment_tokens(input: &HandoffBudgetInput<'_>, attachment_tokens: u64) -> u64 {
    let usage = input.context_usage;
    let window = input
        .model_context_window
        .or(usage.and_then(|u| u.max_tokens))
        .unwrap_or(DEFAULT_CONTEXT_WINDOW)
        .min(usage.and_then(|u| u.max_tokens).unwrap_or(u64::MAX))
        .min(
            usage
                .and_then(|u| u.auto_compact_threshold)
                .unwrap_or(u64::MAX),
        );
    let native = usage.map_or(input.native_context_estimate, |u| u.used_tokens);
    let current = (serde_json::to_string(input.user_text).map_or(0, |s| s.len()) as u64)
        .saturating_add(attachment_tokens);
    // A measured native session keeps compacting on its own, so it needs room
    // for one turn, not a quarter of its window.
    let unmeasured_reserve = if usage.is_none() {
        window.div_ceil(WORK_RESERVE_WINDOW_DIVISOR)
    } else {
        0
    };
    let work_reserve = MIN_WORK_RESERVE
        .max(unmeasured_reserve)
        .min(window.div_ceil(MAX_WORK_RESERVE_WINDOW_DIVISOR));
    let free = window
        .saturating_sub(native)
        .saturating_sub(current)
        .saturating_sub(work_reserve);
    handoff_byte_cap(input.token_cap).min(free)
}

/// Use the same work reserve and attachment allowance before recording and on retry.
pub(crate) fn restore_budget(window: u64, prompt: &str, prefix_bytes: u64, images: usize) -> usize {
    // Counted, not listed: a list of `images` entries could exceed the largest allocation.
    let image_tokens =
        u64::try_from(images).unwrap_or(u64::MAX).saturating_mul(IMAGE_ATTACHMENT_TOKENS);
    let input = HandoffBudgetInput {
        token_cap: DEFAULT_HANDOFF_TOKEN_CAP,
        user_text: prompt,
        attachments: &[],
        context_usage: None,
        native_context_estimate: prefix_bytes,
        model_context_window: Some(window),
    };
    usize::try_from(budget_with_attachment_tokens(&input, image_tokens)).unwrap_or(usize::MAX)
}

/// Keep handed-off command evidence small so it cannot crowd out conversation;
/// verdicts are at the tail, so the tail is kept.
pub fn limit_command_output(output: &str) -> String {
    let total = output.chars().count();
    if total <= HANDOFF_COMMAND_OUTPUT_CHARS {
        return output.to_string();
    }
    let tail: String = output
        .chars()
        .skip(total - HANDOFF_COMMAND_OUTPUT_CHARS)
        .collect();
    format!("{TRUNCATED_MARKER}{tail}")
}

/// Minimal run view for `/clear` boundary handling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryRun {
    pub id: String,
    pub ordinal: u64,
    pub fresh_context: bool,
    pub queued: bool,
    pub cancelled_before_start: bool,
    /// A fresh-session scheduled run starts a side conversation; the thread's
    /// own one continues past it.
    pub scheduled_fresh: bool,
}

/// Ordinal of the latest started fresh-context (`/clear`) run, or 0. Runs
/// before it never reach a provider again.
pub fn context_boundary_ordinal(runs: &[BoundaryRun]) -> u64 {
    runs.iter()
        .filter(|run| {
            run.fresh_context && !run.queued && !run.cancelled_before_start && !run.scheduled_fresh
        })
        .map(|run| run.ordinal)
        .max()
        .unwrap_or(0)
}

/// Ids of the runs kept for handoff: all of them when nothing was cleared,
/// otherwise runs from the latest boundary on. Returns `(boundary, kept_ids)`.
pub fn run_ids_since_context_boundary(runs: &[BoundaryRun]) -> (u64, Vec<&str>) {
    let boundary = context_boundary_ordinal(runs);
    let kept = runs
        .iter()
        .filter(|run| boundary == 0 || run.ordinal >= boundary)
        .map(|run| run.id.as_str())
        .collect();
    (boundary, kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes of the JSON encoding (`""`) of an empty prompt.
    const EMPTY_JSON_STRING_BYTES: u64 = 2;

    fn input<'a>(usage: Option<ContextUsage>) -> HandoffBudgetInput<'a> {
        HandoffBudgetInput {
            token_cap: DEFAULT_HANDOFF_TOKEN_CAP,
            user_text: "",
            attachments: &[],
            context_usage: usage,
            native_context_estimate: 0,
            model_context_window: None,
        }
    }

    fn run(id: &str, ordinal: u64) -> BoundaryRun {
        BoundaryRun {
            id: id.into(),
            ordinal,
            fresh_context: false,
            queued: false,
            cancelled_before_start: false,
            scheduled_fresh: false,
        }
    }

    #[test]
    fn restore_budget_counts_images_without_overflow() {
        const WINDOW: u64 = 200_000;
        for images in [0, 1, 3] {
            let attachments = vec![AttachmentKind::Image; images];
            let listed = handoff_budget(&HandoffBudgetInput {
                attachments: &attachments,
                native_context_estimate: 100,
                model_context_window: Some(WINDOW),
                ..input(None)
            });
            assert_eq!(restore_budget(WINDOW, "", 100, images) as u64, listed, "{images}");
        }
        assert_eq!(restore_budget(WINDOW, "", 0, usize::MAX), 0);
        assert_eq!(restore_budget(u64::MAX, "", u64::MAX, usize::MAX), 0);
    }

    #[test]
    fn constants_match_upstream() {
        assert_eq!(DEFAULT_HANDOFF_TOKEN_CAP, 16_000);
        assert_eq!(HANDOFF_BYTE_CAP, 64_000);
        assert_eq!(HANDOFF_COMMAND_OUTPUT_CHARS, 2_000);
        assert_eq!(BYTES_PER_TOKEN, 4);
    }

    #[test]
    fn token_cap_defaults_and_clamps() {
        assert_eq!(handoff_token_cap(None), 16_000);
        assert_eq!(handoff_token_cap(Some("junk")), 16_000);
        assert_eq!(handoff_token_cap(Some("10")), MIN_HANDOFF_TOKEN_CAP);
        assert_eq!(handoff_token_cap(Some("999999")), HANDOFF_BYTE_CAP);
        assert_eq!(handoff_token_cap(Some(" 30000 ")), 30_000);
    }

    #[test]
    fn estimates_tokens_by_utf8_bytes() {
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("abcd"), 1);
        assert_eq!(estimate_text_tokens("abcde"), 2);
        assert_eq!(estimate_text_tokens("é"), 1);
        assert_eq!(handoff_byte_cap(16_000), 64_000);
        assert_eq!(handoff_byte_cap(2_000), 8_000);
        assert_eq!(handoff_byte_cap(u64::MAX), HANDOFF_BYTE_CAP);
    }

    #[test]
    fn attachment_allowance() {
        assert_eq!(attachment_token_allowance(&[]), 0);
        assert_eq!(
            attachment_token_allowance(&[AttachmentKind::Image, AttachmentKind::File]),
            8_192 + 4_096
        );
    }

    #[test]
    fn budget_reserves_work_for_unmeasured_sessions() {
        // window 128k, reserve max(16k, 32k)=32k, native 0 -> 96k free, capped to 64k.
        assert_eq!(handoff_budget(&input(None)), HANDOFF_BYTE_CAP);
        let mut big_native = input(None);
        big_native.native_context_estimate = 100_000;
        // 128k - 100k - 0 - 32k < 0 -> 0
        assert_eq!(handoff_budget(&big_native), 0);
    }

    #[test]
    fn budget_for_measured_sessions_reserves_one_turn() {
        let usage = ContextUsage {
            used_tokens: 50_000,
            max_tokens: Some(200_000),
            auto_compact_threshold: Some(150_000),
        };
        // window=min(200k,150k)=150k; reserve=max(16k,0)=16k; free=150k-50k-16k=84k -> cap 64k.
        assert_eq!(handoff_budget(&input(Some(usage))), 64_000);
        let tight = ContextUsage {
            used_tokens: 140_000,
            ..usage
        };
        // free = 150k - 140k - 16k < 0 -> 0
        assert_eq!(handoff_budget(&input(Some(tight))), 0);
        let near = ContextUsage {
            used_tokens: 120_000,
            ..usage
        };
        assert_eq!(
            handoff_budget(&input(Some(near))),
            14_000 - EMPTY_JSON_STRING_BYTES
        );
    }

    #[test]
    fn small_windows_do_not_reserve_everything() {
        let usage = ContextUsage {
            used_tokens: 0,
            max_tokens: Some(20_000),
            auto_compact_threshold: None,
        };
        // reserve = min(max(16k,0), ceil(20k/2)=10k) = 10k -> free 10k
        assert_eq!(
            handoff_budget(&input(Some(usage))),
            10_000 - EMPTY_JSON_STRING_BYTES
        );
    }

    #[test]
    fn budget_subtracts_current_prompt_and_attachments() {
        let usage = ContextUsage {
            used_tokens: 0,
            max_tokens: Some(60_000),
            auto_compact_threshold: None,
        };
        let mut i = input(Some(usage));
        i.attachments = &[AttachmentKind::Image];
        i.user_text = "hello";
        // free = 60k - 0 - (7 + 8192) - 16k
        assert_eq!(handoff_budget(&i), 60_000 - 7 - 8_192 - 16_000);
    }

    #[test]
    fn model_window_is_bounded_by_reported_max() {
        let usage = ContextUsage {
            used_tokens: 0,
            max_tokens: Some(50_000),
            auto_compact_threshold: None,
        };
        let mut i = input(Some(usage));
        i.model_context_window = Some(1_000_000);
        // window = 50k, reserve 16k -> 34k
        assert_eq!(handoff_budget(&i), 34_000 - EMPTY_JSON_STRING_BYTES);
    }

    #[test]
    fn usage_for_handoff_follows_native_thread_and_selection() {
        let prev = ContextUsage {
            used_tokens: 10,
            max_tokens: Some(200),
            auto_compact_threshold: Some(150),
        };
        assert_eq!(
            context_usage_for_handoff(false, true, true, Some(prev), None),
            None
        );
        assert_eq!(
            context_usage_for_handoff(true, true, true, None, None),
            None
        );
        assert_eq!(
            context_usage_for_handoff(true, true, true, Some(prev), None),
            Some(prev)
        );
        let changed = context_usage_for_handoff(true, false, true, Some(prev), Some(999)).unwrap();
        assert_eq!(
            changed,
            ContextUsage {
                used_tokens: 10,
                max_tokens: Some(200),
                auto_compact_threshold: None
            }
        );
        let window = context_usage_for_handoff(true, false, false, Some(prev), Some(999)).unwrap();
        assert_eq!(window.max_tokens, Some(999));
        let fallback = context_usage_for_handoff(true, false, false, Some(prev), None).unwrap();
        assert_eq!(fallback.max_tokens, Some(200));
        let zero = ContextUsage {
            max_tokens: Some(0),
            ..prev
        };
        assert_eq!(
            context_usage_for_handoff(true, false, true, Some(zero), None)
                .unwrap()
                .max_tokens,
            None
        );
    }

    #[test]
    fn command_output_keeps_tail() {
        let short = "ok".repeat(10);
        assert_eq!(limit_command_output(&short), short);
        let exact = "x".repeat(HANDOFF_COMMAND_OUTPUT_CHARS);
        assert_eq!(limit_command_output(&exact), exact);
        let long = format!("{}VERDICT: FAIL", "y".repeat(5_000));
        let limited = limit_command_output(&long);
        assert!(limited.starts_with("[truncated]\n"));
        assert!(limited.ends_with("VERDICT: FAIL"));
        assert_eq!(
            limited.chars().count(),
            "[truncated]\n".len() + HANDOFF_COMMAND_OUTPUT_CHARS
        );
    }

    #[test]
    fn command_output_never_splits_multibyte_chars() {
        let long = "😀".repeat(HANDOFF_COMMAND_OUTPUT_CHARS + 5);
        let limited = limit_command_output(&long);
        assert_eq!(
            limited.chars().filter(|c| *c == '😀').count(),
            HANDOFF_COMMAND_OUTPUT_CHARS
        );
    }

    #[test]
    fn boundary_is_latest_started_fresh_run() {
        let mut runs = vec![run("a", 1), run("b", 2), run("c", 3), run("d", 4)];
        assert_eq!(context_boundary_ordinal(&runs), 0);
        assert_eq!(
            run_ids_since_context_boundary(&runs).1,
            vec!["a", "b", "c", "d"]
        );
        runs[1].fresh_context = true;
        runs[2].fresh_context = true;
        assert_eq!(context_boundary_ordinal(&runs), 3);
        assert_eq!(run_ids_since_context_boundary(&runs), (3, vec!["c", "d"]));
    }

    #[test]
    fn boundary_ignores_queued_cancelled_and_scheduled_fresh_runs() {
        let mut runs = vec![run("a", 1), run("b", 2), run("c", 3), run("d", 4)];
        runs[0].fresh_context = true;
        runs[1].fresh_context = true;
        runs[1].queued = true;
        runs[2].fresh_context = true;
        runs[2].cancelled_before_start = true;
        runs[3].fresh_context = true;
        runs[3].scheduled_fresh = true;
        assert_eq!(context_boundary_ordinal(&runs), 1);
    }
}
