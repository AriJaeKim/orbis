//! Mode-tailored Clarify route (`POST /v1/clarify`).
//!
//! Replaces the Python `personal-live/server.py` `/v1/clarify` endpoint natively inside
//! `fw-daemon` with zero new dependencies:
//! - Strict bounded JSON parsing (`fw_core::json::parse_strict` + `deny_unknown_fields`).
//! - Mode-tailored steering (`default` plain-English/outcomes, `vibe` look-and-feel/flow,
//!   `engineer`/`complex`/`power` architecture/contracts/edge-cases).
//! - Depth control (`quick` 2–3 Qs, `comprehensive` 4–12 Qs, `custom` 1..=20 Qs).
//! - Secret redaction via [`crate::ports::redaction::redact_text`].
//! - Honest provenance: returns `source: "deterministic_fallback"` when no live backend
//!   executes the Clarify meta-prompt (never fakes live model telemetry).
#![forbid(unsafe_code)]

use crate::ports::redaction::redact_text;
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Canonical versioned loopback route for Clarify turns.
pub const CLARIFY_PATH: &str = "/v1/clarify";
/// Maximum request body accepted by `POST /v1/clarify` (32 KiB).
pub const MAX_CLARIFY_BODY_BYTES: usize = 32 * 1024;
/// Maximum prompt Unicode scalar values forwarded into the Clarify meta-prompt.
pub const MAX_PROMPT_CHARS: usize = 4_000;
/// Maximum question count allowed when `depth == "custom"`.
pub const MAX_CUSTOM_COUNT: usize = 20;
const MIN_QUESTION_CHARS: usize = 6;
const MAX_QUESTION_CHARS: usize = 320;
const DEFAULT_CUSTOM_COUNT: usize = 5;

/// Normalized UI mode bucket controlling Clarify question style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClarifyMode {
    Default,
    Vibe,
    Power,
}

impl ClarifyMode {
    fn parse(raw: Option<&str>) -> Result<(Self, &'static str), &'static str> {
        let Some(value) = raw else {
            return Ok((Self::Default, "default"));
        };
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "default" => Ok((Self::Default, "default")),
            "vibe" => Ok((Self::Vibe, "vibe")),
            "engineer" => Ok((Self::Power, "engineer")),
            "complex" => Ok((Self::Power, "complex")),
            "power" => Ok((Self::Power, "power")),
            _ => Err("invalid_mode"),
        }
    }

    /// Returns the mode-tailored steering instruction injected into the Clarify meta-prompt.
    pub fn steering_instruction(self) -> &'static str {
        match self {
            Self::Default => {
                "Tailor questions to Default mode: use plain, jargon-free English focused on user outcomes, visible results, and what 'done' looks like (avoid code/architecture jargon)."
            }
            Self::Vibe => {
                "Tailor questions to Vibe mode: focus on visual look-and-feel, layout, interaction flow, polish, and user experience rather than low-level plumbing."
            }
            Self::Power => {
                "Tailor questions to Power/Engineer mode: focus on system architecture, API/data contracts, failure modes, security/edge cases, and exact verification criteria."
            }
        }
    }
}

/// Clarify depth setting controlling question count bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClarifyDepth {
    Quick,
    Comprehensive,
    Custom,
}

impl ClarifyDepth {
    fn parse(raw: Option<&str>) -> Result<Self, &'static str> {
        let Some(value) = raw else {
            return Ok(Self::Comprehensive);
        };
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "comprehensive" => Ok(Self::Comprehensive),
            "quick" => Ok(Self::Quick),
            "custom" => Ok(Self::Custom),
            _ => Err("invalid_depth"),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClarifyRequest {
    prompt: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    depth: Option<String>,
    #[serde(default)]
    count: Option<usize>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

/// Validated Clarify request ready for meta-prompt construction or backend execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClarifyRequest {
    pub prompt: String,
    pub mode: ClarifyMode,
    pub mode_label: &'static str,
    pub depth: ClarifyDepth,
    pub cap: usize,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: String,
}

/// Optional backend hook allowing live model execution in tests or daemon wiring.
pub trait ClarifyBackend: Send + Sync {
    /// Standalone live backends need a daemon state directory for ESTOP admission.
    fn state_dir(&self) -> Option<&std::path::Path> {
        None
    }

    /// Execute a Clarify meta-prompt and return `(reply_text, provider_used, model_used)`.
    fn run_clarify(
        &self,
        req: &ClarifyRequest,
        meta_prompt: &str,
    ) -> Result<(String, String, String), String>;
}

/// Versioned JSON response payload returned by `POST /v1/clarify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClarifyResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub mode: String,
    pub mode_bucket: ClarifyMode,
    pub depth: ClarifyDepth,
    pub question_count: usize,
    pub questions: Vec<String>,
    pub meta_prompt: String,
    pub source: &'static str,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: String,
}

fn sanitize_opt_tag(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(truncate_chars(&redact_text(trimmed), 120))
        }
    })
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn parse_request(body: &[u8]) -> Result<ClarifyRequest, &'static str> {
    if body.is_empty() {
        return Err("invalid_json");
    }
    let val = parse_strict(body, Limits::default()).map_err(|_| "invalid_json")?;
    let raw: RawClarifyRequest = serde_json::from_value(val).map_err(|_| "invalid_payload")?;
    let trimmed = raw.prompt.trim();
    if trimmed.is_empty() {
        return Err("empty_prompt");
    }
    let (mode, mode_label) = ClarifyMode::parse(raw.mode.as_deref())?;
    let depth = ClarifyDepth::parse(raw.depth.as_deref())?;
    let cap = match depth {
        ClarifyDepth::Quick => 3,
        ClarifyDepth::Comprehensive => 12,
        ClarifyDepth::Custom => {
            let n = raw.count.unwrap_or(DEFAULT_CUSTOM_COUNT);
            if !(1..=MAX_CUSTOM_COUNT).contains(&n) {
                return Err("invalid_count");
            }
            n
        }
    };
    let effort = sanitize_opt_tag(raw.effort).unwrap_or_else(|| "low".to_string());
    let provider = match sanitize_opt_tag(raw.provider) {
        Some(p) if !p.eq_ignore_ascii_case("auto") => Some(p),
        _ => Some("auto".to_owned()),
    };
    Ok(ClarifyRequest {
        prompt: truncate_chars(&redact_text(trimmed), MAX_PROMPT_CHARS),
        mode,
        mode_label,
        depth,
        cap,
        provider,
        model: sanitize_opt_tag(raw.model),
        effort,
    })
}

/// Construct the bounded, mode-tailored Clarify turn meta-prompt.
pub fn build_meta_prompt(req: &ClarifyRequest) -> String {
    let qty_instr = match req.depth {
        ClarifyDepth::Quick => "Ask 2 to 3 concise, high-leverage clarifying questions.".to_string(),
        ClarifyDepth::Custom => {
            format!(
                "Ask exactly {} concise, high-leverage clarifying questions.",
                req.cap
            )
        }
        ClarifyDepth::Comprehensive => {
            "Ask as many thorough clarifying questions as needed (at least 4, up to 12) to resolve every ambiguity, scope boundary, constraint, and acceptance criterion.".to_string()
        }
    };
    format!(
        "You are running a Clarify turn BEFORE executing the user's request. \
         Do NOT execute the task yet. {} {} \
         Return ONLY a numbered list (1. ..., 2. ...) with one question per line and no preamble or closing text.\n\n\
         User request:\n{}",
        req.mode.steering_instruction(),
        qty_instr,
        req.prompt
    )
}

/// Parse numbered or bulleted clarifying questions from a model reply, redacted and bounded.
pub fn parse_numbered_questions(reply: &str, cap: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw_line in reply.lines() {
        if out.len() >= cap {
            break;
        }
        let line = raw_line.trim();
        let Some(stripped) = strip_list_prefix(line) else {
            continue;
        };
        let cleaned = truncate_chars(redact_text(stripped.trim()).trim(), MAX_QUESTION_CHARS);
        if cleaned.chars().count() < MIN_QUESTION_CHARS {
            continue;
        }
        let key = cleaned.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(cleaned);
        }
    }
    out
}

fn strip_list_prefix(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        return Some(rest);
    }
    let bytes = line.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == 0 || idx >= bytes.len() {
        return None;
    }
    if matches!(bytes[idx], b'.' | b')') {
        let rest = &line[idx + 1..];
        if rest.starts_with(char::is_whitespace) {
            return Some(rest.trim_start());
        }
    }
    None
}

/// Deterministic, mode-tailored Clarify questions used when no live model backend is attached.
pub fn fallback_questions(mode: ClarifyMode, depth: ClarifyDepth, cap: usize) -> Vec<String> {
    let bank: &[&str] = match mode {
        ClarifyMode::Default => &[
            "What does 'done' look like for you in plain English?",
            "Who will use this, and what is the main thing they should see or be able to do?",
            "Are there any existing parts you definitely want left untouched?",
            "Should this prioritize phone, desktop, or both equally?",
            "How would you like to verify the finished result?",
        ],
        ClarifyMode::Vibe => &[
            "What visual vibe, mood, or reference feel should this match?",
            "Walk through the ideal tap or click flow from start to finish — what should feel effortless?",
            "Should glass surfaces and motion feel calm and subtle or bold and expressive?",
            "Are there mobile layout priorities or elements that should stay uncluttered?",
            "Which existing views or components should this stay visually consistent with?",
        ],
        ClarifyMode::Power => &[
            "Which modules, API contracts, or data schemas are in scope versus frozen?",
            "What failure modes, concurrency/lock boundaries, or security invariants must fail closed?",
            "Should this be a minimal surgical patch or a broader refactor across callers?",
            "What exact test suites, regression gates, or benchmarks define acceptance?",
            "Are there migration, rollback, or cross-environment sync constraints?",
        ],
    };
    let target = match depth {
        ClarifyDepth::Quick => 3.min(cap),
        ClarifyDepth::Comprehensive => bank.len().min(cap),
        ClarifyDepth::Custom => cap.min(bank.len()),
    };
    bank.iter().take(target).map(|s| (*s).to_string()).collect()
}

pub(crate) fn respond(head: &Head<'_>, backend: Option<&dyn ClarifyBackend>) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    let req = match parse_request(head.body) {
        Ok(r) => r,
        Err(code) => return error(400, code),
    };
    let meta_prompt = build_meta_prompt(&req);
    let mut source = "deterministic_fallback";
    let mut provider = req.provider.clone();
    let mut model = req.model.clone();
    let mut questions = Vec::new();

    if let Some(exec) = backend
        && let Ok((reply, prov, mdl)) = exec.run_clarify(&req, &meta_prompt)
    {
        let parsed = parse_numbered_questions(&reply, req.cap);
        if !parsed.is_empty() {
            questions = parsed;
            source = "live_harness";
            if !prov.trim().is_empty() {
                provider = Some(truncate_chars(&redact_text(prov.trim()), 120));
            }
            if !mdl.trim().is_empty() {
                model = Some(truncate_chars(&redact_text(mdl.trim()), 120));
            }
        }
    }

    if questions.is_empty() {
        questions = fallback_questions(req.mode, req.depth, req.cap);
    }

    let payload = ClarifyResponse {
        schema_version: SCHEMA_VERSION,
        ok: true,
        mode: req.mode_label.to_string(),
        mode_bucket: req.mode,
        depth: req.depth,
        question_count: questions.len(),
        questions,
        meta_prompt,
        source,
        provider,
        model,
        effort: req.effort,
    };
    let val = serde_json::to_value(&payload).unwrap_or(serde_json::Value::Null);
    json_response(200, &val)
}

#[cfg(test)]
mod tests;
