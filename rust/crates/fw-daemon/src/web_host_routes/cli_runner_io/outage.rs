//! Recognize a provider outage in the output of a failed CLI. A bare number or assistant text is
//! never enough: a status code counts only beside error wording or in a terminal error frame.
use crate::provider_outage_budget::OUTAGE_WINDOW_MS;
use serde_json::Value;

const OVERLOADED: &str = "overloaded_error";
const CODES: &[(&str, &str, &[&str])] = &[
    ("500", "http_500", &["internal", "server", "error"]),
    ("502", "http_502", &["bad", "gateway"]),
    ("503", "http_503", &["service", "unavailable"]),
    ("504", "http_504", &["gateway", "timeout"]),
    ("529", "http_529", &["overloaded"]),
];
/// Terminal frames come last. Earlier output is only checked for replay safety.
const TERMINAL_LINES: usize = 4;
/// Words searched after "api error" for its status code.
const API_ERROR_WORDS: usize = 4;
/// A CLI that printed only this much to stderr, and nothing else, did not report any work.
const MAX_BARE_STDERR_LINES: usize = 8;
const MAX_RETRY_AFTER_GAP: usize = 5;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Outage {
    pub(super) diagnostic: &'static str,
    pub(super) retry_after_ms: Option<i64>,
    /// The output shows that the model said and did nothing before the failure.
    pub(super) replay_safe: bool,
}

pub(super) fn known(diagnostic: &str) -> bool {
    diagnostic == OVERLOADED || CODES.iter().any(|(_, name, _)| *name == diagnostic)
}

fn code_name(word: &str) -> Option<&'static str> {
    CODES.iter().find(|(code, _, _)| *code == word).map(|(_, name, _)| *name)
}

/// Find an outage in lowercase error text.
fn in_text(text: &str) -> Option<&'static str> {
    if text.contains(OVERLOADED) {
        return Some(OVERLOADED);
    }
    text.lines().find_map(|line| {
        let words: Vec<&str> =
            line.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let before = |index: usize, back: usize| {
            index.checked_sub(back).and_then(|at| words.get(at)).copied().unwrap_or("")
        };
        words.iter().enumerate().find_map(|(at, word)| {
            let name = code_name(word)?;
            let reason = CODES.iter().find(|(code, _, _)| code == word)?.2;
            let status_word = match before(at, 1) {
                "http" | "statuscode" => true,
                "status" => before(at, 2) != "exit",
                "code" => matches!(before(at, 2), "status" | "error" | "http" | "response"),
                // "HTTP/1.1 503" and "HTTP/2 503".
                version if version.bytes().all(|b| b.is_ascii_digit()) => {
                    before(at, 2) == "http" || before(at, 3) == "http"
                }
                "error" => at + 1 == words.len(),
                _ => false,
            };
            // The first number after "API Error" is its status.
            let api_error = (1..=API_ERROR_WORDS).any(|back| {
                before(at, back) == "error" && before(at, back + 1) == "api"
                    && !words[at + 1 - back..at].iter()
                        .any(|w| w.bytes().all(|b| b.is_ascii_digit()))
            });
            (status_word || api_error || words[at + 1..].starts_with(reason)).then_some(name)
        })
    })
}

/// Text and status of a frame that reports a failed run.
fn terminal_error(frame: &Value) -> Option<&'static str> {
    let kind = frame["type"].as_str().or_else(|| frame["event"].as_str())?;
    let error = match kind {
        "result" if frame["is_error"] == true => {
            // The result can repeat assistant text. Only the CLI's own API error counts.
            let text = frame["result"].as_str().unwrap_or_default().trim_start().to_ascii_lowercase();
            let status = numeric_status(&frame["api_error_status"]);
            return status.or_else(|| text.starts_with("api error").then(|| in_text(&text)).flatten());
        }
        "result" if frame["event"] == "result" => {
            let nested = &frame["result"]["error"];
            if nested.is_null() { &frame["error"] } else { nested }
        }
        "error" if frame["error"].is_null() => frame,
        "error" | "turn.failed" => &frame["error"],
        _ => return None,
    };
    error_object(error)
}

fn numeric_status(value: &Value) -> Option<&'static str> {
    code_name(&value.as_u64()?.to_string())
}

pub(super) fn error_object(error: &Value) -> Option<&'static str> {
    if error["type"] == OVERLOADED {
        return Some(OVERLOADED);
    }
    ["status", "status_code", "code"].iter().find_map(|key| numeric_status(&error[*key])).or_else(|| {
        in_text(&error["message"].as_str().or_else(|| error.as_str())?.to_ascii_lowercase())
    })
}

/// Frames that a CLI writes before the model answers or when the request fails.
fn without_output(frame: &Value) -> bool {
    match frame["type"].as_str().unwrap_or_default() {
        "system" => matches!(
            frame["subtype"].as_str(),
            Some("init" | "status" | "api_retry" | "hook_started" | "hook_progress" | "hook_response")
        ),
        "assistant" => frame["message"]["model"] == "<synthetic>",
        // A result-only format hides earlier turns, so the result itself must rule them out.
        "result" => {
            frame["is_error"] == true
                && frame["num_turns"].as_u64().is_some_and(|turns| turns <= 1)
                && frame["usage"]["output_tokens"].as_u64() == Some(0)
        }
        "error" | "thread.started" | "turn.started" | "turn.failed" | "rate_limit_event" => true,
        "item.completed" => frame["item"]["type"] == "error",
        _ => false,
    }
}

fn replay_safe(program: &str, stderr: &str, stdout: &str) -> bool {
    // Antigravity and Gemini do not show whether tools ran before a failure.
    if !matches!(program, "claude" | "codex") {
        return false;
    }
    let mut lines = stdout.lines().filter(|line| !line.trim().is_empty()).peekable();
    if lines.peek().is_none() {
        // Claude always reports a run on stdout, so silence there proves nothing.
        return program == "codex" && stderr.lines().filter(|line| !line.trim().is_empty()).count() <= MAX_BARE_STDERR_LINES;
    }
    // Only Claude's result frame counts its output tokens. A stream without one was cut off.
    let mut proven = program == "codex";
    lines.all(|line| serde_json::from_str::<Value>(line).is_ok_and(|frame| {
        proven |= frame["type"] == "result";
        without_output(&frame)
    })) && proven
}

/// Seconds after "retry-after", in milliseconds. An HTTP date is ignored.
fn retry_after_ms(stderr: &str) -> Option<i64> {
    let rest = ["retry-after", "retry_after"]
        .iter()
        .find_map(|name| stderr.split_once(name).map(|(_, rest)| rest))?;
    let (rest, unit_ms) = match rest.strip_prefix("-ms").or_else(|| rest.strip_prefix("_ms")) {
        Some(rest) => (rest, 1),
        None => (rest, 1_000),
    };
    let start = rest.find(|c: char| c.is_ascii_digit()).filter(|at| *at <= MAX_RETRY_AFTER_GAP)?;
    if rest[..start].contains(|c: char| c.is_ascii_alphabetic() || c == '-') {
        return None;
    }
    let digits: String = rest[start..].chars().take_while(char::is_ascii_digit).collect();
    let value: i64 = digits.parse().unwrap_or(i64::MAX);
    Some(value.saturating_mul(unit_ms).min(OUTAGE_WINDOW_MS))
}

/// `stderr` must already be lowercase.
pub(super) fn detect(program: &str, stderr: &str, stdout: &str) -> Option<Outage> {
    let diagnostic = in_text(stderr).or_else(|| {
        stdout
            .lines()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .take(TERMINAL_LINES)
            .find_map(|line| terminal_error(&serde_json::from_str(line).ok()?))
    })?;
    Some(Outage {
        diagnostic,
        retry_after_ms: retry_after_ms(stderr),
        replay_safe: replay_safe(program, stderr, stdout),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(stderr: &str, stdout: &str) -> Option<&'static str> {
        detect("claude", &stderr.to_ascii_lowercase(), stdout).map(|outage| outage.diagnostic)
    }

    #[test]
    fn status_codes_need_error_context() {
        for (stderr, expected) in [
            ("API Error: 529 {\"type\":\"error\"}", "http_529"),
            ("API Error: Repeated 529 Overloaded errors", "http_529"),
            ("API Error (503 no capacity)", "http_503"),
            ("unexpected status 503 Service Unavailable", "http_503"),
            ("HTTP/1.1 502 Bad Gateway", "http_502"),
            ("HTTP/2 504", "http_504"),
            ("request failed with status code: 500", "http_500"),
            ("{\"error\":{\"code\":503}}", "http_503"),
            ("error: 529", "http_529"),
            ("{\"type\":\"overloaded_error\"}", "overloaded_error"),
        ] {
            assert_eq!(name(stderr, ""), Some(expected), "{stderr}");
        }
        for stderr in [
            "", "500", "wrote 503 files", "error: 500 lines are too long", "port 502 in use",
            "process exited with code 500", "exit status 503", "line 504, column 529",
            "API Error: 400 maximum of 500 items", "connection refused", "connection reset by peer",
            "HTTP 5000", "http 404",
        ] {
            assert_eq!(name(stderr, ""), None, "{stderr}");
        }
    }

    #[test]
    fn stdout_counts_only_in_terminal_error_frames() {
        for frame in [
            r#"{"type":"result","is_error":true,"result":"API Error: 529 Overloaded"}"#,
            r#"{"type":"result","is_error":true,"api_error_status":529,"result":"x"}"#,
            r#"{"type":"error","status":529}"#,
            r#"{"type":"turn.failed","error":{"message":"unexpected status 529"}}"#,
            r#"{"event":"result","result":{"status":"ERROR","error":{"code":529}}}"#,
        ] {
            assert_eq!(name("", frame), Some("http_529"), "{frame}");
        }
        for text in [
            "API Error: 529 Overloaded",
            r#"{"type":"assistant","message":{"content":"HTTP 503 service unavailable"}}"#,
            r#"{"type":"result","is_error":false,"result":"API Error: 529"}"#,
            r#"{"type":"result","is_error":true,"result":"The server sent HTTP 503"}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"overloaded_error"}}"#,
        ] {
            assert_eq!(name("", text), None, "{text}");
        }
    }

    #[test]
    fn replay_needs_proof_that_nothing_ran() {
        let safe = |program, stdout: &str| detect(program, "http 529", stdout).unwrap().replay_safe;
        let init = r#"{"type":"system","subtype":"init"}"#;
        let failed = r#"{"type":"result","is_error":true,"num_turns":1,"usage":{"output_tokens":0}}"#;
        assert!(safe("codex", " \n") && !safe("claude", "") && !safe("claude", " \n"));
        assert!(safe("claude", &format!("{init}\n{failed}\n")));
        let retry = r#"{"type":"system","subtype":"api_retry"}"#;
        assert!(!safe("claude", init) && !safe("claude", retry));
        assert!(!safe("claude", &format!("{init}\n{retry}\n")));
        assert!(safe("codex", "{\"type\":\"thread.started\"}\n{\"type\":\"turn.failed\"}"));
        for stdout in [
            "partial reply",
            r#"{"type":"assistant","message":{"model":"claude-sonnet"}}"#,
            r#"{"type":"user","message":{}}"#,
            r#"{"type":"item.completed","item":{"type":"command_execution"}}"#,
            r#"{"type":"result","is_error":true,"num_turns":4}"#,
            r#"{"type":"result","is_error":true}"#,
            r#"{"type":"result","is_error":true,"num_turns":1}"#,
            r#"{"type":"result","is_error":true,"num_turns":1,"usage":{}}"#,
            r#"{"type":"result","is_error":true,"num_turns":1,"usage":{"output_tokens":null}}"#,
            r#"{"type":"result","is_error":true,"num_turns":1,"usage":{"output_tokens":9}}"#,
            "{\"type\":\"system\",\"subtype\":\"init\"",
        ] {
            assert!(!safe("claude", &format!("{init}\n{stdout}")), "{stdout}");
        }
        assert!(!safe("agy", "") && !safe("gemini", ""));
        // A plain-text run reports its commands on stderr.
        let transcript = "exec ls\n".repeat(MAX_BARE_STDERR_LINES) + "http 529";
        assert!(!detect("codex", &transcript, "").unwrap().replay_safe);
    }

    #[test]
    fn retry_after_is_seconds_and_bounded() {
        let after = |text: &str| detect("codex", &format!("http 503\n{text}"), "").unwrap().retry_after_ms;
        assert_eq!(after("retry-after: 120"), Some(120_000));
        assert_eq!(after("\"retry_after\": 7"), Some(7_000));
        assert_eq!(after("retry-after-ms: 1500"), Some(1_500));
        assert_eq!(after("retry-after: 99999999999999999999"), Some(OUTAGE_WINDOW_MS));
        for ignored in ["", "retry-after: wed, 21 oct", "retry-after: -5", "retry-after: soon"] {
            assert_eq!(after(ignored), None, "{ignored}");
        }
    }
}
