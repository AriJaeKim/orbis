//! CLI output can contain prompts, paths and credentials. Only copy recognized
//! diagnostic phrases, never arbitrary bytes, even from nominally redacted stderr.
use super::super::{AGY_NEEDS_PERMISSION, PromptError, agy_reply_text};
use super::outage;
use crate::delivery_ledger;
use fw_contract::delivery::DeliveryHoldReason;
use serde::{Deserialize, Serialize};
use std::path::Path;

const PREFIX: &str = "cli_failed ";
const MAX_DIAGNOSTIC_BYTES: usize = 48;
const GEMINI_AUTH_EXIT: i32 = 41;
const GEMINI_AUTH_HINT: &str = "Sign in again with Gemini CLI on this host";
const AMBIGUOUS_OUTPUT: &str = "ambiguous_output";
const PROVIDER_OUTAGE: &str = "provider_outage";
const OUTPUT_HINT: &str = "CLI failed after producing output";
const MARKERS: &[(&str, &[&str])] = &[
    (
        "quota_exhausted",
        &[
            "hit your usage limit",
            "usage limit",
            "quota exceeded",
            "rate limit",
            "hit your limit",
        ],
    ),
    (
        "timeout",
        &[
            "timed out",
            "print-timeout",
            "print timeout",
            "context deadline exceeded",
            "deadline exceeded",
            "etimedout",
            "operation timed out",
        ],
    ),
    (
        "permission_denied",
        &[
            "createprocesssecurityenvironment",
            "permission denied",
            "access denied",
            "not permitted",
            "eacces",
            "eperm",
        ],
    ),
    (
        "authentication",
        &[
            "authentication required",
            "authentication failed",
            "please log in",
            "not logged in",
            "not authenticated",
            "signed out",
            "unauthorized",
            "sign in",
            "waiting for authentication",
            "paste the authorization code",
            "oauth login required",
            "oauth failed",
            "oauth refresh failed",
            "oauth token expired",
            "invalid_grant",
        ],
    ),
    (
        "invalid_arguments",
        &[
            "unknown option",
            "unrecognized argument",
            "unexpected argument",
            "invalid argument",
        ],
    ),
    (
        "process_error",
        &[
            "out of memory",
            "connection refused",
            "connection reset",
            "broken pipe",
            "temporarily unavailable",
            "no space left on device",
            "command not found",
            "segmentation fault",
            "panicked",
            "process exited unsuccessfully",
        ],
    ),
    ("agy_error", &["agy_error", "empty reply with stderr"]),
    ("terminated", &["process terminated"]),
];

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CliExit {
    provider: String,
    exit_code: Option<i32>,
    pub(crate) failure_category: String,
    diagnostic: String,
    /// Wait the provider asked for. Only set for an outage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry_after_ms: Option<i64>,
}

impl CliExit {
    /// A provider outage before the model said or did anything.
    pub(crate) fn replay_safe_outage(&self) -> bool {
        self.failure_category == PROVIDER_OUTAGE && self.diagnostic != OUTPUT_HINT
    }

    pub(crate) fn retryable(&self) -> bool {
        if self.failure_category == PROVIDER_OUTAGE {
            return self.replay_safe_outage();
        }
        !matches!(
            self.failure_category.as_str(),
            "auth_error" | "authentication" | AMBIGUOUS_OUTPUT
        ) && (self.exit_code == Some(101)
            || matches!(self.failure_category.as_str(), "process_error" | "timeout"))
    }

    fn valid(&self) -> bool {
        let outage = self.failure_category == PROVIDER_OUTAGE;
        if self.retry_after_ms.is_some_and(|wait| {
            !outage || !(0..=crate::provider_outage_budget::OUTAGE_WINDOW_MS).contains(&wait)
        }) {
            return false;
        }
        if self.provider == "gemini" && self.exit_code == Some(GEMINI_AUTH_EXIT) {
            return self.failure_category == "auth_error" && self.diagnostic == GEMINI_AUTH_HINT;
        }
        matches!(
            self.provider.as_str(),
            "claude" | "codex" | "agy" | "gemini" | "unknown"
        ) && self.diagnostic.len() <= MAX_DIAGNOSTIC_BYTES
            && ((matches!(self.failure_category.as_str(), AMBIGUOUS_OUTPUT | PROVIDER_OUTAGE)
                && self.diagnostic == OUTPUT_HINT)
                || (outage && outage::known(&self.diagnostic))
                || MARKERS.iter().any(|(category, markers)| {
                    *category == self.failure_category
                        && markers.contains(&self.diagnostic.as_str())
                }))
    }

    pub(crate) fn from_error(error: &serde_json::Value) -> Option<Self> {
        let exit: Self = serde_json::from_value(error.clone()).ok()?;
        exit.canonical()
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let exit: Self = serde_json::from_str(raw.strip_prefix(PREFIX)?).ok()?;
        exit.canonical()
    }

    // Gemini CLI defines 41 as fatal authentication, even with misleading stderr.
    fn canonical(mut self) -> Option<Self> {
        if self.provider == "gemini" && self.exit_code == Some(GEMINI_AUTH_EXIT) {
            self.failure_category = "auth_error".into();
            self.diagnostic = GEMINI_AUTH_HINT.into();
        }
        self.valid().then_some(self)
    }

    pub(crate) fn actionable_message(&self) -> Option<&'static str> {
        if self.diagnostic == "createprocesssecurityenvironment" {
            return Some("Windows could not create the CLI command sandbox. Check the daemon account permissions or select another provider.");
        }
        if !matches!(self.failure_category.as_str(), "authentication" | "auth_error") {
            return None;
        }
        Some(match self.provider.as_str() {
            "agy" => {
                "Antigravity CLI is signed out — run `agy login` on the host machine, or pick another model."
            }
            "gemini" => {
                "Gemini CLI is signed out — run `gemini` to sign in on the host machine, or pick another model."
            }
            "claude" => {
                "Claude CLI is signed out — run `claude login` on the host machine, or pick another model."
            }
            "codex" => {
                "Codex CLI is signed out — run `codex login` on the host machine, or pick another model."
            }
            _ => "The provider's CLI is signed out — sign in on the host machine, or pick another model.",
        })
    }

    pub(crate) fn summary(&self) -> String {
        format!(
            "{PREFIX}{}",
            serde_json::to_string(self).expect("CLI receipt")
        )
    }
}

const AUTH_PROMPT_MARKERS: &[&str] = &[
    "authentication required",
    "authentication failed",
    "please log in",
    "not logged in",
    "not authenticated",
    "signed out",
    "unauthorized",
    "please sign in",
    "sign in to",
    "waiting for authentication",
    "paste the authorization code",
    "oauth login required",
    "oauth failed",
    "oauth refresh failed",
    "oauth token expired",
    "invalid_grant",
];

pub(crate) fn stderr_indicates_auth_prompt(stderr: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    AUTH_PROMPT_MARKERS.iter().any(|m| lower.contains(*m))
}

const AGY_STATUSES: &[(&str, &str)] = &[
    ("CANCELLED", "agy_status_cancelled"),
    ("CANCELED", "agy_status_cancelled"),
    ("NEEDS_PERMISSION", AGY_NEEDS_PERMISSION),
    ("PRINT_TIMEOUT", "agy_status_print_timeout"),
    ("FAILED", "agy_status_failed"),
    ("ERROR", "agy_status_error"),
];

pub(in crate::web_host_routes) fn known_agy_status(code: &str) -> bool {
    code == "agy_status_unknown" || AGY_STATUSES.iter().any(|(_, value)| code == *value)
}

// Never reflect arbitrary status strings or provider messages into traces.
pub(in crate::web_host_routes) fn agy_result_error(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Option<PromptError> {
    let result = obj.get("result");
    let status = result
        .and_then(|v| v.get("status"))
        .or_else(|| obj.get("status"));
    let status = status.map(|v| v.as_str().unwrap_or_default().trim());
    let denied = [result.and_then(|v| v.get("denied_actions")), obj.get("denied_actions")]
        .into_iter()
        .flatten()
        .any(|value| value.as_array().is_some_and(|actions| !actions.is_empty()))
        && agy_reply_text(obj).is_none();
    if !denied {
        let status = status?;
        if status.eq_ignore_ascii_case("SUCCESS") || status.eq_ignore_ascii_case("OK") {
            return None;
        }
    }
    if let Some(error) = result.and_then(|v| v.get("error")).or_else(|| obj.get("error")) {
        let message = error
            .get("message")
            .unwrap_or(error)
            .as_str()
            .unwrap_or_default();
        if let err @ PromptError::QuotaExhausted(_) =
            cli_exit_failure("agy", None, message.as_bytes(), b"")
        {
            return Some(err);
        }
        // The frame does not say whether tools ran first, so this outage is never replayed.
        if !denied && outage::error_object(error).is_some() {
            return Some(PromptError::ProviderOutage(outage_receipt("agy", None, None).summary()));
        }
    }
    let code = AGY_STATUSES
        .iter()
        .find(|(name, _)| status.is_some_and(|s| s.eq_ignore_ascii_case(name)))
        .map_or("agy_status_unknown", |(_, code)| *code);
    if matches!(code, "agy_status_cancelled" | "agy_status_print_timeout") {
        return Some(PromptError::Backend(code.into()));
    }
    if denied {
        return Some(PromptError::Backend(AGY_NEEDS_PERMISSION.into()));
    }
    Some(PromptError::Backend(code.into()))
}

pub(in crate::web_host_routes) fn agy_exit_error(
    code: Option<i32>,
    stderr: &[u8],
    stdout: &[u8],
) -> Option<PromptError> {
    if stdout.iter().all(u8::is_ascii_whitespace) && stderr.iter().any(|b| !b.is_ascii_whitespace())
    {
        return Some(cli_exit_failure("agy", code, stderr, stdout));
    }
    if code != Some(0) {
        for line in stdout.split(|b| *b == b'\n').rev() {
            if let Ok(serde_json::Value::Object(obj)) = serde_json::from_slice(line)
                && obj.get("event").and_then(serde_json::Value::as_str) == Some("result")
                && let Some(error) = agy_result_error(&obj)
            {
                return Some(error);
            }
        }
    }
    None
}

/// Receipt for an outage. Without a replay-safe `found`, output may already have been produced.
fn outage_receipt(provider: &str, exit_code: Option<i32>, found: Option<outage::Outage>) -> CliExit {
    let retry_after_ms = found.as_ref().and_then(|found| found.retry_after_ms);
    CliExit {
        provider: provider.to_owned(),
        exit_code,
        failure_category: PROVIDER_OUTAGE.to_owned(),
        diagnostic: found.filter(|found| found.replay_safe)
            .map_or(OUTPUT_HINT, |found| found.diagnostic).to_owned(),
        retry_after_ms,
    }
}

pub(crate) fn cli_exit_failure(
    program: &'static str,
    code: Option<i32>,
    stderr: &[u8],
    stdout: &[u8],
) -> PromptError {
    captured_exit_failure(program, code, stderr, stdout, true)
}

/// The error of a finished prompt, or `None` when the CLI succeeded.
pub(in crate::web_host_routes) fn prompt_exit_error(
    (program, agy_json): (&'static str, bool),
    status: Option<std::process::ExitStatus>,
    stderr: &[u8],
    stdout: &[u8],
    complete: bool,
) -> Option<PromptError> {
    let code = status.and_then(|status| status.code());
    let agy = agy_json.then(|| agy_exit_error(code, stderr, stdout)).flatten();
    agy.or_else(|| {
        (!status.is_some_and(|status| status.success()))
            .then(|| captured_exit_failure(program, code, stderr, stdout, complete))
    })
}

/// `complete` is false when output or a trace event was lost. The lost part can be work,
/// so such an outage is never replayed.
pub(crate) fn captured_exit_failure(
    program: &'static str,
    code: Option<i32>,
    stderr: &[u8],
    stdout: &[u8],
    complete: bool,
) -> PromptError {
    let stderr = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let raw_stdout = String::from_utf8_lossy(stdout);
    let stdout = raw_stdout.to_ascii_lowercase();
    let mut found_outage = None;
    let (category, diagnostic) = MARKERS
        .iter()
        .find_map(|(category, markers)| {
            // Quota, permission and sign-in failures come first. They need a person, not a replay.
            if *category == "process_error" {
                found_outage = outage::detect(program, &stderr, &raw_stdout);
                if let Some(found) = &mut found_outage {
                    found.replay_safe &= complete;
                }
                if found_outage.is_some() {
                    return Some((PROVIDER_OUTAGE, OUTPUT_HINT));
                }
            }
            let marker = markers.iter().find(|m| {
                stderr.contains(**m) || (*category != "timeout" && stdout.contains(**m))
            })?;
            // Assistant text can quote a login error after tools have already run.
            // Only stderr with empty stdout can establish a pre-output rejection.
            // Preserve ambiguity through both Auto fallback and delayed retries.
            if *category == "authentication" && !stdout.trim().is_empty() {
                return Some((AMBIGUOUS_OUTPUT, OUTPUT_HINT));
            }
            Some((*category, *marker))
        })
        .unwrap_or(if program == "agy" && code == Some(0) {
            ("agy_error", "empty reply with stderr")
        } else if code.is_some() {
            ("process_error", "process exited unsuccessfully")
        } else {
            ("terminated", "process terminated")
        });
    let mut exit = CliExit {
        provider: program.to_owned(),
        exit_code: code,
        failure_category: category.to_owned(),
        diagnostic: diagnostic.to_owned(),
        retry_after_ms: None,
    };
    if found_outage.is_some() {
        exit = outage_receipt(program, code, found_outage);
    }
    if !matches!(program, "claude" | "codex" | "agy" | "gemini") {
        exit.provider = "unknown".into();
    }
    let exit = exit.canonical().expect("static CLI receipt");
    let summary = exit.summary();
    match exit.failure_category.as_str() {
        "quota_exhausted" => PromptError::QuotaExhausted(summary),
        "timeout" => PromptError::Timeout(summary),
        PROVIDER_OUTAGE => PromptError::ProviderOutage(summary),
        _ => PromptError::Backend(summary),
    }
}

/// Stderr phrases that mean the account cannot pay. Usage limits and rate
/// limits end on their own and are left out.
const BILLING_MARKERS: &[&str] =
    &["credit balance is too low", "insufficient_quota", "402 payment required"];

/// Whether a failed run shows that the signed-in account itself was refused.
fn account_failure(
    stderr: &[u8],
    stdout: &[u8],
    error: &PromptError,
) -> Option<DeliveryHoldReason> {
    let PromptError::Backend(summary) = error else { return None };
    let exit = CliExit::parse(summary)?;
    if matches!(exit.failure_category.as_str(), AMBIGUOUS_OUTPUT | "timeout" | "quota_exhausted") {
        return None;
    }
    let lower = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    // A server error says nothing about the account, whatever else was printed.
    let server_error = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word.len() == 3 && matches!(word.parse::<u16>(), Ok(500..=599)));
    if server_error {
        return None;
    }
    // A run that already produced output was not refused at the start.
    if stdout.trim_ascii().is_empty() && BILLING_MARKERS.iter().any(|m| lower.contains(m)) {
        return Some(DeliveryHoldReason::Billing);
    }
    matches!(exit.failure_category.as_str(), "authentication" | "auth_error")
        .then_some(DeliveryHoldReason::Authentication)
}

/// Tell mailbox delivery that this machine's account for `program` was refused,
/// or (with no error) that it works again. A run on an API key says nothing
/// about the signed-in account.
pub(in crate::web_host_routes) fn report_account(
    dir: Option<&Path>,
    program: &str,
    api_key: bool,
    (stderr, stdout): (&[u8], &[u8]),
    error: Option<&PromptError>,
) {
    let Some(dir) = dir.filter(|_| !api_key) else { return };
    let failure = error.and_then(|error| account_failure(stderr, stdout, error));
    if error.is_some() && failure.is_none() {
        return;
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    if let Err(err) =
        delivery_ledger::report(dir, delivery_ledger::ANY_TARGET, program, failure, now_ms)
    {
        eprintln!("warning: provider hold could not be updated: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_account_refusals_hold_mailbox_delivery() {
        let dir = crate::storage::tests::TempDir::new("account-hold");
        let holds = || {
            let now_ms = chrono::Utc::now().timestamp_millis();
            delivery_ledger::active_holds(dir.path(), now_ms).unwrap()
        };
        let run = |api_key, stderr: &[u8], stdout: &[u8]| {
            let error = cli_exit_failure("claude", Some(1), stderr, stdout);
            report_account(Some(dir.path()), "claude", api_key, (stderr, stdout), Some(&error));
            holds()
        };
        for stderr in [
            &b"503 service unavailable: authentication failed"[..],
            b"you have hit your usage limit",
            b"request timed out",
            b"segmentation fault",
        ] {
            assert!(run(false, stderr, b"").is_empty());
        }
        assert!(run(false, b"not logged in", b"partial reply").is_empty());
        assert!(run(true, b"not logged in", b"").is_empty());
        assert!(!dir.path().join(delivery_ledger::DATABASE).exists());

        let held = run(false, b"not logged in", b"");
        assert_eq!(held.len(), 1);
        assert_eq!((held[0].target.as_str(), held[0].provider.as_str()), ("*", "claude"));
        assert_eq!(held[0].reason, DeliveryHoldReason::Authentication);
        report_account(Some(dir.path()), "codex", false, (&[], &[]), None);
        assert_eq!(holds().len(), 1);
        report_account(Some(dir.path()), "claude", false, (&[], &[]), None);
        assert!(holds().is_empty());
        let billing = b"your credit balance is too low";
        assert!(run(false, billing, b"partial reply").is_empty());
        // The same words next to a usage limit or a timeout stop on their own.
        assert!(run(false, b"insufficient_quota: usage limit reached", b"").is_empty());
        assert!(run(false, b"402 payment required: request timed out", b"").is_empty());
        let held = run(false, billing, b"\n");
        assert_eq!(held[0].reason, DeliveryHoldReason::Billing);
    }
    use crate::web_host_routes::prompt_backend_error_response;
    use serde_json::{Value, json};

    #[test]
    fn an_incomplete_capture_is_never_replayable() {
        for (complete, diagnostic) in [(true, "http_503"), (false, OUTPUT_HINT)] {
            let error = captured_exit_failure("codex", Some(1), b"HTTP 503", b"", complete);
            let PromptError::ProviderOutage(summary) = error else { panic!("{error:?}") };
            let exit = CliExit::parse(&summary).unwrap();
            assert_eq!(exit.diagnostic, diagnostic);
            assert_eq!(exit.replay_safe_outage(), complete);
        }
    }

    #[test]
    fn agy_terminal_status_precedes_denied_actions() {
        for (status, code) in [
            ("PRINT_TIMEOUT", "agy_status_print_timeout"),
            ("CANCELLED", "agy_status_cancelled"),
            ("CANCELED", "agy_status_cancelled"),
        ] {
            let frame = json!({"result":{"status":status},"denied_actions":[{}]});
            assert_eq!(
                agy_result_error(frame.as_object().unwrap()),
                Some(PromptError::Backend(code.into()))
            );
        }
    }

    #[test]
    fn agy_quota_exhaustion_precedes_denied_actions() {
        let frame = json!({"result":{
            "status":"FAILED","error":{"message":"quota exceeded"},"denied_actions":[{}]
        }});
        assert!(matches!(
            agy_result_error(frame.as_object().unwrap()),
            Some(PromptError::QuotaExhausted(_))
        ));
    }

    #[test]
    fn agy_result_error_requires_an_actual_denial_and_no_reply() {
        let denied = json!([{"action":"command"}]);
        for result in [
            json!({"status":"SUCCESS","response":"","denied_actions":denied}),
            json!({"status":"OK","response":"  ","denied_actions":denied}),
            json!({"status":"FAILED","denied_actions":denied}),
            json!({"denied_actions":denied}),
        ] {
            for frame in [result.clone(), json!({"result":result})] {
                assert_eq!(
                    agy_result_error(frame.as_object().unwrap()),
                    Some(PromptError::Backend(AGY_NEEDS_PERMISSION.into()))
                );
            }
        }
        for frame in [
            json!({"status":"SUCCESS","response":"ok","denied_actions":denied}),
            json!({"status":"SUCCESS","response":"","denied_actions":[]}),
            json!({"status":"OK","denied_actions":"command"}),
            json!({"result":{"message":{"content":"ok"}},"denied_actions":denied}),
        ] {
            assert_eq!(agy_result_error(frame.as_object().unwrap()), None);
        }
    }

    #[test]
    fn cli_exit_auth_replay_requires_pre_execution_evidence() {
        use crate::web_host_routes::schedule_can_fail_over;
        let quoted = cli_exit_failure("codex", Some(1), b"broken pipe", b"not logged in");
        let after_tool = cli_exit_failure("gemini", Some(2), b"unauthorized", b"tool: saved");
        for err in [quoted, after_tool] {
            assert!(!schedule_can_fail_over(&err));
            assert!(!CliExit::parse(&err.to_string()).unwrap().retryable());
        }
        assert!(schedule_can_fail_over(&cli_exit_failure(
            "codex",
            Some(1),
            b"not logged in",
            b"  ",
        )));
        assert!(schedule_can_fail_over(&cli_exit_failure(
            "gemini",
            Some(41),
            b"",
            b"not logged in",
        )));
    }

    #[test]
    fn an_outage_ranks_after_account_failures_and_replays_only_before_output() {
        let classify = |stderr: &str, stdout: &str| {
            let error = cli_exit_failure("codex", Some(1), stderr.as_bytes(), stdout.as_bytes());
            let exit = CliExit::parse(&error.to_string()).unwrap();
            (matches!(error, PromptError::ProviderOutage(_)), exit)
        };
        for (stderr, category) in [
            ("HTTP 503: usage limit", "quota_exhausted"),
            ("HTTP 503: permission denied", "permission_denied"),
            ("HTTP 503: unauthorized", "authentication"),
            ("connection refused", "process_error"),
        ] {
            let (outage, exit) = classify(stderr, "");
            assert_eq!((outage, exit.failure_category.as_str()), (false, category), "{stderr}");
        }
        let (outage, exit) = classify("HTTP 503 broken pipe\nretry-after: 90", "");
        assert!(outage && exit.replay_safe_outage() && exit.retryable());
        assert_eq!((exit.diagnostic.as_str(), exit.retry_after_ms), ("http_503", Some(90_000)));
        let (outage, exit) = classify("HTTP 503", "half a reply");
        assert!(outage && !exit.replay_safe_outage() && !exit.retryable());
        let mut forged = json!(classify("HTTP 503", "").1);
        for (field, value) in [("retry_after_ms", json!(-1)), ("diagnostic", json!("SECRET"))] {
            let kept = std::mem::replace(&mut forged[field], value);
            assert!(CliExit::from_error(&forged).is_none(), "{field}");
            forged[field] = kept;
        }
        let frame = json!({"result":{"status":"ERROR","error":{"code":503,"message":"busy"}}});
        let Some(PromptError::ProviderOutage(raw)) = agy_result_error(frame.as_object().unwrap()) else {
            panic!("expected an outage");
        };
        assert!(!CliExit::parse(&raw).unwrap().replay_safe_outage());
    }

    #[test]
    fn timeout_markers_only_classify_stderr() {
        assert!(matches!(
            cli_exit_failure("codex", Some(2), b"", b"the previous request timed out"),
            PromptError::Backend(_)
        ));
        assert!(matches!(
            cli_exit_failure("codex", Some(2), b"request timed out", b""),
            PromptError::Timeout(_)
        ));
    }

    #[test]
    fn windows_sandbox_failure_is_actionable_and_redacted() {
        for program in ["agy", "gemini"] {
            let err = cli_exit_failure(program, Some(1),
                b"CreateProcessSecurityEnvironment: Access is denied. SECRET", b"");
            let response = prompt_backend_error_response(&err.to_string());
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["error"]["failure_category"], "permission_denied");
            assert!(body["error"]["message"].as_str().unwrap().contains("sandbox"));
            assert!(!body.to_string().contains("SECRET"));
        }
    }

    #[test]
    fn bad_exit_has_bounded_diagnostics_without_credentials_or_echoed_prompts() {
        let err = cli_exit_failure(
            "claude",
            Some(2),
            b"unknown option --key=SECRET Bearer xyz",
            b"echoed prompt",
        );
        let response = prompt_backend_error_response(&err.to_string());
        assert_eq!(response.status, 502);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        let error = &body["error"];
        assert_eq!(error["provider"], "claude");
        assert_eq!(error["exit_code"], 2);
        assert_eq!(error["failure_category"], "invalid_arguments");
        assert_eq!(error["diagnostic"], "unknown option");
        assert_eq!(error["detail"], error["failure_category"]);
        for raw in ["SECRET", "xyz", "echoed prompt"] {
            assert!(!body.to_string().contains(raw));
        }
        for field in ["provider", "diagnostic", "failure_category", "exit_code"] {
            let mut forged = error.clone();
            forged[field] = json!("secret");
            assert!(CliExit::from_error(&forged).is_none());
        }
    }

    #[test]
    fn cli_auth_errors_surface_actionable_provider_messages() {
        use crate::web_host_routes::prompt_contract::retry_trace_detail;
        for (provider, stderr, expected_cmd) in [
            ("agy", b"Error: Authentication required (OAuth token expired)" as &[u8], "agy login"),
            ("agy", b"Please log in to continue", "agy login"),
            ("gemini", b"Please sign in to your account", "gemini"),
            ("claude", b"Not logged in. Run login.", "claude login"),
            ("codex", b"HTTP 401 Unauthorized", "codex login"),
            ("codex", b"oauth refresh failed", "codex login"),
        ] {
            let err = cli_exit_failure(provider, Some(1), stderr, b"");
            let response = prompt_backend_error_response(&err.to_string());
            assert_eq!(response.status, 502);
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            let msg = body["error"]["message"].as_str().unwrap();
            assert!(
                msg.contains(expected_cmd),
                "provider={provider} stderr={:?} got message={msg:?}",
                String::from_utf8_lossy(stderr)
            );
            assert!(
                !msg.contains("updating or signed out"),
                "should not return generic CLI failure message: {msg:?}"
            );
            assert_eq!(body["error"]["failure_category"], "authentication");
            assert_eq!(body["error"]["detail"], "authentication");
            assert!(retry_trace_detail(&err).contains(expected_cmd));
            assert!(stderr_indicates_auth_prompt(stderr));
        }
        for benign in [
            b"connection reset by peer" as &[u8],
            b"OAuth token refreshed successfully",
            b"oauth token refreshed",
        ] {
            assert!(
                !stderr_indicates_auth_prompt(benign),
                "benign stderr must not trigger auth fast-fail: {:?}",
                String::from_utf8_lossy(benign)
            );
        }
        for prompt in [
            b"Waiting for authentication in browser..." as &[u8],
            b"Paste the authorization code here:",
            b"oauth login required",
            b"oauth failed: token revoked",
            b"error: invalid_grant",
        ] {
            assert!(
                stderr_indicates_auth_prompt(prompt),
                "expected auth prompt match for {:?}",
                String::from_utf8_lossy(prompt)
            );
        }
        let benign_exit = cli_exit_failure("agy", Some(1), b"OAuth token refreshed successfully", b"");
        let benign_parsed = CliExit::parse(&benign_exit.to_string()).unwrap();
        assert_eq!(benign_parsed.failure_category, "process_error");
    }
}
