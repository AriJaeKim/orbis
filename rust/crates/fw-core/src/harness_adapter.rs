//! Harness-agnostic adapter contract for Fleet Watch.
//!
//! Provides a zero-Python, deterministic contract so Fleet Watch can identify
//! agent harnesses, declare honest per-harness capabilities, select the best
//! available meter delivery channel, and validate normalized turn telemetry
//! events fail-closed without ever coercing unknown (`None`) metrics to `0`.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::fmt;

/// Current schema version for [`NormalizedTurnEvent`].
pub const NORMALIZED_TURN_EVENT_SCHEMA_VERSION: u32 = 1;

/// Maximum allowed length (in characters and UTF-8 bytes) for a custom harness ID.
pub const MAX_CUSTOM_HARNESS_ID_LEN: usize = 64;

/// Maximum allowed length (in UTF-8 bytes) for a normalized turn `session_id`.
pub const MAX_SESSION_ID_LEN: usize = 256;

/// Deterministic fallback preference order for [`select_meter_channel`] when a
/// harness's preferred channel is not available.
pub const METER_CHANNEL_FALLBACK_ORDER: [MeterDeliveryChannel; 5] = [
    MeterDeliveryChannel::TurnTailFooter,
    MeterDeliveryChannel::McpTool,
    MeterDeliveryChannel::DaemonHttp,
    MeterDeliveryChannel::CliStdout,
    MeterDeliveryChannel::StatusLine,
];

/// Errors returned when parsing harness identifiers or validating normalized
/// turn events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessAdapterError {
    /// Harness identifier was empty or whitespace-only.
    EmptyHarnessId,
    /// Harness identifier contained a control character.
    ControlCharInHarnessId,
    /// Custom harness identifier exceeded [`MAX_CUSTOM_HARNESS_ID_LEN`].
    HarnessIdTooLong { len: usize, max: usize },
    /// Custom harness identifier contained disallowed characters (whitespace or path separators/traversal).
    InvalidHarnessId,
    /// Turn event schema version did not match [`NORMALIZED_TURN_EVENT_SCHEMA_VERSION`].
    UnsupportedSchemaVersion { found: u32, expected: u32 },
    /// Session identifier was empty or whitespace-only.
    EmptySessionId,
    /// Session identifier exceeded [`MAX_SESSION_ID_LEN`].
    SessionIdTooLong { len: usize, max: usize },
    /// Session identifier contained a control character.
    ControlCharInSessionId,
    /// Session identifier contained path traversal (`..`) or path separators (`/`, `\`).
    PathTraversalInSessionId,
    /// Session identifier contained whitespace.
    WhitespaceInSessionId,
    /// Turn cost was negative, `NaN`, or infinite.
    InvalidCostUsd,
}

impl fmt::Display for HarnessAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyHarnessId => f.write_str("harness identifier must not be empty"),
            Self::ControlCharInHarnessId => {
                f.write_str("harness identifier must not contain control characters")
            }
            Self::HarnessIdTooLong { len, max } => {
                write!(f, "harness identifier length {len} exceeds maximum {max}")
            }
            Self::InvalidHarnessId => f.write_str(
                "custom harness identifier must not contain whitespace, path separators, or traversal sequences",
            ),
            Self::UnsupportedSchemaVersion { found, expected } => write!(
                f,
                "unsupported NormalizedTurnEvent schema_version {found} (expected {expected})"
            ),
            Self::EmptySessionId => f.write_str("session_id must not be empty"),
            Self::SessionIdTooLong { len, max } => {
                write!(f, "session_id length {len} exceeds maximum {max}")
            }
            Self::ControlCharInSessionId => {
                f.write_str("session_id must not contain control characters")
            }
            Self::PathTraversalInSessionId => {
                f.write_str("session_id must not contain path separators or traversal sequences")
            }
            Self::WhitespaceInSessionId => f.write_str("session_id must not contain whitespace"),
            Self::InvalidCostUsd => {
                f.write_str("cost_usd must be a finite, non-negative number when present")
            }
        }
    }
}

impl std::error::Error for HarnessAdapterError {}

/// Supported agent harnesses, plus validated custom harness identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    ClaudeCode,
    CodexCli,
    GeminiCli,
    Antigravity,
    Freehand,
    OpenCode,
    Pi,
    Custom(String),
}

impl HarnessKind {
    /// Deterministically parses a harness identifier string (case-insensitive,
    /// trimming leading/trailing spaces).
    ///
    /// Built-in harnesses accept canonical names and common aliases (such as
    /// `"claude-code"`, `"codex"`, `"freehand"`, `"agy"`). Unrecognized IDs are
    /// normalized to lowercase and returned as [`HarnessKind::Custom`] after
    /// fail-closed validation.
    pub fn parse(raw: &str) -> Result<Self, HarnessAdapterError> {
        if raw.chars().any(char::is_control) {
            return Err(HarnessAdapterError::ControlCharInHarnessId);
        }

        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(HarnessAdapterError::EmptyHarnessId);
        }

        let normalized = trimmed.to_ascii_lowercase();
        match normalized.as_str() {
            "claude" | "claude-code" | "claude_code" | "claude code" | "claudecode" | "cc" => {
                Ok(Self::ClaudeCode)
            }
            "codex" | "codex-cli" | "codex_cli" | "codex cli" | "codexcli" => Ok(Self::CodexCli),
            "gemini" | "gemini-cli" | "gemini_cli" | "gemini cli" | "geminicli" => {
                Ok(Self::GeminiCli)
            }
            "antigravity" | "agy" | "anti-gravity" | "anti_gravity" => Ok(Self::Antigravity),
            "freehand" | "microsoft-freehand" | "microsoft_freehand" | "microsoft freehand"
            | "ms-freehand" | "ms_freehand" => Ok(Self::Freehand),
            "opencode" | "open-code" | "open_code" | "open code" => Ok(Self::OpenCode),
            "pi" | "pi-agent" | "pi_agent" | "pi-cli" | "pi_cli" => Ok(Self::Pi),
            _ => {
                validate_custom_harness_id(&normalized)?;
                Ok(Self::Custom(normalized))
            }
        }
    }

    /// Returns the canonical string identifier for this harness.
    pub fn as_str(&self) -> &str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::CodexCli => "codex_cli",
            Self::GeminiCli => "gemini_cli",
            Self::Antigravity => "antigravity",
            Self::Freehand => "freehand",
            Self::OpenCode => "open_code",
            Self::Pi => "pi",
            Self::Custom(id) => id.as_str(),
        }
    }
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stable dispatch keys must not shadow a built-in harness or provider alias.
pub fn is_user_harness_id(id: &str) -> bool {
    matches!(HarnessKind::parse(id), Ok(HarnessKind::Custom(normalized)) if normalized == id)
        && id.split('-').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
        && !matches!(id, "auto" | "local" | "colab" | "bonsai" | "qwen4" | "qwen" | "ollama"
            | "anthropic" | "openai" | "google" | "codex-api" | "openrouter" | "lmstudio")
}

fn validate_custom_harness_id(id: &str) -> Result<(), HarnessAdapterError> {
    if id.chars().any(char::is_control) {
        return Err(HarnessAdapterError::ControlCharInHarnessId);
    }
    if id.trim().is_empty() {
        return Err(HarnessAdapterError::EmptyHarnessId);
    }
    let char_len = id.chars().count();
    let max_len = char_len.max(id.len());
    if max_len > MAX_CUSTOM_HARNESS_ID_LEN {
        return Err(HarnessAdapterError::HarnessIdTooLong {
            len: max_len,
            max: MAX_CUSTOM_HARNESS_ID_LEN,
        });
    }
    if id.chars().any(char::is_whitespace)
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
    {
        return Err(HarnessAdapterError::InvalidHarnessId);
    }
    Ok(())
}

/// Channels through which Fleet Watch can deliver turn/quota meter output to a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeterDeliveryChannel {
    TurnTailFooter,
    McpTool,
    CliStdout,
    DaemonHttp,
    StatusLine,
}

/// Honest, deterministic capability declaration for a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCapabilities {
    /// Harness exposes native lifecycle hooks (e.g., PreToolUse/PostToolUse/Stop).
    pub supports_hooks: bool,
    /// Harness supports calling MCP tools.
    pub supports_mcp: bool,
    /// Harness can display or preserve a compact meter footer at the end of a turn.
    pub supports_turn_tail_meter: bool,
    /// Harness manages its own context window compaction/retrieval loop.
    pub supports_self_managed_context: bool,
    /// Mutating earlier prompt prefixes invalidates provider KV prompt caching.
    pub prefix_kv_cache_sensitive: bool,
    /// Default preferred channel for meter delivery.
    pub preferred_meter_channel: MeterDeliveryChannel,
}

/// Returns deterministic default capabilities for a given [`HarnessKind`].
///
/// Unknown (`Custom`) harnesses stay fail-closed (`false`) for unproven
/// integration surfaces while conservatively assuming prefix KV-cache
/// sensitivity.
pub fn default_capabilities(harness: &HarnessKind) -> HarnessCapabilities {
    match harness {
        HarnessKind::ClaudeCode => HarnessCapabilities {
            supports_hooks: true,
            supports_mcp: true,
            supports_turn_tail_meter: true,
            supports_self_managed_context: false,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::StatusLine,
        },
        HarnessKind::CodexCli => HarnessCapabilities {
            supports_hooks: true,
            supports_mcp: true,
            supports_turn_tail_meter: true,
            supports_self_managed_context: false,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::TurnTailFooter,
        },
        HarnessKind::GeminiCli => HarnessCapabilities {
            supports_hooks: true,
            supports_mcp: true,
            supports_turn_tail_meter: true,
            supports_self_managed_context: false,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::TurnTailFooter,
        },
        HarnessKind::Antigravity => HarnessCapabilities {
            supports_hooks: false,
            supports_mcp: true,
            supports_turn_tail_meter: true,
            supports_self_managed_context: false,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::McpTool,
        },
        HarnessKind::Freehand => HarnessCapabilities {
            supports_hooks: false,
            supports_mcp: true,
            supports_turn_tail_meter: true,
            supports_self_managed_context: true,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::TurnTailFooter,
        },
        HarnessKind::OpenCode => HarnessCapabilities {
            supports_hooks: false,
            supports_mcp: true,
            supports_turn_tail_meter: true,
            supports_self_managed_context: false,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::TurnTailFooter,
        },
        HarnessKind::Pi => HarnessCapabilities {
            supports_hooks: false,
            supports_mcp: false,
            supports_turn_tail_meter: true,
            supports_self_managed_context: false,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::CliStdout,
        },
        HarnessKind::Custom(_) => HarnessCapabilities {
            supports_hooks: false,
            supports_mcp: false,
            supports_turn_tail_meter: false,
            supports_self_managed_context: false,
            prefix_kv_cache_sensitive: true,
            preferred_meter_channel: MeterDeliveryChannel::CliStdout,
        },
    }
}

/// Selects the best available meter delivery channel for a harness.
///
/// Prefers `caps.preferred_meter_channel` when present in `available`.
/// Otherwise falls back in the deterministic order:
/// `TurnTailFooter -> McpTool -> DaemonHttp -> CliStdout -> StatusLine`.
/// Returns `None` when `available` is empty.
pub fn select_meter_channel(
    caps: &HarnessCapabilities,
    available: &[MeterDeliveryChannel],
) -> Option<MeterDeliveryChannel> {
    if available.is_empty() {
        return None;
    }
    if available.contains(&caps.preferred_meter_channel) {
        return Some(caps.preferred_meter_channel);
    }
    METER_CHANNEL_FALLBACK_ORDER
        .iter()
        .copied()
        .find(|channel| available.contains(channel))
}

/// Harness-agnostic normalized telemetry record for a single agent turn.
///
/// Unmeasured metrics stay `None` and are never coerced to `0`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedTurnEvent {
    pub schema_version: u32,
    pub harness: HarnessKind,
    pub session_id: String,
    pub turn_index: u32,
    pub timestamp_epoch_s: u64,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub cached_tokens: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub elapsed_secs: Option<u64>,
}

impl NormalizedTurnEvent {
    /// Constructs a new v1 [`NormalizedTurnEvent`] with all optional metrics
    /// left unknown (`None`).
    pub fn new(
        harness: HarnessKind,
        session_id: impl Into<String>,
        turn_index: u32,
        timestamp_epoch_s: u64,
    ) -> Self {
        Self {
            schema_version: NORMALIZED_TURN_EVENT_SCHEMA_VERSION,
            harness,
            session_id: session_id.into(),
            turn_index,
            timestamp_epoch_s,
            input_tokens: None,
            output_tokens: None,
            cached_tokens: None,
            cost_usd: None,
            elapsed_secs: None,
        }
    }
}

/// Fail-closed validator for [`NormalizedTurnEvent`].
///
/// Rejects:
/// - `schema_version != 1`
/// - invalid custom harness identifiers
/// - empty, overlong, whitespace-containing, control-char, or path-traversal `session_id`
/// - negative, `NaN`, or infinite `cost_usd`
///
/// Never mutates or coerces `None` metrics to `0`.
pub fn validate_turn_event(event: &NormalizedTurnEvent) -> Result<(), HarnessAdapterError> {
    if event.schema_version != NORMALIZED_TURN_EVENT_SCHEMA_VERSION {
        return Err(HarnessAdapterError::UnsupportedSchemaVersion {
            found: event.schema_version,
            expected: NORMALIZED_TURN_EVENT_SCHEMA_VERSION,
        });
    }

    if let HarnessKind::Custom(id) = &event.harness {
        validate_custom_harness_id(id)?;
    }

    validate_session_id(&event.session_id)?;

    if let Some(cost) = event.cost_usd
        && (!cost.is_finite() || cost.is_sign_negative())
    {
        return Err(HarnessAdapterError::InvalidCostUsd);
    }

    Ok(())
}

fn validate_session_id(session_id: &str) -> Result<(), HarnessAdapterError> {
    if session_id.chars().any(char::is_control) {
        return Err(HarnessAdapterError::ControlCharInSessionId);
    }
    if session_id.trim().is_empty() {
        return Err(HarnessAdapterError::EmptySessionId);
    }
    if session_id.len() > MAX_SESSION_ID_LEN {
        return Err(HarnessAdapterError::SessionIdTooLong {
            len: session_id.len(),
            max: MAX_SESSION_ID_LEN,
        });
    }
    if session_id.contains("..") || session_id.contains('/') || session_id.contains('\\') {
        return Err(HarnessAdapterError::PathTraversalInSessionId);
    }
    if session_id.chars().any(char::is_whitespace) {
        return Err(HarnessAdapterError::WhitespaceInSessionId);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_builtin_harnesses_and_aliases() {
        let cases = [
            ("claude", HarnessKind::ClaudeCode),
            ("  Claude-Code  ", HarnessKind::ClaudeCode),
            ("CLAUDE_CODE", HarnessKind::ClaudeCode),
            ("claude code", HarnessKind::ClaudeCode),
            ("cc", HarnessKind::ClaudeCode),
            ("codex", HarnessKind::CodexCli),
            ("Codex-CLI", HarnessKind::CodexCli),
            ("codex_cli", HarnessKind::CodexCli),
            ("gemini", HarnessKind::GeminiCli),
            ("Gemini-Cli", HarnessKind::GeminiCli),
            ("gemini_cli", HarnessKind::GeminiCli),
            ("antigravity", HarnessKind::Antigravity),
            ("AGY", HarnessKind::Antigravity),
            ("anti-gravity", HarnessKind::Antigravity),
            ("freehand", HarnessKind::Freehand),
            ("Microsoft-Freehand", HarnessKind::Freehand),
            ("microsoft freehand", HarnessKind::Freehand),
            ("ms_freehand", HarnessKind::Freehand),
            ("opencode", HarnessKind::OpenCode),
            ("Open-Code", HarnessKind::OpenCode),
            ("open_code", HarnessKind::OpenCode),
            ("pi", HarnessKind::Pi),
            ("PI-CLI", HarnessKind::Pi),
            ("pi_agent", HarnessKind::Pi),
        ];

        for (raw, expected) in cases {
            assert_eq!(
                HarnessKind::parse(raw),
                Ok(expected.clone()),
                "failed parsing {raw:?}"
            );
            assert_eq!(
                HarnessKind::parse(expected.as_str()),
                Ok(expected),
                "canonical round-trip failed"
            );
        }
    }

    #[test]
    fn parse_custom_harness_normalizes_and_accepts_boundary_length() {
        assert_eq!(
            HarnessKind::parse("  Aider-Next_v1.2  "),
            Ok(HarnessKind::Custom("aider-next_v1.2".to_string()))
        );

        let exact_max = "a".repeat(MAX_CUSTOM_HARNESS_ID_LEN);
        assert_eq!(
            HarnessKind::parse(&exact_max),
            Ok(HarnessKind::Custom(exact_max))
        );
    }

    #[test]
    fn parse_rejects_invalid_harness_ids_fail_closed() {
        assert_eq!(
            HarnessKind::parse(""),
            Err(HarnessAdapterError::EmptyHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("   "),
            Err(HarnessAdapterError::EmptyHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("bad\nid"),
            Err(HarnessAdapterError::ControlCharInHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("bad\0id"),
            Err(HarnessAdapterError::ControlCharInHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("claude\t"),
            Err(HarnessAdapterError::ControlCharInHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("\x1b[31mred"),
            Err(HarnessAdapterError::ControlCharInHarnessId)
        );

        let overlong = "x".repeat(MAX_CUSTOM_HARNESS_ID_LEN + 1);
        assert_eq!(
            HarnessKind::parse(&overlong),
            Err(HarnessAdapterError::HarnessIdTooLong {
                len: MAX_CUSTOM_HARNESS_ID_LEN + 1,
                max: MAX_CUSTOM_HARNESS_ID_LEN,
            })
        );

        assert_eq!(
            HarnessKind::parse("../escape"),
            Err(HarnessAdapterError::InvalidHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("foo/bar"),
            Err(HarnessAdapterError::InvalidHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("foo\\bar"),
            Err(HarnessAdapterError::InvalidHarnessId)
        );
        assert_eq!(
            HarnessKind::parse("two words"),
            Err(HarnessAdapterError::InvalidHarnessId)
        );
    }

    #[test]
    fn default_capabilities_freehand_vs_claude_code_vs_custom() {
        let freehand = default_capabilities(&HarnessKind::Freehand);
        assert!(freehand.supports_self_managed_context);
        assert!(freehand.supports_turn_tail_meter);
        assert!(freehand.supports_mcp);
        assert!(!freehand.supports_hooks);
        assert!(freehand.prefix_kv_cache_sensitive);
        assert_eq!(
            freehand.preferred_meter_channel,
            MeterDeliveryChannel::TurnTailFooter
        );

        let claude = default_capabilities(&HarnessKind::ClaudeCode);
        assert!(claude.supports_hooks);
        assert!(claude.supports_mcp);
        assert!(claude.supports_turn_tail_meter);
        assert!(!claude.supports_self_managed_context);
        assert!(claude.prefix_kv_cache_sensitive);
        assert_eq!(
            claude.preferred_meter_channel,
            MeterDeliveryChannel::StatusLine
        );

        let custom = default_capabilities(&HarnessKind::Custom("aider".to_string()));
        assert!(!custom.supports_hooks);
        assert!(!custom.supports_mcp);
        assert!(!custom.supports_turn_tail_meter);
        assert!(!custom.supports_self_managed_context);
        assert!(custom.prefix_kv_cache_sensitive);
        assert_eq!(
            custom.preferred_meter_channel,
            MeterDeliveryChannel::CliStdout
        );
    }

    #[test]
    fn select_meter_channel_prefers_harness_choice_then_deterministic_fallback() {
        let claude_caps = default_capabilities(&HarnessKind::ClaudeCode);
        assert_eq!(select_meter_channel(&claude_caps, &[]), None);

        // Preferred StatusLine wins even when TurnTailFooter is also available.
        assert_eq!(
            select_meter_channel(
                &claude_caps,
                &[
                    MeterDeliveryChannel::TurnTailFooter,
                    MeterDeliveryChannel::StatusLine,
                    MeterDeliveryChannel::McpTool,
                ],
            ),
            Some(MeterDeliveryChannel::StatusLine)
        );

        // When preferred StatusLine is unavailable, deterministic fallback order applies:
        // TurnTailFooter -> McpTool -> DaemonHttp -> CliStdout -> StatusLine.
        assert_eq!(
            select_meter_channel(
                &claude_caps,
                &[
                    MeterDeliveryChannel::CliStdout,
                    MeterDeliveryChannel::DaemonHttp,
                    MeterDeliveryChannel::McpTool,
                    MeterDeliveryChannel::TurnTailFooter,
                ],
            ),
            Some(MeterDeliveryChannel::TurnTailFooter)
        );
        assert_eq!(
            select_meter_channel(
                &claude_caps,
                &[
                    MeterDeliveryChannel::CliStdout,
                    MeterDeliveryChannel::DaemonHttp,
                    MeterDeliveryChannel::McpTool,
                ],
            ),
            Some(MeterDeliveryChannel::McpTool)
        );
        assert_eq!(
            select_meter_channel(
                &claude_caps,
                &[
                    MeterDeliveryChannel::CliStdout,
                    MeterDeliveryChannel::DaemonHttp,
                ],
            ),
            Some(MeterDeliveryChannel::DaemonHttp)
        );
        assert_eq!(
            select_meter_channel(&claude_caps, &[MeterDeliveryChannel::CliStdout]),
            Some(MeterDeliveryChannel::CliStdout)
        );

        // Freehand prefers TurnTailFooter; falls back to StatusLine if it's the only channel.
        let freehand_caps = default_capabilities(&HarnessKind::Freehand);
        assert_eq!(
            select_meter_channel(&freehand_caps, &[MeterDeliveryChannel::StatusLine]),
            Some(MeterDeliveryChannel::StatusLine)
        );
    }

    #[test]
    fn validate_turn_event_accepts_valid_and_preserves_none_metrics() {
        let event =
            NormalizedTurnEvent::new(HarnessKind::Freehand, "sess_01-abc.xyz", 0, 1_760_000_000);
        assert_eq!(validate_turn_event(&event), Ok(()));
        assert_eq!(event.input_tokens, None);
        assert_eq!(event.output_tokens, None);
        assert_eq!(event.cached_tokens, None);
        assert_eq!(event.cost_usd, None);
        assert_eq!(event.elapsed_secs, None);

        let mut with_zero_cost = event.clone();
        with_zero_cost.cost_usd = Some(0.0);
        assert_eq!(validate_turn_event(&with_zero_cost), Ok(()));
    }

    #[test]
    fn validate_turn_event_rejects_bad_schema_session_cost_and_custom_harness() {
        let base = NormalizedTurnEvent::new(HarnessKind::CodexCli, "sess-123", 1, 1_760_000_100);

        let mut bad_schema = base.clone();
        bad_schema.schema_version = 2;
        assert_eq!(
            validate_turn_event(&bad_schema),
            Err(HarnessAdapterError::UnsupportedSchemaVersion {
                found: 2,
                expected: 1,
            })
        );

        let mut empty_session = base.clone();
        empty_session.session_id = "   ".to_string();
        assert_eq!(
            validate_turn_event(&empty_session),
            Err(HarnessAdapterError::EmptySessionId)
        );

        for traversal in ["../etc/passwd", "a/b", "a\\b", "foo..bar"] {
            let mut ev = base.clone();
            ev.session_id = traversal.to_string();
            assert_eq!(
                validate_turn_event(&ev),
                Err(HarnessAdapterError::PathTraversalInSessionId),
                "expected traversal rejection for {traversal:?}"
            );
        }

        for ctrl in ["sess\nid", "sess\0id", "sess\tid", "sess\x1bid"] {
            let mut ev = base.clone();
            ev.session_id = ctrl.to_string();
            assert_eq!(
                validate_turn_event(&ev),
                Err(HarnessAdapterError::ControlCharInSessionId),
                "expected control-char rejection for {ctrl:?}"
            );
        }

        let mut ws_session = base.clone();
        ws_session.session_id = "sess 123".to_string();
        assert_eq!(
            validate_turn_event(&ws_session),
            Err(HarnessAdapterError::WhitespaceInSessionId)
        );

        let mut overlong_session = base.clone();
        overlong_session.session_id = "s".repeat(MAX_SESSION_ID_LEN + 1);
        assert_eq!(
            validate_turn_event(&overlong_session),
            Err(HarnessAdapterError::SessionIdTooLong {
                len: MAX_SESSION_ID_LEN + 1,
                max: MAX_SESSION_ID_LEN,
            })
        );

        for bad_cost in [-0.01, -0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut ev = base.clone();
            ev.cost_usd = Some(bad_cost);
            assert_eq!(
                validate_turn_event(&ev),
                Err(HarnessAdapterError::InvalidCostUsd),
                "expected invalid cost rejection for {bad_cost:?}"
            );
        }

        let mut bad_custom = base;
        bad_custom.harness = HarnessKind::Custom("../evil".to_string());
        assert_eq!(
            validate_turn_event(&bad_custom),
            Err(HarnessAdapterError::InvalidHarnessId)
        );
    }

    #[test]
    fn canonical_json_round_trip_preserves_none_and_populated_metrics() {
        let sparse =
            NormalizedTurnEvent::new(HarnessKind::Freehand, "fh-session-42", 3, 1_760_000_999);
        let sparse_json = serde_json::to_string(&sparse).expect("serialize sparse event");
        let sparse_roundtrip: NormalizedTurnEvent =
            serde_json::from_str(&sparse_json).expect("deserialize sparse event");
        assert_eq!(sparse_roundtrip, sparse);
        assert_eq!(sparse_roundtrip.input_tokens, None);
        assert_eq!(sparse_roundtrip.cost_usd, None);
        assert_eq!(validate_turn_event(&sparse_roundtrip), Ok(()));

        // Omitted optional keys in JSON must deserialize as None, never 0.
        let minimal_json = r#"{"schema_version":1,"harness":"claude_code","session_id":"cc-1","turn_index":0,"timestamp_epoch_s":1760000000}"#;
        let minimal: NormalizedTurnEvent =
            serde_json::from_str(minimal_json).expect("deserialize minimal event");
        assert_eq!(minimal.input_tokens, None);
        assert_eq!(minimal.output_tokens, None);
        assert_eq!(minimal.cached_tokens, None);
        assert_eq!(minimal.cost_usd, None);
        assert_eq!(minimal.elapsed_secs, None);
        assert_eq!(validate_turn_event(&minimal), Ok(()));

        let full = NormalizedTurnEvent {
            schema_version: NORMALIZED_TURN_EVENT_SCHEMA_VERSION,
            harness: HarnessKind::Custom("aider-pro".to_string()),
            session_id: "aider-sess-9".to_string(),
            turn_index: 7,
            timestamp_epoch_s: 1_760_001_234,
            input_tokens: Some(12_345),
            output_tokens: Some(678),
            cached_tokens: Some(9_000),
            cost_usd: Some(0.0425),
            elapsed_secs: Some(14),
        };
        let full_json_1 = serde_json::to_string(&full).expect("serialize full event");
        let full_roundtrip: NormalizedTurnEvent =
            serde_json::from_str(&full_json_1).expect("deserialize full event");
        let full_json_2 = serde_json::to_string(&full_roundtrip).expect("re-serialize full event");
        assert_eq!(full_roundtrip, full);
        assert_eq!(full_json_1, full_json_2);
        assert_eq!(validate_turn_event(&full_roundtrip), Ok(()));

        let caps = default_capabilities(&HarnessKind::Antigravity);
        let caps_json_1 = serde_json::to_string(&caps).expect("serialize capabilities");
        let caps_roundtrip: HarnessCapabilities =
            serde_json::from_str(&caps_json_1).expect("deserialize capabilities");
        let caps_json_2 =
            serde_json::to_string(&caps_roundtrip).expect("re-serialize capabilities");
        assert_eq!(caps_roundtrip, caps);
        assert_eq!(caps_json_1, caps_json_2);
    }
}
