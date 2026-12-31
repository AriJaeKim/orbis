use super::*;
/// Normalize before both socket and in-process preflight. Peer verification
/// still signs the actual request target from the raw request line.
pub fn parse_head(raw: &[u8]) -> Result<Head<'_>, Response> {
    let mut head = fw_http_proto::parse_head(raw)?;
    if (head.method, head.path, head.query) == ("POST", "/v1/peers/reconcile", None) {
        head.path = "/v1/peers";
        head.query = Some("scope=reconcile");
    }
    Ok(head)
}
/// Authenticate a request head against the configured [`BearerToken`].
///
/// When `Authorization` is present, only Bearer auth is checked (never falling back to
/// cookies). When `Authorization` is absent and `cookie_auth_enabled` is true (i.e.
/// `web_host.web_ui_index_path` is configured), accepts the environment-specific session cookie.
pub(super) fn authorized(head: &Head<'_>, token: &BearerToken, cookie_auth_enabled: bool) -> bool {
    if let auth::Browser::Peer(hash, _) = &token.browser {
        return auth::peer_id(head).is_some_and(|id| bearer::digest_eq(hash, id.as_bytes()));
    }
    if let auth::Browser::Paired(hash) = &token.browser {
        return pairing_routes::bearer_credential(head.authorization)
            .is_some_and(|credential| bearer::digest_eq(hash, credential.as_bytes()));
    }
    if head.authorization.is_some() {
        return token.authorizes(head.authorization);
    }
    cookie_auth_enabled && token.authorizes_cookie(head.cookie)
}

pub(super) const LOCAL_LLM_BEARER_HEADER: &str = "X-Orbis-Local-LLM-Bearer";

pub(super) fn file_session(token: &BearerToken) -> String {
    let mut digest = Sha256::new();
    digest.update(b"orbis.file-policy.browser.v1\0");
    digest.update(token.raw_token().as_bytes());
    hex::encode(digest.finalize())
}

pub(super) fn local_llm_browser_bearer(token: &BearerToken) -> String {
    // Domain-separated, with the daemon secret last. The derived credential
    // is valid only for these mutations and only with the existing web session.
    let mut digest = Sha256::new();
    digest.update(b"orbis.local-llm.browser.v1\0");
    digest.update(token.raw_token().as_bytes());
    hex::encode(digest.finalize())
}
