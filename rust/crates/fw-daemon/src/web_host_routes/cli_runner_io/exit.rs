//! CLI output can contain prompts, paths and credentials. Only copy recognized
//! diagnostic phrases, never arbitrary bytes, even from nominally redacted stderr.
use super::super::PromptError;
use serde::{Deserialize, Serialize};

const PREFIX: &str = "cli_failed ";
const MAX_DIAGNOSTIC_BYTES: usize = 48;
const GEMINI_AUTH_EXIT: i32 = 41;
const GEMINI_AUTH_HINT: &str = "Sign in again with Gemini CLI on this host";
const AMBIGUOUS_OUTPUT: &str = "ambiguous_output";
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
            "unauthorized",
            "authentication failed",
            "not logged in",
            "signed out",
            "not authenticated",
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
    ("terminated", &["process terminated"]),
];

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CliExit {
    provider: String,
    exit_code: Option<i32>,
    pub(crate) failure_category: String,
    diagnostic: String,
}

impl CliExit {
    pub(crate) fn retryable(&self) -> bool {
        !matches!(
            self.failure_category.as_str(),
            "auth_error" | "authentication" | AMBIGUOUS_OUTPUT
        ) && (self.exit_code == Some(101)
            || matches!(self.failure_category.as_str(), "process_error" | "timeout"))
    }

    fn valid(&self) -> bool {
        if self.provider == "gemini" && self.exit_code == Some(GEMINI_AUTH_EXIT) {
            return self.failure_category == "auth_error" && self.diagnostic == GEMINI_AUTH_HINT;
        }
        matches!(
            self.provider.as_str(),
            "claude" | "codex" | "agy" | "gemini" | "unknown"
        ) && self.diagnostic.len() <= MAX_DIAGNOSTIC_BYTES
            && ((self.failure_category == AMBIGUOUS_OUTPUT && self.diagnostic == OUTPUT_HINT)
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

    pub(crate) fn summary(&self) -> String {
        format!(
            "{PREFIX}{}",
            serde_json::to_string(self).expect("CLI receipt")
        )
    }
}

pub(crate) fn cli_exit_failure(
    program: &'static str,
    code: Option<i32>,
    stderr: &[u8],
    stdout: &[u8],
) -> PromptError {
    let stderr = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let stdout = String::from_utf8_lossy(stdout).to_ascii_lowercase();
    let (category, diagnostic) = MARKERS
        .iter()
        .find_map(|(category, markers)| {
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
        .unwrap_or(if code.is_some() {
            ("process_error", "process exited unsuccessfully")
        } else {
            ("terminated", "process terminated")
        });
    let mut exit = CliExit {
        provider: program.to_owned(),
        exit_code: code,
        failure_category: category.to_owned(),
        diagnostic: diagnostic.to_owned(),
    };
    if !matches!(program, "claude" | "codex" | "agy" | "gemini") {
        exit.provider = "unknown".into();
    }
    let exit = exit.canonical().expect("static CLI receipt");
    let summary = exit.summary();
    match exit.failure_category.as_str() {
        "quota_exhausted" => PromptError::QuotaExhausted(summary),
        "timeout" => PromptError::Timeout(summary),
        _ => PromptError::Backend(summary),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_host_routes::prompt_backend_error_response;
    use serde_json::{Value, json};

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
}
