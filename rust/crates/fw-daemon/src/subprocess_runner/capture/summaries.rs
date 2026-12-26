pub(super) fn format_success_summary(stdout: &str, truncated: bool) -> String {
    let stdout = sanitize_summary_detail(stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return "completed".to_owned();
    }
    let extracted = extract_codex_jsonl_summary(trimmed);
    let body = extracted.as_deref().unwrap_or(trimmed);
    if !truncated {
        return truncate_summary(body);
    }
    const SUFFIX: &str = "\n[truncated]";
    let budget = MAX_SUMMARY_BYTES.saturating_sub(SUFFIX.len());
    let mut out = truncate_utf8_str(body, budget).to_owned();
    out.push_str(SUFFIX);
    out
}

pub(super) fn format_failure_summary(exit_code: Option<i32>, stderr: &str, stdout: &str) -> String {
    let prefix = match exit_code {
        Some(code) => format!("exited with code {code}"),
        None => "terminated by signal".to_owned(),
    };
    let mut detail = sanitize_summary_detail(stderr);
    if detail.trim().is_empty() {
        detail = sanitize_summary_detail(stdout);
    }
    let detail = detail.trim();
    if detail.is_empty() {
        return prefix;
    }
    truncate_summary(&format!("{prefix}: {detail}"))
}

pub(super) fn format_timeout_summary(timeout_ms: u64, stderr: &str) -> String {
    let base = format!("timed out after {timeout_ms}ms");
    let stderr = sanitize_summary_detail(stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        return base;
    }
    truncate_summary(&format!("{base}: {detail}"))
}

#[cfg(test)]
mod provider_output_tests {
    use super::*;

    #[test]
    fn agy_extracts_human_reply_and_fails_on_empty_or_error() {
        let ok = extract_provider_success_output(
            "agy",
            r#"{"status":"SUCCESS","response":"Fixed the bug.","usage":{"input_tokens":100,"output_tokens":20}}"#,
            false,
        );
        match ok {
            ProviderSuccessOutcome::Reply {
                summary,
                reply_text,
            } => {
                assert_eq!(summary, "Fixed the bug.");
                assert_eq!(reply_text, "Fixed the bug.");
            }
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }

        let empty_reply = extract_provider_success_output(
            "agy",
            r#"{"status":"SUCCESS","response":"","usage":{"input_tokens":14183,"output_tokens":483}}"#,
            false,
        );
        assert!(matches!(
            empty_reply,
            ProviderSuccessOutcome::Failed(ref msg) if msg.contains("agy_empty_reply") && !msg.contains('{')
        ));

        let empty_out = extract_provider_success_output("agy", "   \n", false);
        assert!(matches!(
            empty_out,
            ProviderSuccessOutcome::Failed(ref msg) if msg.contains("agy_empty_output")
        ));

        let status_fail = extract_provider_success_output(
            "agy",
            r#"{"status":"FAILED","response":"quota exceeded"}"#,
            false,
        );
        assert!(matches!(
            status_fail,
            ProviderSuccessOutcome::Failed(ref msg) if msg.contains("agy_status_failed") && !msg.contains('{')
        ));
    }

    #[test]
    fn claude_and_codex_unwrap_json_envelopes_while_preserving_plain_text() {
        let claude = extract_provider_success_output(
            "claude",
            r#"{"type":"result","subtype":"success","is_error":false,"result":"All checks passed"}"#,
            false,
        );
        match claude {
            ProviderSuccessOutcome::Reply {
                summary,
                reply_text,
            } => {
                assert_eq!(summary, "All checks passed");
                assert_eq!(reply_text, "All checks passed");
            }
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }

        let codex = extract_provider_success_output(
            "codex",
            concat!(
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"Codex reply"}}"#,
                "\n",
                r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}"#
            ),
            false,
        );
        match codex {
            ProviderSuccessOutcome::Reply {
                summary,
                reply_text,
            } => {
                assert_eq!(summary, "Codex reply");
                assert_eq!(reply_text, "Codex reply");
            }
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }

        let plain = extract_provider_success_output("claude", "plain output", false);
        match plain {
            ProviderSuccessOutcome::Reply { summary, .. } => assert_eq!(summary, "plain output"),
            ProviderSuccessOutcome::Failed(err) => panic!("unexpected failure: {err}"),
        }
    }
}
