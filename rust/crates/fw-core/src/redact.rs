#![forbid(unsafe_code)]

pub mod exact_stream;
pub mod fail_closed;
pub mod field_dumps;
macro_rules! header_prefix {
    () => {
        r#"(?i)(?-u:\b)((?:proxy-)?authorization|x-api-key|cookie|set-cookie)((?:\\*["'])?[\s\p{Cf}]*[:=][\s\p{Cf}]*)"#
    };
}

mod normalized;
pub mod url_filter;

pub use exact_stream::{DEFAULT_EXACT_PLACEHOLDER, ExactValueStreamScrubber, redact_exact_values};
pub use fail_closed::{
    REDACTED_UNAVAILABLE, redact_or_unavailable, scrub_diagnostics_text_fail_closed,
    scrub_diagnostics_value_fail_closed, serialize_diagnostics_json_fail_closed,
};
pub use field_dumps::redact_labelled_fields;
pub use url_filter::url_carries_secret;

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
const CREDENTIAL_KEY_MARKERS: &[&[u8]] = &[b"key", b"pair", b"pass", b"secret", b"token"];
const SESSION_KEY_MARKER: &[u8] = b"session";
const FIELD_DUMP_MARKER: &[u8] = b"field";
const WIN_HOME_MARKER: &[u8] = b"users";

const TOKEN_HYPHEN_MARKERS: &[&str] = &["sk-", "GOCSPX-", "xox", "pplx-", "xai-", "csk-"];
const TOKEN_UNDERSCORE_MARKERS: &[&str] = &[
    "gh", "github_pat_", "sk_", "rk_", "whsec_", "hf_", "gsk_", "r8_", "orb_v1.",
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

#[inline]
fn is_path_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

fn find_ascii_ci_from(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    let Some((&first, rest)) = needle.split_first() else {
        return (start <= haystack.len()).then_some(start);
    };
    let end = haystack.len().checked_sub(rest.len())?;
    if start >= end {
        return None;
    }
    let first_lower = first.to_ascii_lowercase();
    let first_upper = first.to_ascii_uppercase();
    let mut idx = start;
    while idx < end {
        let b = haystack[idx];
        if (b == first_lower || b == first_upper)
            && haystack[idx + 1..idx + needle.len()].eq_ignore_ascii_case(rest)
        {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    find_ascii_ci_from(haystack, 0, needle_lower).is_some()
}

fn contains_any_ascii_ci(haystack: &[u8], needles_lower: &[&[u8]]) -> bool {
    needles_lower
        .iter()
        .any(|needle| contains_ascii_ci(haystack, needle))
}

fn longest_path_segment(bytes: &[u8]) -> &[u8] {
    let mut best: &[u8] = &[];
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && is_path_sep(bytes[i]) {
            i += 1;
        }
        let seg_start = i;
        while i < bytes.len() && !is_path_sep(bytes[i]) {
            i += 1;
        }
        let seg = &bytes[seg_start..i];
        if seg.len() > best.len() {
            best = seg;
        }
    }
    best
}

fn match_home_tail(haystack: &[u8], mut h_pos: usize, tail_pattern: &[u8]) -> Option<usize> {
    let mut p_pos = 0;
    while p_pos < tail_pattern.len() {
        let sep_start = p_pos;
        while p_pos < tail_pattern.len() && is_path_sep(tail_pattern[p_pos]) {
            p_pos += 1;
        }
        let min_seps = p_pos - sep_start;
        let h_sep_start = h_pos;
        while h_pos < haystack.len() && is_path_sep(haystack[h_pos]) {
            h_pos += 1;
        }
        if h_pos - h_sep_start < min_seps {
            return None;
        }
        let seg_start = p_pos;
        while p_pos < tail_pattern.len() && !is_path_sep(tail_pattern[p_pos]) {
            p_pos += 1;
        }
        let seg = &tail_pattern[seg_start..p_pos];
        let seg_end = h_pos.checked_add(seg.len())?;
        if seg_end > haystack.len() || !haystack[h_pos..seg_end].eq_ignore_ascii_case(seg) {
            return None;
        }
        h_pos = seg_end;
    }
    Some(h_pos)
}

/// Zero-regex, allocation-free-on-miss equivalent of compiling
/// `RegexBuilder::new(&parts.join(r"[\\/]+")).case_insensitive(true)` when both
/// `out` and `home` are pure ASCII. Because `/` and `\` are disjoint from literal
/// path segments, every separator run consumes greedily with no backtracking.
fn replace_ascii_home_cow<'a>(out: &mut Cow<'a, str>, home: &str) {
    let home_bytes = home.as_bytes();
    let haystack = out.as_bytes();
    if haystack.len() < home_bytes.len() {
        return;
    }
    let longest = longest_path_segment(home_bytes);
    if longest.is_empty() || !contains_ascii_ci(haystack, longest) {
        return;
    }

    let mut leading_seps = 0;
    while leading_seps < home_bytes.len() && is_path_sep(home_bytes[leading_seps]) {
        leading_seps += 1;
    }
    let mut first_end = leading_seps;
    while first_end < home_bytes.len() && !is_path_sep(home_bytes[first_end]) {
        first_end += 1;
    }
    let first_seg = &home_bytes[leading_seps..first_end];
    let tail_pattern = &home_bytes[first_end..];

    let mut replaced: Option<String> = None;
    let mut copied_until = 0usize;
    let mut search_from = leading_seps;
    while let Some(lit_pos) = find_ascii_ci_from(haystack, search_from, first_seg) {
        let mut match_start = lit_pos;
        if leading_seps > 0 {
            while match_start > copied_until && is_path_sep(haystack[match_start - 1]) {
                match_start -= 1;
            }
            if lit_pos - match_start < leading_seps {
                search_from = lit_pos + 1;
                continue;
            }
        }
        if let Some(match_end) = match_home_tail(haystack, lit_pos + first_seg.len(), tail_pattern)
        {
            let buf = replaced.get_or_insert_with(|| String::with_capacity(haystack.len()));
            buf.push_str(&out[copied_until..match_start]);
            buf.push_str("%USERPROFILE%");
            copied_until = match_end;
            search_from = match_end.saturating_add(leading_seps);
        } else {
            search_from = lit_pos + 1;
        }
    }
    if let Some(mut buf) = replaced {
        buf.push_str(&out[copied_until..]);
        *out = Cow::Owned(buf);
    }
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

fn may_match_field_dump(text: &str, sig: u16) -> bool {
    (sig & SIG_COLON) != 0
        && ((sig & SIG_NON_ASCII) != 0 || contains_ascii_ci(text.as_bytes(), FIELD_DUMP_MARKER))
}

fn may_match_win_home(text: &str, sig: u16) -> bool {
    (sig & SIG_COLON) != 0
        && (sig & SIG_PATH_SEP) != 0
        && ((sig & SIG_NON_ASCII) != 0 || contains_ascii_ci(text.as_bytes(), WIN_HOME_MARKER))
}

fn may_match_unix_home(text: &str, sig: u16) -> bool {
    (sig & SIG_SLASH) != 0 && (text.contains(UNIX_HOME_MARKER) || text.contains(UNIX_USERS_MARKER))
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
    r"(?-u:\b)orb_v1\.[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]+)*|",
    r"(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]+)?"
)).unwrap()
});
static SECRET_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|[^A-Za-z0-9_])[A-Z][A-Z0-9_]{1,127}=\S+|",
        // Same credential-key shapes as the export rule below: camelCase and compound prefixes
        // (`clientSecret`, `dbPassword`, `myApiKey`), with format characters around `=`.
        r"(?:^|[^A-Za-z0-9])(?i:key|authorization|[a-z0-9_-]*(?:api[_-]?key|private[_-]?key|",
        r"password|passwd|pair(?:ing)?[_-]?code|secret(?:[_-]?(?:access[_-]?)?key)?|token))[ \t\p{Cf}]*=[ \t\p{Cf}]*\S+|",
        concat!(r"-----BEGIN [A-Z0-9 ]*PRIVATE ", "KEY(?: BLOCK)?-----",),
    ))
    .unwrap()
});
static SHORT_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:(?:sk|rk)[-_][A-Za-z0-9_-]{3,}|(?:AIza|GOCSPX-|gh[pousr]_|github_pat_|xox[abprs]-|",
        r"hf_|gsk_|r8_|whsec_|pplx-|xai-|csk-)[A-Za-z0-9_-]{4,}|orb_v1\.[A-Za-z0-9._-]{4,}|",
        r"eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)",
    )).unwrap()
});
// Include reserved tag code points too, even when Unicode still assigns them Cn.
static FORMAT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Cf}\x{E0000}-\x{E007F}\x{FE00}-\x{FE0F}\x{034F}]+").unwrap());
static AUTH_SEPARATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)(Bearer|Basic)\z").unwrap());

fn credential_value(gate: RuleGate, caps: &regex::Captures<'_>) -> Option<std::ops::Range<usize>> {
    let full = caps.get(0)?;
    let end = full.end();
    let range = match gate {
        RuleGate::Email | RuleGate::SessionKv => return None,
        RuleGate::Pem => full.range(),
        RuleGate::UrlUserinfo => caps.get(1)?.end()..end - 1,
        RuleGate::HeaderKv => caps.get(2)?.end()..end,
        RuleGate::CredentialKv => {
            let key = caps.get(1)?;
            let value = &full.as_str()[key.len()..];
            if key.as_str().trim_end().eq_ignore_ascii_case("password:")
                && value.eq_ignore_ascii_case("required")
            {
                return None;
            }
            if key.as_str().eq_ignore_ascii_case("byte-token:")
                && value
                    .strip_suffix(['b', 'B'])
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            key.end()..end
        }
        RuleGate::AuthScheme => {
            let token = caps.get(2)?;
            if crate::secrets::auth_prose(caps[1].eq_ignore_ascii_case("basic"), token.as_str()) {
                return None;
            }
            token.range()
        }
    };
    let value = &full.as_str()[range.start - full.start()..range.end - full.start()];
    (!range.is_empty() && value.trim() != "<redacted>").then_some(range)
}

fn credential_rule(s: &str, sig: u16) -> bool {
    // In a standalone image reference, a fused lowercase suffix has no
    // token boundary. Keep /token:, accessToken and delimited key names.
    static IMAGE_TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9._-]+/[a-z0-9]+token:[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$").unwrap()
    });
    RULES.iter().any(|(gate, rule, _)| {
        !matches!(gate, RuleGate::Email | RuleGate::SessionKv)
            && gate.may_match(s, sig)
            && !(matches!(gate, RuleGate::CredentialKv) && IMAGE_TAG.is_match(s))
            && rule
                .captures_iter(s)
                .any(|caps| credential_value(*gate, &caps).is_some())
    })
}

/// Detect credential patterns, optionally including short keys and assignments.
pub fn secret(s: &str, strict: bool) -> bool {
    let sig = scan_signals(s.as_bytes());
    credential_rule(s, sig)
        || (may_contain_token(s, sig) && url_filter::has_unexcused_token(s, &TOKEN))
        || (may_match_field_dump(s, sig) && field_dumps::has_labelled_field_secret(s))
        || (may_match_secret_assign(s, sig)
            && SECRET_ASSIGN.find_iter(s).any(|m| {
                !m.as_str()
                    .split_once('=')
                    .is_some_and(|(_, value)| value.trim() == "<redacted>")
            }))
        || strict && ((sig & SIG_EQUALS) != 0 || SHORT_KEY.is_match(s.trim()))
        || !normalized::hidden_ranges(s).is_empty()
}

static RULES: LazyLock<[(RuleGate, Regex, &str); 7]> = LazyLock::new(|| {
    [
    // PEM and PGP (`... PRIVATE KEY BLOCK-----`) private keys.
    (RuleGate::Pem, concat!(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE ", "KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE ", r"KEY(?: BLOCK)?-----|\z)"), "<redacted>"),
    // URL userinfo for any host, including single-label, Tailnet and IP hosts the email rule misses.
    // Up to the last `@` before the path, so a raw `@` in the password cannot split it.
    (RuleGate::UrlUserinfo, r"(?i)(?-u:\b)([a-z][a-z0-9+.-]*://)(?:[^\s/?#@]*@)+", "${1}<redacted>@"),
    (RuleGate::HeaderKv, concat!(header_prefix!(), r"[^\r\n]+"), "${1}${2}<redacted>"),
    (RuleGate::AuthScheme, concat!(
        r#"(?im)(?-u:\b)(Bearer|Basic)[\s\p{Cf}]+("#,
        r#"\\+"[^"\r\n]*"?|\\+'[^'\r\n]*'?|"#,
        r#""(?:\\[^\r\n]|[^"\\\r\n])*(?:"|\\?\r?$)|"#,
        r#"'(?:\\[^\r\n]|[^'\\\r\n])*(?:'|\\?\r?$)|[A-Za-z0-9._~+/=-]+)"#,
    ), "$1 <redacted>"),
    // Any key ending in a credential word (`db_password`, `accessToken`, `PGPASSWORD`), quoted,
    // backslash-escaped (JSON inside a string) or bare, with format characters around `:`/`=`.
    (RuleGate::CredentialKv, concat!(
        r#"(?im)(?-u:\b)([a-z0-9_-]*(?:api[_-]?key|private[_-]?key|password|passwd|pair(?:ing)?[_-]?code|"#,
        r#"secret(?:[_-]?(?:access[_-]?)?key)?|token)(?:\\*["'])?[\s\p{Cf}]*[:=][\s\p{Cf}]*)"#,
        r#"(?:"(?:\\[^\r\n]|[^"\\\r\n])*(?:"|\r?$)|'(?:\\[^\r\n]|[^'\\\r\n])*(?:'|\r?$)|"#,
        r#"\\+"(?:[^"\r\n]|"[^,}\]\s])*"?|[^\s"',;&]+)"#,
    ), "${1}<redacted>"),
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

fn scrub_secret_rules(out: &mut Cow<'_, str>, sig: u16) {
    // An owned result already includes full raw matches outside queries and
    // wire-bounded parameters inside them. Replacing placeholders again would
    // swallow adjacent parameters and undo those boundaries.
    let credentials_collected = matches!(out, Cow::Owned(_));
    if may_match_field_dump(out, sig) {
        field_dumps::redact_labelled_fields_cow(out);
    }
    for (gate, rule, replacement) in RULES.iter() {
        if credentials_collected && !matches!(gate, RuleGate::Email | RuleGate::SessionKv) {
            continue;
        }
        if gate.may_match(out, sig) {
            if matches!(gate, RuleGate::AuthScheme | RuleGate::CredentialKv) {
                let mut masked = String::new();
                let mut copied = 0;
                for caps in rule.captures_iter(out) {
                    if credential_value(*gate, &caps).is_some() {
                        let m = caps.get(0).unwrap();
                        masked.push_str(&out[copied..m.start()]);
                        caps.expand(replacement, &mut masked);
                        copied = m.end();
                    }
                }
                if copied > 0 {
                    masked.push_str(&out[copied..]);
                    *out = Cow::Owned(masked);
                }
            } else {
                apply_regex(out, rule, replacement);
            }
        }
    }
    if may_contain_token(out, sig) {
        url_filter::redact_tokens_cow(out, &TOKEN, "<redacted>");
    }
}

/// Google OAuth access tokens (`ya29.`) and refresh tokens (`1//`, also with JSON-escaped or
/// percent-encoded slashes) of any length, so a truncated token still matches.
static GOOGLE_OAUTH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:ya29\.|1(?:\\?/|%2[Ff]){2})[A-Za-z0-9._-]+").unwrap());

/// Redact bare Google OAuth tokens. `1//` also occurs in ordinary URLs with a doubled slash,
/// so this is kept out of the shared rules and is for diagnostics that may over-redact.
pub fn scrub_google_oauth_cow(text: &str) -> Cow<'_, str> {
    GOOGLE_OAUTH.replace_all(text, "<redacted>")
}

/// Scrub credentials, auth headers, session ids and emails exactly like
/// [`scrub_for_export_cow`], but keep local home-directory paths as written. Only for
/// authenticated local display; exports, telemetry and anything that leaves the machine use
/// [`scrub_for_export_cow`].
pub fn scrub_secrets_only_cow(text: &str) -> Cow<'_, str> {
    let mut out = normalized::scrub(text);
    let sig = scan_signals(out.as_bytes());
    scrub_secret_rules(&mut out, sig);
    out
}

/// Scrub personal home paths without re-running credential rules.
pub fn scrub_home_paths_cow<'a>(text: &'a str, home: Option<&str>) -> Cow<'a, str> {
    let mut out = Cow::Borrowed(text);
    scrub_home_paths_inner(&mut out, scan_signals(text.as_bytes()), home);
    out
}
fn scrub_home_paths_inner(out: &mut Cow<'_, str>, sig: u16, home: Option<&str>) {
    if let Some(h) = home.map(|s| s.trim_end_matches(['\\', '/'])).filter(|h| h.len() >= MIN_HOME_LEN)
        && (!h.contains(['\\', '/']) || (sig & SIG_PATH_SEP) != 0)
    {
        if (sig & SIG_NON_ASCII) == 0 && h.is_ascii() {
            replace_ascii_home_cow(out, h);
        } else if let Ok(re) = RegexBuilder::new(
            &h.split(['\\', '/']).map(regex::escape).collect::<Vec<_>>().join(r"[\\/]+"),
        ).case_insensitive(true).build() {
            apply_regex(out, &re, "%USERPROFILE%");
        }
    }
    if may_match_win_home(out, sig) {
        apply_regex(out, &WIN_HOME, "%USERPROFILE%");
    }
    if may_match_unix_home(out, sig) {
        apply_regex(out, &UNIX_HOME, "$1$2~");
    }
}

pub fn scrub_for_export_cow<'a>(text: &'a str, home: Option<&str>) -> Cow<'a, str> {
    let mut out = normalized::scrub(text);
    let sig = scan_signals(out.as_bytes());
    scrub_secret_rules(&mut out, sig);
    scrub_home_paths_inner(&mut out, sig, home);
    out
}

pub fn scrub_for_export(text: &str, home: Option<&str>) -> String {
    scrub_for_export_cow(text, home).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obfuscated_credentials_are_hidden_in_local_and_export_views() {
        for s in [
            "sk\u{200b}-abcdefghijklmnop",
            "sk-\u{e0000}abcdefghijklmnop",
            "sk-\u{e007f}abcdefghijklmnop",
            "sk-\u{13430}abcdefghijklmnop",
            "sk%252Dabcdefghijklmnop",
            "pass%77ord%3D%22two%20words%22",
            r#"Bearer "two words""#,
            r#""apiKey": "two words""#,
            "pass\u{ad}word='two words'",
        ] {
            assert!(secret(s, false), "{s}");
            for result in [scrub_for_export_cow(s, None), scrub_secrets_only_cow(s)] {
                assert!(result.contains("<redacted>"), "{result}");
                assert!(!result.contains("abcdef") && !result.contains("words"));
            }
        }
        let url = "https://example.test/docs/a%20b?lang=en";
        assert_eq!(scrub_for_export(url, None), url);
        assert!(!secret(url, false));
    }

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
            ["orb_v1.", "payload123456.sig7890abcd"].concat(),
            format!("pairing_code={opaque} pair_code: {opaque}"),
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

        let clean_path = "rust/crates/fw-core/src/redact.rs:289";
        let home = ["C:\\", "Users\\", "example"].concat();
        assert!(
            matches!(scrub_for_export_cow(clean_path, Some(&home)), Cow::Borrowed(s) if s == clean_path)
        );
    }

    #[test]
    fn ascii_home_fast_path_matches_regex_across_edge_cases() {
        let homes = [
            ["C:\\", "Users\\", "example"].concat(),
            ["C:\\", "Users\\", "example\\"].concat(),
            ["/", "srv/", "CanaryHome"].concat(),
            ["/", "srv//", "CanaryHome"].concat(),
            ["//", "srv/", "CanaryHome"].concat(),
            ["/", "a/", "b"].concat(),
            ["/", "aa/", "b"].concat(),
            ["a//", "b"].concat(),
            ["/", "home/", "home"].concat(),
            ["C:\\", "Users\\", "a.b+c(1)[x]$^"].concat(),
            "myhome".to_owned(),
            ["C:\\", "Users\\", "sky"].concat(),
            ["C:\\", "Users\\", "caf\u{00E9}"].concat(),
        ];
        let texts = [
            "rust/crates/fw-core/src/redact.rs".to_owned(),
            ["C:\\", "Users\\", "example\\Documents\\a.rs"].concat(),
            ["c:/", "users//", "EXAMPLE\\Docs and C:\\USERS\\example"].concat(),
            ["////", "srv//", "canaryhome/file.log"].concat(),
            ["/", "srv/", "canaryhome and //srv//CANARYHOME/x"].concat(),
            ["/", "a/", "a/b /a/b/a/b /aa/b /aaa/b"].concat(),
            ["a/b a//b a///b"].concat(),
            ["/", "home/", "home/home"].concat(),
            ["C:\\", "Users\\", "a.b+c(1)[x]$^/sub"].concat(),
            "prefix myHOME MYhome suffix".to_owned(),
            ["C:\\", "Users\\", "\u{017F}\u{212A}y\\file.log"].concat(),
            ["C:\\", "Users\\", "CAF\u{00C9}\\file.log"].concat(),
        ];

        for home in &homes {
            for text in &texts {
                assert_eq!(
                    scrub_for_export(text, Some(home)),
                    scrub_unfiltered(text, Some(home)),
                    "home={home:?} text={text:?}"
                );
            }
        }
    }
}
