//! Behavioral tests for the release transport's HTTPS-only enforcement. The
//! production `curl` invocation runs against a local listener: cleartext must
//! be refused before any connection, while HTTPS (the positive control)
//! reaches the socket and fails only at the TLS handshake.
use super::{CurlGitHubTransport, GitHubReleaseTransport, REFUSED_RELEASE_URL};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::process::{Command, Stdio};

/// `CURLE_UNSUPPORTED_PROTOCOL`: curl refused the scheme before connecting.
const CURLE_UNSUPPORTED_PROTOCOL: i32 = 1;
/// The local listener never answers, so HTTPS waits out this budget.
const TEST_TIMEOUT_SECS: u64 = 2;
const RELEASE_PATH: &str = "/repos/AriJaeKim/orbis/releases/latest";

fn curl_available() -> bool {
    Command::new("curl")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn local_listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let authority = listener.local_addr().unwrap().to_string();
    (listener, authority)
}

fn received_connection(listener: &TcpListener) -> bool {
    match listener.accept() {
        Ok(_) => true,
        Err(err) if err.kind() == ErrorKind::WouldBlock => false,
        Err(err) => panic!("accept failed: {err}"),
    }
}

#[test]
fn transport_refuses_non_https_or_non_github_urls_before_spawning_curl() {
    let (listener, authority) = local_listener();
    let transport = CurlGitHubTransport::with_timeout_secs(TEST_TIMEOUT_SECS);
    for url in [
        format!("http://api.github.com{RELEASE_PATH}"),
        format!("HTTP://api.github.com{RELEASE_PATH}"),
        format!("http://{authority}{RELEASE_PATH}"),
        format!("https://{authority}{RELEASE_PATH}"),
        format!("file:///api.github.com{RELEASE_PATH}"),
        format!("https://api.github.com.evil.example{RELEASE_PATH}"),
    ] {
        assert_eq!(
            transport.get_latest_release(&url).unwrap_err(),
            REFUSED_RELEASE_URL,
            "{url}"
        );
    }
    assert!(
        !received_connection(&listener),
        "a refused URL reached the network"
    );
}

#[test]
fn curl_invocation_never_connects_over_cleartext() {
    if !curl_available() {
        eprintln!("skipping: curl is not on PATH");
        return;
    }
    let transport = CurlGitHubTransport::with_timeout_secs(TEST_TIMEOUT_SECS);

    let (cleartext, authority) = local_listener();
    let mut refused_cmd = transport.command(&format!("http://{authority}{RELEASE_PATH}"));
    for var in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        refused_cmd.env_remove(var);
    }
    let refused = refused_cmd.env("NO_PROXY", "*").env("no_proxy", "*").output().unwrap();
    assert_eq!(refused.status.code(), Some(CURLE_UNSUPPORTED_PROTOCOL));
    assert!(
        !received_connection(&cleartext),
        "curl connected over http://"
    );

    let (tls, authority) = local_listener();
    let mut attempted_cmd = transport.command(&format!("https://{authority}{RELEASE_PATH}"));
    for var in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        attempted_cmd.env_remove(var);
    }
    let attempted = attempted_cmd.env("NO_PROXY", "*").env("no_proxy", "*").output().unwrap();
    assert!(!attempted.status.success(), "no TLS server is listening");
    assert!(
        received_connection(&tls),
        "positive control: https:// must reach the socket"
    );
}
