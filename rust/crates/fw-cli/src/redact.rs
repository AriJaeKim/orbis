//! Commercial-grade text and JSON redaction matching `gui/redact.py` + PEM scrubbing.
//!
//! Masks home directory paths (`%USERPROFILE%` / `~`), API keys, OAuth/Bearer tokens,
//! auth headers, `key=value` secrets, PEM private keys, session identifiers, and emails.

use std::sync::OnceLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value};

pub const HOME_MARK: &str = "%USERPROFILE%";
const SENSITIVE_KEY_PROBE: &str = "0000000000000000";

struct Patterns {
    pem: Regex,
    header: Regex,
    bearer: Regex,
    secret: Regex,
    keyval: Regex,
    session: Regex,
    email: Regex,
    win_user: Regex,
    nix_user: Regex,
}

fn patterns() -> &'static Patterns {
    static PATS: OnceLock<Patterns> = OnceLock::new();
    PATS.get_or_init(|| Patterns {
        pem: Regex::new(&[
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE ",
            r"KEY-----.*?-----END [A-Z0-9 ]*PRIVATE ",
            r"KEY-----",
        ].concat())
            .expect("valid pem regex"),
        header: Regex::new(
            r#"(?i)\b((?:proxy-)?authorization|x-api-key|cookie|set-cookie)(["']?\s*[:=]\s*)[^\r\n]+"#,
        )
        .expect("valid header regex"),
        bearer: Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{12,}")
            .expect("valid bearer regex"),
        secret: Regex::new(
            r"sk-ant-[A-Za-z0-9_-]{8,}|\bsk-(?:proj-|or-v1-|svcacct-|admin-)?[A-Za-z0-9_-]{12,}|\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|github_pat_\w{20,}|\b(?:AKIA|ASIA)[0-9A-Z]{16}\b|\bxox[abprs]-[A-Za-z0-9-]{10,}|\bAIza[0-9A-Za-z_-]{16,}|\bGOCSPX-[A-Za-z0-9_-]{16,}|\b(?:hf_|gsk_|r8_|whsec_)[A-Za-z0-9_-]{12,}|\b(?:pplx-|xai-|csk-)[A-Za-z0-9_-]{12,}|\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]+)?",
        )
        .expect("valid secret regex"),
        keyval: Regex::new(
            r#"(?i)\b((?:api[_-]?key|password|passwd|secret|token|access[_-]?token|refresh[_-]?token)["']?\s*[:=]\s*)(?:"(?:\\[^\r\n]|[^"\\\r\n])*"|'(?:\\[^\r\n]|[^'\\\r\n])*'|["']?[^\s"',;&]{6,}["']?)"#,
        )
        .expect("valid keyval regex"),
        session: Regex::new(
            r#"(?i)\b(session[_-]?(?:id|key)?["']?\s*[:=]\s*)["']?[A-Za-z0-9._-]{8,}["']?"#,
        )
        .expect("valid session regex"),
        email: Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
            .expect("valid email regex"),
        win_user: Regex::new(r#"(?i)\b[A-Z]:[\\/]+Users[\\/]+[^\\/\r\n"'<>|:*?]+"#)
            .expect("valid win_user regex"),
        nix_user: Regex::new(r#"(?P<prefix>^|[^A-Za-z0-9_.~%/-])/(?:home|Users)/[^/\s"':]+"#)
            .expect("valid nix_user regex"),
    })
}

fn replace_win_user_paths(text: &str) -> String {
    let p = patterns();
    p.win_user
        .replace_all(text, |caps: &Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let last_seg = full
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(last_seg.as_str(), "public" | "default" | "all users") {
                full.to_owned()
            } else {
                HOME_MARK.to_owned()
            }
        })
        .into_owned()
}

fn home_regex(home: &str) -> Option<Regex> {
    let trimmed = home.trim_end_matches(['\\', '/']);
    if trimmed.len() < 4 || trimmed == "~" {
        return None;
    }
    let parts: Vec<String> = trimmed
        .split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .map(regex::escape)
        .collect();
    if parts.is_empty() {
        return None;
    }
    let prefix = if trimmed.starts_with('/') { "/" } else { "" };
    let case_flag = if cfg!(windows) || trimmed.contains(':') {
        "(?i)"
    } else {
        ""
    };
    let pat = format!("{case_flag}{prefix}{}", parts.join(r"[\\/]+"));
    Regex::new(&pat).ok()
}

/// Mask user home folders in text (`%USERPROFILE%` for Windows / explicit home, `~` for Unix).
pub fn scrub_paths(text: &str, explicit_home: Option<&str>) -> String {
    let mut out = text.to_owned();
    let homes: Vec<String> = match explicit_home {
        Some(h) => vec![h.to_owned()],
        None => {
            let mut list = Vec::new();
            if let Ok(v) = std::env::var("USERPROFILE") {
                list.push(v);
            }
            if let Ok(v) = std::env::var("HOME") {
                list.push(v);
            }
            list
        }
    };
    for h in homes {
        if let Some(re) = home_regex(&h) {
            out = re.replace_all(&out, HOME_MARK).into_owned();
        }
    }
    out = replace_win_user_paths(&out);
    let p = patterns();
    p.nix_user
        .replace_all(&out, |caps: &Captures<'_>| {
            let prefix = caps.name("prefix").map(|m| m.as_str()).unwrap_or("");
            format!("{prefix}~")
        })
        .into_owned()
}

/// Scrub secrets, PEM blocks, auth headers, credentials, emails, session IDs, and home paths.
pub fn scrub(text: &str, explicit_home: Option<&str>) -> String {
    let p = patterns();
    let s = p.pem.replace_all(text, "<redacted>");
    let s = fw_core::redact::redact_labelled_fields(&s);
    let s = p.header.replace_all(&s, |caps: &Captures<'_>| {
        format!("{}{}<redacted>", &caps[1], &caps[2])
    });
    let s = p.bearer.replace_all(&s, |caps: &Captures<'_>| {
        format!("{} <redacted>", &caps[1])
    });
    let s = p.secret.replace_all(&s, "<redacted>");
    let s = p.keyval.replace_all(&s, |caps: &Captures<'_>| {
        format!("{}<redacted>", &caps[1])
    });
    let s = p.session.replace_all(&s, |caps: &Captures<'_>| {
        format!("{}<session>", &caps[1])
    });
    let s = p.email.replace_all(&s, "<email>");
    scrub_paths(&s, explicit_home)
}

fn key_redaction_token(key: &str) -> Option<&'static str> {
    if key.trim().is_empty() {
        return None;
    }
    let probe = format!("{key}: {SENSITIVE_KEY_PROBE}");
    let scrubbed = scrub(&probe, Some(""));
    if scrubbed.ends_with("<redacted>") {
        Some("<redacted>")
    } else if scrubbed.ends_with("<session>") {
        Some("<session>")
    } else {
        None
    }
}

/// Recursively scrub JSON keys and values for safe diagnostics export.
pub fn scrub_json_value(value: &Value, explicit_home: Option<&str>) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let key_str = scrub(k, explicit_home);
                match key_redaction_token(k) {
                    Some("<redacted>") if !v.is_null() => {
                        out.insert(key_str, Value::String("<redacted>".to_owned()));
                    }
                    Some("<session>") if !v.is_null() && !v.is_object() && !v.is_array() => {
                        out.insert(key_str, Value::String("<session>".to_owned()));
                    }
                    _ => {
                        out.insert(key_str, scrub_json_value(v, explicit_home));
                    }
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| scrub_json_value(item, explicit_home))
                .collect(),
        ),
        Value::String(s) => Value::String(scrub(s, explicit_home)),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scrubs_secrets_emails_sessions_and_paths() {
        let sample = concat!(
            "Authorization: Bearer super_secret_token_value_12345\n",
            "key=",
            "sk-",
            "ant-api03-abcdefghijklmno123456\n",
            "user=ops@example.com\n",
            "session_id=sess_9876543210\n",
            r"path=C:\Users\example\project\file.json",
            "\nunix=/home/example-user/.config/app.json\n",
            concat!("-----BEGIN ", "PRIVATE KEY-----\nMIIBVQIBADAN\n-----END ", "PRIVATE KEY-----")
        );
        let cleaned = scrub(sample, Some(r"C:\Users\example"));
        assert!(!cleaned.contains("super_secret_token"));
        assert!(!cleaned.contains(["sk-", "ant-api03"].concat().as_str()));
        assert!(!cleaned.contains("ops@example.com"));
        assert!(!cleaned.contains("sess_9876543210"));
        assert!(!cleaned.contains(r"C:\Users\example"));
        assert!(!cleaned.contains("example-user"));
        assert!(!cleaned.contains("MIIBVQIBADAN"));
        assert!(cleaned.contains("<redacted>"));
        assert!(cleaned.contains("<email>"));
        assert!(cleaned.contains("<session>"));
        assert!(cleaned.contains("%USERPROFILE%"));
        assert!(cleaned.contains("~/.config/app.json"));
    }

    #[test]
    fn scrubs_json_sensitive_keys() {
        let doc = json!({
            "api_key": "plain-secret",
            "session_id": "abc123456789",
            "normal": "/Users/example/work",
            "nested": { "password": "pw", "safe": 42 }
        });
        let cleaned = scrub_json_value(&doc, Some(""));
        assert_eq!(cleaned["api_key"], "<redacted>");
        assert_eq!(cleaned["session_id"], "<session>");
        assert_eq!(cleaned["normal"], "~/work");
        assert_eq!(cleaned["nested"]["password"], "<redacted>");
        assert_eq!(cleaned["nested"]["safe"], 42);
    }
}
