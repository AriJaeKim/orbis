//! Canonical credential detection shared by the CLI provider registry and the
//! daemon's loopback read API. One denylist, one raw-secret pattern set.
use regex::Regex;
use std::sync::LazyLock;

/// Replacement for a string value that carries credential material.
pub const REDACTED: &str = "<redacted>";

fn patterns(sources: &[&str]) -> Vec<Regex> {
    sources.iter().map(|re| Regex::new(re).unwrap()).collect()
}

/// Issuer prefixes, JWTs and PEM private keys: a credential wherever they appear.
static TOKEN_SHAPES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"(?:^|[^A-Za-z0-9_])sk-(?:ant-|proj-|or-v1-|svcacct-|admin-)?[A-Za-z0-9_-]{12,}",
        r"(?:^|[^A-Za-z0-9_])AIza[0-9A-Za-z_-]{16,}",
        r"(?:^|[^A-Za-z0-9_])GOCSPX-[A-Za-z0-9_-]{16,}",
        r"(?:^|[^A-Za-z0-9_])(?:AKIA|ASIA)[0-9A-Z]{16}(?:$|[^A-Za-z0-9_])",
        r"(?:^|[^A-Za-z0-9_])(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
        r"(?:^|[^A-Za-z0-9_])xox[abprs]-[A-Za-z0-9-]{10,}",
        r"(?:^|[^A-Za-z0-9_])(?:(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{12,}|whsec_[A-Za-z0-9]{16,})",
        r"(?:^|[^A-Za-z0-9_])(?:hf_[A-Za-z0-9]{16,}|gsk_[A-Za-z0-9]{16,}|pplx-[A-Za-z0-9]{16,}|xai-[A-Za-z0-9]{16,}|r8_[A-Za-z0-9]{16,}|csk-[A-Za-z0-9]{16,})",
        r"(?:^|[^A-Za-z0-9_])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}",
        &["-----BEGIN ", "[A-Z0-9 ]*PRIVATE ", "KEY-----"].concat(),
    ])
});

/// `NAME=value` and `key=value` assignments.
static ASSIGNMENTS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"(?:^|[^A-Za-z0-9_])[A-Z][A-Z0-9_]{1,127}=\S+",
        r"(?i)(?:^|[^A-Za-z0-9])(?:(?:api[_-]?)?key|secret(?:[_-]?key)?|token|password|passwd|private[_-]?key|authorization)[ \t]*=[ \t]*\S+",
    ])
});

/// An assignment whose own name says it is a credential, as in a connection string or
/// query. Unlike [`ASSIGNMENTS`] it leaves build flags such as `-DCMAKE_BUILD_TYPE=x`.
static SECRET_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        // Unambiguous words also match inside names such as `trustStorePassword`.
        r"(?i)(?:(?:password|passwd|secret|token|(?:api|access|account|private|secret)[_-]?key)",
        r"|(?:^|[^A-Za-z0-9])(?:key|pass|authorization|bearer|cookie)",
        // SQL connection strings; a bare `PWD=` is the working directory.
        r"|;[ \t]*pwd)[ \t]*=[ \t]*\S",
    ))
    .unwrap()
});

// Explicit authorization schemes can carry even very short opaque values.
// Outside a header, "basic" is also ordinary prose and needs credential evidence.
static AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:authorization[ \t]*:[ \t]*(?:",
        r"(?P<scheme>(?:bearer|basic|token|negotiate)[ \t]+\S+|digest[ \t]+[^\r\n]+)",
        r"|(?P<header>[a-z0-9._~+/=-]+))",
        r"|bearer\s+(?P<bearer>[a-z0-9._~+/=-]+)|basic\s+(?P<basic>\\+[\x22'][a-z0-9._~+/=-]+\\+[\x22']|\x22[a-z0-9._~+/=-]+[ \t]*\x22|'[a-z0-9._~+/=-]+[ \t]*'|[a-z0-9._~+/=-]+))",
    ))
    .unwrap()
});

// Prefix-only shapes, applied when a field must hold an env-var name, not a value.
static ENV_FIELD_SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"^(?:sk|rk)[-_][A-Za-z0-9_-]{3,}",
        r"^AIza[0-9A-Za-z_-]{4,}",
        r"^GOCSPX-[A-Za-z0-9_-]{4,}",
        r"^(?:gh[pousr]_|github_pat_)[A-Za-z0-9_]{4,}",
        r"^xox[abprs]-[A-Za-z0-9-]{4,}",
        r"^(?:hf_|gsk_|r8_|whsec_)[A-Za-z0-9_-]{4,}",
        r"^(?:pplx-|xai-|csk-)[A-Za-z0-9_-]{4,}",
        r"^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
    ]
    .iter()
    .map(|re| Regex::new(re).unwrap())
    .collect()
});

// `scheme://userinfo@` with any userinfo (a token as user name counts).
static URL_USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://)[^\s/?#@]+@").unwrap());

/// Exact field names (after [`normalize_field`]) that hold credentials.
const FORBIDDEN_FIELDS: [&str; 14] = [
    "key",
    "apikey",
    "secret",
    "token",
    "password",
    "passwd",
    "privatekey",
    "credential",
    "credentials",
    "authorization",
    "headers",
    "cookie",
    "cookies",
    "bearer",
];
/// Normalized suffixes that mark a credential field, e.g. `x-api-key`,
/// `accessToken`, `clientSecret`, `proxy_authorization`, `set-cookie`.
const FORBIDDEN_SUFFIXES: [&str; 10] = [
    "apikey",
    "token",
    "secret",
    "secretkey",
    "password",
    "passwd",
    "privatekey",
    "credentials",
    "authorization",
    "cookie",
];

/// ASCII-lowercase alphanumerics only, so `x-api-key`, `X_API_KEY` and `xApiKey`
/// all normalize to `xapikey`.
fn normalize_field(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// True when an object key names credential material in any casing or separator
/// style. `api_key_env` and `api_key_present` are not credential fields.
pub fn is_forbidden_secret_field(key: &str) -> bool {
    let norm = normalize_field(key);
    FORBIDDEN_FIELDS.contains(&norm.as_str())
        || FORBIDDEN_SUFFIXES.iter().any(|s| norm.ends_with(s))
}

// Damaged padding, truncated tokens and non-UTF8 passwords still need masking.
pub(crate) fn auth_prose(basic: bool, token: &str) -> bool {
    use base64::{
        Engine as _,
        engine::{GeneralPurpose, GeneralPurposeConfig},
    };
    let word = token.trim_end_matches('.');
    if !basic {
        return matches!(
            word.to_ascii_lowercase().as_str(),
            "token" | "tokens" | "auth" | "authentication" | "credentials"
        );
    }
    // Escaped or unfinished quotes remain suspect.
    let word = if let Some(quote) = word.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let Some(inner) = word[1..].strip_suffix(quote) else {
            return false;
        };
        if inner.contains('\\') {
            return false;
        }
        inner
    } else {
        word
    };
    let non_base64 = |c: char| !c.is_ascii_alphanumeric() && !"+/=_-".contains(c);
    let candidate = word;
    let word = word
        .trim_start_matches(['.', '~', '\\', '"', '\''])
        .split(non_base64)
        .next()
        .unwrap_or_default();
    if word.ends_with('=') {
        return false;
    }
    // Decode bytes, including Latin-1 and incomplete trailing bits. Preserve
    // established short user:pass forms even below the heuristic length floor.
    const DECODER: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
    );
    let decodes_credentials = |word: &str| {
        let mut encoded = word
            .trim_end_matches('=')
            .replace('-', "+")
            .replace('_', "/");
        // A dangling sextet supplies no complete byte after truncation.
        if encoded.len() > 1 && encoded.len() % 4 == 1 {
            encoded.pop();
        }
        encoded.extend(std::iter::repeat_n('=', (4 - encoded.len() % 4) % 4));
        if let Ok(bytes) = DECODER.decode(encoded)
            && let Some(i) = bytes.iter().position(|&b| b == b':')
        {
            let valid = if i == 0 {
                bytes.len() > 1 && bytes[1..].iter().all(|b| (0x20..=0x7e).contains(b))
            } else {
                !bytes[..i].iter().any(u8::is_ascii_control)
            };
            return valid;
        }
        false
    };
    let stripped = candidate.trim_start_matches(['.', '~', '\\', '"', '\'', '=', '-', '_']);
    if decodes_credentials(word)
        || (stripped.len() < candidate.len()
            && decodes_credentials(stripped.split(non_base64).next().unwrap_or_default()))
    {
        return false;
    }
    let slash_words = word.split('/').all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_alphabetic())
            && part.bytes().skip(1).all(|b| b.is_ascii_lowercase())
    });
    word.len() < 12
        || !(word.contains('+')
            || word.contains('/') && !slash_words
            || word.bytes().any(|b| b.is_ascii_digit())
                && word.bytes().any(|b| b.is_ascii_alphabetic()))
}

fn auth_credentials(value: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut offset = 0;
    std::iter::from_fn(move || {
        while let Some(caps) = AUTH.captures_at(value, offset) {
            let token = caps.iter().skip(1).flatten().next().unwrap();
            let text = token.as_str();
            let credential = if caps.name("basic").is_some() || caps.name("bearer").is_some() {
                !auth_prose(caps.name("basic").is_some(), text)
            } else {
                // A heading such as "Authorization: require review" is not a header.
                caps.name("scheme").is_some()
                    || value[token.end()..]
                        .lines()
                        .next()
                        .is_none_or(|s| s.trim().is_empty())
                    || text.len() >= 16
                    || text.bytes().any(|b| !b.is_ascii_alphabetic())
            };
            if credential {
                offset = token.end();
                return Some(caps.get(0).unwrap().range());
            }
            // A rejected token may itself introduce the next credential.
            offset = token.start();
        }
        None
    })
}

/// Preserve instructions around embedded HTTP credentials. Other secret shapes
/// still use the conservative whole-value redaction policy.
pub fn redact_rule(value: &str) -> String {
    let mut out = String::new();
    let mut start = 0;
    for range in auth_credentials(value) {
        out.push_str(&value[start..range.start]);
        out.push_str(REDACTED);
        start = range.end;
    }
    out.push_str(&value[start..]);
    redact_string(&out)
}

/// True when `value` contains a known token shape, a bearer/basic credential, a
/// PEM private key, or a `NAME=value` / `key=value` assignment. `strict_env_field`
/// also rejects any `=` and short token prefixes, for fields that must hold an
/// environment variable name.
pub fn looks_like_raw_secret(value: &str, strict_env_field: bool) -> bool {
    if TOKEN_SHAPES
        .iter()
        .chain(ASSIGNMENTS.iter())
        .any(|r| r.is_match(value))
    {
        return true;
    }
    if auth_credentials(value).next().is_some() {
        return true;
    }
    if strict_env_field {
        let trimmed = value.trim();
        return trimmed.contains('=') || ENV_FIELD_SECRETS.iter().any(|r| r.is_match(trimmed));
    }
    false
}

/// True when an environment variable's value carries a credential: a known token shape, an
/// authorization header, URL userinfo, or an assignment to a secret-named key. Ordinary
/// `NAME=value` flags do not count, since build and runtime options are full of them.
pub fn env_value_has_secret(value: &str) -> bool {
    TOKEN_SHAPES.iter().any(|r| r.is_match(value))
        || SECRET_ASSIGNMENT.is_match(value)
        || auth_credentials(value).next().is_some()
        || has_url_credentials(value)
}

/// True when `value` contains a URL with userinfo (`scheme://user:pass@host`).
pub fn has_url_credentials(value: &str) -> bool {
    URL_USERINFO.is_match(value)
}

/// Replace URL userinfo with [`REDACTED`], keeping scheme and host.
pub fn strip_url_credentials(value: &str) -> String {
    URL_USERINFO
        .replace_all(value, format!("${{1}}{REDACTED}@").as_str())
        .into_owned()
}

/// Redact a string value for serving: raw secrets become [`REDACTED`], URL
/// credentials lose their userinfo, and anything else is returned unchanged.
pub fn redact_string(value: &str) -> String {
    if looks_like_raw_secret(value, false) {
        REDACTED.to_owned()
    } else if has_url_credentials(value) {
        strip_url_credentials(value)
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_values_are_judged_by_credentials_not_by_assignments() {
        for benign in [
            "-DFOO=1",
            "-DCMAKE_BUILD_TYPE=Release",
            "-DAPP_ENV=prod",
            "FOO=bar",
            "https://host/v1?API_VERSION=2024-02-01",
            "--max_tokens=4096 -DMONKEY=1 -DBYPASS=1",
            "PWD=/srv/app",
        ] {
            assert!(!env_value_has_secret(benign), "{benign}");
        }
        let token = format!("{}{}", "ghp_", "a".repeat(36));
        let jwt = format!("{}.{}.sig", "eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMjM0In0");
        let pem = ["-----BEGIN RSA PRIVATE ", "KEY-----"].concat();
        for secret in [
            token.as_str(),
            &jwt,
            &pem,
            "Authorization: Bearer abc123",
            "postgres://u:p@host/db",
            "https://host/v1?api_key=abc",
            "https://host/v1?key=abc",
            "-DAPI_KEY=abc",
            "-Djavax.net.ssl.trustStorePassword=changeit",
            "Server=db;Uid=app;Pwd=hunter2",
            "AccountName=a;AccountKey=abc==",
            "user=me pass=hunter2",
            "session cookie=abc",
        ] {
            assert!(env_value_has_secret(secret), "{secret}");
        }
    }

    #[test]
    fn forbidden_fields_cover_separators_and_case() {
        for key in [
            "api_key",
            "API-KEY",
            "apiKey",
            "x-api-key",
            "X_Api_Key",
            "accessToken",
            "access_token",
            "refresh-token",
            "clientSecret",
            "client_secret",
            "headers",
            "Headers",
            "Authorization",
            "proxy-authorization",
            "set-cookie",
            "github_token",
            "private_key",
            "privateKey",
            "password",
            "db_password",
            "credentials",
            "token",
            "key",
            "secret",
            "bearer",
        ] {
            assert!(is_forbidden_secret_field(key), "{key}");
        }
        for key in [
            "api_key_env",
            "api_key_present",
            "base_url",
            "display_name",
            "models",
            "max_tokens",
            "weekly_pct",
            "keep",
            "enabled",
            "auth_mode",
        ] {
            assert!(!is_forbidden_secret_field(key), "{key}");
        }
    }

    #[test]
    fn basic_prose_survives_credential_redaction() {
        for rule in [
            "Run basic checks before merging",
            "Use basic JavaScript examples",
            "Use basic authentication",
            "Run basic validation",
        ] {
            assert_eq!(redact_string(rule), rule);
        }
        for credential in [
            "Basic Og==",   // : alone
            "Basic dToK",   // u: followed by a newline
            "Basic dTr/",   // invalid UTF-8
            "Basic dTpw==", // invalid padding
            "Basic OnB3",   // :pw
            "Basic dXM6",   // us:
            "Basic OnA",    // :p without padding
            "Basic dTo",    // u: without padding
            "Use Authorization: Bearer exampleCredential123",
            "Use Authorization: Basic dXNlcjpwYXNz",
            "Use Bearer exampleCredential123",
            "Use Authorization: Basic example",
            "Use Basic dTpw",
            "Use Basic Basic dTpw",
            "Use Basic dTpwYQ",
            "Use Basic w7w6cA==", // UTF-8 username
            "Use Basic dXNlcjpwYXNz",
            "Use Basic dTpwYQ==",
            "Use Basic dXNlcjpwYXNzd29yZA==",
        ] {
            assert_eq!(redact_string(credential), REDACTED);
        }
    }

    #[test]
    fn rule_prose_and_embedded_credentials() {
        for rule in [
            "Never log bearer tokens",
            "use bearer token... here",
            "Use bearer authentication.",
            "Authorization: require review",
            "Authorization: always ask first",
            "> Authorization: <redacted>",
        ] {
            assert_eq!(redact_string(rule), rule);
            assert_eq!(redact_rule(rule), rule);
        }
        assert_eq!(
            redact_rule("Replace Basic OnB3 and Authorization: Bearer abc before logging"),
            "Replace <redacted> and <redacted> before logging"
        );
        assert_eq!(
            redact_rule("Use Basic dXM6 carefully"),
            "Use <redacted> carefully"
        );
        assert_eq!(redact_rule("Authorization: Bearer tokens"), REDACTED);
        assert_eq!(redact_rule("Authorization: Digest a=123, b=456"), REDACTED);
    }

    #[test]
    fn raw_secret_and_url_credentials_are_detected() {
        let sk = ["sk", "-ant-", "abcdefghijklmnop"].concat();
        assert!(looks_like_raw_secret(&sk, false));
        assert!(looks_like_raw_secret("Bearer abc", false));
        assert!(looks_like_raw_secret("OPENAI_API_KEY=abc", false));
        assert!(!looks_like_raw_secret("weekly over even pace", false));
        assert!(looks_like_raw_secret("sk-x1y", true));
        assert!(!looks_like_raw_secret("OPENAI_API_KEY", true));

        assert!(has_url_credentials("https://user:pass@host.example/x"));
        assert!(has_url_credentials("see redis://tok@127.0.0.1:6379"));
        assert!(!has_url_credentials("https://host.example/a@b"));
        assert!(!has_url_credentials("ops@example.com"));
        assert_eq!(
            strip_url_credentials("https://user:pass@host.example/x"),
            "https://<redacted>@host.example/x"
        );
        assert_eq!(redact_string(&sk), REDACTED);
        assert_eq!(redact_string("plain"), "plain");
    }
}
