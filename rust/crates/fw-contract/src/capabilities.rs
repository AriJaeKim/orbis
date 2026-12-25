//! Capability scopes carried by `orb_v1` tokens. This module defines the vocabulary and the
//! signed claims layout. The daemon signs, verifies and maps routes to scopes.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Error code of a `403` for a valid token whose scopes do not cover the route.
pub const INSUFFICIENT_SCOPE: &str = "insufficient_scope";
/// Text before the hex body of every scoped token.
pub const SCOPED_TOKEN_PREFIX: &str = "orb_v1.";
/// Longest lifetime a scoped token may be minted with or accepted for: one day.
pub const MAX_SCOPED_TOKEN_TTL_SECS: u64 = 24 * 60 * 60;
pub const TOKEN_ID_BYTES: usize = 16;

const CLAIMS_VERSION: u8 = 1;
const TIME_BYTES: usize = size_of::<u64>();
const ISSUED_AT: usize = 2;
const EXPIRES_AT: usize = ISSUED_AT + TIME_BYTES;
const TOKEN_ID: usize = EXPIRES_AT + TIME_BYTES;
/// Encoded size: version, scope bits, issued-at, expires-at, token ID.
pub const SCOPED_CLAIMS_BYTES: usize = TOKEN_ID + TOKEN_ID_BYTES;

/// One capability. No scope implies another: a token needs each scope it uses.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
pub enum TokenScope {
    #[serde(rename = "ui:read")]
    UiRead,
    #[serde(rename = "mcp:tool")]
    McpTool,
    #[serde(rename = "worker:delegate")]
    WorkerDelegate,
    #[serde(rename = "hook:ingest")]
    HookIngest,
    #[serde(rename = "admin:control")]
    AdminControl,
    #[serde(rename = "admin:estop")]
    AdminEstop,
    #[serde(rename = "admin:deploy")]
    AdminDeploy,
}

impl TokenScope {
    pub const ALL: [Self; 7] = [
        Self::UiRead,
        Self::McpTool,
        Self::WorkerDelegate,
        Self::HookIngest,
        Self::AdminControl,
        Self::AdminEstop,
        Self::AdminDeploy,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UiRead => "ui:read",
            Self::McpTool => "mcp:tool",
            Self::WorkerDelegate => "worker:delegate",
            Self::HookIngest => "hook:ingest",
            Self::AdminControl => "admin:control",
            Self::AdminEstop => "admin:estop",
            Self::AdminDeploy => "admin:deploy",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.as_str() == name)
    }

    /// Wire bit inside signed claims. Never renumber: issued tokens would change meaning.
    const fn bit(self) -> u8 {
        match self {
            Self::UiRead => 1,
            Self::McpTool => 1 << 1,
            Self::WorkerDelegate => 1 << 2,
            Self::HookIngest => 1 << 3,
            Self::AdminControl => 1 << 4,
            Self::AdminEstop => 1 << 5,
            Self::AdminDeploy => 1 << 6,
        }
    }
}

/// The scopes of one token.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScopeSet(u8);

impl ScopeSet {
    #[must_use]
    pub fn new(scopes: &[TokenScope]) -> Self {
        Self(scopes.iter().fold(0, |bits, scope| bits | scope.bit()))
    }

    #[must_use]
    pub const fn contains(self, scope: TokenScope) -> bool {
        self.0 & scope.bit() != 0
    }

    /// True when the token holds at least one of `accepted`.
    #[must_use]
    pub fn allows_any(self, accepted: &[TokenScope]) -> bool {
        accepted.iter().any(|scope| self.contains(*scope))
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// `None` when a bit names no known scope.
    fn from_bits(bits: u8) -> Option<Self> {
        (bits & !Self::new(&TokenScope::ALL).0 == 0).then_some(Self(bits))
    }
}

/// The signed body of an `orb_v1` token. Times are Unix seconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScopedClaims {
    pub scopes: ScopeSet,
    pub issued_at: u64,
    pub expires_at: u64,
    pub token_id: [u8; TOKEN_ID_BYTES],
}

impl ScopedClaims {
    #[must_use]
    pub fn encode(&self) -> [u8; SCOPED_CLAIMS_BYTES] {
        let mut out = [0; SCOPED_CLAIMS_BYTES];
        out[0] = CLAIMS_VERSION;
        out[1] = self.scopes.0;
        out[ISSUED_AT..EXPIRES_AT].copy_from_slice(&self.issued_at.to_be_bytes());
        out[EXPIRES_AT..TOKEN_ID].copy_from_slice(&self.expires_at.to_be_bytes());
        out[TOKEN_ID..].copy_from_slice(&self.token_id);
        out
    }

    /// Reject unknown versions or scope bits, an empty scope set, and a lifetime that is
    /// empty or longer than [`MAX_SCOPED_TOKEN_TTL_SECS`].
    #[must_use]
    pub fn decode(bytes: &[u8; SCOPED_CLAIMS_BYTES]) -> Option<Self> {
        let time = |from: usize| {
            Some(u64::from_be_bytes(
                bytes[from..from + TIME_BYTES].try_into().ok()?,
            ))
        };
        let claims = Self {
            scopes: ScopeSet::from_bits(bytes[1])?,
            issued_at: time(ISSUED_AT)?,
            expires_at: time(EXPIRES_AT)?,
            token_id: bytes[TOKEN_ID..].try_into().ok()?,
        };
        let ttl_secs = claims.expires_at.checked_sub(claims.issued_at)?;
        (bytes[0] == CLAIMS_VERSION
            && !claims.scopes.is_empty()
            && (1..=MAX_SCOPED_TOKEN_TTL_SECS).contains(&ttl_secs))
        .then_some(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims() -> ScopedClaims {
        ScopedClaims {
            scopes: ScopeSet::new(&[TokenScope::McpTool, TokenScope::WorkerDelegate]),
            issued_at: 1_000,
            expires_at: 1_060,
            token_id: [7; TOKEN_ID_BYTES],
        }
    }

    #[test]
    fn scope_names_round_trip_and_bits_are_distinct() {
        let mut bits = 0u8;
        for scope in TokenScope::ALL {
            assert_eq!(TokenScope::parse(scope.as_str()), Some(scope));
            assert_eq!(serde_json::to_value(scope).unwrap(), scope.as_str());
            assert_eq!(
                serde_json::from_value::<TokenScope>(scope.as_str().into()).unwrap(),
                scope
            );
            assert_eq!(bits & scope.bit(), 0, "{scope:?} reuses a bit");
            bits |= scope.bit();
        }
        for unknown in ["", "admin", "admin:*", "MCP:TOOL", "ui:read "] {
            assert_eq!(TokenScope::parse(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn scopes_never_imply_each_other() {
        for held in TokenScope::ALL {
            let set = ScopeSet::new(&[held]);
            for other in TokenScope::ALL {
                assert_eq!(set.contains(other), held == other);
            }
            assert!(!set.allows_any(&[]));
        }
        assert!(ScopeSet::default().is_empty());
    }

    #[test]
    fn claims_round_trip_and_reject_malformed_bodies() {
        let good = claims();
        assert_eq!(ScopedClaims::decode(&good.encode()), Some(good));
        let reject = |change: &dyn Fn(&mut [u8; SCOPED_CLAIMS_BYTES])| {
            let mut bytes = good.encode();
            change(&mut bytes);
            assert_eq!(ScopedClaims::decode(&bytes), None);
        };
        reject(&|b| b[0] = CLAIMS_VERSION + 1);
        reject(&|b| b[1] = 0);
        reject(&|b| b[1] |= 1 << 7);
        for expires_at in [
            0,
            good.issued_at,
            good.issued_at + MAX_SCOPED_TOKEN_TTL_SECS + 1,
        ] {
            let bad = ScopedClaims { expires_at, ..good };
            assert_eq!(ScopedClaims::decode(&bad.encode()), None, "{expires_at}");
        }
    }
}
