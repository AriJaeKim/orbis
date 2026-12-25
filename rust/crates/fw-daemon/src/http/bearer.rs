//! HTTP bearer (extracted from `http.rs`).

use super::*;
use aws_lc_rs::{constant_time::verify_slices_are_equal, hmac};
use ed25519_dalek::{SIGNATURE_LENGTH, Signature, Signer, SigningKey};
use fw_contract::capabilities::{
    SCOPED_CLAIMS_BYTES, SCOPED_TOKEN_PREFIX, ScopeSet, ScopedClaims, TOKEN_ID_BYTES, TokenScope,
};
use zeroize::Zeroizing;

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

/// Constant-time equality of two 32-byte digests.
pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    verify_slices_are_equal(a, b).is_ok()
}

const SCOPED_KEY_LABEL: &[u8] = b"orbis.scoped-token.ed25519.v1\0";
const SCOPED_TOKEN_BYTES: usize = SCOPED_CLAIMS_BYTES + SIGNATURE_LENGTH;
/// How far ahead an issue time may be, for clocks that step backwards.
const MAX_CLOCK_SKEW_SECS: u64 = 60;

/// The bearer secret a [`LoopbackServer`] requires. Constant-time comparison uses only
/// its SHA-256 `digest`, and `Debug` never prints the secret so it cannot reach a log
/// through this type. The raw token is retained privately solely to issue the
/// `HttpOnly; SameSite=Strict` session cookie when `GET /` serves the opt-in web UI.
#[derive(Clone, PartialEq, Eq)]
pub struct BearerToken {
    pub(super) digest: [u8; 32],
    pub(super) secret: Zeroizing<String>,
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
            secret: Zeroizing::new(token.to_owned()),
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
    /// Signing key for scoped tokens. It is bound to this secret and environment, so rotating
    /// the secret revokes every scoped token and staging tokens never work in production.
    fn scoped_key(&self) -> SigningKey {
        let mut mac =
            hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, self.secret.as_bytes()));
        mac.update(SCOPED_KEY_LABEL);
        mac.update(self.session_cookie().as_bytes());
        let mut seed = Zeroizing::new([0; 32]);
        seed.copy_from_slice(mac.sign().as_ref());
        SigningKey::from_bytes(&seed)
    }
    /// Mint an `orb_v1` token limited to `scopes` for `ttl_secs` from `now` (Unix seconds).
    /// Fails for no scopes, or a lifetime of zero or more than
    /// [`fw_contract::capabilities::MAX_SCOPED_TOKEN_TTL_SECS`].
    pub fn mint_scoped(
        &self,
        scopes: &[TokenScope],
        ttl_secs: u64,
        now: u64,
    ) -> io::Result<Zeroizing<String>> {
        let mut token_id = [0; TOKEN_ID_BYTES];
        getrandom::fill(&mut token_id).map_err(|_| io::ErrorKind::Other)?;
        let body = ScopedClaims {
            scopes: ScopeSet::new(scopes),
            issued_at: now,
            expires_at: now.saturating_add(ttl_secs),
            token_id,
        }
        .encode();
        if ScopedClaims::decode(&body).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a scoped token needs at least one scope and a lifetime of up to one day",
            ));
        }
        let signature = self.scoped_key().sign(&body).to_bytes();
        Ok(Zeroizing::new(format!(
            "{SCOPED_TOKEN_PREFIX}{}{}",
            hex::encode(body),
            hex::encode(signature)
        )))
    }
    /// The scopes of a valid, current `orb_v1` credential. [`Self::authorizes`] never accepts
    /// one, so code that asks for the primary bearer stays closed to scoped tokens.
    pub(super) fn verify_scoped(&self, credential: &str, now: u64) -> Option<ScopeSet> {
        let mut token = [0; SCOPED_TOKEN_BYTES];
        hex::decode_to_slice(credential.strip_prefix(SCOPED_TOKEN_PREFIX)?, &mut token).ok()?;
        let (body, signature) = token.split_first_chunk::<SCOPED_CLAIMS_BYTES>()?;
        let signature = Signature::from_slice(signature).ok()?;
        self.scoped_key()
            .verifying_key()
            .verify_strict(body, &signature)
            .ok()?;
        let claims = ScopedClaims::decode(body)?;
        (now < claims.expires_at && claims.issued_at <= now.saturating_add(MAX_CLOCK_SKEW_SECS))
            .then_some(claims.scopes)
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

#[cfg(test)]
mod tests {
    use super::*;
    use fw_contract::capabilities::MAX_SCOPED_TOKEN_TTL_SECS;

    const NOW: u64 = 1_800_000_000;
    const TTL_SECS: u64 = 600;

    fn token(secret: char) -> BearerToken {
        BearerToken::new(&secret.to_string().repeat(MIN_TOKEN_LEN)).unwrap()
    }

    #[test]
    fn scoped_token_round_trips_and_is_never_the_primary_bearer() {
        let daemon = token('a');
        let scopes = [TokenScope::McpTool, TokenScope::WorkerDelegate];
        let minted = daemon.mint_scoped(&scopes, TTL_SECS, NOW).unwrap();
        assert!(minted.len() <= MAX_TOKEN_LEN && is_token68(&minted));
        assert_eq!(
            daemon.verify_scoped(&minted, NOW),
            Some(ScopeSet::new(&scopes))
        );
        assert!(!daemon.matches(&minted));
        assert!(!daemon.authorizes(Some(&format!("Bearer {}", *minted))));
        assert_ne!(minted, daemon.mint_scoped(&scopes, TTL_SECS, NOW).unwrap());
    }

    #[test]
    fn scoped_token_is_bound_to_time_secret_and_environment() {
        let daemon = token('a');
        let minted = daemon
            .mint_scoped(&[TokenScope::UiRead], TTL_SECS, NOW)
            .unwrap();
        let valid = |now| daemon.verify_scoped(&minted, now).is_some();
        assert!(valid(NOW + TTL_SECS - 1) && !valid(NOW + TTL_SECS));
        assert!(valid(NOW - MAX_CLOCK_SKEW_SECS) && !valid(NOW - MAX_CLOCK_SKEW_SECS - 1));
        assert_eq!(token('b').verify_scoped(&minted, NOW), None);
        let staging = BearerToken {
            environment: RuntimeEnvironment::Staging,
            ..daemon.clone()
        };
        assert_eq!(staging.verify_scoped(&minted, NOW), None);
        for (scopes, ttl) in [
            (&[][..], TTL_SECS),
            (&[TokenScope::UiRead][..], 0),
            (&[TokenScope::UiRead][..], MAX_SCOPED_TOKEN_TTL_SECS + 1),
        ] {
            assert!(daemon.mint_scoped(scopes, ttl, NOW).is_err());
        }
    }

    #[test]
    fn changed_scoped_tokens_are_rejected() {
        let daemon = token('a');
        let minted = daemon
            .mint_scoped(&[TokenScope::UiRead], TTL_SECS, NOW)
            .unwrap();
        for index in SCOPED_TOKEN_PREFIX.len()..minted.len() {
            let mut changed = minted.as_bytes().to_vec();
            changed[index] = if changed[index] == b'0' { b'1' } else { b'0' };
            let changed = String::from_utf8(changed).unwrap();
            assert_eq!(
                daemon.verify_scoped(&changed, NOW),
                None,
                "character {index}"
            );
        }
        for bad in [
            "",
            SCOPED_TOKEN_PREFIX,
            &minted[1..],
            &minted[..minted.len() - 2],
            &format!("{}00", *minted),
        ] {
            assert_eq!(daemon.verify_scoped(bad, NOW), None);
        }
    }

    #[test]
    fn digest_comparison_checks_every_byte() {
        let digest = [7; 32];
        assert!(ct_eq_32(&digest, &digest));
        for index in 0..digest.len() {
            let mut other = digest;
            other[index] ^= 1;
            assert!(!ct_eq_32(&digest, &other));
        }
    }
}
