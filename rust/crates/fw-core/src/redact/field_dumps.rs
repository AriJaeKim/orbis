//! Labelled field-dump secret redaction (`field password: CONCEALED = "v"`, `db field ...`).
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License, Copyright (c) 2025 Nous Research)
//! — `agent/redaction/field_dumps.py`, `agent/redact_db_url.py`, and `agent/redact.py`.
//!
//! Scripts that dump secret records one field per line (such as 1Password Connect dumps:
//! `field password: CONCEALED = "v"`) place a `field` / `db field` label before the key and an
//! optional type between the colon and `= value`. Running this pass before generic key-value
//! redaction ensures the typed value is masked instead of only redacting the type word.

#![forbid(unsafe_code)]

use regex::Regex;
use std::borrow::Cow;
use std::sync::LazyLock;

const MASK: &str = "<redacted>";

/// Matches labelled field dumps:
/// - Typed: `field <key>: <TYPE> = <value>` (optional line-number gutter and `db ` prefix)
/// - Untyped quoted: `field <key>: "<value>"` or `field <key>: '<value>'`
static LABELLED_FIELD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)",
        r"(^[ \t]{0,64}(?:[0-9]+(?:[|:\-]|\t)[ \t]*)?(?:db[ \t]{1,8})?field[ \t]{1,8}",
        r"[A-Za-z0-9_.\-]{0,64}",
        r"(?:api[ _.\-]?key|token|secret|passwd|password|credential",
        r"|client[ _.\-]?key[ _.\-]?data|(?:private|signing|encryption|master|hmac)[ _.\-]?key)",
        r"[A-Za-z0-9_.\-]{0,64})",
        r"(:[ \t]{0,16})",
        r"(?:",
        r"([A-Za-z][A-Za-z0-9_\[\],.]{0,63}[ \t]{0,16}=[ \t]{0,16})",
        r#"("(?:\\[^\r\n]|[^"\\\r\n])*"|'(?:''|\\[^\r\n]|[^'\\\r\n])*'|['"][^\r\n]*|<[^<>\r\n]{1,128}>|\$\{[^}\r\n]{1,128}\}|[^\s&]+)"#,
        r"|",
        r#"("(?:\\[^\r\n]|[^"\\\r\n])*"|'(?:''|\\[^\r\n]|[^'\\\r\n])*'|['"][^\r\n]*)"#,
        r")",
    ))
    .unwrap()
});

/// Docs placeholder values (`<password>`, `<PASSWORD>`, `${REDIS_PASSWORD}`, `%SECRET%`).
/// Case-sensitive so mixed-case passwords like `<Zq8x...>` are NOT excused.
static DSN_PW_PLACEHOLDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:<(?:[a-z][a-z_ -]*|[A-Z][A-Z_ -]*)>|\$\{?[A-Z_][A-Z0-9_]*\}?|%[A-Z_][A-Z0-9_]*%)$")
        .unwrap()
});

static KEY_KEYWORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:api|auth|access|refresh|session|secret)[ _.\-]?(?:key|token)|token|secret|passwd|password|pass|pw|credential|auth|key",
    )
    .unwrap()
});

static STRONG_KEY_KEYWORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:api|auth|access|refresh|session|id|bearer)[ _.\-]?(?:key|token)|key[ _.\-]?material|secret|passwd|password|pass|pw|credential|auth|bearer",
    )
    .unwrap()
});

static PASSWORD_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)passwd|password|pass|pw").unwrap());

static PASSWORD_WORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)passwd|password").unwrap());

static QUALIFIED_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:client[ _.\-]?key[ _.\-]?data|(?:secret|private|signing|encryption|encrypt|master|hmac|symmetric|access)[ _.\-]?key)",
    )
    .unwrap()
});

static ENV_LOOKUP_VALUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:os\.environ(?:\.get)?|os\.getenv|process\.env|std::env::var|env::var|ENV\[|System\.getenv)\b",
    )
    .unwrap()
});

static PATH_OR_VAR_VALUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:\$(?:\{[A-Za-z_]\w*[^}]*\}|[A-Za-z_]\w*)|\$\(|~|/)(?:[\w./:-]|\$(?:\{[A-Za-z_]\w*[^}]*\}|[A-Za-z_]\w*))*$",
    )
    .unwrap()
});

static CONFIG_PLACEHOLDER_VALUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:changeme|replace_me|your_[a-z0-9_.-]+|example|placeholder|xxx+|todo|tbd)$")
        .unwrap()
});

const CONFIG_LITERAL_VALUES: &[&str] = &["true", "false", "yes", "no", "on", "off", "null", "none"];

fn is_word_start(s: &str, byte_idx: usize) -> bool {
    if byte_idx == 0 {
        return true;
    }
    let Some(prev) = s[..byte_idx].chars().next_back() else {
        return true;
    };
    let Some(cur) = s[byte_idx..].chars().next() else {
        return true;
    };
    if !prev.is_alphabetic() || (cur.is_uppercase() && prev.is_lowercase()) {
        return true;
    }
    if cur.is_uppercase() && prev.is_uppercase() {
        let next_idx = byte_idx + cur.len_utf8();
        if let Some(next) = s[next_idx..].chars().next() {
            return next.is_lowercase();
        }
    }
    false
}

fn is_word_end(s: &str, byte_idx: usize, allow_plural: bool) -> bool {
    if byte_idx >= s.len() {
        return true;
    }
    let Some(cur) = s[byte_idx..].chars().next() else {
        return true;
    };
    let prev = s[..byte_idx].chars().next_back();
    if !cur.is_alphabetic()
        || (cur.is_uppercase() && prev.is_some_and(char::is_lowercase))
    {
        return true;
    }
    allow_plural
        && matches!(cur, 's' | 'S')
        && is_word_end(s, byte_idx + cur.len_utf8(), false)
}

fn has_word_bounded_keyword(key: &str, re: &Regex) -> bool {
    re.find_iter(key)
        .any(|m| is_word_start(key, m.start()) && is_word_end(key, m.end(), true))
}

fn has_password_keyword(key: &str) -> bool {
    PASSWORD_WORD_RE
        .find_iter(key)
        .any(|m| is_word_end(key, m.end(), true))
}

fn is_glued_credential_env(key: &str) -> bool {
    let trimmed = key.trim_matches(['"', '\'']);
    trimmed.eq_ignore_ascii_case("PGPASSWORD")
        || trimmed.eq_ignore_ascii_case("MYSQL_PWD")
        || trimmed.eq_ignore_ascii_case("SSHPASS")
}

fn is_qualified_key_name(key: &str) -> bool {
    has_word_bounded_keyword(key, &QUALIFIED_KEY_RE)
}

fn key_has_secret_keyword(key: &str) -> bool {
    has_word_bounded_keyword(key, &KEY_KEYWORD_RE)
        || has_password_keyword(key)
        || is_qualified_key_name(key)
        || is_glued_credential_env(key)
}

fn looks_like_opaque_path_segment(seg: &str) -> bool {
    if seg.len() < 16 || seg.contains('.') {
        return false;
    }
    let has_lower = seg.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = seg.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = seg.bytes().any(|b| b.is_ascii_digit());
    has_lower && has_upper && has_digit
}

fn looks_like_opaque_credential(value: &str) -> bool {
    if value == "***" || value == MASK || value.starts_with("«redacted:") {
        return true;
    }
    if value.len() >= 16 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if value.len() >= 20
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'+' | b'=' | b'-'))
    {
        return true;
    }
    if value.len() < 12 {
        return false;
    }
    let classes = usize::from(value.bytes().any(|b| b.is_ascii_lowercase()))
        + usize::from(value.bytes().any(|b| b.is_ascii_uppercase()))
        + usize::from(value.bytes().any(|b| b.is_ascii_digit()));
    classes >= 2
}

fn should_redact_assignment(key: &str, value: &str) -> bool {
    if ENV_LOOKUP_VALUE_RE.is_match(value) {
        return false;
    }
    if value == "***" || value == MASK || value.starts_with("«redacted") {
        return false;
    }
    if CONFIG_LITERAL_VALUES
        .iter()
        .any(|lit| value.eq_ignore_ascii_case(lit))
    {
        return false;
    }
    if !key_has_secret_keyword(key) {
        return false;
    }
    let password_key =
        has_word_bounded_keyword(key, &PASSWORD_KEY_RE) || has_password_keyword(key);
    if PATH_OR_VAR_VALUE_RE.is_match(value)
        && !password_key
        && (value.starts_with('$') || !value.split('/').any(looks_like_opaque_path_segment))
    {
        return false;
    }
    password_key
        || has_word_bounded_keyword(key, &STRONG_KEY_KEYWORD_RE)
        || is_glued_credential_env(key)
        || (is_qualified_key_name(key) && !CONFIG_PLACEHOLDER_VALUE_RE.is_match(value))
        || looks_like_opaque_credential(value)
}

fn should_redact_capture(caps: &regex::Captures<'_>) -> Option<(String, String)> {
    let key = caps.get(1)?.as_str();
    let colon = caps.get(2)?.as_str();
    let (typed_eq, value) = match (caps.get(3), caps.get(4), caps.get(5)) {
        (Some(eq), Some(val), _) => (Some(eq.as_str()), val.as_str()),
        (None, None, Some(val)) => (None, val.as_str()),
        _ => return None,
    };

    let quote = if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        &value[..1]
    } else {
        ""
    };
    let inner = if quote.is_empty() {
        value
    } else {
        &value[1..value.len() - 1]
    };

    if inner.is_empty()
        || DSN_PW_PLACEHOLDER_RE.is_match(inner)
        || (inner.starts_with("{{") && inner.ends_with("}}"))
    {
        return None;
    }
    if !key_has_secret_keyword(key) {
        return None;
    }
    let policy_key = if typed_eq.is_some() && !has_password_keyword(key) {
        "api_token"
    } else {
        key
    };
    if !should_redact_assignment(policy_key, inner) {
        return None;
    }

    let mut replacement = String::with_capacity(
        key.len()
            + colon.len()
            + typed_eq.map_or(0, str::len)
            + quote.len() * 2
            + MASK.len(),
    );
    replacement.push_str(key);
    replacement.push_str(colon);
    if let Some(eq) = typed_eq {
        replacement.push_str(eq);
    }
    replacement.push_str(quote);
    replacement.push_str(MASK);
    replacement.push_str(quote);
    Some((key.to_owned(), replacement))
}

/// Mask the value of each labelled field dump whose key names a secret; keep the rest verbatim.
/// Allocation-free when no labelled field dump needs redaction.
pub(crate) fn redact_labelled_fields_cow<'a>(out: &mut Cow<'a, str>) {
    if !out.contains(':') {
        return;
    }
    let mut replaced: Option<String> = None;
    let mut copied_until = 0usize;
    for caps in LABELLED_FIELD_RE.captures_iter(out) {
        let Some(full) = caps.get(0) else {
            continue;
        };
        let Some((_, replacement)) = should_redact_capture(&caps) else {
            continue;
        };
        let buf = replaced.get_or_insert_with(|| String::with_capacity(out.len()));
        buf.push_str(&out[copied_until..full.start()]);
        buf.push_str(&replacement);
        copied_until = full.end();
    }
    if let Some(mut buf) = replaced {
        buf.push_str(&out[copied_until..]);
        *out = Cow::Owned(buf);
    }
}

/// Returns `true` when `text` contains at least one redactable labelled field-dump secret.
pub(crate) fn has_labelled_field_secret(text: &str) -> bool {
    if !text.contains(':') {
        return false;
    }
    LABELLED_FIELD_RE
        .captures_iter(text)
        .any(|caps| should_redact_capture(&caps).is_some())
}

/// Mask the value of each labelled field dump whose key names a secret; keep the rest verbatim.
pub fn redact_labelled_fields(text: &str) -> String {
    let mut out = Cow::Borrowed(text);
    redact_labelled_fields_cow(&mut out);
    out.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redact::{scrub_for_export, secret};

    #[test]
    fn redacts_typed_and_untyped_labelled_field_dumps() {
        let cases = [
            (
                r"field password: CONCEALED = 'foo\'secret99'",
                "field password: CONCEALED = '<redacted>'",
            ),
            (
                r"field password: 'foo\'secret99'",
                "field password: '<redacted>'",
            ),
            (
                r#"field password: CONCEALED = "v""#,
                r#"field password: CONCEALED = "<redacted>""#,
            ),
            (
                r#"  db field api_key: STRING = "opaque-val-12345""#,
                r#"  db field api_key: STRING = "<redacted>""#,
            ),
            (
                r#"12| field client_key_data: CONCEALED = LS0tLS1CRUdJTi"#,
                r#"12| field client_key_data: CONCEALED = <redacted>"#,
            ),
            (
                r#"field signing_key: CONCEALED = "sign-secret-99""#,
                r#"field signing_key: CONCEALED = "<redacted>""#,
            ),
            (
                r#"field encryption_key: CONCEALED = "enc-secret-88""#,
                r#"field encryption_key: CONCEALED = "<redacted>""#,
            ),
            (
                r#"field master_key: CONCEALED = "master-secret-77""#,
                r#"field master_key: CONCEALED = "<redacted>""#,
            ),
            (
                r#"field hmac_key: CONCEALED = "hmac-secret-66""#,
                r#"field hmac_key: CONCEALED = "<redacted>""#,
            ),
            (
                r#"field client_key_data: "LS0tLS1CRUdJTi1LRVk=""#,
                r#"field client_key_data: "<redacted>""#,
            ),
            (
                r#"  7: db field dbpassword: 'hunter2!'"#,
                r#"  7: db field dbpassword: '<redacted>'"#,
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(redact_labelled_fields(input), expected, "input={input}");
            assert!(secret(input, false), "secret() missed: {input}");
            let exported = scrub_for_export(input, None);
            assert!(
                exported.contains("<redacted>"),
                "scrub_for_export missed: {input} -> {exported}"
            );
            assert!(
                !exported.contains("opaque-val-12345")
                    && !exported.contains("LS0tLS1CRUdJTi")
                    && !exported.contains("sign-secret-99")
                    && !exported.contains("enc-secret-88")
                    && !exported.contains("master-secret-77")
                    && !exported.contains("hmac-secret-66")
                    && !exported.contains("hunter2!"),
                "scrub_for_export leaked raw value: {input} -> {exported}"
            );
        }
    }

    #[test]
    fn scrub_for_export_does_not_leak_value_of_typed_password_dump() {
        let input = r#"field password: CONCEALED = "super-secret-dump-val""#;
        let exported = scrub_for_export(input, None);
        assert!(
            !exported.contains("super-secret-dump-val"),
            "leaked typed dump value: {exported}"
        );
        assert!(exported.contains("<redacted>"));
    }

    #[test]
    fn skips_placeholders_templates_booleans_and_non_secret_prose_words() {
        for benign in [
            r#"field password: CONCEALED = "<password>""#,
            r#"field password: CONCEALED = "${DB_PASSWORD}""#,
            r#"field master_key: CONCEALED = "{{ .Values.masterKey }}""#,
            r#"field password: CONCEALED = """#,
            r#"field token: CONCEALED = true"#,
            r#"field api_key: STRING = os.getenv('API_KEY')"#,
            r#"field secretary: STRING = "Jane""#,
            r#"field tokenizer: STRING = "cl100k_base""#,
            r#"field auth_sock: STRING = "/run/user/1000/ssh.sock""#,
            r#"field username: STRING = "alice""#,
        ] {
            assert_eq!(
                redact_labelled_fields(benign),
                benign,
                "false positive on: {benign}"
            );
        }
    }
}
