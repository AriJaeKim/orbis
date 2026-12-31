pub(crate) use fw_auth::bearer::{digest_eq, is_token68};
#[cfg(test)]
pub(crate) use fw_auth::bearer::ct_eq_32;
use fw_auth::{auth_store::device_credentials, browser as auth};
use fw_contract::{
    capabilities::{ScopeSet, TokenScope},
    environment::{MAX_TOKEN_LEN, MIN_TOKEN_LEN, RuntimeEnvironment},
};
use sha2::{Digest, Sha256};
use std::{fmt, io, path::Path};
use zeroize::Zeroizing;

/// The token68 credential of a `Bearer` header, without comparing it to anything.
pub(crate) fn bearer_credential(header: Option<&str>) -> Option<&str> {
    let (scheme, credential) = header?.split_once(' ')?;
    let credential = credential.trim_start_matches(' ');
    (scheme.eq_ignore_ascii_case("bearer")
        && credential.len() <= MAX_TOKEN_LEN
        && is_token68(credential))
    .then_some(credential)
}

/// The bearer secret a [`crate::http::LoopbackServer`] requires. Constant-time comparison uses only
/// its SHA-256 `digest`, and `Debug` never prints the secret so it cannot reach a log
/// through this type. The raw token is retained privately solely to issue the
/// `HttpOnly; SameSite=Strict` session cookie when `GET /` serves the opt-in web UI.
#[derive(Clone, PartialEq, Eq)]
pub struct BearerToken {
    pub(crate) digest: [u8; 32],
    pub(crate) secret: Zeroizing<String>,
    pub(crate) browser: auth::Browser,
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

    fn credentials(&self) -> fw_auth::bearer::Credentials<'_> {
        fw_auth::bearer::Credentials {
            secret: &self.secret,
            digest: &self.digest,
            cookie_name: self.session_cookie(),
            browser: &self.browser,
        }
    }
    pub(crate) fn legacy_browser_cookie(&self) -> String {
        self.credentials().legacy_browser_cookie()
    }
    pub fn matches(&self, presented: &str) -> bool {
        self.credentials().matches(presented)
    }
    pub fn authorizes(&self, header: Option<&str>) -> bool {
        self.credentials().authorizes(header)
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
        self.credentials().mint_scoped(scopes, ttl_secs, now)
    }
    /// This caller as an owner device, when `credential` is a current device key. A store
    /// that cannot be read accepts no device.
    pub(crate) fn for_device(&self, root: Option<&Path>, credential: &str, now: u64) -> Option<Self> {
        let device = device_credentials::verify(root?, self.environment, credential, now).ok()??;
        Some(Self { browser: auth::Browser::Device(device.hash), ..self.clone() })
    }
    pub(crate) fn verify_scoped(&self, credential: &str, now: u64) -> Option<ScopeSet> {
        self.credentials().verify_scoped(credential, now)
    }
    pub fn authorizes_cookie(&self, header: Option<&str>) -> bool {
        self.credentials().authorizes_cookie(header)
    }
    pub(crate) fn session_cookie(&self) -> &'static str {
        if self.demo_mode {
            "fw_demo_session"
        } else {
            self.environment.session_cookie()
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
    use fw_auth::bearer::MAX_CLOCK_SKEW_SECS;
    use fw_contract::capabilities::{MAX_SCOPED_TOKEN_TTL_SECS, SCOPED_TOKEN_PREFIX};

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
