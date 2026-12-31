//! Verified envelopes for sharing non-secret configuration between linked computers.
//!
//! The digest detects damage and mismatched metadata. It is not a signature: callers
//! must authenticate the peer and check its assigned role before accepting an envelope.
#![forbid(unsafe_code)]

use crate::secrets::{has_url_credentials, is_forbidden_secret_field, looks_like_raw_secret};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

pub const SCHEMA_VERSION: u8 = 1;
/// Largest integer every JSON client reads exactly.
pub const MAX_REVISION: u64 = (1 << 53) - 1;
const NODE_ID_LEN: usize = 32;

/// A leading slash, home or drive marker at the start of a word means a local path.
static LOCAL_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:^|[\s"'`()\[\]{}<>=,;:|])(?:[a-z]:[\\/]|~[\\/]|/[a-z0-9._-]|\\\\|\.\.?[\\/])|file://|[\\/]\.\.[\\/]|%(?:userprofile|appdata|localappdata|homepath)%|\$\{?home\b"#,
    )
    .expect("valid path pattern")
});

/// This computer's part in configuration sync. Every computer starts as a worker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerRole {
    Main,
    Backup,
    #[default]
    Worker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    UnsupportedSchema,
    InvalidMetadata,
    HashMismatch,
    NotFromMain,
    Unshareable,
    StaleRevision,
    RevisionConflict,
}

impl Rejection {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::UnsupportedSchema => "unsupported_snapshot_schema",
            Self::InvalidMetadata => "invalid_snapshot",
            Self::HashMismatch => "snapshot_hash_mismatch",
            Self::NotFromMain => "snapshot_not_from_main",
            Self::Unshareable => "snapshot_contains_private_data",
            Self::StaleRevision => "stale_config_revision",
            Self::RevisionConflict => "config_revision_conflict",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope<T> {
    pub schema_version: u8,
    pub config_revision: u64,
    pub updated_at_ms: i64,
    pub sha256: String,
    pub source_node_id: String,
    pub source_role: PeerRole,
    pub config: T,
}

impl<T: Serialize> Envelope<T> {
    /// Build a verified envelope for the main computer.
    pub fn seal(
        config: T,
        config_revision: u64,
        updated_at_ms: i64,
        source_node_id: &str,
    ) -> Result<Self, Rejection> {
        let mut envelope = Self {
            schema_version: SCHEMA_VERSION,
            config_revision,
            updated_at_ms,
            sha256: String::new(),
            source_node_id: source_node_id.into(),
            source_role: PeerRole::Main,
            config,
        };
        envelope.sha256 = envelope.digest()?;
        envelope.verify()?;
        Ok(envelope)
    }

    pub fn verify(&self) -> Result<(), Rejection> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(Rejection::UnsupportedSchema);
        }
        if !(1..=MAX_REVISION).contains(&self.config_revision)
            || self.updated_at_ms < 0
            || !valid_node_id(&self.source_node_id)
        {
            return Err(Rejection::InvalidMetadata);
        }
        if self.source_role != PeerRole::Main {
            return Err(Rejection::NotFromMain);
        }
        if self.sha256 != self.digest()? {
            return Err(Rejection::HashMismatch);
        }
        let config = serde_json::to_value(&self.config).map_err(|_| Rejection::InvalidMetadata)?;
        if !shareable(&config) {
            return Err(Rejection::Unshareable);
        }
        Ok(())
    }

    /// Verify `self`, then require it to be newer than, or identical to, `current`.
    pub fn verify_after(&self, current: Option<&Self>) -> Result<(), Rejection> {
        self.verify()?;
        match current {
            Some(old) if self.config_revision < old.config_revision => {
                Err(Rejection::StaleRevision)
            }
            Some(old)
                if self.config_revision == old.config_revision && self.sha256 != old.sha256 =>
            {
                Err(Rejection::RevisionConflict)
            }
            _ => Ok(()),
        }
    }

    /// Covers the metadata too, so a revision or source cannot be swapped on its own.
    fn digest(&self) -> Result<String, Rejection> {
        let bound = serde_json::json!({
            "schema_version": self.schema_version,
            "config_revision": self.config_revision,
            "updated_at_ms": self.updated_at_ms,
            "source_node_id": self.source_node_id,
            "source_role": self.source_role,
            "config": serde_json::to_value(&self.config).map_err(|_| Rejection::InvalidMetadata)?,
        });
        let mut canonical = String::new();
        write_canonical(&bound, &mut canonical);
        Ok(Sha256::digest(canonical)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }
}

#[must_use]
pub fn valid_node_id(id: &str) -> bool {
    id.len() == NODE_ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Object keys are sorted, so field order never changes the digest.
fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push(':');
                write_canonical(item, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// False when text looks like a credential or a path on this computer.
#[must_use]
pub fn shareable_text(text: &str) -> bool {
    !looks_like_raw_secret(text, false)
        && !has_url_credentials(text)
        && !LOCAL_PATH.is_match(text)
}

/// Also covers derived fields such as `password_hash` and `cookie_jar`.
fn private_field(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    is_forbidden_secret_field(&key)
        || ["passw", "secret", "credential", "cookie", "private_key", "tls_key"]
            .iter()
            .any(|word| key.contains(word))
}

/// Check every key and string. One private value makes the whole value private.
#[must_use]
pub fn shareable(value: &Value) -> bool {
    match value {
        Value::String(text) => shareable_text(text),
        Value::Array(items) => items.iter().all(shareable),
        Value::Object(map) => map.iter().all(|(key, item)| {
            !private_field(key) && shareable_text(key) && shareable(item)
        }),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node() -> String {
        "a1".repeat(NODE_ID_LEN / 2)
    }

    fn seal(revision: u64, config: Value) -> Envelope<Value> {
        Envelope::seal(config, revision, 1_000, &node()).unwrap()
    }

    #[test]
    fn config_sync_peer_role_defaults_to_worker_and_uses_snake_case() {
        assert_eq!(PeerRole::default(), PeerRole::Worker);
        assert_eq!(
            json!([PeerRole::Main, PeerRole::Backup, PeerRole::Worker]),
            json!(["main", "backup", "worker"])
        );
        assert!(serde_json::from_value::<PeerRole>(json!("admin")).is_err());
    }

    #[test]
    fn config_sync_digest_ignores_key_order_and_survives_the_wire() {
        let one = seal(1, json!({"a":1.5,"b":{"c":true,"d":[1,"x"]}}));
        let two = seal(1, json!({"b":{"d":[1,"x"],"c":true},"a":1.5}));
        assert_eq!(one.sha256, two.sha256);
        let wire: Envelope<Value> =
            serde_json::from_slice(&serde_json::to_vec(&one).unwrap()).unwrap();
        wire.verify().unwrap();
        assert_eq!(wire.sha256.len(), 64);
    }

    #[test]
    fn config_sync_rejects_sha256_tampering_of_config_and_metadata() {
        let good = seal(7, json!({"enabled": true}));
        let tampered = [
            Envelope { config: json!({"enabled": false}), ..good.clone() },
            Envelope { config_revision: 8, ..good.clone() },
            Envelope { updated_at_ms: 1_001, ..good.clone() },
            Envelope { source_node_id: "b2".repeat(16), ..good.clone() },
            Envelope { sha256: "0".repeat(64), ..good.clone() },
        ];
        for envelope in tampered {
            assert_eq!(envelope.verify(), Err(Rejection::HashMismatch));
        }
        let forged = Envelope { source_role: PeerRole::Backup, ..good };
        assert_eq!(forged.verify(), Err(Rejection::NotFromMain));
    }

    #[test]
    fn config_sync_rejects_stale_and_conflicting_revisions() {
        let current = seal(5, json!({"n": 5}));
        let check = |next: &Envelope<Value>| next.verify_after(Some(&current));
        assert_eq!(check(&seal(4, json!({"n": 9}))), Err(Rejection::StaleRevision));
        assert_eq!(check(&seal(5, json!({"n": 9}))), Err(Rejection::RevisionConflict));
        assert_eq!(check(&current), Ok(()));
        assert_eq!(check(&seal(6, json!({"n": 1}))), Ok(()));
    }

    #[test]
    fn config_sync_rejects_invalid_metadata() {
        for (revision, at, id) in [
            (0, 1, node()),
            (MAX_REVISION + 1, 1, node()),
            (1, -1, node()),
            (1, 1, "Studio-PC".into()),
        ] {
            assert_eq!(
                Envelope::seal(json!({}), revision, at, &id),
                Err(Rejection::InvalidMetadata)
            );
        }
        let future = Envelope { schema_version: 2, ..seal(1, json!({})) };
        assert_eq!(future.verify(), Err(Rejection::UnsupportedSchema));
        let mut extra = json!(seal(1, json!({})));
        extra["password_hash"] = json!("x");
        assert!(serde_json::from_value::<Envelope<Value>>(extra).is_err());
    }

    #[test]
    fn config_sync_refuses_secrets_and_local_paths_anywhere() {
        let token = format!("sk-proj-{}", "a1".repeat(16));
        for text in [
            token.as_str(),
            "Bearer abcdefghijklmnop1234567890",
            "https://user:pass@host.example/x",
            r"C:\Users\example\models",
            "use D:/models/local.gguf",
            r"\\server\share",
            "~/models/local.gguf",
            "/home/example/.config",
            "see /etc/passwd",
            "../outside",
            "file:///tmp/a",
            "%USERPROFILE%/x",
            "$HOME/x",
        ] {
            assert!(!shareable_text(text), "{text}");
            for config in [json!({"a":[{"b": text}]}), json!({"map": {text: true}})] {
                assert_eq!(
                    Envelope::seal(config, 1, 1, &node()),
                    Err(Rejection::Unshareable),
                    "{text}"
                );
            }
        }
        for key in [
            "password", "password_hash", "access_token", "cookie", "session_cookies", "private_key", "tls_key_pem",
        ] {
            assert!(!shareable(&json!({key: "x"})), "{key}");
        }
        for text in ["org/model-1.5:free", "openai:gpt-5@high", "tests and/or docs", "a / b", "50%"] {
            assert!(shareable_text(text), "{text}");
        }
    }
}
