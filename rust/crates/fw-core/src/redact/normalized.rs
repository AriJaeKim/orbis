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

    fn collect_query_kv(
        &self,
        original: &str,
        gate: RuleGate,
        rule: &Regex,
        record: &mut impl FnMut(Range<usize>, &mut usize),
    ) {
        let s = &self.text;
        // Bound greedy header matches to one parameter before running the regex.
        // A decoded space or ampersand is data, never a wire delimiter.
        let mut quoted_end = 0;
        let mut parameters = Vec::new();
        let mut queries: Vec<Range<usize>> = Vec::new();
        let mut start = None;
        let mut path = true;
        let mut quote = None;
        let mut escaped = false;
        let mut header = false;
        static HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(header_prefix!()).unwrap());
        let mut headers = HEADER.find_iter(s).peekable();
        for (i, ch) in s.char_indices().chain([(s.len(), ' ')]) {
            if headers.peek().is_some_and(|m| m.start() == i) {
                headers.next();
                header = start.is_none();
            }
            let literal = original[self.source[i]..].starts_with(ch);
            if matches!(ch, '\r' | '\n') && literal {
                header = false;
                quote = None;
            }
            if literal && !escaped && matches!(ch, '"' | '\'') {
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                }
            }
            escaped = literal && !escaped && ch == '\\';
            if let Some(from) = start {
                if i == s.len() || ((ch == '&' || ch.is_whitespace()) && literal && quote.is_none())
                {
                    let part = &s[from..i];
                    for caps in rule.captures_iter(part) {
                        if let Some(value) = credential_value(gate, &caps) {
                            let range = from + value.start..i;
                            let field = caps.get(0).unwrap();
                            let assignment =
                                field.start() == 0 && part[..value.start].ends_with('=');
                            parameters.push((range.clone(), assignment));
                            record(range, &mut quoted_end);
                            break;
                        }
                    }
                    start = (ch == '&').then_some(i + 1);
                    if start.is_none() {
                        queries.last_mut().unwrap().end = i;
                    }
                }
            } else if ch == '?' && literal && path && quote.is_none() && !header {
                queries.push(i + 1..s.len());
                start = Some(i + 1);
            }
            if literal && ch.is_whitespace() {
                path = true;
            } else if matches!(ch, '=' | '?' | '#' | '"' | '\'') {
                path = false;
            }
        }
        // A query may end between a key and its value. Prefer wire boundaries
        // only for a complete value or an assignment at a wire boundary.
        let mut cursor = 0;
        quoted_end = 0;
        let mut pending = queries.iter().peekable();
        // On a retry, matching the entire remaining line again would be quadratic.
        // Match just the prefix and one value character, then reuse the line end.
        static HEADER_START: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(concat!(header_prefix!(), r"[^\r\n]")).unwrap());
        static COOKIE_PAIR: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r";[ \t]*[^\s;=&]+=").unwrap());
        let header = matches!(gate, RuleGate::HeaderKv);
        let pass_rule = if header { &*HEADER_START } else { rule };
        let mut pairs = COOKIE_PAIR.find_iter(s).peekable();
        let mut line_end = 0;
        let mut pos = 0;
        while let Some(caps) = pass_rule.captures_at(s, pos) {
            let m = caps.get(0).unwrap();
            let start = m.start();
            pos = m.end();
            while pending.peek().is_some_and(|q| q.end <= start) {
                pending.next();
            }
            let Some(mut value) = credential_value(gate, &caps) else {
                continue;
            };
            if header {
                if pos > line_end {
                    line_end = s[pos..].find(['\r', '\n']).map_or(s.len(), |i| pos + i);
                }
                value.end = line_end;
                pos = line_end;
            }
            if pending.peek().is_some_and(|q| start >= q.start) {
                while cursor < parameters.len() && parameters[cursor].0.end <= value.start {
                    cursor += 1;
                }
                if let Some((part, assignment)) = parameters.get(cursor)
                    && part.start <= value.start
                {
                    if part.end >= value.end {
                        continue;
                    }
                    if *assignment && part.start == value.start {
                        let field = &s[part.clone()];
                        let tail = &s[part.end..value.end];
                        // A repeated standalone assignment is scanned again by
                        // the post-query pass below (e.g. ?cookie=a cookie=b).
                        let repeated = tail.trim_start().starts_with(&s[start..value.start]);
                        while pairs.peek().is_some_and(|pair| pair.start() < part.end) {
                            pairs.next();
                        }
                        let cookie_tail = header
                            && caps[1].eq_ignore_ascii_case("cookie")
                            && pairs.peek().is_some_and(|pair| pair.start() < value.end);
                        if !field.starts_with(['"', '\'', '\\'])
                            && !field.ends_with(';')
                            && (tail.starts_with('&') || repeated)
                            && !cookie_tail
                        {
                            pos = part.end;
                            continue;
                        }
                    }
                }
            }
            if !header || s[value.clone()].trim() != "<redacted>" {
                record(value, &mut quoted_end);
            }
        }
        if queries.is_empty() {
            return;
        }
        // Include the query when matching a preceding value containing '?'.
        // A greedy match starting inside the query must not consume later text.
        quoted_end = 0;
        let mut offset = 0;
        for query in queries.into_iter().chain(std::iter::once(s.len()..s.len())) {
            for caps in rule.captures_iter(&s[offset..query.end]) {
                let full = caps.get(0).unwrap();
                if offset + full.start() >= query.start {
                    break;
                }
                if let Some(value) = credential_value(gate, &caps) {
                    record(offset + value.start..offset + value.end, &mut quoted_end);
                }
            }
            offset = query.end;
        }
    }

    fn collect(&self, original: &str, ranges: &mut Vec<Range<usize>>) {
        let s = &self.text;
        let sig = scan_signals(s.as_bytes());
        for (gate, rule, _) in RULES.iter() {
            // Matches advance in source order per rule. Scan each literal quoted
            // span once, even if decoding introduced many apparent terminators.
            let mut quoted_end = 0;
            let mut record = |value: Range<usize>, quoted_end: &mut usize| {
                let start = self.source[value.start];
                let mut end = self.source[value.end];
                let slash_quote =
                    original[start..].starts_with("\\\"") || original[start..].starts_with("\\'");
                let opener = start + usize::from(slash_quote);
                if start >= *quoted_end
                    && matches!(gate, RuleGate::AuthScheme | RuleGate::CredentialKv)
                    && let Some(&q @ (b'"' | b'\'')) = original.as_bytes().get(opener)
                {
                    let mut escaped = false;
                    *quoted_end = original.len();
                    for (i, b) in original.bytes().enumerate().skip(opener + 1) {
                        if matches!(b, b'\r' | b'\n') || (b == q && escaped == slash_quote) {
                            *quoted_end = i + usize::from(b == q);
                            break;
                        }
                        escaped = b == b'\\' && !escaped;
                    }
                    end = end.max(*quoted_end);
                }
                ranges.push(start..end);
            };
            if !matches!(gate, RuleGate::Email | RuleGate::SessionKv) && gate.may_match(s, sig) {
                if matches!(gate, RuleGate::HeaderKv | RuleGate::CredentialKv) && s.contains('?') {
                    self.collect_query_kv(original, *gate, rule, &mut record);
                } else {
                    for caps in rule.captures_iter(s) {
                        if let Some(value) = credential_value(*gate, &caps) {
                            record(value, &mut quoted_end);
                        }
                    }
                }
            }
        }
        if may_contain_token(s, sig) {
            let paths = url_filter::collect_url_path_ranges(s);
            for m in TOKEN.find_iter(s) {
                if !url_filter::is_excused_url_sk_match(s, m.start(), m.end(), &paths) {
                    ranges.push(self.source[m.start()]..self.source[m.end()]);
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
            view.collect(text, &mut ranges);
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

fn mask(out: &mut Cow<'_, str>, ranges: Vec<Range<usize>>) {
    if ranges.is_empty() {
        return;
    }
    // Bucket by source byte so union is linear across all decoding passes.
    let mut ends = vec![0; out.len() + 1];
    for range in ranges {
        ends[range.start] = ends[range.start].max(range.end);
    }
    let mut masked = String::with_capacity(out.len());
    let mut copied = 0;
    for (start, end) in ends.into_iter().enumerate() {
        if end <= copied {
            continue;
        }
        if start >= copied {
            masked.push_str(&out[copied..start]);
            masked.push_str("<redacted>");
        }
        copied = end;
    }
    masked.push_str(&out[copied..]);
    *out = Cow::Owned(masked);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoded_punctuation_cannot_shorten_source_redactions() {
        for (input, expected) in [
            (
                r#"{"password":"what%21? SECRET words"}"#,
                r#"{"password":<redacted>}"#,
            ),
            (
                r#"{"password":"ab%22 SECRET words"}"#,
                r#"{"password":<redacted>}"#,
            ),
            (r#"password="a%21b? two SECRET""#, "password=<redacted>"),
            ("Cookie%3A a=b?c; sid=SECRETSID", "Cookie%3A <redacted>"),
            (r#"pass%77ord="why? two SECRET""#, "pass%77ord=<redacted>"),
            (r#"Bearer "ab%22 two SECRET""#, "Bearer <redacted>"),
            (
                r#"pass%77ord="a%22 \" SECRET" ok"#,
                "pass%77ord=<redacted> ok",
            ),
        ] {
            assert_eq!(scrub_secrets_only_cow(input), expected);
            assert_eq!(scrub_for_export_cow(input, None), expected);
        }
    }

    #[test]
    fn header_and_escaped_quote_question_marks_are_data() {
        for (input, expected) in [
            (
                "Authorization: Token ab?cd SECRETTAIL a%20b",
                "Authorization: <redacted>",
            ),
            (
                "Authorization%3A Token foo? SECRET",
                "Authorization%3A <redacted>",
            ),
            ("X-Api-Key: a?b SECRETTAIL %20", "X-Api-Key: <redacted>"),
            ("cookie=a; b?c; sid=SECRETSID a%20b", "cookie=<redacted>"),
            (
                r#""Cookie": a; b?c; sid=SECRETSID a%20b"#,
                r#""Cookie": <redacted>"#,
            ),
            (
                r#"{\"password\":\"my why? two SECRET\"} a%20b"#,
                r#"{\"password\":<redacted>} a%20b"#,
            ),
            (
                r#"{"h":"Bear%65r \"ab%22 two SECRET\""}"#,
                r#"{"h":"Bear%65r <redacted>"}"#,
            ),
        ] {
            assert_eq!(scrub_secrets_only_cow(input), expected);
            assert_eq!(scrub_for_export_cow(input, None), expected);
        }
    }

    #[test]
    fn masks_later_headers_and_cookie_pairs_after_query_assignments() {
        for input in [
            "GET /cb?cookie=a&Authorization:Token SECRETVAL a%20b",
            "GET /cb?cookie=a&Authorization: Token SECRETVAL a%20b",
            "GET /cb?cookie%3Da&Authorization%3AToken SECRETVAL",
            "GET /cb?cookie=a&authorization=Token SECRETVAL a%20b",
            "GET /cb?x-api-key=a&Cookie=a=b; sid=SECRETSID a%20b",
            "Why?Cookie=a&b; sid=SECRETSID a%20b",
        ] {
            for out in [
                scrub_secrets_only_cow(input),
                scrub_for_export_cow(input, None),
            ] {
                assert!(
                    out.contains("<redacted>") && !out.contains("SECRET"),
                    "{out}"
                );
                assert!(!out.contains("Authorization: Token"), "{out}");
            }
        }
    }

    #[test]
    fn query_prefix_cannot_shorten_a_header_or_quoted_value() {
        for (input, leak) in [
            (
                "https://h.test/cb?x=1;Authorization:Token SECRETVAL a%20b",
                "SECRETVAL",
            ),
            (
                "GET /cb?x=1;Authorization:Token SECRETVAL\nunrelated \u{1f469}\u{200d}\u{1f4bb}",
                "SECRETVAL",
            ),
            (
                "https://h.test/cb?x=1;Authorization:Digest username=u, response=SECRETVAL a%20b",
                "SECRETVAL",
            ),
            ("Set?Cookie:a=b; sid=SECRETSID\nx a%20b", "SECRETSID"),
            ("Why?X-Api-Key:abc SECRETTAIL a%20b", "SECRETTAIL"),
            (
                "Why?Cookie=a; Authorization:Token SECRETVAL a%20b",
                "SECRETVAL",
            ),
            (r#"Why?password:"two hunter2zz" a%20b"#, "hunter2zz"),
            (r#"Why?password:\"two hunter2zz\" a%20b"#, "hunter2zz"),
        ] {
            for out in [
                scrub_secrets_only_cow(input),
                scrub_for_export_cow(input, None),
            ] {
                assert!(out.contains("<redacted>") && !out.contains(leak), "{out}");
            }
        }
    }

    #[test]
    fn query_keys_with_values_after_whitespace_are_masked() {
        for (input, expected) in [
            (
                "GET /cb?x=1,token: hunter2zz sk-abcdefghijklmnop a%20b",
                "GET /cb?x=1,token: <redacted> <redacted> a%20b",
            ),
            (
                r#"https://h.test/cb?x=1,"password": "two hunter2zz" token%3Dabc"#,
                r#"https://h.test/cb?x=1,"password": <redacted> token%3D<redacted>"#,
            ),
            (
                "https://h.test/cb?x=1;Authorization: Token SECRETVAL next a%20b password%3Dq",
                "https://h.test/cb?x=1;Authorization: <redacted>",
            ),
            (
                "Why?password: hunter2zz pass%77ord=abc",
                "Why?password: <redacted> pass%77ord=<redacted>",
            ),
        ] {
            assert_eq!(scrub_secrets_only_cow(input), expected);
            assert_eq!(scrub_for_export_cow(input, None), expected);
        }
    }

    #[test]
    fn query_values_use_wire_boundaries() {
        for (key, value) in [
            ("password", "ab%26SECRETTAIL"),
            ("password", "%22two%20SECRETWORDS%22"),
            ("authorization", "Token%20SECRET123"),
            ("cookie", "a%3D1%3B%20sid%3DSECRETSID"),
        ] {
            let input = format!("GET /cb?{key}%3D{value}&lang=en");
            assert_eq!(
                scrub_secrets_only_cow(&input),
                format!("GET /cb?{key}%3D<redacted>&lang=en")
            );
        }
        for (a, b) in [("cookie", "cookie"), ("set-cookie", "authorization")] {
            let input = format!("GET /cb?{a}%3Da&{b}%3DSUPERSECRET&lang=en");
            assert_eq!(
                scrub_secrets_only_cow(&input),
                format!("GET /cb?{a}%3D<redacted>&{b}%3D<redacted>&lang=en")
            );
        }
        assert_eq!(scrub("password%3Dabc?SECRET"), "password%3D<redacted>");
        assert_eq!(
            scrub("?cookie%3Da cookie%3Db"),
            "?cookie%3D<redacted> cookie%3D<redacted>"
        );
        let chain = format!(
            "?{}Authorization:Token SECRETVAL a%20b",
            "cookie=\u{9b5a}&".repeat(16384)
        );
        assert!(!scrub_secrets_only_cow(&chain).contains("SECRETVAL"));
        let large = "?password%3Da%26".repeat(16384);
        assert_eq!(scrub(&large), "?password%3D<redacted>");
    }

    #[test]
    fn basic_prose_is_preserved_by_both_secrets_filters() {
        for s in [
            "Basic Options",
            "Basic Output",
            "basic interoperability",
            "basic internationalization",
            "basic responsibilities",
            "basic authentication/authorization",
            "basic implementation/verification",
            "Run basic end-to-end tests",
            "Use basic step-by-step-instructions",
            "Use basic step-by-step instructions",
            "basic 3D modeling",
            "basic read-only",
            "basic HTTP/2",
            "basic OAuth2",
            "basic python3",
            "basic follow-up",
            "basic PostgreSQL",
            "Basic Plan",
            "Basic%20Usage",
            "basic setup",
            "Use basic tests before merging",
            "Run basic tests",
            "a basic idea",
            "basic example",
            "Basic auth is used",
            "basic understanding of rust",
            "basic config",
            r#"basic "foo bar" example"#,
            "password: required",
            "use a bearer token here",
        ] {
            assert!(
                !secret(s, false) && !crate::secrets::looks_like_raw_secret(s, false),
                "{s}"
            );
            assert_eq!(scrub_secrets_only_cow(s), s);
        }
    }

    #[test]
    fn truncated_and_prefixed_basic_credentials_are_masked() {
        for input in [
            "Basic =dXNlcjpwYXNz",
            "Basic -dXNlcjpwYXNz",
            "Basic _dXNlcjpwYXNz",
            "got Basic dXNlcjpwYXNzd [truncated]",
            "Basic .dXNlcjpwYXNzd29yZA==",
            "Basic ~dXNlcjpwYXNzd29yZA==",
            "Basic ...dXNlcjpwYXNzd29yZA==",
            r#"{"h":"Basic \"dXNlcjpwYXNzd29yZA==\""}"#,
            r"Basic \'dXNlcjpwYXNzd29yZA==\'",
        ] {
            assert!(secret(input, false), "{input}");
            assert!(
                crate::secrets::looks_like_raw_secret(input, false),
                "{input}"
            );
            for out in [
                scrub_secrets_only_cow(input),
                scrub_for_export_cow(input, None),
            ] {
                assert!(
                    out.contains("<redacted>") && !out.contains("dXNlcj"),
                    "{out}"
                );
            }
        }
    }

    #[test]
    fn basic_credentials_survive_punctuation_and_empty_usernames() {
        for input in [
            "Basic dXNlcjpwYXNzd29yZA==...",
            "got Basic dXNlcjpwYXNzd29yZA==... retrying",
            "Basic dXNlcjpwYXNzd29yZA==.then",
            "Basic dXNlcjpwYXNzd29yZA..",
            "Basic dXNlcjpwYXNzd29yZA~",
            r#"Basic "dXNlcjpwYXNzd29yZA== ""#,
            "Basic OnBhc3N3b3Jk",
            "Basic OnNlY3JldGtleQ",
            "Basic OnBhc3M",
            "Basic w7w6cA",
            "Basic dTpw==",
            "Basic dTpw",
        ] {
            assert!(
                secret(input, false) && crate::secrets::looks_like_raw_secret(input, false),
                "{input}"
            );
            for out in [
                scrub_secrets_only_cow(input),
                scrub_for_export_cow(input, None),
            ] {
                assert_eq!(
                    out,
                    if input.starts_with("got") {
                        "got Basic <redacted> retrying"
                    } else {
                        "Basic <redacted>"
                    }
                );
            }
        }
    }

    #[test]
    fn incomplete_and_encoded_secrets_are_masked_in_both_views() {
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
            if input.contains("Basic dXN") {
                assert!(
                    crate::secrets::looks_like_raw_secret(input, false),
                    "{input}"
                );
            }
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
    fn token_key_boundaries() {
        for s in [
            "token: SECRETVAL",
            "/token:SECRETVAL",
            "accessToken:SECRETVAL",
            "api_token:SECRETVAL",
        ] {
            assert!(secret(s, false), "{s}");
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
            "org/longtoken:latest",
            "use bearer token... here",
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
