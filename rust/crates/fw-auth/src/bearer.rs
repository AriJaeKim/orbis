#![forbid(unsafe_code)]

use crate::browser as auth;
use aws_lc_rs::{constant_time::verify_slices_are_equal, hmac};
use ed25519_dalek::{SIGNATURE_LENGTH, Signature, Signer, SigningKey};
use fw_contract::capabilities::{
    SCOPED_CLAIMS_BYTES, SCOPED_TOKEN_PREFIX, ScopeSet, ScopedClaims, TOKEN_ID_BYTES, TokenScope,
};
use fw_contract::environment::MAX_TOKEN_LEN;
use sha2::{Digest, Sha256};
use std::io;
use zeroize::Zeroizing;

/// token68 (RFC 9110 11.2): `=` padding is allowed only at the end.
pub fn is_token68(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// SHA-256 the presented secret, then compare digests with [`ct_eq_32`]. Hashing first
/// reduces every input to 32 bytes, so the presented length never changes the loop.
pub fn digest_eq(expected: &[u8; 32], presented: &[u8]) -> bool {
    let presented: [u8; 32] = Sha256::digest(presented).into();
    ct_eq_32(expected, &presented)
}

/// Constant-time equality of two 32-byte digests.
pub fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    verify_slices_are_equal(a, b).is_ok()
}

const SCOPED_KEY_LABEL: &[u8] = b"orbis.scoped-token.ed25519.v1\0";
const SCOPED_TOKEN_BYTES: usize = SCOPED_CLAIMS_BYTES + SIGNATURE_LENGTH;
/// How far ahead an issue time may be, for clocks that step backwards.
pub const MAX_CLOCK_SKEW_SECS: u64 = 60;

pub struct Credentials<'a> {
    pub secret: &'a str,
    pub digest: &'a [u8; 32],
    pub cookie_name: &'a str,
    pub browser: &'a auth::Browser,
}
impl Credentials<'_> {
    /// Domain-separated browser cookie derived from the daemon secret for local
    /// legacy mode. One-way derived so `GET /` never exposes the master bearer token.
    pub fn legacy_browser_cookie(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"orbis.web-ui.legacy-cookie.v1\0");
        digest.update(self.secret.as_bytes());
        hex::encode(digest.finalize())
    }
    /// Constant-time comparison against a presented secret, or against the device key when
    /// this request was accepted for one.
    pub fn matches(&self, presented: &str) -> bool {
        let expected = match self.browser {
            auth::Browser::Device(hash) => hash,
            _ => self.digest,
        };
        digest_eq(expected, presented.as_bytes())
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
        mac.update(self.cookie_name.as_bytes());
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
    pub fn verify_scoped(&self, credential: &str, now: u64) -> Option<ScopeSet> {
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
    /// Check a `Cookie` header value for this environment's session cookie.
    /// Missing, malformed, or duplicate session entries never match.
    pub fn authorizes_cookie(&self, header: Option<&str>) -> bool {
        let Some(credential) = auth::credential(header, self.cookie_name) else {
            return false;
        };
        credential.len() <= MAX_TOKEN_LEN
            && is_token68(credential)
            && match self.browser {
                auth::Browser::Legacy => {
                    let expected: [u8; 32] =
                        Sha256::digest(self.legacy_browser_cookie().as_bytes()).into();
                    digest_eq(&expected, credential.as_bytes())
                }
                auth::Browser::Denied
                | auth::Browser::RemoteLoginDisabled
                | auth::Browser::Peer(..)
                | auth::Browser::Paired(_)
                | auth::Browser::Device(_) => false,
                auth::Browser::Session(hash) => digest_eq(hash, credential.as_bytes()),
            }
    }
}
