//! TUF check of a local update bundle, and the versions this installation accepted.
//!
//! A bundle keeps its metadata in `tuf/`. The accepted versions are stored beside the
//! installation, so a later bundle can never present older metadata.
#![forbid(unsafe_code)]

use crate::storage::{atomic, invalid, read, regular_exists_no_follow, verify_dir_no_reparse};
use chrono::{DateTime, Utc};
use fw_core::tuf::{
    MAX_METADATA_BYTES, MetadataSet, TrustedVersions, TufError, VerifiedTargets,
    root_is_provisioned, verify,
};
use std::{
    io,
    path::{Path, PathBuf},
};

const TRUST_FILE: &str = "tuf-trust.json";
const MAX_TRUST_BYTES: usize = 1024;

fn metadata_dir(bundle: &Path) -> PathBuf {
    bundle.join("tuf")
}

/// True when `bundle` claims to carry TUF metadata, so it must pass [`verify_bundle`].
pub(crate) fn has_metadata(bundle: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(metadata_dir(bundle)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn trusted_versions(dir: &Path) -> io::Result<TrustedVersions> {
    let path = dir.join(TRUST_FILE);
    if !regular_exists_no_follow(&path)? {
        return Ok(TrustedVersions::default());
    }
    // A damaged record is an error. Starting over would allow a rollback.
    serde_json::from_slice(&read(&path, MAX_TRUST_BYTES)?)
        .map_err(|error| invalid(format!("damaged {TRUST_FILE}: {error}")))
}

/// Verifies the metadata of `bundle` and records its versions in `trust_dir`. The caller
/// holds the lock that covers `trust_dir`.
pub(crate) fn verify_bundle(
    trust_dir: &Path,
    bundle: &Path,
    root: &[u8],
    now: DateTime<Utc>,
) -> io::Result<VerifiedTargets> {
    if !root_is_provisioned(root)? {
        return Err(TufError::Unprovisioned.into());
    }
    let dir = metadata_dir(bundle);
    verify_dir_no_reparse(&dir)?;
    let metadata = MetadataSet::load(root, |name| {
        let path = dir.join(name);
        if !regular_exists_no_follow(&path)? {
            return Ok(None);
        }
        read(&path, MAX_METADATA_BYTES).map(Some)
    })?;
    let trusted = trusted_versions(trust_dir)?;
    let verified = verify(root, &metadata, &trusted, now)?;
    if verified.versions != trusted {
        atomic(
            &trust_dir.join(TRUST_FILE),
            &serde_json::to_vec(&verified.versions)?,
            None,
        )?;
    }
    Ok(verified)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use ed25519_dalek::{Signer, SigningKey};
    use fw_core::signing::signing_bytes_v1;
    use serde_json::{Map, Value, json};
    use sha2::{Digest, Sha256};
    use std::fs;

    const EXPIRES: &str = "2030-01-01T00:00:00Z";

    pub(crate) fn now() -> DateTime<Utc> {
        "2027-01-01T00:00:00Z".parse().unwrap()
    }

    fn key(seed: u8) -> (String, Value, SigningKey) {
        let key = SigningKey::from_bytes(&[seed; 32]);
        let object = json!({"keytype":"ed25519","scheme":"ed25519",
            "keyval":{"public":hex::encode(key.verifying_key().as_bytes())}});
        (
            hex::encode(Sha256::digest(signing_bytes_v1(&object).unwrap())),
            object,
            key,
        )
    }

    fn signed(role: &str, version: u64, extra: Value, seeds: &[u8]) -> Vec<u8> {
        let mut signed =
            json!({"_type":role,"spec_version":"1.0.31","version":version,"expires":EXPIRES});
        signed
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let message = signing_bytes_v1(&signed).unwrap();
        let signatures: Vec<_> = seeds
            .iter()
            .map(|seed| {
                let (id, _, key) = key(*seed);
                json!({"keyid":id,"sig":hex::encode(key.sign(&message).to_bytes())})
            })
            .collect();
        serde_json::to_vec(&json!({"signed":signed,"signatures":signatures})).unwrap()
    }

    /// A 2-of-3 root. Seed 10 signs timestamp and snapshot; 20 and 21 sign targets.
    pub(crate) fn root() -> Vec<u8> {
        let keys: Map<String, Value> = [1, 2, 3, 10, 20, 21]
            .into_iter()
            .map(|s| (key(s).0, key(s).1))
            .collect();
        let role = |seeds: &[u8], threshold: u64| {
            let ids: Vec<_> = seeds.iter().map(|s| key(*s).0).collect();
            json!({"keyids":ids,"threshold":threshold})
        };
        let roles = json!({"root":role(&[1, 2, 3], 2),"timestamp":role(&[10], 1),
            "snapshot":role(&[10], 1),"targets":role(&[20, 21], 2)});
        signed(
            "root",
            1,
            json!({"consistent_snapshot":false,"keys":keys,"roles":roles}),
            &[1, 2],
        )
    }

    fn entry(bytes: &[u8]) -> Value {
        json!({"length":bytes.len(),"hashes":{"sha256":hex::encode(Sha256::digest(bytes))}})
    }

    /// Writes `tuf/` metadata of repository state `version` for `targets` into `bundle`.
    pub(crate) fn write_metadata(bundle: &Path, version: u64, targets: &[(String, &[u8])]) {
        let pin = |name: &str, bytes: &[u8]| {
            let mut entry = entry(bytes);
            entry["version"] = json!(version);
            json!({"meta":{name:entry}})
        };
        let list: Map<String, Value> = targets
            .iter()
            .map(|(name, bytes)| (name.clone(), entry(bytes)))
            .collect();
        let targets = signed("targets", version, json!({"targets":list}), &[20, 21]);
        let snapshot = signed("snapshot", version, pin("targets.json", &targets), &[10]);
        let timestamp = signed("timestamp", version, pin("snapshot.json", &snapshot), &[10]);
        let dir = metadata_dir(bundle);
        fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in [
            ("targets.json", targets),
            ("snapshot.json", snapshot),
            ("timestamp.json", timestamp),
        ] {
            fs::write(dir.join(name), bytes).unwrap();
        }
    }

    #[test]
    fn accepted_versions_persist_and_refuse_an_older_bundle() {
        let root_dir = TempDir::new("fw-tuf-trust");
        let (trust, old, new) = (
            root_dir.path(),
            root_dir.path().join("old"),
            root_dir.path().join("new"),
        );
        write_metadata(&old, 1, &[("x".into(), b"1")]);
        write_metadata(&new, 2, &[("x".into(), b"2")]);
        assert!(has_metadata(&old).unwrap());
        assert!(!has_metadata(trust).unwrap());

        verify_bundle(trust, &old, &root(), now()).unwrap();
        let verified = verify_bundle(trust, &new, &root(), now()).unwrap();
        assert_eq!(trusted_versions(trust).unwrap(), verified.versions);
        // The same state again is fine, an older one is not.
        verify_bundle(trust, &new, &root(), now()).unwrap();
        let error = verify_bundle(trust, &old, &root(), now()).unwrap_err();
        assert!(
            matches!(
                error.get_ref().and_then(|e| e.downcast_ref()),
                Some(TufError::Rollback { .. })
            ),
            "{error}"
        );

        fs::write(trust.join(TRUST_FILE), "{").unwrap();
        assert!(
            verify_bundle(trust, &new, &root(), now()).is_err(),
            "damaged trust record"
        );
    }

    #[test]
    fn a_build_without_root_keys_refuses_every_bundle() {
        let root_dir = TempDir::new("fw-tuf-unprovisioned");
        let bundle = root_dir.path().join("bundle");
        write_metadata(&bundle, 1, &[]);
        let unprovisioned = json!({"signatures":[],"signed":{"_type":"root","spec_version":"1.0.31",
            "version":1,"expires":EXPIRES,"consistent_snapshot":false,"keys":{},"roles":{
            "root":{"keyids":[],"threshold":2},"timestamp":{"keyids":[],"threshold":1},
            "snapshot":{"keyids":[],"threshold":1},"targets":{"keyids":[],"threshold":2}}}});
        let error = verify_bundle(
            root_dir.path(),
            &bundle,
            unprovisioned.to_string().as_bytes(),
            now(),
        )
        .unwrap_err();
        assert!(
            matches!(
                error.get_ref().and_then(|e| e.downcast_ref()),
                Some(TufError::Unprovisioned)
            ),
            "{error}"
        );
        assert!(!root_dir.path().join(TRUST_FILE).exists());
    }
}
