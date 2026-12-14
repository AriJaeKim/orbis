//! Scrubs secrets and URLs from Colab runner text before it can reach `last_error`.
//!
//! Launcher stderr and JSON reasons are untrusted: they can echo bearer headers, `token=` /
//! `key=` assignments or Colab tunnel URLs. [`scrub_colab_text`] removes all of them so no
//! credential-shaped word survives into the status payload.

use fw_core::secrets::{REDACTED, redact_string};

/// Words that, when they head an assignment (`name=value`), hold a credential.
const SECRET_NAMES: &[&str] = &[
    "key",
    "apikey",
    "api_key",
    "api-key",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "pwd",
    "authorization",
    "auth",
    "credential",
    "credentials",
    "cookie",
    "session_token",
];

fn is_secret_name(name: &str) -> bool {
    let lower = name
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase();
    SECRET_NAMES.contains(&lower.as_str())
        || lower.ends_with("_token")
        || lower.ends_with("_key")
        || lower.ends_with("_secret")
        || lower.ends_with("-token")
        || lower.ends_with("-key")
        || lower.ends_with("-secret")
}

/// Replace secrets and HTTP(S) URLs in `text`; whitespace between words is preserved as one space.
pub(crate) fn scrub_colab_text(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    // Words still to redact after an `Authorization` / `Bearer` / `Basic` marker.
    let mut redact_next = 0u8;
    for word in text.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        let bare = lower.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let replaced = if redact_next > 0 {
            redact_next -= 1;
            REDACTED.to_owned()
        } else if lower.contains("http://") || lower.contains("https://") {
            "<url>".to_owned()
        } else if let Some((name, _)) = word.split_once('=')
            && (is_secret_name(name) || name.is_empty())
        {
            format!("{name}={REDACTED}")
        } else if let Some((name, value)) = word.split_once(':')
            && !value.is_empty()
            && is_secret_name(name)
        {
            format!("{name}:{REDACTED}")
        } else {
            redact_string(word)
        };
        if redact_next == 0 {
            // `Authorization:Bearer tok` / `Authorization=Basic tok` (no space): the scheme is glued to the
            // header name, so the credential is the next word.
            let glued_scheme = word
                .split_once([':', '='])
                .filter(|(name, _)| {
                    matches!(
                        name.to_ascii_lowercase().as_str(),
                        "authorization" | "proxy-authorization"
                    )
                })
                .map(|(_, value)| value.to_ascii_lowercase())
                .is_some_and(|value| matches!(value.as_str(), "bearer" | "basic"));
            if glued_scheme {
                redact_next = 1;
            }
            match bare {
                "authorization" | "proxy-authorization" => redact_next = 2,
                "bearer" | "basic" => redact_next = 1,
                _ if is_secret_name(bare) && word.ends_with(':') => redact_next = 1,
                _ => {}
            }
        }
        out.push(replaced);
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_removes_bearer_header_and_assignments() {
        let out = scrub_colab_text("RuntimeError: Authorization: Bearer SECRET token=SECRET");
        assert!(!out.contains("SECRET"), "{out}");
        assert!(out.starts_with("RuntimeError:"), "{out}");
    }

    #[test]
    fn scrub_handles_key_assignments_urls_and_plain_text() {
        let out =
            scrub_colab_text("failed key=abc123 api_key=zzz https://colab.example/t/abc see log");
        assert!(!out.contains("abc123") && !out.contains("zzz") && !out.contains("colab.example"));
        assert!(out.ends_with("see log"), "{out}");
        assert_eq!(
            scrub_colab_text("plain  failure   text"),
            "plain failure text"
        );
    }

    #[test]
    fn scrub_redacts_bearer_without_authorization_word() {
        let out = scrub_colab_text("denied: Bearer abcDEF123 afterwards");
        assert!(!out.contains("abcDEF123"), "{out}");
        assert!(out.ends_with("afterwards"), "{out}");
    }

    #[test]
    fn scrub_redacts_authorization_scheme_glued_to_header_name() {
        let out = scrub_colab_text("failed Authorization:Bearer abc123 afterwards");
        assert!(!out.contains("abc123"), "{out}");
        assert!(out.ends_with("afterwards"), "{out}");
        let out = scrub_colab_text("Authorization:Basic dXNlcjpwYXNz afterwards");
        assert!(!out.contains("dXNlcjpwYXNz"), "{out}");
        assert!(out.ends_with("afterwards"), "{out}");
        let out = scrub_colab_text("proxy-authorization:bearer abc123 afterwards");
        assert!(!out.contains("abc123"), "{out}");
    }

    #[test]
    fn scrub_redacts_name_colon_value_and_spaced_secret_names() {
        let out = scrub_colab_text("token:abc123 password: hunter2 done");
        assert!(!out.contains("abc123") && !out.contains("hunter2"), "{out}");
        assert!(out.ends_with("done"), "{out}");
    }
}
