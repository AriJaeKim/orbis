use super::*;

#[test]
fn submission_dedup_is_thread_scoped_with_an_exact_ttl() {
    let mut dedup = SubmissionDeduplicator::default();
    let now = Instant::now();
    let ttl = Duration::from_secs(REQUEST_ID_DEDUP_TTL_SECS);
    assert!(!dedup.contains("thread-a", "req", now));
    dedup.record_accepted("thread-a", "req", now);
    assert!(!dedup.contains("thread-b", "req", now));
    assert!(dedup.contains("thread-a", "req", now + ttl - Duration::from_nanos(1)));
    assert!(!dedup.contains("thread-a", "req", now + ttl));
    assert!(dedup.accepted.is_empty());
}

#[test]
fn submission_dedup_evicts_oldest_without_refresh_on_duplicate() {
    let mut dedup = SubmissionDeduplicator::default();
    let now = Instant::now();
    for index in 0..MAX_TRACKED_REQUEST_IDS {
        dedup.record_accepted("thread", &format!("req-{index}"), now);
    }
    assert!(dedup.contains("thread", "req-0", now));
    dedup.record_accepted("thread", "new-req", now);
    assert_eq!(dedup.accepted.len(), MAX_TRACKED_REQUEST_IDS);
    assert!(!dedup.contains("thread", "req-0", now));
    assert!(dedup.contains("thread", "req-1", now));
    assert!(dedup.contains("thread", "new-req", now));
}

#[test]
fn sanitize_handoff_redacts_inline_secret_values() {
    for (input, expected) in [
        (
            "user: bob, password: hunter2",
            "user: bob, password: <redacted>",
        ),
        (
            r#"{"user":"bob","token":"abc123def"}"#,
            r#"{"user":"bob","token":"<redacted>"}"#,
        ),
        (
            r#"curl -H "X-Foo: 1" -H "Authorization: Bearer abc""#,
            r#"curl -H "X-Foo: 1" -H "Authorization: <redacted>""#,
        ),
        (
            "At 10:30 the password: hunter2 worked",
            "At 10:30 the password: <redacted>",
        ),
        (
            r#"password: first, 'token': 'second', user: bob"#,
            r#"password: <redacted>, 'token': '<redacted>', user: bob"#,
        ),
        (
            r#"{"headers":{"X-Custom":"secret-value"},"user":"bob","token":"escaped\"value"}"#,
            r#"{"headers":<redacted>,"user":"bob","token":"<redacted>"}"#,
        ),
    ] {
        assert_eq!(sanitize_handoff(input).unwrap(), expected);
    }
}

#[test]
fn sanitize_handoff_redacts_markdown_auth_schemes_passphrases_multiline_and_compound_keys() {
    // 1. Markdown bold/italic/code markup after `:` must not block redacting the real value.
    let md = sanitize_handoff("- **Password:** hunter2, user: bob").unwrap();
    assert_eq!(md, "- **Password:** <redacted>, user: bob");
    assert!(!md.contains("hunter2"));

    let md_italic = sanitize_handoff("- _Password:_ hunter2, user: bob").unwrap();
    assert_eq!(md_italic, "- _Password:_ <redacted>, user: bob");

    let md_code = sanitize_handoff("- `Password:` hunter2, user: bob").unwrap();
    assert_eq!(md_code, "- `Password:` <redacted>, user: bob");

    // 2. Every auth scheme (Token, Digest, Basic, Bearer, etc.) is redacted in full.
    let auth_token = sanitize_handoff("Use header Authorization: Token abc123opaque").unwrap();
    assert_eq!(auth_token, "Use header Authorization: <redacted>");
    assert!(!auth_token.contains("abc123opaque"));

    let auth_digest = sanitize_handoff(
        r#"Use header Authorization: Digest username="Mufasa", response="6629fae49393""#,
    )
    .unwrap();
    assert_eq!(auth_digest, "Use header Authorization: <redacted>");
    assert!(!auth_digest.contains("Mufasa"));
    assert!(!auth_digest.contains("6629fae49393"));

    // 3. Multi-word passphrases after a forbidden key are redacted up to delimiter or EOL.
    let phrase = sanitize_handoff("the password: correct horse battery staple").unwrap();
    assert_eq!(phrase, "the password: <redacted>");
    for leaked in ["correct", "horse", "battery", "staple"] {
        assert!(!phrase.contains(leaked));
    }

    // 4. Empty value on forbidden-key line redacts the next non-empty line.
    assert!(matches!(
        sanitize_handoff("password:\n  hunter2"),
        Err(StoreError::InvalidInput(_))
    ));
    let multiline = sanitize_handoff("Continue task.\npassword:\n  hunter2\nNext.").unwrap();
    assert_eq!(multiline, "Continue task.\n<redacted>\n<redacted>\nNext.");
    assert!(!multiline.contains("hunter2"));

    let multiline_blank =
        sanitize_handoff("Continue task.\n- **Password:**\n\n  hunter2\nNext.").unwrap();
    assert_eq!(
        multiline_blank,
        "Continue task.\n<redacted>\n\n<redacted>\nNext."
    );
    assert!(!multiline_blank.contains("hunter2"));

    // 5. Compound keys with `=` and short `pwd:` keys are redacted.
    assert!(matches!(
        sanitize_handoff("myPassword=hunter2"),
        Err(StoreError::InvalidInput(_))
    ));
    let compound_inline = sanitize_handoff("Use myPassword=hunter2, user: bob").unwrap();
    assert_eq!(compound_inline, "Use myPassword=<redacted>, user: bob");
    assert!(!compound_inline.contains("hunter2"));

    assert!(matches!(
        sanitize_handoff("pwd: hunter2"),
        Err(StoreError::InvalidInput(_))
    ));
    let pwd_inline = sanitize_handoff("user: bob, pwd: hunter2").unwrap();
    assert_eq!(pwd_inline, "user: bob, pwd: <redacted>");
    assert!(!pwd_inline.contains("hunter2"));
}

#[test]
fn sanitize_handoff_blocks_escaped_quote_multi_tick_doubled_quote_and_fence_bypasses() {
    // 1. Escaped quotes inside quoted headers must not terminate redaction early.
    let digest_escaped = sanitize_handoff(
        r#"curl -H "Authorization: Digest username=\"Mufasa\", response=\"6629fae49393\"""#,
    )
    .unwrap();
    assert_eq!(digest_escaped, r#"curl -H "Authorization: <redacted>""#);
    assert!(!digest_escaped.contains("Mufasa"));
    assert!(!digest_escaped.contains("6629fae49393"));

    let secret_escaped = sanitize_handoff(r#"curl -H "X-Secret: foo\"bar""#).unwrap();
    assert_eq!(secret_escaped, r#"curl -H "X-Secret: <redacted>""#);
    assert!(!secret_escaped.contains("foo"));
    assert!(!secret_escaped.contains("bar"));

    let single_escaped = sanitize_handoff(r#"curl -H 'X-Secret: foo\'bar'"#).unwrap();
    assert_eq!(single_escaped, r#"curl -H 'X-Secret: <redacted>'"#);
    assert!(!single_escaped.contains("foo"));
    assert!(!single_escaped.contains("bar"));

    // 2. Multi-backtick spans and doubled quotes must not bypass redaction.
    let double_ticks = sanitize_handoff("user: bob, password: ``hunter2``, role: dev").unwrap();
    assert_eq!(
        double_ticks,
        "user: bob, password: ``<redacted>``, role: dev"
    );
    assert!(!double_ticks.contains("hunter2"));

    let nested_ticks =
        sanitize_handoff("user: bob, password: ``my`secret``, role: dev").unwrap();
    assert_eq!(
        nested_ticks,
        "user: bob, password: ``<redacted>``, role: dev"
    );
    assert!(!nested_ticks.contains("secret"));

    let unclosed_ticks = sanitize_handoff("user: bob, password: ``hunter2").unwrap();
    assert_eq!(unclosed_ticks, "user: bob, password: <redacted>");
    assert!(!unclosed_ticks.contains("hunter2"));

    let doubled_quotes =
        sanitize_handoff(r#"user: bob, password: ""hunter2"", role: dev"#).unwrap();
    assert_eq!(
        doubled_quotes,
        r#"user: bob, password: ""<redacted>"", role: dev"#
    );
    assert!(!doubled_quotes.contains("hunter2"));

    let doubled_unclosed = sanitize_handoff(r#"user: bob, password: ""hunter2"#).unwrap();
    assert_eq!(doubled_unclosed, "user: bob, password: <redacted>");
    assert!(!doubled_unclosed.contains("hunter2"));

    let doubled_single =
        sanitize_handoff("user: bob, password: ''hunter2'', role: dev").unwrap();
    assert_eq!(
        doubled_single,
        "user: bob, password: ''<redacted>'', role: dev"
    );
    assert!(!doubled_single.contains("hunter2"));

    // Legitimate empty quoted value in JSON still preserves surrounding fields.
    let empty_json = sanitize_handoff(r#"{"password":"","user":"bob"}"#).unwrap();
    assert_eq!(empty_json, r#"{"password":"<redacted>","user":"bob"}"#);

    // 3. Empty-value next-line edge cases: lone closing enclosing_quote, markdown fence, chained headers.
    let lone_quote_next =
        sanitize_handoff("Continue task.\n\"Password:\"\nhunter2\nNext.").unwrap();
    assert_eq!(
        lone_quote_next,
        "Continue task.\n<redacted>\n<redacted>\nNext."
    );
    assert!(!lone_quote_next.contains("hunter2"));

    let fenced_secret =
        sanitize_handoff("Continue task.\nPassword:\n```\nhunter2\n```\nNext.").unwrap();
    assert_eq!(
        fenced_secret,
        "Continue task.\n<redacted>\n<redacted>\n<redacted>\n```\nNext."
    );
    assert!(!fenced_secret.contains("hunter2"));

    let fenced_lang =
        sanitize_handoff("Continue task.\nPassword:\n```text\nhunter2\n```\nNext.").unwrap();
    assert!(!fenced_lang.contains("hunter2"));
    assert!(fenced_lang.contains("Next."));

    let chained_headers =
        sanitize_handoff("Continue task.\nCredentials:\nPassword:\nhunter2\nNext.").unwrap();
    assert_eq!(
        chained_headers,
        "Continue task.\n<redacted>\n<redacted>\n<redacted>\nNext."
    );
    assert!(!chained_headers.contains("hunter2"));
}

#[test]
fn sanitize_handoff_redacts_standalone_passphrases() {
    assert_eq!(
        sanitize_handoff("Continue the task.\nPassword: multiword passphrase").unwrap(),
        "Continue the task.\n<redacted>"
    );
}
