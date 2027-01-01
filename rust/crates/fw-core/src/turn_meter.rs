//! Deterministic, zero-Python Fleet Watch per-turn resource meter.
//!
//! Inspired by Microsoft Research's Freehand (`arXiv:2612.02442`), this module
//! computes and renders a compact per-turn resource footer (context utilization,
//! session tokens, cache hit rate, cost, elapsed time, live subscription quota %,
//! pace state, and reset countdown).
//!
//! All rendered footers are strictly append-at-turn-tail (`"turn_tail_kv_safe"`)
//! so hosted API prompt-prefix KV caches are never invalidated.
//!
//! Fail-closed contract:
//! - Missing (`None`), `NaN`, infinite, or negative values, as well as zero
//!   denominators (`context_tokens_limit == Some(0)`, `session_input_tokens == Some(0)`),
//!   are NEVER fabricated as `0%` or `$0.00`.
//! - `ctx` and `wk` are always rendered (as `ctx unknown` / `wk unknown` when absent
//!   or invalid) so models never confuse missing telemetry with `0%`.
//! - Optional telemetry segments (`tok`, cost, elapsed time, `rst`) are omitted when
//!   unknown rather than rendered as zero.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

pub mod prompt_cache;
pub mod turn_one;

/// Placement contract for injected meters: always appended at turn tail so
/// prompt-prefix KV caches remain intact.
pub const INJECTION_PLACEMENT: &str = "turn_tail_kv_safe";

/// Hard upper bound in ASCII bytes for [`render_compact_line`].
pub const MAX_COMPACT_LINE_BYTES: usize = 160;

/// Hard upper bound in ASCII bytes for [`render_minimal_hud`].
pub const MAX_MINIMAL_HUD_BYTES: usize = 48;

/// Allowed canonical pace states. Any other input normalizes to `"unknown"`.
pub const ALLOWED_PACE_STATES: [&str; 5] = ["catch_up", "even", "step_down", "hold", "unknown"];

/// Raw per-turn resource telemetry supplied by the caller or runtime.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnMeterInput {
    pub turn_index: u32,
    pub context_tokens_used: Option<u64>,
    pub context_tokens_limit: Option<u64>,
    pub session_input_tokens: Option<u64>,
    pub session_output_tokens: Option<u64>,
    pub session_cached_tokens: Option<u64>,
    pub session_cost_usd: Option<f64>,
    pub elapsed_secs: Option<u64>,
    pub quota_used_pct: Option<f64>,
    pub pace_state: Option<String>,
    pub reset_in_secs: Option<u64>,
}

fn deserialize_injection_placement<'de, D>(deserializer: D) -> Result<&'static str, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if value == INJECTION_PLACEMENT {
        Ok(INJECTION_PLACEMENT)
    } else {
        Err(serde::de::Error::custom(format!(
            "unsupported injection_placement: {value}"
        )))
    }
}

type StaticPlacement = &'static str;

/// Sanitized, computed per-turn resource snapshot suitable for deterministic
/// JSON serialization (MCP, `fw-daemon`, Tauri UI) and footer rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnMeterSnapshot {
    pub turn_index: u32,
    pub context_tokens_used: Option<u64>,
    pub context_tokens_limit: Option<u64>,
    pub context_pct: Option<f64>,
    pub session_input_tokens: Option<u64>,
    pub session_output_tokens: Option<u64>,
    pub session_cached_tokens: Option<u64>,
    pub total_session_tokens: Option<u64>,
    pub cache_hit_pct: Option<f64>,
    pub session_cost_usd: Option<f64>,
    pub elapsed_secs: Option<u64>,
    pub quota_used_pct: Option<f64>,
    pub normalized_pace: String,
    pub reset_in_secs: Option<u64>,
    #[serde(deserialize_with = "deserialize_injection_placement")]
    pub injection_placement: StaticPlacement,
    pub compact_line: String,
    pub minimal_hud: String,
}

/// Normalize an untrusted pace state string against [`ALLOWED_PACE_STATES`].
/// Any missing, unrecognized, or control-character-bearing value becomes `"unknown"`.
pub fn normalize_pace_state(pace_state: Option<&str>) -> &'static str {
    ALLOWED_PACE_STATES
        .into_iter()
        .find(|&state| Some(state) == pace_state)
        .unwrap_or("unknown")
}

/// Sanitize a non-negative finite `f64`, rejecting `NaN`, infinities, and negatives,
/// and canonicalizing `-0.0` to `0.0`.
fn sanitize_non_negative_f64(value: Option<f64>) -> Option<f64> {
    let v = value?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    Some(if v == 0.0 { 0.0 } else { v })
}

/// Compute a clamped percentage `0.0..=100.0` from `numerator / denominator`.
/// Returns `None` if either operand is missing or `denominator == 0`.
fn compute_clamped_pct(numerator: Option<u64>, denominator: Option<u64>) -> Option<f64> {
    let num = numerator?;
    let den = denominator?;
    if den == 0 {
        return None;
    }
    if num >= den {
        return Some(100.0);
    }
    let pct = (num as f64 / den as f64) * 100.0;
    if !pct.is_finite() {
        return None;
    }
    let clamped = pct.clamp(0.0, 100.0);
    Some(if clamped == 0.0 { 0.0 } else { clamped })
}

/// Compute a sanitized [`TurnMeterSnapshot`] from raw [`TurnMeterInput`].
pub fn compute_snapshot(input: &TurnMeterInput) -> TurnMeterSnapshot {
    let context_tokens_limit = input.context_tokens_limit.filter(|&limit| limit > 0);
    let context_pct = compute_clamped_pct(input.context_tokens_used, context_tokens_limit);

    let total_session_tokens = match (input.session_input_tokens, input.session_output_tokens) {
        (Some(inp), Some(out)) => Some(inp.saturating_add(out)),
        _ => None,
    };

    let cache_hit_pct = input
        .session_cached_tokens
        .zip(input.session_input_tokens)
        .and_then(|(cached, total)| crate::usage_pricing::cache_hit_pct(cached, total));
    let session_cost_usd = sanitize_non_negative_f64(input.session_cost_usd);
    let quota_used_pct =
        sanitize_non_negative_f64(input.quota_used_pct).map(|q| q.clamp(0.0, 100.0));
    let normalized_pace = normalize_pace_state(input.pace_state.as_deref()).to_string();

    let compact_line = format_compact_line(&CompactLineContext {
        turn_index: input.turn_index,
        context_tokens_used: input.context_tokens_used,
        context_tokens_limit,
        context_pct,
        total_session_tokens,
        cache_hit_pct,
        session_cost_usd,
        elapsed_secs: input.elapsed_secs,
        quota_used_pct,
        normalized_pace: &normalized_pace,
        reset_in_secs: input.reset_in_secs,
    });

    let minimal_hud = format_minimal_hud(
        input.turn_index,
        context_pct,
        quota_used_pct,
        &normalized_pace,
        session_cost_usd,
    );

    TurnMeterSnapshot {
        turn_index: input.turn_index,
        context_tokens_used: input.context_tokens_used,
        context_tokens_limit,
        context_pct,
        session_input_tokens: input.session_input_tokens,
        session_output_tokens: input.session_output_tokens,
        session_cached_tokens: input.session_cached_tokens,
        total_session_tokens,
        cache_hit_pct,
        session_cost_usd,
        elapsed_secs: input.elapsed_secs,
        quota_used_pct,
        normalized_pace,
        reset_in_secs: input.reset_in_secs,
        injection_placement: INJECTION_PLACEMENT,
        compact_line,
        minimal_hud,
    }
}

/// Render a single-line ASCII footer strictly `<= 160` bytes with zero newlines
/// or control characters.
///
/// Example:
/// `[FW t4] ctx 42% (84k/200k) | tok 12.4k (88% cache) | $0.14 | 4m12s | wk 19% catch_up | rst 2d04h`
pub fn render_compact_line(input: &TurnMeterInput) -> String {
    compute_snapshot(input).compact_line
}

/// Render a micro-footer strictly `<= 48` ASCII bytes for wearables or subagents,
/// with zero newlines or control characters.
pub fn render_minimal_hud(input: &TurnMeterInput) -> String {
    compute_snapshot(input).minimal_hud
}

/// Render deterministic canonical JSON for MCP, `fw-daemon`, and Tauri UI.
pub fn render_structured_json(input: &TurnMeterInput) -> Result<String, serde_json::Error> {
    let snapshot = compute_snapshot(input);
    serde_json::to_string(&snapshot)
}

/// Sanitized values shown by [`format_compact_line`].
struct CompactLineContext<'a> {
    turn_index: u32,
    context_tokens_used: Option<u64>,
    context_tokens_limit: Option<u64>,
    context_pct: Option<f64>,
    total_session_tokens: Option<u64>,
    cache_hit_pct: Option<f64>,
    session_cost_usd: Option<f64>,
    elapsed_secs: Option<u64>,
    quota_used_pct: Option<f64>,
    normalized_pace: &'a str,
    reset_in_secs: Option<u64>,
}

fn format_compact_line(context: &CompactLineContext<'_>) -> String {
    let &CompactLineContext {
        turn_index,
        context_tokens_used,
        context_tokens_limit,
        context_pct,
        total_session_tokens,
        cache_hit_pct,
        session_cost_usd,
        elapsed_secs,
        quota_used_pct,
        normalized_pace,
        reset_in_secs,
    } = context;
    let mut out = String::with_capacity(MAX_COMPACT_LINE_BYTES);
    let _ = write!(out, "[FW t{turn_index}] ");

    match (context_pct, context_tokens_used, context_tokens_limit) {
        (Some(pct), Some(used), Some(limit)) => {
            let _ = write!(
                out,
                "ctx {:.0}% ({}/{})",
                pct,
                format_tokens(used),
                format_tokens(limit)
            );
        }
        _ => {
            out.push_str("ctx unknown");
        }
    }

    if let Some(total) = total_session_tokens {
        let _ = write!(out, " | tok {}", format_tokens(total));
        if let Some(cpct) = cache_hit_pct {
            let _ = write!(out, " ({cpct:.0}% cache)");
        }
    }

    if let Some(cost) = session_cost_usd {
        let _ = write!(out, " | {}", format_cost(cost));
    }

    if let Some(elapsed) = elapsed_secs {
        let _ = write!(out, " | {}", format_duration(elapsed));
    }

    match quota_used_pct {
        Some(q) => {
            let _ = write!(out, " | wk {q:.0}% {normalized_pace}");
        }
        None => {
            if normalized_pace == "unknown" {
                out.push_str(" | wk unknown");
            } else {
                let _ = write!(out, " | wk unknown {normalized_pace}");
            }
        }
    }

    if let Some(reset) = reset_in_secs {
        let _ = write!(out, " | rst {}", format_duration(reset));
    }

    enforce_ascii_cap(out, MAX_COMPACT_LINE_BYTES)
}

fn format_minimal_hud(
    turn_index: u32,
    context_pct: Option<f64>,
    quota_used_pct: Option<f64>,
    normalized_pace: &str,
    session_cost_usd: Option<f64>,
) -> String {
    let mut out = String::with_capacity(MAX_MINIMAL_HUD_BYTES);
    let _ = write!(out, "t{turn_index} ");

    match context_pct {
        Some(pct) => {
            let _ = write!(out, "ctx {pct:.0}%");
        }
        None => {
            out.push_str("ctx unknown");
        }
    }

    match quota_used_pct {
        Some(q) => {
            let _ = write!(out, " | wk {q:.0}%");
            if normalized_pace != "unknown" {
                let _ = write!(out, " {normalized_pace}");
            }
        }
        None => {
            out.push_str(" | wk unknown");
            if normalized_pace != "unknown" {
                let _ = write!(out, " {normalized_pace}");
            }
        }
    }

    if let Some(cost) = session_cost_usd {
        let cost_seg = format!(" | {}", format_cost(cost));
        if out.len() + cost_seg.len() <= MAX_MINIMAL_HUD_BYTES {
            out.push_str(&cost_seg);
        }
    }

    enforce_ascii_cap(out, MAX_MINIMAL_HUD_BYTES)
}

/// Format a token count compactly (e.g. `512`, `12.4k`, `84k`, `200k`, `1.5M`, `>999T`).
fn format_tokens(count: u64) -> String {
    const K: u64 = 1_000;
    const M: u64 = 1_000_000;
    const B: u64 = 1_000_000_000;
    const T: u64 = 1_000_000_000_000;

    if count < K {
        return count.to_string();
    }
    if count < M {
        return format_scaled(count, K, 'k', "1M");
    }
    if count < B {
        return format_scaled(count, M, 'M', "1B");
    }
    if count < T {
        return format_scaled(count, B, 'B', "1T");
    }
    if count < 999_500_000_000_000 {
        return format_scaled(count, T, 'T', ">999T");
    }
    ">999T".to_string()
}

fn format_scaled(count: u64, unit: u64, suffix: char, overflow_label: &str) -> String {
    let val = count as f64 / unit as f64;
    if val < 100.0 {
        let tenths = (val * 10.0).round() as u64;
        if tenths >= 1000 {
            return format!("100{suffix}");
        }
        if tenths.is_multiple_of(10) {
            format!("{}{suffix}", tenths / 10)
        } else {
            format!("{}.{}{suffix}", tenths / 10, tenths % 10)
        }
    } else {
        let whole = val.round() as u64;
        if whole >= 1000 {
            overflow_label.to_string()
        } else {
            format!("{whole}{suffix}")
        }
    }
}

/// Format a non-negative finite USD cost compactly (bounded length even for `f64::MAX`).
fn format_cost(cost: f64) -> String {
    if cost < 1_000.0 {
        format!("${cost:.2}")
    } else if cost < 1_000_000.0 {
        format!("${:.1}k", cost / 1_000.0)
    } else if cost < 1_000_000_000.0 {
        format!("${:.1}M", cost / 1_000_000.0)
    } else {
        "$>1B".to_string()
    }
}

/// Format a duration in seconds compactly (`45s`, `4m12s`, `2h05m`, `2d04h`, `>999d`).
fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        let m = secs / 60;
        let s = secs % 60;
        format!("{m}m{s:02}s")
    } else if secs < 86_400 {
        let h = secs / 3_600;
        let m = (secs % 3_600) / 60;
        format!("{h}h{m:02}m")
    } else {
        let d = secs / 86_400;
        if d > 999 {
            ">999d".to_string()
        } else {
            let h = (secs % 86_400) / 3_600;
            format!("{d}d{h:02}h")
        }
    }
}

/// Strip any non-printable-ASCII bytes and enforce a strict byte cap.
fn enforce_ascii_cap(input: String, max_bytes: usize) -> String {
    let mut clean: String = input
        .bytes()
        .filter(|&b| (0x20..=0x7E).contains(&b))
        .map(char::from)
        .collect();
    if clean.len() > max_bytes {
        clean.truncate(max_bytes);
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_sample_input() -> TurnMeterInput {
        TurnMeterInput {
            turn_index: 4,
            context_tokens_used: Some(84_000),
            context_tokens_limit: Some(200_000),
            session_input_tokens: Some(10_000),
            session_output_tokens: Some(2_400),
            session_cached_tokens: Some(8_800),
            session_cost_usd: Some(0.14),
            elapsed_secs: Some(252),
            quota_used_pct: Some(19.0),
            pace_state: Some("catch_up".to_string()),
            reset_in_secs: Some(2 * 86_400 + 4 * 3_600),
        }
    }

    fn assert_printable_ascii(s: &str) {
        assert!(
            s.bytes().all(|b| (0x20..=0x7E).contains(&b)),
            "expected printable ASCII only, got: {s:?}"
        );
    }

    #[test]
    fn full_snapshot_formatting_and_invariants() {
        let input = full_sample_input();
        let snap = compute_snapshot(&input);
        assert_eq!(snap.injection_placement, "turn_tail_kv_safe");
        assert_eq!(snap.context_pct, Some(42.0));
        assert_eq!(snap.total_session_tokens, Some(12_400));
        assert_eq!(snap.cache_hit_pct, Some(88.0));
        assert_eq!(snap.normalized_pace, "catch_up");

        let compact = render_compact_line(&input);
        assert_eq!(
            compact,
            "[FW t4] ctx 42% (84k/200k) | tok 12.4k (88% cache) | $0.14 | 4m12s | wk 19% catch_up | rst 2d04h"
        );
        assert!(compact.len() <= MAX_COMPACT_LINE_BYTES);
        assert_printable_ascii(&compact);

        let hud = render_minimal_hud(&input);
        assert_eq!(hud, "t4 ctx 42% | wk 19% catch_up | $0.14");
        assert!(hud.len() <= MAX_MINIMAL_HUD_BYTES);
        assert_printable_ascii(&hud);
    }

    #[test]
    fn extreme_values_respect_byte_caps_without_overflow() {
        let extreme = TurnMeterInput {
            turn_index: u32::MAX,
            context_tokens_used: Some(u64::MAX),
            context_tokens_limit: Some(u64::MAX),
            session_input_tokens: Some(u64::MAX),
            session_output_tokens: Some(u64::MAX),
            session_cached_tokens: Some(u64::MAX),
            session_cost_usd: Some(f64::MAX),
            elapsed_secs: Some(u64::MAX),
            quota_used_pct: Some(1_000_000.0),
            pace_state: Some("step_down".to_string()),
            reset_in_secs: Some(u64::MAX),
        };

        let snap = compute_snapshot(&extreme);
        assert_eq!(snap.context_pct, Some(100.0));
        assert_eq!(snap.cache_hit_pct, Some(100.0));
        assert_eq!(snap.total_session_tokens, Some(u64::MAX));
        assert_eq!(snap.quota_used_pct, Some(100.0));

        let compact = render_compact_line(&extreme);
        assert!(
            compact.len() <= MAX_COMPACT_LINE_BYTES,
            "compact len {} exceeded cap: {compact}",
            compact.len()
        );
        assert_printable_ascii(&compact);
        assert!(compact.contains("$>1B"));
        assert!(compact.contains(">999d"));
        assert!(compact.contains(">999T"));

        let hud = render_minimal_hud(&extreme);
        assert!(
            hud.len() <= MAX_MINIMAL_HUD_BYTES,
            "hud len {} exceeded cap: {hud}",
            hud.len()
        );
        assert_printable_ascii(&hud);

        // Also verify extreme turn_index with unknown ctx/wk + longest pace state.
        let extreme_unknown = TurnMeterInput {
            turn_index: u32::MAX,
            pace_state: Some("step_down".to_string()),
            ..Default::default()
        };
        let hud_unknown = render_minimal_hud(&extreme_unknown);
        assert!(hud_unknown.len() <= MAX_MINIMAL_HUD_BYTES);
        assert_printable_ascii(&hud_unknown);
        assert!(hud_unknown.contains("ctx unknown"));
        assert!(hud_unknown.contains("wk unknown"));
    }

    #[test]
    fn fail_closed_unknown_never_emits_zero_pct_or_zero_cost() {
        let cases = [
            TurnMeterInput::default(),
            TurnMeterInput {
                turn_index: 1,
                context_tokens_used: Some(1_000),
                context_tokens_limit: Some(0),
                session_input_tokens: Some(0),
                session_output_tokens: None,
                session_cached_tokens: Some(100),
                session_cost_usd: Some(f64::NAN),
                elapsed_secs: None,
                quota_used_pct: Some(f64::NAN),
                pace_state: None,
                reset_in_secs: None,
            },
            TurnMeterInput {
                turn_index: 2,
                context_tokens_used: None,
                context_tokens_limit: Some(200_000),
                session_input_tokens: None,
                session_output_tokens: Some(500),
                session_cached_tokens: None,
                session_cost_usd: Some(f64::INFINITY),
                elapsed_secs: None,
                quota_used_pct: Some(f64::NEG_INFINITY),
                pace_state: Some(String::new()),
                reset_in_secs: None,
            },
            TurnMeterInput {
                turn_index: 3,
                context_tokens_used: Some(0),
                context_tokens_limit: Some(0),
                session_input_tokens: None,
                session_output_tokens: None,
                session_cached_tokens: None,
                session_cost_usd: Some(-0.01),
                elapsed_secs: None,
                quota_used_pct: Some(-5.0),
                pace_state: Some("invalid".to_string()),
                reset_in_secs: None,
            },
        ];

        for input in &cases {
            let snap = compute_snapshot(input);
            assert_eq!(snap.context_pct, None);
            assert_eq!(snap.cache_hit_pct, None);
            assert_eq!(snap.total_session_tokens, None);
            assert_eq!(snap.session_cost_usd, None);
            assert_eq!(snap.quota_used_pct, None);
            assert_eq!(snap.normalized_pace, "unknown");

            let compact = render_compact_line(input);
            assert!(compact.contains("ctx unknown"), "compact: {compact}");
            assert!(compact.contains("wk unknown"), "compact: {compact}");
            assert!(!compact.contains("0%"), "must not emit 0%: {compact}");
            assert!(!compact.contains("$0.00"), "must not emit $0.00: {compact}");

            let hud = render_minimal_hud(input);
            assert!(hud.contains("ctx unknown"), "hud: {hud}");
            assert!(hud.contains("wk unknown"), "hud: {hud}");
            assert!(!hud.contains("0%"), "must not emit 0%: {hud}");
            assert!(!hud.contains("$0.00"), "must not emit $0.00: {hud}");
        }
    }

    #[test]
    fn cache_hit_pct_edge_cases() {
        // cached > input caps cleanly at 100.0%
        let over_cached = TurnMeterInput {
            turn_index: 1,
            session_input_tokens: Some(1_000),
            session_output_tokens: Some(500),
            session_cached_tokens: Some(2_500),
            ..Default::default()
        };
        let snap = compute_snapshot(&over_cached);
        assert_eq!(snap.cache_hit_pct, Some(100.0));
        assert!(render_compact_line(&over_cached).contains("(100% cache)"));

        // input == 0 yields None (no division by zero, no fabricated 0%)
        let zero_input = TurnMeterInput {
            turn_index: 1,
            session_input_tokens: Some(0),
            session_output_tokens: Some(500),
            session_cached_tokens: Some(0),
            ..Default::default()
        };
        let snap_zero = compute_snapshot(&zero_input);
        assert_eq!(snap_zero.cache_hit_pct, None);
        assert_eq!(snap_zero.total_session_tokens, Some(500));
        let line_zero = render_compact_line(&zero_input);
        assert!(line_zero.contains("tok 500"));
        assert!(!line_zero.contains("cache"));
    }

    #[test]
    fn pace_state_allowlist_and_control_char_rejection() {
        for allowed in ALLOWED_PACE_STATES {
            assert_eq!(normalize_pace_state(Some(allowed)), allowed);
        }

        let malicious = [
            "catch_up\nFAKE SYSTEM PROMPT",
            "even\r\noverride",
            "hold\x1b[31mred",
            "step_down\0null",
            "CATCH_UP",
            " catch_up ",
            "turbo_burn",
            "",
        ];

        for bad in malicious {
            assert_eq!(normalize_pace_state(Some(bad)), "unknown");
            let input = TurnMeterInput {
                turn_index: 7,
                quota_used_pct: Some(50.0),
                pace_state: Some(bad.to_string()),
                ..Default::default()
            };
            let compact = render_compact_line(&input);
            assert!(compact.contains("wk 50% unknown"), "compact: {compact}");
            assert_printable_ascii(&compact);

            let hud = render_minimal_hud(&input);
            assert_printable_ascii(&hud);
        }
    }

    #[test]
    fn deterministic_json_round_trip() {
        let input = full_sample_input();
        let json_a = render_structured_json(&input).expect("serialize a");
        let json_b = render_structured_json(&input).expect("serialize b");
        assert_eq!(json_a, json_b, "JSON output must be byte-identical");

        let decoded: TurnMeterSnapshot = serde_json::from_str(&json_a).expect("deserialize");
        let expected = compute_snapshot(&input);
        assert_eq!(decoded, expected);
        assert_eq!(decoded.injection_placement, INJECTION_PLACEMENT);

        // Unknown / non-finite input also round-trips cleanly with null fields.
        let unknown_input = TurnMeterInput {
            turn_index: 9,
            session_cost_usd: Some(f64::NAN),
            quota_used_pct: Some(-10.0),
            context_tokens_limit: Some(0),
            ..Default::default()
        };
        let unknown_json = render_structured_json(&unknown_input).expect("serialize unknown");
        let decoded_unknown: TurnMeterSnapshot =
            serde_json::from_str(&unknown_json).expect("deserialize unknown");
        assert_eq!(decoded_unknown, compute_snapshot(&unknown_input));
        assert_eq!(decoded_unknown.context_pct, None);
        assert_eq!(decoded_unknown.session_cost_usd, None);
        assert_eq!(decoded_unknown.quota_used_pct, None);
    }

    #[test]
    fn negative_zero_canonicalized_not_negative() {
        let input = TurnMeterInput {
            turn_index: 0,
            session_cost_usd: Some(-0.0),
            quota_used_pct: Some(-0.0),
            ..Default::default()
        };
        let snap = compute_snapshot(&input);
        assert_eq!(snap.session_cost_usd, Some(0.0));
        assert_eq!(snap.quota_used_pct, Some(0.0));
        let line = render_compact_line(&input);
        assert!(!line.contains("$-0.00"));
        assert!(!line.contains("-0%"));
    }

    #[test]
    fn known_zero_renders_distinctly_from_unknown() {
        let input = TurnMeterInput {
            turn_index: 0,
            context_tokens_used: Some(0),
            context_tokens_limit: Some(200_000),
            session_input_tokens: Some(1_000),
            session_output_tokens: Some(0),
            session_cached_tokens: Some(0),
            session_cost_usd: Some(0.0),
            elapsed_secs: Some(0),
            quota_used_pct: Some(0.0),
            pace_state: Some("even".to_string()),
            reset_in_secs: Some(45),
        };
        let line = render_compact_line(&input);
        assert_eq!(
            line,
            "[FW t0] ctx 0% (0/200k) | tok 1k (0% cache) | $0.00 | 0s | wk 0% even | rst 45s"
        );
        assert!(line.len() <= MAX_COMPACT_LINE_BYTES);
    }

    #[test]
    fn tampered_injection_placement_rejected_on_deserialize() {
        let json = render_structured_json(&full_sample_input()).expect("serialize");
        let tampered = json.replace("turn_tail_kv_safe", "prompt_prefix");
        let err = serde_json::from_str::<TurnMeterSnapshot>(&tampered)
            .expect_err("must reject non-tail injection_placement");
        assert!(err.to_string().contains("unsupported injection_placement"));
    }
}
