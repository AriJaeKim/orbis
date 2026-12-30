//! Inspect normalized copies, but only replace the corresponding source value.
use super::*;
use std::ops::Range;

static ESCAPES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:%[a-fA-F0-9]{2})+").unwrap());

struct View {
    text: String,
    // Original byte boundary for every byte boundary in the inspection copy.
    source: Vec<usize>,
}

impl View {
    fn rewrite(&self, pattern: &Regex, decode: bool) -> Self {
        let mut text = String::with_capacity(self.text.len());
        let mut source = Vec::with_capacity(self.source.len());
        let mut copied = 0;
        for m in pattern.find_iter(&self.text) {
            text.push_str(&self.text[copied..m.start()]);
            source.extend_from_slice(&self.source[copied..m.start()]);
            if decode {
                let bytes: Vec<_> = (m.start()..m.end())
                    .step_by(3)
                    .map(|i| u8::from_str_radix(&self.text[i + 1..i + 3], 16).unwrap())
                    .collect();
                let mut i = m.start();
                for chunk in bytes.utf8_chunks() {
                    text.push_str(chunk.valid());
                    for _ in 0..chunk.valid().len() {
                        source.push(self.source[i]);
                        i += 3;
                    }
                    if !chunk.invalid().is_empty() {
                        text.push(char::REPLACEMENT_CHARACTER);
                        source.extend([self.source[i]; 3]);
                        i += 3 * chunk.invalid().len();
                    }
                }
            } else if AUTH_SEPARATOR.is_match_at(&text, text.len().saturating_sub(6)) {
                text.push(' ');
                source.push(self.source[m.start()]);
            }
            copied = m.end();
        }
        text.push_str(&self.text[copied..]);
        source.extend_from_slice(&self.source[copied..]);
        Self { text, source }
    }

    fn collect(&self, original: &str, ranges: &mut Vec<Range<usize>>) {
        let s = &self.text;
        let sig = scan_signals(s.as_bytes());
        let mut record = |full: Range<usize>, value: Range<usize>| {
            if original[self.source[full.start]..self.source[full.end]] != s[full] {
                ranges.push(self.source[value.start]..self.source[value.end]);
            }
        };
        for (gate, rule, _) in RULES.iter() {
            if !matches!(gate, RuleGate::Email | RuleGate::SessionKv) && gate.may_match(s, sig) {
                for caps in rule.captures_iter(s) {
                    if let Some(mut value) = credential_value(*gate, &caps) {
                        let mut full = caps.get(0).unwrap().range();
                        if matches!(gate, RuleGate::HeaderKv | RuleGate::CredentialKv)
                            && s[..full.start]
                                .rsplit(char::is_whitespace)
                                .next()
                                .is_some_and(|word| word.contains('?'))
                            && let Some(n) =
                                s[value.clone()].find(|c: char| c == '&' || c.is_whitespace())
                        {
                            value.end = value.start + n;
                            full.end = value.end;
                        }
                        record(full, value);
                    }
                }
            }
        }
        if may_contain_token(s, sig) {
            let paths = url_filter::collect_url_path_ranges(s);
            for m in TOKEN.find_iter(s) {
                if !url_filter::is_excused_url_sk_match(s, m.start(), m.end(), &paths) {
                    record(m.range(), m.range());
                }
            }
        }
    }
}

fn ranges_for(text: &str, depth_limit: usize) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    if !(text.contains('%') && ESCAPES.is_match(text) || !text.is_ascii() && FORMAT.is_match(text))
    {
        return ranges;
    }
    let mut view = View {
        text: text.to_owned(),
        source: (0..=text.len()).collect(),
    };
    for depth in 0..=depth_limit {
        if !view.text.is_ascii() && FORMAT.is_match(&view.text) {
            view = view.rewrite(&FORMAT, false);
        }
        view.collect(text, &mut ranges);
        if depth == depth_limit || !ESCAPES.is_match(&view.text) {
            break;
        }
        view = view.rewrite(&ESCAPES, true);
    }
    ranges
}

pub(super) fn hidden_ranges(text: &str) -> Vec<Range<usize>> {
    ranges_for(text, 4)
}

pub(super) fn scrub(text: &str) -> Cow<'_, str> {
    let mut out = Cow::Borrowed(text);
    mask(&mut out, hidden_ranges(text));
    out
}

fn mask(out: &mut Cow<'_, str>, mut ranges: Vec<Range<usize>>) {
    if ranges.is_empty() {
        return;
    }
    ranges.sort_unstable_by_key(|r| r.start);
    let mut masked = String::with_capacity(out.len());
    let mut copied = 0;
    for range in ranges {
        if range.start >= copied {
            masked.push_str(&out[copied..range.start]);
            masked.push_str("<redacted>");
        }
        copied = copied.max(range.end);
    }
    masked.push_str(&out[copied..]);
    *out = Cow::Owned(masked);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_and_encoded_credentials_are_masked_in_both_views() {
        for (input, leak) in [
            ("use Basic dXNlcjpwYXNzd29yZA==. then retry", "dXN"),
            (r#"curl -H "Basic dXNlcjpwYXNzd29yZA=""#, "dXN"),
            ("Basic dXNlcjpwYXNzd29yZDEyM", "dXN"),
            ("Basic dXNlcjrk9vw=", "dXN"),
            ("Basic dXNlcjpww6TDpA-_", "dXN"),
            (r#"{"h":"Bearer \"two secret words\""}"#, "words"),
            ("Bearer \"two secret words\\", "words"),
            ("Basic \"two secret words\\\r\nok", "words"),
            ("Bearer abcdef%2BSECRETTAIL123", "SECRET"),
            ("sk-abcdefghijklmnop%2D1234567890SECRET", "SECRET"),
            ("Bear\u{200b}er\u{200b}abcdefSECRET", "SECRET"),
            ("Bea\u{fe0f}rer abc\u{034f}SECRET", "SECRET"),
        ] {
            assert!(secret(input, false), "{input}");
            for out in [
                scrub_secrets_only_cow(input),
                scrub_for_export_cow(input, None),
            ] {
                assert!(out.contains("<redacted>") && !out.contains(leak), "{out}");
            }
        }
        for s in [
            "password: required",
            "use a bearer token here",
            "basic \"hello world\" example",
            "basic setup",
            "Basic Plan",
            "Basic%20Usage",
            "a\u{fe00}\u{034f}b",
        ] {
            assert!(!secret(s, false), "{s}");
            assert_eq!(scrub_secrets_only_cow(s), s);
            assert_eq!(scrub_for_export_cow(s, None), s);
        }
    }

    #[test]
    fn benign_joiners_and_encoded_context_survive() {
        let prose = "\u{1f469}\u{200d}\u{1f4bb} \u{645}\u{6cc}\u{200c}\u{631}\u{648}\u{645}";
        for s in [
            prose,
            "Basic%20Usage",
            "Basic Usage a%20b",
            "basic setup a%20b",
            "https://<redacted>@example.test/docs/a%20b",
            "Basic Plan",
            "byte-token:7b",
            "error: token: <redacted>",
            "session_id=abc123",
        ] {
            assert!(!secret(s, false), "{s}");
        }
        for (input, expected) in [
            (
                "GET /cb?set-cookie%3Dyes&lang=en HTTP/1.1 200 done",
                "GET /cb?set-cookie%3D<redacted>&lang=en HTTP/1.1 200 done",
            ),
            (
                "https://user:pw@host/a%20b",
                "https://<redacted>@host/a%20b",
            ),
            ("session_id=abc123 a%20b", "session_id=<session> a%20b"),
            ("Bearer abc\u{200c}def ok", "Bearer <redacted> ok"),
            ("Basic dTpw a%20b", "Basic <redacted> a%20b"),
            (
                "GET https://user%3Apw%40host.test/a%20b ok",
                "GET https://<redacted>%40host.test/a%20b ok",
            ),
            ("password=abc a%20b", "password=<redacted> a%20b"),
            (
                "GET https://example.test/a%20b?pass%77ord%3Dabc&lang=en ok",
                "GET https://example.test/a%20b?pass%77ord%3D<redacted>&lang=en ok",
            ),
            (
                "Basic%20Usage Basic Plan basic setup",
                "Basic%20Usage Basic Plan basic setup",
            ),
            (
                "https://<redacted>@example.test/docs/a%20b",
                "https://<redacted>@example.test/docs/a%20b",
            ),
            ("sk\u{200d}-abcdefghijklmnop", "<redacted>"),
            ("sk\u{e0000}-abcdefghijklmnop", "<redacted>"),
            ("Bearer \"a \\\"b\\\" c\" ok", "Bearer <redacted> ok"),
            ("Basic 'a \\'b\\' c' ok", "Basic <redacted> ok"),
            ("Bearer \"unterminated words\nok", "Bearer <redacted>\nok"),
        ] {
            let s = format!("{prose} {input}");
            for actual in [scrub_secrets_only_cow(&s), scrub_for_export_cow(&s, None)] {
                assert_eq!(actual, format!("{prose} {expected}"));
            }
        }
    }
}
