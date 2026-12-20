//! HTTP bearer (extracted from `http.rs`).

use super::*;

/// token68 (RFC 9110 11.2): `=` padding is allowed only at the end.
pub(super) fn is_token68(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// SHA-256 the presented secret, then compare digests with [`ct_eq_32`]. Hashing first
/// reduces every input to 32 bytes, so the presented length never changes the loop.
pub(super) fn digest_eq(expected: &[u8; 32], presented: &[u8]) -> bool {
    let presented: [u8; 32] = Sha256::digest(presented).into();
    ct_eq_32(expected, &presented)
}

/// Constant-time equality of two 32-byte digests. Every byte's XOR and the running
/// OR-accumulator pass through [`std::hint::black_box`], so LLVM cannot see that the
/// result is decided once the accumulator is non-zero and turn the fold into an
/// early-exit branch. The loop always visits all 32 bytes.
pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut acc = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        acc = std::hint::black_box(acc | std::hint::black_box(x ^ y));
    }
    std::hint::black_box(acc) == 0
}

/// The bearer secret a [`LoopbackServer`] requires. Constant-time comparison uses only
/// its SHA-256 `digest`, and `Debug` never prints the secret so it cannot reach a log
/// through this type. The raw token is retained privately solely to issue the
/// `HttpOnly; SameSite=Strict` session cookie when `GET /` serves the opt-in web UI.
#[derive(Clone, PartialEq, Eq)]
pub struct BearerToken {
    pub(super) digest: [u8; 32],
    pub(super) secret: String,
    pub(super) browser: auth::Browser,
    pub(crate) environment: RuntimeEnvironment,
    pub(crate) demo_mode: bool,
}
impl BearerToken {
    /// Accept a token68 secret of [`MIN_TOKEN_LEN`]..=[`MAX_TOKEN_LEN`] characters.
    /// The error never contains the candidate.
    pub fn new(token: &str) -> io::Result<Self> {
        if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&token.len()) || !is_token68(token) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "bearer token must be 32-256 token68 characters",
            ));
        }
        Ok(Self {
            digest: Sha256::digest(token.as_bytes()).into(),
            secret: token.to_owned(),
            browser: auth::Browser::Legacy,
            environment: RuntimeEnvironment::Production,
            demo_mode: false,
        })
    }
    /// Raw token string for internal domain-separated credential derivation.
    pub(crate) fn raw_token(&self) -> &str {
        &self.secret
    }
    /// Domain-separated browser cookie derived from the daemon secret for local
    /// legacy mode. One-way derived so `GET /` never exposes the master bearer token.
    pub(crate) fn legacy_browser_cookie(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"orbis.web-ui.legacy-cookie.v1\0");
        digest.update(self.secret.as_bytes());
        hex::encode(digest.finalize())
    }
    /// Constant-time comparison against a presented secret.
    pub fn matches(&self, presented: &str) -> bool {
        digest_eq(&self.digest, presented.as_bytes())
    }
    /// Check an `Authorization` header value: `Bearer` (any case), one or more spaces,
    /// then a token68 credential. Missing or malformed values never match.
    pub fn authorizes(&self, header: Option<&str>) -> bool {
        let Some((scheme, credential)) = header.and_then(|h| h.split_once(' ')) else {
            return false;
        };
        let credential = credential.trim_start_matches(' ');
        scheme.eq_ignore_ascii_case("bearer")
            && credential.len() <= MAX_TOKEN_LEN
            && is_token68(credential)
            && self.matches(credential)
    }
    pub(crate) fn session_cookie(&self) -> &'static str {
        if self.demo_mode {
            "fw_demo_session"
        } else {
            self.environment.session_cookie()
        }
    }
    /// Check a `Cookie` header value for this environment's session cookie.
    /// Missing, malformed, or duplicate session entries never match.
    pub fn authorizes_cookie(&self, header: Option<&str>) -> bool {
        let Some(credential) = auth::credential(header, self.session_cookie()) else {
            return false;
        };
        credential.len() <= MAX_TOKEN_LEN
            && is_token68(credential)
            && match &self.browser {
                auth::Browser::Legacy => {
                    let expected: [u8; 32] =
                        Sha256::digest(self.legacy_browser_cookie().as_bytes()).into();
                    digest_eq(&expected, credential.as_bytes())
                }
                auth::Browser::Denied | auth::Browser::RemoteLoginDisabled
                | auth::Browser::Peer(..) | auth::Browser::Paired(_) => false,
                auth::Browser::Session(hash) => digest_eq(hash, credential.as_bytes()),
            }
    }

    pub(crate) fn issues_browser_bearer(&self) -> bool {
        self.browser == auth::Browser::Legacy
    }
}
impl fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerToken(<redacted>)")
    }
}
