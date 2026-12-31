use regex::Regex;
use std::borrow::Cow;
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

/// Whole values that stand in for a secret. A real password can contain any of these symbols
/// (`%21` in a URL, `$` or `(` in a generated one), so a symbol alone is not enough. This is
/// stricter than `collab.py`, which exempts any value with such a symbol.
fn placeholder_res() -> &'static [Regex; 4] {
    static RES: OnceLock<[Regex; 4]> = OnceLock::new();
    RES.get_or_init(|| {
        [
            // <key>, [key], {key}, {{ key }}, ${{ key }}, $(command), ${KEY}, ${KEY:?message},
            // $KEY, $env:KEY, %KEY% and %(key)s.
            Regex::new(concat!(
                r"\A(?:<[^<>]*>|\[[^\[\]]*\]|\$?\{\{[^{}]*\}\}|\{[^{}]*\}|\$\(.*\)",
                r"|\$\{[A-Za-z_][\w.:]*\}|\$\{[A-Za-z_]\w*:?\?[^{}]*\}",
                r"|\$(?:env:)?(?:[A-Z_][A-Z0-9_]*|[A-Za-z_]+)|%[A-Za-z_]\w*%|%\(\w+\)s)\z"
            ))
            .unwrap(),
            // your_api_key, example-token-1, placeholder_value_abc123; then abcd...wxyz and ab****yz.
            Regex::new(concat!(
                r"(?i)\A(?:(?:your|xxx|redacted|example|placeholder|changeme|dummy|fake)",
                r"[a-z]*(?:[_.-](?:[a-z]+\d{0,3}|\d{1,4}))*\d{0,4}",
                r"|[\w-]{0,16}(?:\.{3,}|…|\*{3,})[\w-]{0,8})\z"
            ))
            .unwrap(),
            // ***REDACTED***, [hidden] and <removed>, with or without a closing mark.
            Regex::new(concat!(
                r"(?i)\A[*_<\[(#=-]*(?:redacted|hidden|masked|removed|omitted|placeholder)",
                r"[*_>\])#=-]*\z"
            ))
            .unwrap(),
            // Code that reads the secret: os.getenv(NAME), env::var( and config[key]. A value cut
            // at a comma, os.getenv(NAME, must hold a plain name.
            Regex::new(concat!(
                r"\A[A-Za-z_][\w.:]*(?:[(\[]|\([A-Za-z_][\w.]*\)|\[[A-Za-z_][\w.]*\]",
                r"|[(\[](?:[A-Z]+(?:_[A-Z0-9]+)*|[a-z]+(?:[_.][a-z]+)*),)\z"
            ))
            .unwrap(),
        ]
    })
}

/// A template inside a longer value, such as `sk-<your-key>` or `prod-${SECRET}`. Everything
/// around the template must be plain words, so `${X}9fkQ2mZx71` is still a secret.
fn has_template_and_plain_words(v: &str) -> bool {
    const MAX_PLAIN_CHARS: usize = 32;
    static RES: OnceLock<[Regex; 2]> = OnceLock::new();
    let [template, plain] = RES.get_or_init(|| {
        let words = r"[A-Za-z]+\d{0,2}(?:[ _.:/-]+[A-Za-z]+\d{0,2})*";
        [
            Regex::new(&format!(
                concat!(
                    r"<{w}>|\$?\{{\{{\s*{w}\s*\}}\}}|\$\{{[A-Za-z_]\w*(?:[.:][A-Za-z_]\w*)*\}}",
                    r"|\{{{w}\}}|\[{w}\]|\$\([^()]*\)|%[A-Z][A-Z_]+%|%[a-z][a-z_]+%|%\(\w+\)s",
                    r"|%[sd]\b|\A\$(?:env:)?[A-Z_][A-Z0-9_]*"
                ),
                w = words
            ))
            .unwrap(),
            Regex::new(concat!(
                r"\A[-_./:@+~]*",
                r"(?:(?:[a-z]+|[A-Z][a-z]*|[A-Z]+)\d{0,2}(?:[-_./:@+~]+|\z))*\z"
            ))
            .unwrap(),
        ]
    });
    match template.replace_all(v, "-") {
        Cow::Owned(rest) => rest.len() <= MAX_PLAIN_CHARS && plain.is_match(&rest),
        Cow::Borrowed(_) => false,
    }
}

fn is_placeholder_secret(v: &str) -> bool {
    if placeholder_res().iter().any(|re| re.is_match(v)) {
        return true;
    }
    // ${KEY:-default} is only as safe as its default.
    if let Some((name, default)) = v
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
        .and_then(|rest| rest.split_once('-'))
    {
        let name = name.strip_suffix(':').unwrap_or(name);
        return name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && (default.is_empty()
                || DEFAULT_PASSWORDS.contains(&default.to_ascii_lowercase().as_str())
                || is_placeholder_secret(default));
    }
    v.chars().all(|c| "xX*.-_#…•".contains(c)) || has_template_and_plain_words(v)
}

/// The assignment regex ends an unquoted value at a closing bracket. Add the rest of each template
/// or call, so that `<my key>`, `sk-<my-key>-1` and `getenv(NAME)` are judged whole.
fn whole_unquoted<'a>(line: &'a str, value: &regex::Match<'_>) -> &'a str {
    static OPEN_RE: OnceLock<Regex> = OnceLock::new();
    let open_re = OPEN_RE.get_or_init(|| Regex::new(r"[<{]|[$%]\(|\A\[").unwrap());
    let rest = &line[value.start()..];
    let text = &rest[..value.len()];
    let (mut closed, mut end) = (0, text.len());
    while let Some(open) = open_re.find_at(&rest[..end], closed) {
        let close = match open.as_str().chars().last() {
            Some('<') => '>',
            Some('{') => '}',
            Some('[') => ']',
            _ => ')',
        };
        let Some(at) = rest[open.end()..].find(close) else {
            break;
        };
        let run = rest[open.end() + at..].chars().take_while(|c| *c == close).count();
        closed = open.end() + at + run;
        let tail = &rest[closed..];
        end = closed
            + tail
                .find(|c: char| c.is_whitespace() || "\"'`|,;)]}>&#\\".contains(c))
                .unwrap_or(tail.len());
    }
    if closed == 0 {
        let next = rest[end..].chars().next().filter(|c| match c {
            ')' => text.contains('('),
            ']' => text.contains('['),
            ',' => text.contains(['(', '[']),
            _ => false,
        });
        return &rest[..end + next.map_or(0, char::len_utf8)];
    }
    // The end of a sentence is not part of the value.
    let tail = rest[closed..end].trim_end_matches(['.', ':', '!', '?']);
    let whole = &rest[..closed + tail.len()];
    // A value with a space counts as prose. Do not let a bracket far along the line cause that.
    if whole.contains(' ') && !is_placeholder_secret(whole) {
        return text;
    }
    whole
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
                caps.name("uv").map(|m| whole_unquoted(line, &m))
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

#[cfg(test)]
mod tests {
    use super::secret_findings;

    #[test]
    fn symbols_in_a_real_password_do_not_hide_it() {
        for text in [
            "postgres://app:s3cr%40t%21Zq9@db.example.com/x",
            "postgres://app:9f$kQ(2m@db.example.com/x",
            "postgres://app:${PW:-9fkQ2mZx71}@db.example.com/x",
            "DB_PASSWORD=9f%24kQ2mZx",
            "DB_PASSWORD=$9fkQ2mZx71",
            "password: \"9fkQ{2m}Zx71\"",
            "password: \"9fkQ*2m<Zx71\"",
            "password: \"fakeX9kQz71\"",
            "API_KEY=ab(9fkQ2mZx71",
            "API_KEY=ab(9fkQ2mZx71, next",
            "API_KEY=prod-${PW:-9fkQ2mZx71}",
            "API_KEY=${X}9fkQ2mZx71",
            "API_KEY=<a>9fkQ2mZx71<b>",
            "API_KEY=9fkQ{abc}Zx71",
            "API_KEY=9fkQ2m<Zx71 and more text>",
            "API_KEY=sk-abcd1234<br>",
            "postgres://app:prod-${PW:-9fkQ2mZx71}@db.example.com/x",
        ] {
            assert!(!secret_findings(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn whole_value_placeholders_stay_allowed() {
        for value in [
            "<your-api-key>", "<insert the key here>", "[redacted-by-owner]", "{db.password}",
            "{{ secrets.API_KEY }}", "${{ secrets.API_KEY }}", "${API_KEY}", "${API_KEY:-}",
            "${API_KEY:-changeme}", "$API_KEY_2", "$env:API_KEY", "$(cat /run/key)", "%API_KEY%",
            "********", "sk-ab...wxyz", "sk-ab…", "your_api_key_here", "example-token-123",
            "changeme123", "os.getenv(API_KEY)", "env::var(\"API_KEY\")", "config[api_key]",
            "sk-<your-key>", "prod-${SECRET}", "${ENV}-{{ app.key }}", "$HOME/.secrets/key",
            "${API_KEY:?must be set}", "***REDACTED***", "sk-ant-api03-...",
            "placeholder_value_abc123", "os.getenv(API_KEY, None)", "<your-key>.",
            "<TOKEN>&chat_id=123",
        ] {
            let text = format!("API_KEY={value}");
            assert!(secret_findings(&text).is_empty(), "{text}");
        }
        for value in ["<password>", "{password}", "${PW}", "$PW", "%(pw)s", "***", "postgres", "dev-${PW}"] {
            let text = format!("postgres://app:{value}@db.example.com/x");
            assert!(secret_findings(&text).is_empty(), "{text}");
        }
    }
}
