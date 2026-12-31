//! Canonical identity. Only the digest and surface are ever used as a path component.
#![forbid(unsafe_code)]

use super::{StoreError, validate_id};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ThreadKey(String);

impl ThreadKey {
    /// Bare IDs are native for compatibility with the existing session routes.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        if let Some(raw) = value.strip_prefix("t3:") {
            // A delegated child's literal %3A is part of its opaque T3 ID.
            // The HTTP boundary already decoded the path once.
            if (raw.contains('%') && !raw.starts_with("thread:delegated-task:"))
                || !crate::t3_chat::valid(raw)
            {
                return Err(StoreError::InvalidInput(
                    "invalid external thread id".into(),
                ));
            }
            return Ok(Self(value.to_owned()));
        }
        let raw = value.strip_prefix("orbis:").unwrap_or(value);
        validate_id(raw)?;
        Ok(Self(format!("orbis:{raw}")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Native prompt locks predate surface prefixes. T3 uses the full canonical key.
    pub(crate) fn reservation_id(&self) -> &str {
        self.0.strip_prefix("orbis:").unwrap_or(&self.0)
    }

    pub fn storage_key(&self) -> String {
        let (surface, raw) = self.0.split_once(':').expect("validated thread key");
        let digest = format!("{:x}", Sha256::digest(raw));
        format!("{surface}-{}", &digest[..16])
    }
}
