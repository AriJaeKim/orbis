//! One local document policy for navigation, native commands and media reads.
use tauri::{ipc::Invoke, App, Url, WebviewWindowBuilder, Wry};

pub const MAIN_WINDOW: &str = "main";
#[cfg(any(windows, target_os = "android"))]
pub const APP: &str = "http://tauri.localhost";
#[cfg(not(any(windows, target_os = "android")))]
pub const APP: &str = "tauri://localhost";
const DEV: &str = "http://localhost:1420";

fn trusted_origin(origin: &str, dev: bool) -> bool {
    origin == APP || (dev && origin == DEV)
}

pub fn allowed_origin(origin: &str) -> bool {
    trusted_origin(origin, cfg!(debug_assertions) && tauri::is_dev())
}

fn matches_origin(url: &Url, dev: bool) -> bool {
    // Custom schemes have opaque URL origins. Compare the parsed authority, never a prefix.
    let origin = format!("{}://{}", url.scheme(), url.authority());
    url.username().is_empty() && url.password().is_none() && trusted_origin(&origin, dev)
}

pub fn allowed(url: &Url) -> bool {
    matches_origin(url, cfg!(debug_assertions) && tauri::is_dev())
}

pub fn navigation_allowed(url: &Url) -> bool {
    allowed(url) || url.as_str() == "about:srcdoc"
}

pub fn create_main(app: &App) -> tauri::Result<()> {
    let window = &app.config().app.windows[0];
    WebviewWindowBuilder::from_config(app, window)?
        .on_navigation(navigation_allowed)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .build()?;
    Ok(())
}

// Tauri checks the calling frame against the local-only ACL. Also check the current
// top-level document, including after redirects, before dispatching any app command.
pub fn guard(
    handler: impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static,
) -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static {
    move |invoke| {
        let view = invoke.message.webview_ref();
        let main = view.label() == MAIN_WINDOW && view.window_ref().label() == MAIN_WINDOW;
        if main && view.url().is_ok_and(|url| allowed(&url)) {
            handler(invoke)
        } else {
            invoke.resolver.reject("Orbis origin denied");
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn only_the_bundled_origin_and_debug_dev_server_are_trusted() {
        let check = |s: &str, dev| matches_origin(&Url::parse(s).unwrap(), dev);
        assert!(check(&format!("{APP}/index.html?view=work#tab"), false));
        assert!(check(DEV, true));
        assert!(!check(DEV, false));
        for url in [
            "http://localhost:1421", "http://127.0.0.1:1420", "http://localhost.evil.test:1420",
            "http://user@localhost:1420", "http://tauri.localhost:9999", "https://tauri.localhost",
            "tauri://localhost:1234", "tauri://localhost.evil.test", "https://example.org",
            "orbis-media://localhost", "file:///tmp/page", "data:text/html,hello", "about:blank",
            "about:srcdoc",
        ] {
            assert!(!check(url, true), "{url}");
        }
    }

    #[test]
    fn navigation_allows_about_srcdoc_only_for_iframe_navigation() {
        let srcdoc = Url::parse("about:srcdoc").unwrap();
        assert!(navigation_allowed(&srcdoc));
        assert!(!allowed(&srcdoc));
        assert!(!navigation_allowed(&Url::parse("about:blank").unwrap()));
        assert!(!navigation_allowed(&Url::parse("https://example.org").unwrap()));
        assert!(navigation_allowed(&Url::parse(&format!("{APP}/index.html")).unwrap()));
    }

    #[test]
    fn local_acl_matches_exactly_the_registered_commands() {
        let config: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let windows = config["app"]["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["label"], MAIN_WINDOW);
        assert_eq!(windows[0]["create"], false);
        assert_eq!(config["build"]["devUrl"], DEV);
        assert_eq!(config["app"]["security"]["capabilities"], json!(["default"]));
        let acl: Value = serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
        assert_eq!(acl["windows"], json!([MAIN_WINDOW]));
        assert_eq!(acl["local"], true);
        assert!(acl.get("remote").is_none() && acl.get("webviews").is_none());
        assert_eq!(acl["permissions"], json!(["allow-main-commands"]));
        let manifest: Value = serde_json::from_str(include_str!("../permissions/main.json")).unwrap();
        let handler = include_str!("lib.rs").split_once("tauri::generate_handler![").unwrap().1;
        let commands: Vec<_> = handler.split(']').next().unwrap().split(',')
            .map(|name| name.trim().rsplit("::").next().unwrap()).filter(|s| !s.is_empty()).collect();
        assert_eq!(manifest["permission"][0]["commands"]["allow"], json!(commands));
    }
}
