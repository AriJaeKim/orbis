//! Dashboard-only boot policy. The import map pins the two vendored Three.js
//! modules. Its hash covers the literal map, including the normalized newlines.
use super::{AssetStamp, WebHostConfig, respond_web_ui_asset};

pub(super) const CSP: &str = concat!(
    "default-src 'self'; script-src 'self' 'sha256-W4eD+3vtGZ6akO4scGU4gWVx/FDCD4ujUG9ZJ6T+6gM='; ",
    "script-src-attr 'none'; style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' data: blob: https:; media-src 'self' blob:; frame-src 'self'; font-src 'self' data:; ",
    "connect-src 'self' https://*:*/v1/health http://localhost:*/v1/health ",
    "http://127.0.0.1:*/v1/health; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
);

// A fixed network document starts a new CSP context. No preview text is
// reflected by this route, even if opened directly outside the dashboard.
pub(super) fn preview_frame() -> super::Response {
    let body = include_bytes!("preview-frame.html").to_vec();
    let csp = format!(
        "{} sandbox allow-scripts; frame-ancestors 'self'",
        crate::preview_routes::html_prepare::CSP
    );
    super::Response {
        status: 200,
        headers: vec![
            ("Content-Type", super::WEB_UI_CONTENT_TYPE_HTML.into()),
            ("Content-Length", body.len().to_string()),
            ("Content-Security-Policy", csp),
            ("Cache-Control", "no-store".into()),
            ("Referrer-Policy", "no-referrer".into()),
            ("X-Content-Type-Options", "nosniff".into()),
            ("Connection", "close".into()),
        ],
        body,
    }
}

const STYLE_LINK: &str =
    r#"<link id="fwBootStyle" rel="stylesheet" href="/assets/bundles/boot.css">"#;
const STYLE_PATH: &str = "bundles/boot.css";

/// Only the opt-in dashboard may inline this fixed, allowlisted sheet. Resolve
/// through the normal asset route so overlays and the embedded build stay equal.
/// Track every part even when a missing or oversized asset leaves the link intact.
pub(super) fn compile(cfg: &WebHostConfig, raw: &mut Vec<u8>) -> Vec<AssetStamp> {
    compact(raw);
    let Ok(page) = std::str::from_utf8(raw) else {
        return Vec::new();
    };
    if !page.contains(r#"data-fw-boot="now""#) || !page.contains(STYLE_LINK) {
        return Vec::new();
    }
    let stamps = AssetStamp::of_asset(cfg, STYLE_PATH);
    let response = respond_web_ui_asset(STYLE_PATH, None, Some(cfg), None, None);
    if response.status == 200
        && let Ok(css) = std::str::from_utf8(&response.body)
        && !css.to_ascii_lowercase().contains("</style")
    {
        let style = format!(r#"<style id="fwBootStyle">{css}</style>"#);
        if page.len() - STYLE_LINK.len() + style.len() <= cfg.max_web_ui_bytes {
            *raw = page.replacen(STYLE_LINK, &style, 1).into_bytes();
        }
    }
    stamps
}

/// Strip markup indentation, preserving line endings and text. Keep arbitrary
/// overlays byte-for-byte intact. Mirrored by android/fw-app/web_shell.py.
fn compact(raw: &mut Vec<u8>) {
    let Ok(source) = std::str::from_utf8(raw) else {
        return;
    };
    if !source.contains(r#"data-fw-boot="now""#) {
        return;
    }
    let mut html = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let tag = line.trim_start_matches(' ');
        html.push_str(if tag.starts_with('<') { tag } else { line });
    }
    *raw = html.into_bytes();
}

#[cfg(test)]
mod tests {
    use super::super::*;

    #[test]
    fn compaction_is_opt_in_and_preserves_body_text() {
        let mut page = b"<html>\r\n   <div>\n  paragraph\n".to_vec();
        let original = page.clone();
        super::compact(&mut page);
        assert_eq!(page, original);
        let mut page = b"<html data-fw-boot=\"now\">\r\n   <div>\n  paragraph\n".to_vec();
        super::compact(&mut page);
        assert_eq!(page, b"<html data-fw-boot=\"now\">\r\n<div>\n  paragraph\n");
    }

    #[test]
    fn preview_frame_has_its_own_opaque_sandbox() {
        let cfg = WebHostConfig {
            demo_mode: true,
            ..WebHostConfig::new()
        };
        let frame = respond_web_ui_asset("preview-frame.html", None, Some(&cfg), None, None);
        assert_eq!(frame.status, 200);
        assert_eq!(frame.header("Content-Type"), Some(WEB_UI_CONTENT_TYPE_HTML));
        let policy = frame.header("Content-Security-Policy").unwrap();
        assert!(policy.contains("script-src 'unsafe-inline'"));
        assert!(policy.contains("connect-src 'none'"));
        assert!(policy.contains("sandbox allow-scripts; frame-ancestors 'self'"));
        assert!(!policy.contains("allow-same-origin"));
        assert_eq!(frame.header("Cache-Control"), Some("no-store"));
    }

    #[test]
    fn cached_and_fresh_dashboard_forbid_inline_script() {
        let cfg = WebHostConfig {
            demo_mode: true,
            ..WebHostConfig::new()
        };
        let fresh = respond_web_ui_index(None, Some(&cfg));
        let cached = respond_web_ui_index_with_token(
            None,
            Some(&cfg),
            None,
            None,
            fresh.header("ETag"),
            false,
        );
        assert_eq!((fresh.status, cached.status), (200, 304));
        for response in [&fresh, &cached] {
            let csp = response.header("Content-Security-Policy").unwrap();
            assert!(csp.contains("script-src-attr 'none'"));
            let script = csp
                .split(';')
                .find(|s| s.trim().starts_with("script-src "))
                .unwrap();
            assert!(!script.contains("unsafe-inline"));
            assert!(script.contains("'self' 'sha256-"));
        }
        assert!(
            std::str::from_utf8(&fresh.body)
                .unwrap()
                .contains(r#"<style id="fwBootStyle">"#)
        );
        let mut bytes = fresh.body.len();
        for path in ["bundles/boot-appearance.js", "generated/v1-routes.js"] {
            let asset = respond_web_ui_asset(path, None, Some(&cfg), None, None);
            assert_eq!(asset.status, 200, "{path}");
            bytes += asset.body.len();
        }
        assert!(bytes <= 420 * 1024, "raw boot assets: {bytes} bytes");
    }
}
