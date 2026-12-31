//! `fleet-watch license [--json] [--skill-dir DIR] [--license-file PATH] [--pub-key PATH] [--update-key PATH] [--now ISO]`
//!
//! Offline Ed25519 license verifier (schema v1).
//! Enforces strict canonical signing bytes, `ed25519-dalek` `verify_strict`, prime-order
//! subgroup validation, identity-point rejection, and key separation from the updater key.

use std::path::Path;

use chrono::{DateTime, FixedOffset, Utc};
use curve25519_dalek::edwards::CompressedEdwardsY;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{json, Map, Value};

use crate::json_strict::{self, strict_i64};
use crate::path_safety::{self, ReadErrorKind};
use crate::status::parse_zoned_iso;

pub const LICENSE_SCHEMA_VERSION: u32 = 1;
const MAX_LICENSE_BYTES: usize = 16 * 1024;
const MAX_KEY_BYTES: usize = 4 * 1024;
const IDENTITY_KEY: [u8; 32] = [
    1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0,
];

pub struct LicenseOutcome {
    pub exit_code: i32,
    pub json_output: Value,
    pub text_output: String,
}

pub(crate) fn read_pubkey_hex(path: &Path) -> Result<[u8; 32], &'static str> {
    let raw = path_safety::read_bytes_safe(path, None, MAX_KEY_BYTES).map_err(|e| match e {
        ReadErrorKind::Missing => "missing",
        ReadErrorKind::UnsafePath => "unsafe_path",
        ReadErrorKind::TooLarge => "too_large",
        ReadErrorKind::Unreadable => "unreadable",
        ReadErrorKind::ChangedDuringRead => "changed_during_read",
    })?;
    parse_key(&raw)
}

fn parse_key(raw: &[u8]) -> Result<[u8; 32], &'static str> {
    fw_core::license::parse_license_pubkey(raw).map_err(|_| "invalid")
}

/// The installed key takes precedence. Only an absent default key selects the packaged trust anchor.
pub fn installed_update_key(skill: &Path) -> Result<[u8; 32], &'static str> {
    match read_pubkey_hex(&skill.join("update_key.pub")) {
        Err("missing") => parse_key(fw_core::signing::EMBEDDED_UPDATE_KEY),
        result => result,
    }

}

/// Reject identity points and any point with a small-order torsion component.
pub fn is_valid_public_key(key: &[u8; 32]) -> bool {
    if *key == IDENTITY_KEY {
        return false;
    }
    let compressed = CompressedEdwardsY(*key);
    let Some(point) = compressed.decompress() else {
        return false;
    };
    point.is_torsion_free()
}

/// Canonical signing bytes excluding top-level `"signature"` (Python `manifest_signing_bytes` parity).
pub fn signing_bytes_v1(doc: &Map<String, Value>) -> Result<Vec<u8>, serde_json::Error> {
    let mut without_sig = Map::with_capacity(doc.len());
    for (k, v) in doc {
        if k != "signature" {
            without_sig.insert(k.clone(), v.clone());
        }
    }
    json_strict::to_canonical_json_bytes(&Value::Object(without_sig))
}

fn grace_outcome(reason: &str) -> LicenseOutcome {
    let json_output = json!({
        "schema_version": LICENSE_SCHEMA_VERSION,
        "ok": false,
        "enforced": true,
        "valid": false,
        "mode": "read_only_grace",
        "reason": reason,
    });
    let text_output = format!("License: read_only_grace ({reason})");
    LicenseOutcome {
        exit_code: crate::EXIT_REFUSED,
        json_output,
        text_output,
    }
}

pub fn run_license(
    license_path: &Path,
    pubkey_path: &Path,
    update_key_path: &Path,
    now_fixed: DateTime<FixedOffset>,
) -> LicenseOutcome {
    verify_license(license_path, pubkey_path, read_pubkey_hex(update_key_path), now_fixed)
}

pub(crate) fn verify_license(
    license_path: &Path,
    pubkey_path: &Path,
    update_key: Result<[u8; 32], &str>,
    now_fixed: DateTime<FixedOffset>,
) -> LicenseOutcome {
    let raw_license = match path_safety::read_bytes_safe(license_path, None, MAX_LICENSE_BYTES) {
        Ok(b) => b,
        Err(kind) => return grace_outcome(&format!("license_{}", kind.as_code())),
    };

    let doc = match json_strict::parse_object_strict(&raw_license) {
        Ok(m) => m,
        Err(_) => return grace_outcome("license_invalid"),
    };

    let schema_ok = doc
        .get("schema")
        .and_then(strict_i64)
        .is_some_and(|v| v == LICENSE_SCHEMA_VERSION as i64);
    let seats = doc.get("seats").and_then(strict_i64);
    let seats_ok = seats.is_some_and(|s| s >= 1);

    let non_empty_str = |k: &str| -> Option<&str> {
        doc.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let (Some(_customer), Some(edition), Some(expiry_str), Some(sig_hex)) = (
        non_empty_str("customer"),
        non_empty_str("edition"),
        non_empty_str("expiry"),
        non_empty_str("signature"),
    ) else {
        return grace_outcome("license_invalid");
    };
    if !(schema_ok && seats_ok) {
        return grace_outcome("license_invalid");
    }

    let Some(expiry_dt) = parse_zoned_iso(expiry_str) else {
        return grace_outcome("license_invalid");
    };
    let sig_bytes: [u8; 64] = match hex::decode(sig_hex).ok().and_then(|b| b.try_into().ok()) {
        Some(arr) => arr,
        None => return grace_outcome("license_invalid"),
    };
    let signature = Signature::from_bytes(&sig_bytes);

    let signed_bytes = match signing_bytes_v1(&doc) {
        Ok(b) => b,
        Err(_) => return grace_outcome("license_invalid"),
    };

    let key = match read_pubkey_hex(pubkey_path) {
        Ok(k) => k,
        Err(state) => return grace_outcome(&format!("license_key_{state}")),
    };

    // Enforce strict separation from the updater public key.
    let update_key = match update_key {
        Ok(k) => k,
        Err(_) => return grace_outcome("update_key_unavailable"),
    };
    if key == update_key {
        return grace_outcome("license_key_is_update_key");
    }
    if !is_valid_public_key(&key) {
        return grace_outcome("license_key_invalid");
    }

    let Ok(verifying_key) = VerifyingKey::from_bytes(&key) else {
        return grace_outcome("license_key_invalid");
    };
    if verifying_key.verify_strict(&signed_bytes, &signature).is_err() {
        return grace_outcome("license_bad_signature");
    }

    let now_utc = now_fixed.with_timezone(&Utc);
    let expiry_utc = expiry_dt.with_timezone(&Utc);
    if now_utc >= expiry_utc {
        return grace_outcome("license_expired");
    }

    let seats_val = seats.unwrap();
    let json_output = json!({
        "schema_version": LICENSE_SCHEMA_VERSION,
        "ok": true,
        "enforced": true,
        "valid": true,
        "mode": "licensed",
        "reason": "license_valid",
        "edition": edition,
        "seats": seats_val,
        "expiry": expiry_str,
    });
    let text_output = format!(
        "License: licensed (license_valid) | edition={edition} seats={seats_val} expiry={expiry_str}"
    );
    LicenseOutcome {
        exit_code: 0,
        json_output,
        text_output,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn rejects_identity_public_key() {
        assert!(!is_valid_public_key(&IDENTITY_KEY));
    }

    #[test]
    fn verifies_valid_signed_license_and_rejects_expired_or_tampered() {
        let dir = std::env::temp_dir().join(format!(
            "fw-cli-lic-unit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let lic_sk = SigningKey::from_bytes(&[7u8; 32]);
        let upd_sk = SigningKey::from_bytes(&[9u8; 32]);
        let pub_path = dir.join("license_key.pub");
        let upd_path = dir.join("update_key.pub");
        std::fs::write(&pub_path, format!("{}\n", hex::encode(lic_sk.verifying_key().to_bytes()))).unwrap();
        std::fs::write(&upd_path, format!("{}\n", hex::encode(upd_sk.verifying_key().to_bytes()))).unwrap();

        let mut payload = Map::new();
        payload.insert("schema".to_owned(), json!(1));
        payload.insert("customer".to_owned(), json!("Acme Corp"));
        payload.insert("edition".to_owned(), json!("pro"));
        payload.insert("seats".to_owned(), json!(5));
        payload.insert("expiry".to_owned(), json!("2027-01-01T00:00:00Z"));

        let msg = signing_bytes_v1(&payload).unwrap();
        let sig = lic_sk.sign(&msg);
        payload.insert("signature".to_owned(), json!(hex::encode(sig.to_bytes())));

        let lic_path = dir.join("license.json");
        std::fs::write(&lic_path, serde_json::to_vec(&Value::Object(payload.clone())).unwrap()).unwrap();

        let valid_now = parse_zoned_iso("2026-12-05T12:00:00Z").unwrap();
        let res = verify_license(&lic_path, &pub_path, installed_update_key(&dir), valid_now);
        assert_eq!(res.exit_code, 0);
        assert_eq!(res.json_output["valid"], true);
        assert_eq!(res.json_output["mode"], "licensed");

        std::fs::remove_file(&upd_path).unwrap();
        assert_eq!(verify_license(&lic_path, &pub_path, installed_update_key(&dir), valid_now).exit_code, 0);

        // Expired at exact expiry instant
        let expired_now = parse_zoned_iso("2027-01-01T00:00:00Z").unwrap();
        let exp = verify_license(&lic_path, &pub_path, installed_update_key(&dir), expired_now);
        assert_eq!(exp.exit_code, crate::EXIT_REFUSED);
        assert_eq!(exp.json_output["reason"], "license_expired");

        // Key reuse with updater key fails closed
        let same_key = run_license(&lic_path, &pub_path, &pub_path, valid_now);
        assert_eq!(same_key.exit_code, crate::EXIT_REFUSED);
        assert_eq!(same_key.json_output["reason"], "license_key_is_update_key");

        // Tampered seat count fails signature verification
        payload.insert("seats".to_owned(), json!(50));
        std::fs::write(&lic_path, serde_json::to_vec(&Value::Object(payload)).unwrap()).unwrap();
        let tampered = verify_license(&lic_path, &pub_path, installed_update_key(&dir), valid_now);
        assert_eq!(tampered.exit_code, crate::EXIT_REFUSED);
        assert_eq!(tampered.json_output["reason"], "license_bad_signature");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
