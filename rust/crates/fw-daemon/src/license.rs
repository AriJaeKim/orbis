use crate::storage::{read, verify_dir_no_reparse};
use fw_core::{
    license::{
        License, LicenseStatus, MAX_LICENSE_BYTES, PUBLIC_KEY_LEN, parse_license_pubkey,
        verify_license_bytes,
    },
    storage::open_verified_dir,
};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
};

const MAX_KEY_BYTES: usize = 4 * 1024;

/// Local settings for the license API. The verification key is read from
/// `license_key.pub` in the skill directory.
#[derive(Debug, Clone)]
pub struct LicenseConfig {
    pub path: PathBuf,
    pub perpetual_fallback: bool,
    key_path: PathBuf,
}

impl LicenseConfig {
    pub fn for_skill_dir(skill: &Path) -> Self {
        Self {
            path: skill.join("license.json"),
            perpetual_fallback: true,
            key_path: skill.join("license_key.pub"),
        }
    }

    /// Read optional `license.path` and `license.perpetual_fallback` settings.
    /// Relative paths are resolved against the installed skill directory.
    pub(crate) fn load(skill: &Path) -> Self {
        let mut options = Self::for_skill_dir(skill);
        let limits = fw_core::json::Limits::default();
        let config = read(&skill.join("config.json"), limits.max_bytes)
            .ok()
            .and_then(|bytes| fw_core::json::parse_strict(&bytes, limits).ok());
        if let Some(config) = config {
            let section = &config["license"];
            if let Some(setting) = section.get("path") {
                let path = setting
                    .as_str()
                    .filter(|path| !path.trim().is_empty() && !path.contains('\0'))
                    .map(Path::new)
                    .filter(|path| path.file_name().is_some());
                if let Some(path) = path {
                    options.path = skill.join(path);
                } else {
                    eprintln!(
                        "fw-daemon: warning: invalid license.path; using default license.json"
                    );
                }
            }
            if let Some(enabled) = section["perpetual_fallback"].as_bool() {
                options.perpetual_fallback = enabled;
            }
        }
        options
    }

    fn public_key(&self) -> Option<[u8; PUBLIC_KEY_LEN]> {
        let bytes = read(&self.key_path, MAX_KEY_BYTES).ok()?;
        let key = parse_license_pubkey(&bytes).ok()?;
        let update_key = parse_license_pubkey(fw_core::signing::EMBEDDED_UPDATE_KEY).ok()?;
        (key != update_key).then_some(key)
    }

    pub(crate) fn status(&self, now: i64) -> Value {
        match read(&self.path, MAX_LICENSE_BYTES) {
            Ok(bytes) => {
                let Some(key) = self.public_key() else {
                    return self.view("key_unavailable", None);
                };
                match verify_license_bytes(&bytes, &key, now) {
                    LicenseStatus::Valid(license) => self.view("valid", Some(&license)),
                    LicenseStatus::Expired(license) => self.view("expired", Some(&license)),
                    LicenseStatus::Invalid(_) => self.view("invalid", None),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.view("missing", None),
            Err(_) => self.view("invalid", None),
        }
    }

    pub(crate) fn import(&self, bytes: &[u8], now: i64) -> Result<Value, ImportError> {
        let key = self.public_key().ok_or(ImportError::KeyUnavailable)?;
        let (status, license) = match verify_license_bytes(bytes, &key, now) {
            LicenseStatus::Valid(license) => ("valid", license),
            LicenseStatus::Expired(license) => ("expired", license),
            LicenseStatus::Invalid(_) => return Err(ImportError::Invalid),
        };
        let path = std::path::absolute(&self.path).map_err(|_| ImportError::Storage)?;
        let leaf = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(ImportError::Storage)?;
        let parent = path.parent().ok_or(ImportError::Storage)?;
        verify_dir_no_reparse(parent)
            .and_then(|()| open_verified_dir(parent))
            .and_then(|dir| dir.atomic_replace(leaf, bytes))
            .map_err(|_| ImportError::Storage)?;
        Ok(self.view(status, Some(&license)))
    }

    fn view(&self, status: &str, license: Option<&License>) -> Value {
        json!({
            "schema_version": fw_http_proto::SCHEMA_VERSION,
            "status": status,
            "valid": status == "valid",
            "edition": license.map(|value| &value.edition),
            "seats": license.map(|value| value.seats),
            "expiry": license.map(|value| &value.expiry),
            "perpetual_fallback": self.perpetual_fallback,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ImportError {
    KeyUnavailable,
    Invalid,
    Storage,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::fs;

    #[test]
    fn default_install_without_a_license_reports_perpetual_fallback() {
        let dir = crate::storage::tests::temp_root("license-default");
        let status = LicenseConfig::load(&dir).status(0);
        assert_eq!(status["status"], "missing");
        assert_eq!(status["valid"], false);
        assert_eq!(status["perpetual_fallback"], true);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_path_uses_default_and_explicit_fallback_override_is_preserved() {
        let dir = crate::storage::tests::temp_root("license-config");
        for path in [
            json!(null),
            json!(12),
            json!("  "),
            json!("bad\0path"),
            json!("."),
        ] {
            let config = json!({"license": {"path": path, "perpetual_fallback": false}});
            fs::write(dir.join("config.json"), config.to_string()).unwrap();
            let options = LicenseConfig::load(&dir);
            assert_eq!(options.path, dir.join("license.json"));
            assert_eq!(options.status(0)["perpetual_fallback"], false);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn status_reports_expiry_at_the_signed_instant_and_never_projects_unverified_fields() {
        let dir = crate::storage::tests::temp_root("license-status");
        let config = LicenseConfig::for_skill_dir(&dir);
        let key = SigningKey::from_bytes(&[8; 32]);
        fs::write(
            &config.key_path,
            hex::encode(key.verifying_key().to_bytes()),
        )
        .unwrap();
        let mut doc = json!({
            "schema": 1, "customer": "private customer", "edition": "pro",
            "seats": 2, "expiry": "2030-01-01T00:00:00Z"
        });
        let signed = fw_core::signing::signing_bytes_v1(&doc).unwrap();
        doc["signature"] = json!(hex::encode(key.sign(&signed).to_bytes()));
        let original = serde_json::to_vec(&doc).unwrap();
        fs::write(&config.path, &original).unwrap();

        let valid = config.status(1_893_455_999);
        assert_eq!(valid["status"], "valid");
        assert_eq!(valid["perpetual_fallback"], true);
        assert_eq!(valid["edition"], "pro");
        assert_eq!(valid["seats"], 2);
        let expired = config.status(1_893_456_000);
        assert_eq!(expired["status"], "expired");
        assert_eq!(expired["valid"], false);
        assert_eq!(expired["expiry"], "2030-01-01T00:00:00Z");
        assert_eq!(expired["perpetual_fallback"], true);

        doc["edition"] = json!("tampered edition");
        fs::write(&config.path, serde_json::to_vec(&doc).unwrap()).unwrap();
        let invalid = config.status(1_893_455_999);
        assert_eq!(invalid, config.view("invalid", None));
        assert_eq!(invalid["perpetual_fallback"], true);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn status_distinguishes_an_unavailable_key_from_an_invalid_license() {
        let dir = crate::storage::tests::temp_root("license-no-key");
        let config = LicenseConfig::for_skill_dir(&dir);
        fs::write(&config.path, b"{}").unwrap();
        let expected = config.view("key_unavailable", None);
        assert_eq!(config.status(0), expected);
        fs::create_dir(&config.key_path).unwrap();
        assert_eq!(config.status(0), expected);
        assert_eq!(expected["perpetual_fallback"], true);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn updater_key_is_rejected_as_a_license_key() {
        let dir = crate::storage::tests::temp_root("license-key");
        let config = LicenseConfig::for_skill_dir(&dir);
        assert!(parse_license_pubkey(fw_core::signing::EMBEDDED_UPDATE_KEY).is_ok());
        fs::write(&config.key_path, fw_core::signing::EMBEDDED_UPDATE_KEY).unwrap();
        assert_eq!(config.import(b"{}", 0), Err(ImportError::KeyUnavailable));
        assert!(!config.path.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
