use regex::Regex;
use std::sync::OnceLock;

// ── secret scanner (collab.py parity) ────────────────────────────────────────

const DEFAULT_PASSWORDS: [&str; 15] = [
    "postgres",
    "password",
    "pass",
    "minioadmin",
    "minio123",
    "changeme",
    "example",
    "guest",
    "admin",
    "root",
    "test",
    "secret",
    "dev",
    "local",
    "localdev",
];

const TYPE_WORDS: [&str; 10] = [
    "none",
    "null",
    "nil",
    "true",
    "false",
    "undefined",
    "string",
    "optional",
    "secretstr",
    "bytes",
];

fn secret_token_rules() -> &'static [(&'static str, Regex)] {
    static RULES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            (
                "AWS access key",
                Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").unwrap(),
            ),
            (
                "GitHub token",
                Regex::new(
                    r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\b|\bgithub_pat_[A-Za-z0-9_]{40,}\b",
                )
                .unwrap(),
            ),
            (
                "Slack token",
                Regex::new(r"\bxox[abprs]-[A-Za-z0-9-]{10,}").unwrap(),
            ),
            (
                "Google API key",
                Regex::new(r"\bAIza[0-9A-Za-z_-]{35}\b").unwrap(),
            ),
            (
                "Google OAuth client secret",
                Regex::new(r"\bGOCSPX-[A-Za-z0-9_-]{20,}").unwrap(),
            ),
            (
                "Stripe key",
                Regex::new(
                    r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}|\bwhsec_[A-Za-z0-9]{24,}",
                )
                .unwrap(),
            ),
            (
                "Anthropic key",
                Regex::new(r"\bsk-ant-[A-Za-z0-9_-]{20,}").unwrap(),
            ),
            (
                "OpenAI key",
                Regex::new(r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{32,}").unwrap(),
            ),
            (
                "Doppler token",
                Regex::new(r"\bdp\.(?:st|pt|ct|sa|scim|audit)\.[A-Za-z0-9._-]{20,}").unwrap(),
            ),
            (
                "Telegram bot token",
                Regex::new(r"\b\d{8,10}:[A-Za-z0-9_-]{35}\b").unwrap(),
            ),
            (
                "JWT",
                Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}")
                    .unwrap(),
            ),
            (
                "private key",
                Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----").unwrap(),
            ),
            (
                "session cookie",
                Regex::new(r"\b(?:sAccessToken|sRefreshToken|sessionid)=[^\s;]{12,}").unwrap(),
            ),
            (
                "bearer token",
                Regex::new(r"\bBearer\s+[A-Za-z0-9._~+/-]{24,}").unwrap(),
            ),
            (
                "basic auth",
                Regex::new(r"\bBasic\s+[A-Za-z0-9+/]{16,}={0,2}").unwrap(),
            ),
        ]
    })
}

fn url_cred_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b[a-z][a-z0-9+.-]*://[^\s:/@]+:(?P<pw>[^\s@]{3,})@")
            .expect("url cred regex")
    })
}

fn assign_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            concat!(
                r#"(?i)(?:^|[^A-Za-z0-9_])(?P<key>[A-Za-z0-9_-]*?"#,
                r#"(?:password|passwd|secret|api[_-]?key|access[_-]?key|private[_-]?key|token|credentials?))"#,
                r#"["'`]?[ \t]*(?P<sep>[:=|])[ \t]*"#,
                r#"(?:(?P<q>["'`])(?P<qv>[^"'`\n]*)|(?P<uv>[^\s"'`|,;)\]\}>]+))"#,
            ),
        )
        .expect("assign regex")
    })
}

fn is_placeholder_secret(v: &str) -> bool {
    let low = v.to_ascii_lowercase();
    v.chars().any(|c| "()[]{}$<>*%…".contains(c))
        || v.contains("...")
        || [
            "your",
            "xxx",
            "redacted",
            "example",
            "placeholder",
            "changeme",
            "dummy",
            "fake",
        ]
        .iter()
        .any(|p| low.starts_with(p))
        || v.chars().all(|c| "x*.-_#".contains(c))
}

fn is_literal_secret(key: &str, sep: &str, value: &str, quoted: bool) -> bool {
    static WORDY_RE: OnceLock<Regex> = OnceLock::new();
    static REF_DOT_RE: OnceLock<Regex> = OnceLock::new();
    static REF_CONST_RE: OnceLock<Regex> = OnceLock::new();
    static SCHEME_RE: OnceLock<Regex> = OnceLock::new();

    let v = value.trim();
    if v.len() < 8
        || v.contains(' ')
        || v.chars().all(|c| c.is_ascii_digit())
        || is_placeholder_secret(v)
    {
        return false;
    }
    let low = v.to_ascii_lowercase();
    let scheme_re = SCHEME_RE.get_or_init(|| Regex::new(r"\A[a-z][a-z0-9+.-]*://").unwrap());
    if DEFAULT_PASSWORDS.contains(&low.as_str())
        || TYPE_WORDS.contains(&low.as_str())
        || scheme_re.is_match(&low)
    {
        return false;
    }
    let ref_dot =
        REF_DOT_RE.get_or_init(|| Regex::new(r"\A[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)+\z").unwrap());
    let ref_const = REF_CONST_RE.get_or_init(|| Regex::new(r"\A[A-Z][A-Z0-9_]*\z").unwrap());
    if ref_dot.is_match(v) || ref_const.is_match(v) {
        return false;
    }
    let env_style =
        sep == "=" && key == key.to_uppercase() && key.chars().any(|c| c.is_alphabetic());
    let wordy = WORDY_RE.get_or_init(|| Regex::new(r"\A[a-z]+(?:[_.-][a-z]+)*\z").unwrap());
    if wordy.is_match(v) {
        return env_style;
    }
    if env_style || quoted {
        return true;
    }
    v.len() >= 10
        && v.chars().any(|c| c.is_ascii_alphabetic())
        && v.chars().any(|c| c.is_ascii_digit())
}

pub(super) fn secret_findings(text: &str) -> Vec<(&'static str, usize)> {
    static PORT_RE: OnceLock<Regex> = OnceLock::new();
    let port_re = PORT_RE.get_or_init(|| Regex::new(r"\A\d{1,5}(?:/.*)?\z").unwrap());
    let mut hits = Vec::new();
    for (idx, line) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        for (name, re) in secret_token_rules() {
            if *name == "OpenAI key" {
                if re
                    .find_iter(line)
                    .any(|m| !m.as_str().starts_with("sk-ant-"))
                {
                    hits.push((*name, line_no));
                }
            } else if re.is_match(line) {
                hits.push((*name, line_no));
            }
        }
        if line.contains("://") && line.contains('@') {
            for caps in url_cred_re().captures_iter(line) {
                let pw = &caps["pw"];
                if !port_re.is_match(pw)
                    && !is_placeholder_secret(pw)
                    && !DEFAULT_PASSWORDS.contains(&pw.to_ascii_lowercase().as_str())
                {
                    hits.push(("URL with credentials", line_no));
                    break;
                }
            }
        }
        for caps in assign_re().captures_iter(line) {
            let quoted = caps.name("q").is_some();
            let val = if quoted {
                caps.name("qv").map(|m| m.as_str())
            } else {
                caps.name("uv").map(|m| m.as_str())
            };
            if let Some(val) = val {
                if is_literal_secret(&caps["key"], &caps["sep"], val, quoted) {
                    hits.push(("secret assignment", line_no));
                    break;
                }
            }
        }
    }
    hits
}
