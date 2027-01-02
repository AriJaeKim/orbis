use super::*;

#[test]
fn scrub_removes_bearer_header_and_assignments() {
    let out = scrub_colab_text("RuntimeError: Authorization: Bearer SECRET token=SECRET");
    assert!(!out.contains("SECRET"), "{out}");
    assert!(out.starts_with("RuntimeError:"), "{out}");
}

#[test]
fn scrub_handles_key_assignments_urls_and_plain_text() {
    let out = scrub_colab_text("failed key=abc123 api_key=zzz https://colab.example/t/abc see log");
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

#[test]
fn scrub_redacts_double_and_single_quoted_multi_word_secrets() {
    let out = scrub_colab_text(
        r#"token="my secret value" password='hunter two' api_key="a \"nested\" tailval" done"#,
    );
    for leaked in [
        "my", "secret", "value", "hunter", "two", "nested", "tailval",
    ] {
        assert!(!out.contains(leaked), "leaked {leaked} in {out}");
    }
    assert!(out.ends_with("done"), "{out}");

    let escaped = scrub_colab_text(r#"{\"token\": \"esc one two\", \"ok\": true}"#);
    assert!(
        !escaped.contains("esc") && !escaped.contains("one") && !escaped.contains("two"),
        "{escaped}"
    );
    assert!(escaped.contains("true}"), "{escaped}");

    let auth = scrub_colab_text(r#"Authorization: "Bearer super secret tok" after"#);
    assert!(
        !auth.contains("super") && !auth.contains("secret") && !auth.contains("tok"),
        "{auth}"
    );
    assert!(auth.ends_with("after"), "{auth}");

    let single = scrub_colab_text(r#"token: 'it\'s private here' ok"#);
    assert!(
        !single.contains("private") && !single.contains("here"),
        "{single}"
    );
    assert!(single.ends_with("ok"), "{single}");

    let unterminated = scrub_colab_text(r#"token="unterminated secret tail"#);
    assert!(
        !unterminated.contains("unterminated")
            && !unterminated.contains("secret")
            && !unterminated.contains("tail"),
        "{unterminated}"
    );
}

#[test]
fn scrub_redacts_multi_cookie_and_set_cookie_headers() {
    let cookie = scrub_colab_text("Cookie: a=1; session=secret; b=2\nRuntimeError: boom");
    for leaked in ["a=1", "session", "secret", "b=2"] {
        assert!(!cookie.contains(leaked), "leaked {leaked} in {cookie}");
    }
    assert!(cookie.ends_with("RuntimeError: boom"), "{cookie}");

    let set_cookie = scrub_colab_text(
        "Set-Cookie: sid=s3cr3t; Path=/; HttpOnly; SameSite=Strict, other=topsecret\nnext ok",
    );
    for leaked in ["sid", "s3cr3t", "other", "topsecret", "Path=/", "HttpOnly"] {
        assert!(
            !set_cookie.contains(leaked),
            "leaked {leaked} in {set_cookie}"
        );
    }
    assert!(set_cookie.ends_with("next ok"), "{set_cookie}");

    let json_cookie = scrub_colab_text(r#"{"Cookie": "a=1; session=secret; b=2", "status": 500}"#);
    for leaked in ["a=1", "session", "secret", "b=2"] {
        assert!(
            !json_cookie.contains(leaked),
            "leaked {leaked} in {json_cookie}"
        );
    }
    assert!(json_cookie.ends_with("500}"), "{json_cookie}");

    let quoted_single = scrub_colab_text("'Cookie: a=1; session=secret; b=2' done");
    for leaked in ["a=1", "session", "secret", "b=2"] {
        assert!(
            !quoted_single.contains(leaked),
            "leaked {leaked} in {quoted_single}"
        );
    }
    assert!(quoted_single.ends_with("done"), "{quoted_single}");

    let quoted_first = scrub_colab_text(r#"Cookie: "a=1"; session=secret; b=2"#);
    for leaked in ["a=1", "session", "secret", "b=2"] {
        assert!(
            !quoted_first.contains(leaked),
            "leaked {leaked} in {quoted_first}"
        );
    }

    let glued = scrub_colab_text("Cookie:a=1; session=secret; b=2");
    for leaked in ["a=1", "session", "secret", "b=2"] {
        assert!(!glued.contains(leaked), "leaked {leaked} in {glued}");
    }
}

#[test]
fn scrub_carries_multiline_credentials_and_quotes_across_newlines() {
    for sample in [
        "password:\nLEAK",
        "Token:\n  LEAK",
        "Authorization: Bearer\n LEAK",
        "token=\"first\nLEAK\"",
    ] {
        let out = scrub_colab_text(sample);
        assert!(!out.contains("LEAK"), "leaked in {out} from {sample:?}");
        assert!(!out.contains("first"), "leaked in {out} from {sample:?}");
    }

    let quoted_cookie = scrub_colab_text("'Cookie: a=1;\nsession=LEAK' done");
    assert!(
        !quoted_cookie.contains("a=1") && !quoted_cookie.contains("LEAK"),
        "{quoted_cookie}"
    );
    assert!(quoted_cookie.ends_with("done"), "{quoted_cookie}");

    let unquoted_cookie = scrub_colab_text("Cookie: a=1; session=LEAK\nRuntimeError: boom");
    assert!(!unquoted_cookie.contains("LEAK"), "{unquoted_cookie}");
    assert!(
        unquoted_cookie.ends_with("RuntimeError: boom"),
        "{unquoted_cookie}"
    );
}

#[test]
fn scrub_redacts_secret_named_first_cookie_quoted_cookie_and_cookies_variants() {
    for sample in [
        "Cookie:csrf_token=x; sid=LEAK",
        r#"{"Cookie":"csrf_token=x; sid=LEAK"}"#,
        r#"Cookie: "a b"; session=LEAK"#,
        "Cookies: a=1; session=LEAK",
        "Cookie2: csrf_token=x; sid=LEAK",
        "Set-Cookie2: csrf_token=x; sid=LEAK",
    ] {
        let out = scrub_colab_text(sample);
        for leaked in ["LEAK", "sid=", "session=", "=x", "a=1"] {
            assert!(
                !out.contains(leaked),
                "leaked {leaked} in {out} from {sample}"
            );
        }
    }

    let json_with_tail = scrub_colab_text(r#"{"Cookie":"csrf_token=x; sid=LEAK","status":500}"#);
    assert!(
        !json_with_tail.contains("LEAK") && !json_with_tail.contains("sid="),
        "{json_with_tail}"
    );
    assert!(
        json_with_tail.ends_with("\"status\":500}"),
        "{json_with_tail}"
    );
}

#[test]
fn scrub_redacts_all_secrets_in_compact_json_and_comma_separated_tokens() {
    let multi_spaced = scrub_colab_text(r#"{"token":"a b","password":"c LEAK"}"#);
    for leaked in ["\"a", "b\"", "\"c", "LEAK"] {
        assert!(
            !multi_spaced.contains(leaked),
            "leaked {leaked} in {multi_spaced}"
        );
    }

    let second_spaced = scrub_colab_text(r#"{"token":"abc","password":"hunter LEAK"}"#);
    for leaked in ["abc", "hunter", "LEAK"] {
        assert!(
            !second_spaced.contains(leaked),
            "leaked {leaked} in {second_spaced}"
        );
    }

    let after_non_secret = scrub_colab_text(r#"{"status":500,"token":"LEAK"}"#);
    assert!(!after_non_secret.contains("LEAK"), "{after_non_secret}");
    assert!(
        after_non_secret.contains("\"status\":500"),
        "{after_non_secret}"
    );

    for extra in [
        r#"{"status":500,"token": "LEAK"}"#,
        r#"{"nested":{"token":"LEAK"}}"#,
        "status=500,token=LEAK",
        r#"token="a b",password="c LEAK""#,
    ] {
        let out = scrub_colab_text(extra);
        assert!(!out.contains("LEAK"), "leaked in {out} from {extra}");
    }
}

#[test]
fn scrub_redacts_empty_equals_assignment_next_line_token() {
    for sample in [
        "token=\nLEAK",
        "token=\n LEAK tail",
        "API_TOKEN=\nLEAK ok",
        "custom_flag=\nLEAK ok",
    ] {
        let out = scrub_colab_text(sample);
        assert!(!out.contains("LEAK"), "leaked in {out} from {sample:?}");
    }
    assert!(scrub_colab_text("token=\nLEAK tail").ends_with("tail"));
}

#[test]
fn scrub_redacts_following_token_after_bearer_and_basic_forms() {
    for sample in [
        "token: Bearer LEAK ok",
        "auth: Basic LEAK ok",
        "Authorization = Bearer LEAK ok",
        "Bearer: LEAK ok",
        r#""Bearer" LEAK ok"#,
        r#"'basic' LEAK ok"#,
        "header: Bearer LEAK ok",
        "\"Authorization\": Bearer LEAK ok",
        r#"token: "Bearer" LEAK ok"#,
        "Authorization = Basic LEAK ok",
    ] {
        let out = scrub_colab_text(sample);
        assert!(!out.contains("LEAK"), "leaked in {out} from {sample}");
        assert!(out.ends_with("ok"), "truncated tail in {out} from {sample}");
    }
}

#[test]
fn scrub_redacts_glued_comma_ipv6_and_userinfo_urls() {
    for sample in [
        "Request(https://colab.example/t/LEAK) done",
        "git+https://colab.example/t/LEAK done",
        "url=https://colab.example/t/LEAK done",
        "https://colab.example/t/a,LEAK done",
        "http://[::1]:8080/t/LEAK done",
        "postgres://user:p,ass@host done",
        "redis://user:p,a]s)s@host:6379/0 done",
        r#"{"dsn":"postgres://user:p,ass@host","url":"https://colab.example/t/a,LEAK"} done"#,
    ] {
        let out = scrub_colab_text(sample);
        for leaked in ["LEAK", "colab.example", "p,ass", "p,a]s)s", "user:"] {
            assert!(
                !out.contains(leaked),
                "leaked {leaked} in {out} from {sample}"
            );
        }
        assert!(out.ends_with("done"), "missing tail in {out} from {sample}");
    }
}

#[test]
fn scrub_redacts_secrets_in_prefixes_before_embedded_urls_and_userinfo() {
    for sample in [
        "password:LEAK,https://h/x",
        "Client(auth='LEAK',url='https://h')",
        "Cookie:session=LEAK;url=https://h",
        "password:LEAK,postgres://u:p@h",
    ] {
        let out = scrub_colab_text(sample);
        for leaked in ["LEAK", "u:p", "https://h"] {
            assert!(
                !out.contains(leaked),
                "leaked {leaked} in {out} from {sample}"
            );
        }
    }
}

#[test]
fn scrub_rearms_when_consumed_redact_next_word_is_itself_a_secret_marker() {
    for sample in [
        "token=\npassword: LEAK",
        "custom_flag=\npassword: LEAK",
        "token=\nAuthorization: Bearer LEAK",
        "custom_flag=\nCookie: session=LEAK; a=1",
        "token=\nBearer LEAK",
    ] {
        let out = scrub_colab_text(sample);
        assert!(!out.contains("LEAK"), "leaked in {out} from {sample:?}");
    }
}

#[test]
fn scrub_preserves_redact_next_across_punctuation_and_quoted_header_tuples() {
    for sample in [
        r#"["Bearer", "LEAK"]"#,
        "Bearer, LEAK",
        "(Bearer) LEAK",
        r#"("Authorization", "LEAK")"#,
        "[('Authorization', 'token LEAK')]",
    ] {
        let out = scrub_colab_text(sample);
        assert!(!out.contains("LEAK"), "leaked in {out} from {sample}");
    }
}
