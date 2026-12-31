use super::{OsStr, OsString, invalid, io};

pub const DEFAULT_BONSAI_BASE_URL: &str = "http://127.0.0.1:8089";

pub(super) fn chat_url(configured: Option<OsString>) -> io::Result<String> {
    let base = configured
        .as_deref()
        .unwrap_or_else(|| OsStr::new(DEFAULT_BONSAI_BASE_URL));
    let port = base
        .to_str()
        .and_then(|url| url.strip_prefix("http://127.0.0.1:"))
        .map(|s| s.strip_suffix('/').unwrap_or(s))
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or_else(|| invalid("BONSAI_BASE_URL must be an HTTP loopback origin with a port"))?;
    Ok(format!("http://127.0.0.1:{port}/v1/chat/completions"))
}

#[cfg(test)]
mod tests {
    use super::super::*;
    const PROMPT: &str = "--model=\"other\" & echo $HOME\n--help | %PATH% 🪴";

    #[test]
    fn bonsai_config_requires_a_loopback_origin() {
        let build = |base: &str| {
            build_request_with_env(Provider::Bonsai, "bonsai", None, "hi", |key| {
                assert_eq!(key, "BONSAI_BASE_URL");
                Some(base.into())
            })
        };
        let DirectRequest::Http { url, .. } = build("http://127.0.0.1:9876/").unwrap() else {
            panic!()
        };
        assert_eq!(url, "http://127.0.0.1:9876/v1/chat/completions");
        for bad in [
            "",
            "http://example.org:8089",
            "http://127.0.0.1:1@example.org",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:80/path",
        ] {
            assert!(build(bad).is_err());
        }
    }

    #[test]
    fn bonsai_posts_escaped_chat_to_loopback() {
        let prompt = format!("{PROMPT}\\\t\u{7}\r");
        let DirectRequest::Http { url, body, timeout } =
            build_request_with_env(Provider::Bonsai, "bonsai-2.5-27b", None, &prompt, |_| None)
                .unwrap()
        else {
            panic!("expected HTTP")
        };
        assert_eq!(url, "http://127.0.0.1:8089/v1/chat/completions");
        assert_eq!(timeout, Duration::from_secs(75));
        let json = parse_strict(body.as_bytes(), Limits::default()).unwrap();
        assert_eq!(json["model"], "bonsai-2.5-27b");
        assert_eq!(json["messages"][0]["content"], prompt);
        assert_eq!(json["messages"][0]["role"], "user");
        assert_eq!(json["stream"], false);
    }

}
