//! CLI output can contain prompts, paths and credentials. Only copy recognized
//! diagnostic phrases, never arbitrary bytes, even from nominally redacted stderr.
use super::super::PromptError;
use serde::{Deserialize, Serialize};

const PREFIX: &str = "cli_failed ";
const MAX_DIAGNOSTIC_BYTES: usize = 48;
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
    fn valid(&self) -> bool {
        matches!(
            self.provider.as_str(),
            "claude" | "codex" | "agy" | "gemini" | "unknown"
        ) && self.diagnostic.len() <= MAX_DIAGNOSTIC_BYTES
            && MARKERS.iter().any(|(category, markers)| {
                *category == self.failure_category && markers.contains(&self.diagnostic.as_str())
            })
    }

    pub(crate) fn from_error(error: &serde_json::Value) -> Option<Self> {
        let exit: Self = serde_json::from_value(error.clone()).ok()?;
        exit.valid().then_some(exit)
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let exit: Self = serde_json::from_str(raw.strip_prefix(PREFIX)?).ok()?;
        exit.valid().then_some(exit)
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
            markers
                .iter()
                .find(|m| stderr.contains(**m) || (*category != "timeout" && stdout.contains(**m)))
                .map(|m| (*category, *m))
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
    if !exit.valid() {
        exit.provider = "unknown".into();
    }
    let summary = exit.summary();
    match category {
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
