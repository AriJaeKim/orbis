//! Prepare a document for a sandboxed srcdoc iframe. Scripts remain untrusted.
use crate::html_render_safety::{HtmlRenderRefusal, MAX_PAGE_BYTES, validate_html_document};
use fw_contract::media::{HtmlPreviewPrepareRequest, HtmlPreviewPrepareResponse};
use fw_http_proto::{
    Response, SCHEMA_VERSION, error, json_bytes_response, parse_json_body_with_limit,
};
use html5gum::{DefaultEmitter, Token, Tokenizer};
use std::fs::File;

const INLINE_LIMIT: usize = 2 * 1024 * 1024;
// A single ASCII byte may be escaped as six JSON bytes.
pub(crate) const MAX_BODY: usize = INLINE_LIMIT * 6 + 1024;
pub(crate) const CSP: &str = concat!(
    "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; ",
    "img-src data: blob:; media-src data: blob:; font-src data:; connect-src 'none'; ",
    "frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';"
);

pub(crate) fn respond(
    query: Option<&str>,
    body: &[u8],
    open: impl FnOnce(&str) -> Result<File, Response>,
) -> Response {
    if query.is_some_and(|s| !s.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    prepare(body, open).unwrap_or_else(|response| response)
}

fn prepare(
    body: &[u8],
    open: impl FnOnce(&str) -> Result<File, Response>,
) -> Result<Response, Response> {
    let HtmlPreviewPrepareRequest { html, path, title } =
        parse_json_body_with_limit(body, MAX_BODY)?;
    let bytes = match (html, path) {
        (Some(html), None) => {
            if html.len() > INLINE_LIMIT {
                return Err(error(413, "payload_too_large"));
            }
            html.into_bytes()
        }
        (None, Some(path)) => {
            let file = open(&path)?;
            if file
                .metadata()
                .map_err(|_| error(503, "media_unavailable"))?
                .len()
                > MAX_PAGE_BYTES
            {
                return Err(error(413, "payload_too_large"));
            }
            crate::storage::read_bounded(file, MAX_PAGE_BYTES as usize).map_err(|e| {
                if e.kind() == std::io::ErrorKind::InvalidData {
                    error(413, "payload_too_large")
                } else {
                    error(503, "media_unavailable")
                }
            })?
        }
        _ => return Err(error(400, "invalid_request")),
    };
    let html = validate_html_document(&bytes).map_err(|reason| match reason {
        HtmlRenderRefusal::NotHtmlDocument => error(400, "invalid_html_document"),
        HtmlRenderRefusal::TooLarge { .. } => error(413, "payload_too_large"),
        HtmlRenderRefusal::ViewportHeight { .. } => error(400, "viewport_height_not_allowed"),
    })?;
    let srcdoc = lock_document(html.trim_start_matches('\u{feff}'))
        .ok_or_else(|| error(400, "invalid_html_document"))?;
    let prepared = HtmlPreviewPrepareResponse {
        ok: true,
        schema_version: SCHEMA_VERSION,
        title: title.unwrap_or_else(|| "HTML preview".into()),
        byte_len: bytes.len() as u64,
        source: String::from_utf8(bytes).expect("validated UTF-8"),
        csp: CSP.into(),
        sandbox: "allow-scripts".into(),
        warnings: Vec::new(),
        srcdoc,
    };
    Ok(json_bytes_response(
        200,
        serde_json::to_vec(&prepared).expect("serializable preview"),
    ))
}

// Splice token spans, preserving original attribute quoting, script source and comments.
// Insert before the first non-prologue token, even when <head> is omitted or appears late.
fn lock_document(html: &str) -> Option<String> {
    let mut emitter = DefaultEmitter::<usize>::new_with_span();
    emitter.naively_switch_states(true);
    let policy = format!(r#"<meta http-equiv="Content-Security-Policy" content="{CSP}">"#);
    let mut out = String::with_capacity(html.len() + policy.len() + 13);
    let mut cursor = 0;
    let mut prologue = true;
    let mut insertion = 0;
    let mut explicit_head = false;
    for token in Tokenizer::new_with_emitter(html, emitter) {
        let Ok(token) = token;
        if prologue {
            match &token {
                Token::Error(_) | Token::Comment(_) => continue,
                Token::String(text) if text.value.iter().all(u8::is_ascii_whitespace) => continue,
                Token::Doctype(tag) => {
                    insertion = tag.span.end;
                    continue;
                }
                Token::StartTag(tag) if tag.name.as_slice() == b"html" => {
                    insertion = tag.span.end;
                    continue;
                }
                Token::StartTag(tag) if tag.name.as_slice() == b"head" => {
                    insertion = tag.span.end;
                    explicit_head = true;
                }
                _ => {}
            }
            prologue = false;
        }
        let Token::StartTag(tag) = token else {
            continue;
        };
        let strip = match tag.name.as_slice() {
            b"base" => true,
            b"meta" => tag.attributes.iter().any(|(key, value)| {
                key.as_slice() == b"http-equiv"
                    && value
                        .value
                        .as_slice()
                        .trim_ascii()
                        .eq_ignore_ascii_case(b"content-security-policy")
            }),
            _ => false,
        };
        if strip {
            out.push_str(html.get(cursor..tag.span.start)?);
            cursor = tag.span.end;
        }
    }
    out.push_str(html.get(cursor..)?);
    if !out.is_char_boundary(insertion) {
        return None;
    }
    if explicit_head {
        out.insert_str(insertion, &policy);
    } else {
        out.insert_str(insertion, &format!("<head>{policy}</head>"));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, Snapshot, route_with_workspace_roots_and_web_host};
    use crate::storage::tests::{RedirectGuard, TempDir};
    use crate::workspace_routes::WorkspaceRoots;
    use serde_json::{Value, json};

    #[test]
    fn policy_is_first_and_author_tags_are_removed_without_rewriting_script_or_comments() {
        let policy = format!(r#"<meta http-equiv="Content-Security-Policy" content="{CSP}">"#);
        let html = concat!(
            "<!DOCTYPE html>\r\n<html lang='en'><HEAD data-a='>'>",
            "<base href='x>y'><meta charset=utf-8><MeTa content='a>b' HTTP-EQUIV=Content-Security-Policy>",
            "</head><body><!-- <base> --><script>let s='<base>'</script>",
            "<BASE/><meta http-equiv='content-security-&#112;olicy' content='x'>ok</body></html>"
        );
        assert_eq!(
            lock_document(html).unwrap(),
            format!(
                "<!DOCTYPE html>\r\n<html lang='en'><HEAD data-a='>'>{policy}<meta charset=utf-8></head><body><!-- <base> --><script>let s='<base>'</script>ok</body></html>"
            )
        );
        let expected = format!("<html><head>{policy}</head><body>ok");
        assert_eq!(lock_document("<html><body>ok").unwrap(), expected);
        assert_eq!(lock_document(&expected).unwrap(), expected);
    }

    #[test]
    fn html_prepare_uses_authenticated_workspace_and_validates_both_inputs() {
        let dir = TempDir::new("html-prepare");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let _link = RedirectGuard::new(project.join("link"), dir.path());
        let mut roots = WorkspaceRoots::new();
        roots.insert("repo", project.clone());
        let html = "\u{feff}<html><head><base href='x'></head><body>caf\u{e9}!</body></html>";
        for name in ["demo.htm", "demo.txt", "token.html"] {
            std::fs::write(project.join(name), html).unwrap();
        }
        std::fs::write(dir.path().join("outside.html"), html).unwrap();
        File::create(project.join("large.html"))
            .unwrap()
            .set_len(MAX_PAGE_BYTES + 1)
            .unwrap();
        let key = "html-prepare-private-token-0123456789";
        let token = BearerToken::new(key).unwrap();
        let send = |input: Value, auth| {
            let body = input.to_string();
            let header = if auth {
                format!("Authorization: Bearer {key}\r\n")
            } else {
                String::new()
            };
            let raw = format!(
                "POST /v1/preview/html/prepare HTTP/1.1\r\nHost: localhost\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let empty = json!({});
            route_with_workspace_roots_and_web_host(
                raw.as_bytes(),
                &Snapshot {
                    status: &empty.clone().into(),
                    providers: &empty,
                },
                Some(&roots),
                None,
                Some(&token),
                chrono::Utc::now(),
            )
        };
        assert_eq!(send(json!({"html":html}), false).status, 401);
        for input in [
            json!({"html":html, "title":"Demo"}),
            json!({"path":"workspace://repo/demo.htm", "title":"Demo"}),
        ] {
            let resp = send(input, true);
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
            let value: Value = serde_json::from_slice(&resp.body).unwrap();
            let result = value["srcdoc"].as_str().unwrap();
            assert_eq!(value["title"], "Demo");
            assert_eq!(value["source"], html);
            assert_eq!(value["byte_len"], html.len());
            assert_eq!(value["sandbox"], "allow-scripts");
            assert_eq!(value["csp"], CSP);
            assert_eq!(value["warnings"], json!([]));
            assert!(result.contains(CSP) && !result.contains("<base"));
            assert!(value.get("size_bytes").is_none());
        }
        assert_eq!(send(json!({"title":"Missing"}), true).status, 400);
        assert_eq!(send(json!({"path":"large.html"}), true).status, 413);
        for unit in ["vh", "dvh", "lvh", "svh"] {
            assert_eq!(
                send(
                    json!({"html":format!("<html><style>p{{height:100{unit}}}</style>")}),
                    true
                )
                .status,
                400
            );
        }
        for path in ["link/outside.html", "token.html", "../outside.html"] {
            assert_eq!(send(json!({"path":path}), true).status, 403);
        }
        assert_eq!(send(json!({"path":"demo.txt"}), true).status, 415);
        assert_eq!(send(json!({"html":"invalid"}), true).status, 400);
        assert_eq!(
            send(json!({"html":html,"path":"demo.htm"}), true).status,
            400
        );
        assert_eq!(
            send(json!({"html":"a".repeat(INLINE_LIMIT+1)}), true).status,
            413
        );
    }
}
