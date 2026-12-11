#![forbid(unsafe_code)]

use regex::{Regex, RegexBuilder};
use std::borrow::Cow;
use std::sync::LazyLock;

const SIG_AT: u16 = 1 << 0;
const SIG_COLON: u16 = 1 << 1;
const SIG_EQUALS: u16 = 1 << 2;
const SIG_DOT: u16 = 1 << 3;
const SIG_SLASH: u16 = 1 << 4;
const SIG_BACKSLASH: u16 = 1 << 5;
const SIG_HYPHEN: u16 = 1 << 6;
const SIG_UNDERSCORE: u16 = 1 << 7;
const SIG_UPPER_A: u16 = 1 << 8;
const SIG_NON_ASCII: u16 = 1 << 9;
const SIG_ASCII_B: u16 = 1 << 10;

const SIG_KV_SEP: u16 = SIG_COLON | SIG_EQUALS;
const SIG_PATH_SEP: u16 = SIG_SLASH | SIG_BACKSLASH;
const SIG_URL_USERINFO: u16 = SIG_AT | SIG_COLON | SIG_SLASH;
const SIG_EMAIL: u16 = SIG_AT | SIG_DOT;
const SIG_TOKEN_ANY: u16 = SIG_HYPHEN | SIG_UNDERSCORE | SIG_DOT | SIG_UPPER_A;

const ASCII_MAX_BYTE: usize = 0x7F;
const BYTE_TABLE_LEN: usize = 256;

/// Minimum length of any string that can match [`TOKEN`] (`sk-` + 12 chars = 15).
const TOKEN_MIN_LEN: usize = 15;
/// Minimum explicit home path length scrubbed by [`scrub_for_export`].
const MIN_HOME_LEN: usize = 4;

const PEM_BEGIN_MARKER: &str = "-----BEGIN ";
const URL_SCHEME_MARKER: &str = "://";
const UNIX_HOME_MARKER: &str = "/home/";
const UNIX_USERS_MARKER: &str = "/Users/";

const HEADER_KEY_MARKERS: &[&[u8]] = &[b"authorization", b"x-api-key", b"cookie"];
const AUTH_SCHEME_MARKERS: &[&[u8]] = &[b"bearer", b"basic"];
const CREDENTIAL_KEY_MARKERS: &[&[u8]] = &[b"key", b"pass", b"secret", b"token"];
const SESSION_KEY_MARKER: &[u8] = b"session";
const WIN_HOME_MARKER: &[u8] = b"users";

const TOKEN_HYPHEN_MARKERS: &[&str] = &["sk-", "GOCSPX-", "xox", "pplx-", "xai-", "csk-"];
const TOKEN_UNDERSCORE_MARKERS: &[&str] = &[
    "gh",
    "github_pat_",
    "sk_",
    "rk_",
    "whsec_",
    "hf_",
    "gsk_",
    "r8_",
];
const TOKEN_UPPER_A_MARKERS: &[&str] = &["AIza", "AKIA", "ASIA"];
const TOKEN_JWT_MARKER: &str = ".eyJ";

const SIGNAL_TABLE: [u16; BYTE_TABLE_LEN] = {
    let mut table = [0u16; BYTE_TABLE_LEN];
    table[b'@' as usize] = SIG_AT;
    table[b':' as usize] = SIG_COLON;
    table[b'=' as usize] = SIG_EQUALS;
    table[b'.' as usize] = SIG_DOT;
    table[b'/' as usize] = SIG_SLASH;
    table[b'\\' as usize] = SIG_BACKSLASH;
    table[b'-' as usize] = SIG_HYPHEN;
    table[b'_' as usize] = SIG_UNDERSCORE;
    table[b'A' as usize] = SIG_UPPER_A;
    table[b'b' as usize] = SIG_ASCII_B;
    table[b'B' as usize] = SIG_ASCII_B;
    let mut b = ASCII_MAX_BYTE + 1;
    while b < BYTE_TABLE_LEN {
        table[b] = SIG_NON_ASCII;
        b += 1;
    }
    table
};

fn scan_signals(bytes: &[u8]) -> u16 {
    let mut mask = 0u16;
    for &b in bytes {
        mask |= SIGNAL_TABLE[b as usize];
    }
    mask
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let Some((&first, rest)) = needle_lower.split_first() else {
        return true;
    };
    if haystack.len() < needle_lower.len() {
        return false;
    }
    let first_upper = first.to_ascii_uppercase();
    let end = haystack.len() - rest.len();
    let mut idx = 0;
    while idx < end {
        let b = haystack[idx];
        if (b == first || b == first_upper)
            && haystack[idx + 1..idx + needle_lower.len()].eq_ignore_ascii_case(rest)
        {
            return true;
        }
        idx += 1;
    }
    false
}

fn contains_any_ascii_ci(haystack: &[u8], needles_lower: &[&[u8]]) -> bool {
    needles_lower
        .iter()
        .any(|needle| contains_ascii_ci(haystack, needle))
}

fn may_contain_token(text: &str, sig: u16) -> bool {
    if text.len() < TOKEN_MIN_LEN || (sig & SIG_TOKEN_ANY) == 0 {
        return false;
    }
    if (sig & SIG_HYPHEN) != 0 && TOKEN_HYPHEN_MARKERS.iter().any(|m| text.contains(m)) {
        return true;
    }
    if (sig & SIG_UNDERSCORE) != 0 && TOKEN_UNDERSCORE_MARKERS.iter().any(|m| text.contains(m)) {
        return true;
    }
    if (sig & SIG_UPPER_A) != 0 && TOKEN_UPPER_A_MARKERS.iter().any(|m| text.contains(m)) {
        return true;
    }
    (sig & SIG_DOT) != 0 && text.contains(TOKEN_JWT_MARKER)
}

fn may_match_secret_assign(text: &str, sig: u16) -> bool {
    if (sig & SIG_EQUALS) != 0 {
        return true;
    }
    if (sig & SIG_HYPHEN) != 0 && text.contains(PEM_BEGIN_MARKER) {
        return true;
    }
    if (sig & SIG_ASCII_B) != 0 {
        if (sig & SIG_NON_ASCII) != 0 {
            return true;
        }
        if text
            .trim_start()
            .as_bytes()
            .first()
            .is_some_and(|&b| b == b'b' || b == b'B')
        {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy)]
enum RuleGate {
    Pem,
    UrlUserinfo,
    HeaderKv,
    AuthScheme,
    CredentialKv,
    SessionKv,
    Email,
}

impl RuleGate {
    /// Sound pre-gate: returns `false` only when the corresponding regex is
    /// guaranteed not to match `text`. Non-ASCII text conservatively bypasses
    /// ASCII case-insensitive keyword checks to preserve Unicode `(?i)` folding.
    fn may_match(self, text: &str, sig: u16) -> bool {
        match self {
            Self::Pem => (sig & SIG_HYPHEN) != 0 && text.contains(PEM_BEGIN_MARKER),
            Self::UrlUserinfo => {
                (sig & SIG_URL_USERINFO) == SIG_URL_USERINFO && text.contains(URL_SCHEME_MARKER)
            }
            Self::HeaderKv => {
                (sig & SIG_KV_SEP) != 0
                    && ((sig & SIG_NON_ASCII) != 0
                        || contains_any_ascii_ci(text.as_bytes(), HEADER_KEY_MARKERS))
            }
            Self::AuthScheme => {
                (sig & SIG_ASCII_B) != 0
                    && ((sig & SIG_NON_ASCII) != 0
                        || contains_any_ascii_ci(text.as_bytes(), AUTH_SCHEME_MARKERS))
            }
            Self::CredentialKv => {
                (sig & SIG_KV_SEP) != 0
                    && ((sig & SIG_NON_ASCII) != 0
                        || contains_any_ascii_ci(text.as_bytes(), CREDENTIAL_KEY_MARKERS))
            }
            Self::SessionKv => {
                (sig & SIG_KV_SEP) != 0
                    && ((sig & SIG_NON_ASCII) != 0
                        || contains_ascii_ci(text.as_bytes(), SESSION_KEY_MARKER))
            }
            Self::Email => (sig & SIG_EMAIL) == SIG_EMAIL,
        }
    }
}

fn may_match_win_home(text: &str, sig: u16) -> bool {
    (sig & SIG_COLON) != 0
        && (sig & SIG_PATH_SEP) != 0
        && ((sig & SIG_NON_ASCII) != 0 || contains_ascii_ci(text.as_bytes(), WIN_HOME_MARKER))
}

fn may_match_unix_home(text: &str, sig: u16) -> bool {
    (sig & SIG_SLASH) != 0
        && (text.contains(UNIX_HOME_MARKER) || text.contains(UNIX_USERS_MARKER))
}

// Also applied at registry ingestion, before constructing any error containing a key.
// `(?-u:\b)` is an ASCII word boundary: Unicode `\b` finds no boundary between CJK or accented
// letters and a token glued to them (`密钥是sk-...`), which let such tokens through unredacted.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"sk-ant-[A-Za-z0-9_-]{8,}|(?-u:\b)sk-[A-Za-z0-9_-]{12,}|(?-u:\b)(?:AIza|GOCSPX-)[A-Za-z0-9_-]{16,}|",
    r"(?-u:\b)(?:AKIA|ASIA)[0-9A-Z]{16}(?-u:\b)|(?-u:\b)(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})|",
    r"(?-u:\b)xox[abprs]-[A-Za-z0-9-]{10,}|(?-u:\b)(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{12,}|",
    r"(?-u:\b)(?:whsec_|hf_|gsk_|pplx-|xai-|r8_|csk-)[A-Za-z0-9_-]{16,}|",
    r"(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]+)?"
)).unwrap()
});
static SECRET_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|[^A-Za-z0-9_])[A-Z][A-Z0-9_]{1,127}=\S+|",
        // Same credential-key shapes as the export rule below: camelCase and compound prefixes
        // (`clientSecret`, `dbPassword`, `myApiKey`), with format characters around `=`.
        r"(?:^|[^A-Za-z0-9])(?i:key|authorization|[a-z0-9_-]*(?:api[_-]?key|private[_-]?key|",
        r"password|passwd|secret(?:[_-]?(?:access[_-]?)?key)?|token))[ \t\p{Cf}]*=[ \t\p{Cf}]*\S+|",
        concat!(
            r"(?i:^\s*(?:bearer|basic)\s+\S+)|-----BEGIN [A-Z0-9 ]*PRIVATE ",
            "KEY(?: BLOCK)?-----",
        ),
    ))
    .unwrap()
});
static SHORT_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:sk|rk)[-_][A-Za-z0-9_-]{3,}|(?:AIza|GOCSPX-|gh[pousr]_|github_pat_|xox[abprs]-|hf_|gsk_|r8_|whsec_|pplx-|xai-|csk-)[A-Za-z0-9_-]{4,}|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)").unwrap()
});
pub(crate) fn secret(s: &str, strict: bool) -> bool {
    let sig = scan_signals(s.as_bytes());
    (may_contain_token(s, sig) && TOKEN.is_match(s))
        || (may_match_secret_assign(s, sig) && SECRET_ASSIGN.is_match(s))
        || strict && ((sig & SIG_EQUALS) != 0 || SHORT_KEY.is_match(s.trim()))
}

static RULES: LazyLock<[(RuleGate, Regex, &str); 7]> = LazyLock::new(|| {
    [
    // PEM and PGP (`... PRIVATE KEY BLOCK-----`) private keys.
    (RuleGate::Pem, concat!(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE ", "KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE ", r"KEY(?: BLOCK)?-----|\z)"), "<redacted>"),
    // URL userinfo for any host, including single-label, Tailnet and IP hosts the email rule misses.
    // Up to the last `@` before the path, so a raw `@` in the password cannot split it.
    (RuleGate::UrlUserinfo, r"(?i)(?-u:\b)([a-z][a-z0-9+.-]*://)(?:[^\s/?#@]*@)+", "${1}<redacted>@"),
    (RuleGate::HeaderKv, r#"(?i)(?-u:\b)((?:proxy-)?authorization|x-api-key|cookie|set-cookie)((?:\\*["'])?[\s\p{Cf}]*[:=][\s\p{Cf}]*)[^\r\n]+"#, "${1}${2}<redacted>"),
    (RuleGate::AuthScheme, r"(?i)(?-u:\b)(Bearer|Basic)[\s\p{Cf}]+[A-Za-z0-9._~+/=-]+", "${1} <redacted>"),
    // Any key ending in a credential word (`db_password`, `accessToken`, `PGPASSWORD`), quoted,
    // backslash-escaped (JSON inside a string) or bare, with format characters around `:`/`=`.
    (RuleGate::CredentialKv, r#"(?im)(?-u:\b)([a-z0-9_-]*(?:api[_-]?key|private[_-]?key|password|passwd|secret(?:[_-]?(?:access[_-]?)?key)?|token)(?:\\*["'])?[\s\p{Cf}]*[:=][\s\p{Cf}]*)(?:"(?:\\[^\r\n]|[^"\\\r\n])*(?:"|\r?$)|'(?:\\[^\r\n]|[^'\\\r\n])*(?:'|\r?$)|\\+"(?:[^"\r\n]|"[^,}\]\s])*"?|[^\s"',;&]+)"#, "${1}<redacted>"),
    (RuleGate::SessionKv, r#"(?i)(?-u:\b)(session[_-]?(?:id|key)?["']?\s*[:=]\s*)["']?[A-Za-z0-9._-]+["']?"#, "${1}<session>"),
    (RuleGate::Email, r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}", "<email>"),
].map(|(gate, re, to)| (gate, Regex::new(re).unwrap(), to))
});

static WIN_HOME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?-u:\b)[A-Z]:[\\/]+Users[\\/]+[^\\/\r\n"'<>|:*?]+"#).unwrap()
});
static UNIX_HOME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(^|[^\w.%~/-])(?:((?i:file):///)|/)(?:mnt/[A-Za-z]/)?(?:home|Users)/[^/\s"':]+"#)
        .unwrap()
});

fn apply_regex<'a>(out: &mut Cow<'a, str>, re: &Regex, replacement: &str) {
    if let Cow::Owned(replaced) = re.replace_all(out, replacement) {
        *out = Cow::Owned(replaced);
    }
}

pub fn scrub_for_export_cow<'a>(text: &'a str, home: Option<&str>) -> Cow<'a, str> {
    let sig = scan_signals(text.as_bytes());
    let mut out = Cow::Borrowed(text);
    for (gate, rule, replacement) in RULES.iter() {
        if gate.may_match(&out, sig) {
            apply_regex(&mut out, rule, replacement);
        }
    }
    if may_contain_token(&out, sig) {
        apply_regex(&mut out, &TOKEN, "<redacted>");
    }
    if let Some(h) = home
        .map(|s| s.trim_end_matches(['\\', '/']))
        .filter(|h| h.len() >= MIN_HOME_LEN)
    {
        let needs_sep = h.contains(['\\', '/']);
        if !needs_sep || (sig & SIG_PATH_SEP) != 0 {
            let parts = h.split(['\\', '/']).map(regex::escape).collect::<Vec<_>>();
            if let Ok(re) = RegexBuilder::new(&parts.join(r"[\\/]+"))
                .case_insensitive(true)
                .build()
            {
                apply_regex(&mut out, &re, "%USERPROFILE%");
            }
        }
    }
    if may_match_win_home(&out, sig) {
        apply_regex(&mut out, &WIN_HOME, "%USERPROFILE%");
    }
    if may_match_unix_home(&out, sig) {
        apply_regex(&mut out, &UNIX_HOME, "$1$2~");
    }
    out
}

pub fn scrub_for_export(text: &str, home: Option<&str>) -> String {
    scrub_for_export_cow(text, home).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub_unfiltered(text: &str, home: Option<&str>) -> String {
        let mut out = text.to_owned();
        for (_, rule, replacement) in RULES.iter() {
            out = rule.replace_all(&out, *replacement).into_owned();
        }
        out = TOKEN.replace_all(&out, "<redacted>").into_owned();
        if let Some(h) = home
            .map(|s| s.trim_end_matches(['\\', '/']))
            .filter(|h| h.len() >= MIN_HOME_LEN)
        {
            let parts = h.split(['\\', '/']).map(regex::escape).collect::<Vec<_>>();
            if let Ok(re) = RegexBuilder::new(&parts.join(r"[\\/]+"))
                .case_insensitive(true)
                .build()
            {
                out = re.replace_all(&out, "%USERPROFILE%").into_owned();
            }
        }
        out = WIN_HOME.replace_all(&out, "%USERPROFILE%").into_owned();
        UNIX_HOME.replace_all(&out, "$1$2~").into_owned()
    }

    /// [regression] `secret()` lagged the export rules: camelCase and compound credential keys,
    /// format characters around `=`, and PGP `PRIVATE KEY BLOCK` armor were not flagged.
    #[test]
    fn secret_matches_export_rule_key_shapes() {
        let opaque = "Opaq9ue7Val5ue3X";
        for key in [
            "clientSecret",
            "dbPassword",
            "myApiKey",
            "awsSecretAccessKey",
            "signingPrivateKey",
            "refreshToken",
            "x-api-key",
            "db_passwd",
            "password",
            "key",
            "authorization",
        ] {
            for sep in ["=", " = ", "\u{200B}=\u{FEFF}", "\u{2060}="] {
                let s = format!("{key}{sep}{opaque}");
                assert!(secret(&s, false), "not flagged: {s:?}");
            }
        }
        let pgp = concat!("-----BEGIN PGP PRIVATE ", "KEY BLOCK-----");
        assert!(secret(pgp, false));
        assert!(secret(&format!("note\n{pgp}\nlQOYBGXyz0123"), false));
    }

    #[test]
    fn secret_keeps_ordinary_values() {
        for s in [
            "gpt-4o-mini",
            "https://api.example.com/v1",
            "My Provider",
            "monkey=banana",
            "keyboard layout",
            "tokens used: 12",
        ] {
            assert!(!secret(s, false), "false positive: {s:?}");
        }
    }

    #[test]
    fn clean_strings_bypass_regex_gates_and_preserve_text() {
        for clean in [
            "gpt-4o-mini",
            "My Provider",
            "2026-12-09T23:00:00Z status ok",
            "https://api.example.com/v1/models",
            "tokens used: 12",
            "RUST_LOG=debug PATH_SEP=; max_count: 4096",
        ] {
            let sig = scan_signals(clean.as_bytes());
            assert!(!RuleGate::Pem.may_match(clean, sig), "pem: {clean}");
            assert!(
                !RuleGate::UrlUserinfo.may_match(clean, sig),
                "userinfo: {clean}"
            );
            assert!(!RuleGate::Email.may_match(clean, sig), "email: {clean}");
            assert!(!may_contain_token(clean, sig), "token: {clean}");
            assert!(!may_match_win_home(clean, sig), "win_home: {clean}");
            assert!(!may_match_unix_home(clean, sig), "unix_home: {clean}");
            assert_eq!(scrub_for_export(clean, None), clean);
        }
    }

    #[test]
    fn pregate_matches_unfiltered_scrub_across_all_rule_families() {
        let opaque = "Opaq9ue7Val5ue3X";
        let custom_home = ["/srv/", "CanaryHome"].concat();
        let cases = [
            "plain text with no secrets".to_owned(),
            ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat(),
            ["github_", "pat_11ABCDEFG0123456789_abcdefghij"].concat(),
            ["ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8"].concat(),
            ["eyJ", "hbGciOiJIUzI1NiJ9.eyJ", "zdWIiOiIxMjM0NTY3ODkwIn0"].concat(),
            ["AIza", "SyA1b2C3d4E5f6G7h8I9j0K"].concat(),
            format!("Bearer {opaque}"),
            format!("Ba\u{017F}ic {opaque}"),
            format!("api_\u{212A}ey={opaque}"),
            format!("pa\u{017F}\u{017F}word={opaque}"),
            format!("Authorization: Bearer {opaque}"),
            format!("session_id={opaque}"),
            ["first.last", "@example.com"].concat(),
            format!("postgres://admin:{opaque}@devbox/db"),
            concat!(
                "-----BEGIN RSA PRIVATE ",
                "KEY-----\nMIIBVgIBADAN\n-----END RSA PRIVATE ",
                "KEY-----"
            )
            .to_owned(),
            ["C:\\", "Users\\", "Fixture\\AppData\\x.log"].concat(),
            ["/", "home/", "fixture/.claude"].concat(),
            ["/srv/", "canaryhome/file.log"].concat(),
        ];

        for case in &cases {
            assert_eq!(
                scrub_for_export(case, Some(&custom_home)),
                scrub_unfiltered(case, Some(&custom_home)),
                "mismatch for {case:?}"
            );
            assert_eq!(
                scrub_for_export(case, None),
                scrub_unfiltered(case, None),
                "mismatch (no home) for {case:?}"
            );
        }
    }

    #[test]
    fn scrub_for_export_cow_borrows_clean_and_allocates_dirty() {
        let clean = "rust daemon streaming bm25 search across 4096 tokens";
        assert!(matches!(scrub_for_export_cow(clean, None), Cow::Borrowed(s) if s == clean));

        let dirty = ["Bearer ", "Opaq9ue7Val5ue3X"].concat();
        let scrubbed = scrub_for_export_cow(&dirty, None);
        assert!(matches!(scrubbed, Cow::Owned(_)));
        assert_eq!(scrubbed.as_ref(), scrub_for_export(&dirty, None));
    }
}
