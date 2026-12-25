//! Explicit, opt-in Codex API profiles. Only the private store contains credentials.
//! Public views are built from an allowlist, never by redacting the persisted document.
use crate::{
    http::{Response, error, json_response, parse_json_body_with_limit},
    provider_ingest::{
        CustomProviderKind, SecretLookup, validate_env_var_syntax, validate_model_id,
        validate_provider_base_url,
    },
    storage,
};
use fw_core::{
    providers::{self, CODEX_API, CODEX_API_URL, codex_api_id},
    secret_references::ResolvedSecret,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::Path, process::Command, time::Duration};

const STORE: &str = "codex-api.private";
const MAX_PROFILES: usize = 32;
const MAX_KEY_BYTES: usize = 4096;
pub(crate) const MAX_BODY_BYTES: usize = 8192;
const MAX_STORE_BYTES: usize = MAX_PROFILES * MAX_BODY_BYTES;
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_POLL: Duration = Duration::from_millis(25);
const DEFAULT_ENV: &str = "CODEX_API_KEY";
const OPENAI_ENV: &str = "OPENAI_API_KEY";

type Profiles = BTreeMap<String, Profile>;

// No Debug on persisted records or submitted bodies.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    enabled: bool,
    pub(crate) base_url: String,
    api_key_env: String,
    pub(crate) model: Option<String>,
    saved: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    id: String,
    enabled: bool,
    base_url: String,
    api_key_env: String,
    model: Option<String>,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    clear: bool,
    #[serde(default)]
    create: bool,
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_BYTES && key.bytes().all(|b| b.is_ascii_graphic())
}

fn is_allowed_codex_api_key_env(name: &str) -> bool {
    matches!(name, DEFAULT_ENV | OPENAI_ENV)
        || ["CODEX_", "OPENAI_", "ORBIS_CODEX_"].iter().any(|prefix| {
            name.strip_prefix(prefix)
                .and_then(|s| s.strip_suffix("_API_KEY"))
                .is_some_and(|label| !label.is_empty())
        })
}

struct CodexEnvSecretLookup;

impl SecretLookup for CodexEnvSecretLookup {
    fn lookup(&self, env_name: &str) -> Option<String> {
        if validate_env_var_syntax(env_name).is_err() || !is_allowed_codex_api_key_env(env_name) {
            return None;
        }
        std::env::var(env_name)
            .ok()
            .filter(|v| !v.trim().is_empty() && !v.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)))
    }
}

impl Profile {
    fn validate(&mut self) -> Result<(), &'static str> {
        self.base_url =
            validate_provider_base_url(CustomProviderKind::OpenaiCompatible, &self.base_url)
                .map_err(|_| "invalid_base_url")?;
        validate_env_var_syntax(&self.api_key_env).map_err(|_| "invalid_api_key_env")?;
        if !is_allowed_codex_api_key_env(&self.api_key_env) {
            return Err("expected_api_key_variable");
        }
        if let Some(model) = &self.model {
            validate_model_id(model).map_err(|_| "invalid_model")?;
            crate::threads::validate_model(model).map_err(|_| "invalid_model")?;
        }
        if let Some(key) = &self.saved
            && (!valid_key(key)
                || self.base_url.contains(key)
                || self.api_key_env.contains(key)
                || self.model.as_ref().is_some_and(|m| m.contains(key)))
        {
            return Err("invalid_api_key");
        }
        Ok(())
    }

    fn key(&self, lookup: &dyn SecretLookup) -> Option<ResolvedSecret> {
        // Never forward ambient daemon credentials to a URL supplied by a client.
        let value = self.saved.clone().or_else(|| {
            if self.base_url != CODEX_API_URL {
                return None;
            }
            lookup.lookup(&self.api_key_env).or_else(|| {
                (self.api_key_env == DEFAULT_ENV)
                    .then(|| lookup.lookup(OPENAI_ENV))
                    .flatten()
            })
        })?;
        valid_key(&value).then(|| ResolvedSecret::new(value))
    }

    fn view(&self, id: &str, installed: bool, lookup: &dyn SecretLookup) -> Value {
        let present = self.key(lookup).is_some();
        let ready = self.enabled && installed && present;
        let status = if !self.enabled {
            "offline"
        } else if !installed {
            "not_installed"
        } else if present {
            "connected"
        } else {
            "auth_required"
        };
        let name = match id.strip_prefix("codex_api_") {
            Some(label) => format!("Codex API Key · {label}"),
            None => "Codex API Key".into(),
        };
        // Preserve the complete v1 provider contract, including caps and burn policy.
        let mut view = json!(providers::Provider {
            id: id.into(),
            display_name: Some(name),
            enabled: self.enabled,
            api_key_present: present,
            base_url: Some(self.base_url.clone()),
            api_key_env: Some(self.api_key_env.clone()),
            models: self.model.clone().into_iter().collect(),
            ..providers::codex_api_default()
        });
        let method = if self.saved.is_some() {
            "api_key_file"
        } else if present {
            "api_key_env"
        } else {
            "none"
        };
        view["installed"] = json!(installed);
        view["auth_method"] = json!(method);
        view["authenticated"] = json!(ready);
        view["auth_ready"] = json!(ready);
        view["status"] = json!(status);
        view["has_saved_key"] = json!(self.saved.is_some());
        view
    }

    pub(crate) fn configure(
        &self,
        dir: &Path,
        id: &str,
        cmd: &mut Command,
    ) -> Result<ResolvedSecret, &'static str> {
        if !self.enabled {
            return Err("codex_api_disabled");
        }
        let key = self.key(&CodexEnvSecretLookup).ok_or("codex_api_key_missing")?;
        // Only canonical, single-component profile IDs may become directory names.
        if codex_api_id(id) != Some(id) {
            return Err("invalid_profile");
        }
        let home = dir.join("codex-api-home").join(id);
        ensure_private_home(&home).map_err(|_| "codex_api_home_unavailable")?;
        cmd.env("CODEX_HOME", home)
            .env("OPENAI_BASE_URL", &self.base_url)
            .env(DEFAULT_ENV, key.expose())
            .env(OPENAI_ENV, key.expose());
        Ok(key)
    }
}

#[cfg(unix)]
fn ensure_private_home(home: &Path) -> io::Result<()> {
    use std::fs::{DirBuilder, Permissions};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    const OWNER_ONLY: u32 = 0o700;
    storage::verify_dir_no_reparse(home)?;
    DirBuilder::new()
        .recursive(true)
        .mode(OWNER_ONLY)
        .create(home)?;
    storage::verify_dir_no_reparse(home)?;
    std::fs::set_permissions(home, Permissions::from_mode(OWNER_ONLY))
}

#[cfg(not(unix))]
use storage::ensure_dir_no_reparse as ensure_private_home;

fn load(dir: &Path) -> io::Result<Profiles> {
    let mut profiles: Profiles = match storage::read(&dir.join(STORE), MAX_STORE_BYTES) {
        Ok(bytes) => {
            #[cfg(windows)]
            let bytes = dpapi(&bytes, false)?;
            serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Profiles::new(),
        Err(e) => return Err(e),
    };
    if !profiles.contains_key(CODEX_API) {
        let mut registry = providers::inspect(providers::Source::SkillDir(dir), |_| false);
        let p = registry
            .providers
            .remove(CODEX_API)
            .unwrap_or_else(providers::codex_api_default);
        profiles.insert(
            CODEX_API.into(),
            Profile {
                enabled: p.enabled && p.auth_mode == "api_key",
                base_url: p.base_url.unwrap_or_else(|| CODEX_API_URL.into()),
                api_key_env: p.api_key_env.unwrap_or_else(|| DEFAULT_ENV.into()),
                model: p.models.into_iter().next(),
                saved: None,
            },
        );
    }
    for (id, profile) in &mut profiles {
        if codex_api_id(id) != Some(id) || profile.validate().is_err() {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(profiles)
}

pub(crate) fn profile(dir: &Path, id: &str) -> Option<Profile> {
    load(dir).ok()?.remove(codex_api_id(id)?)
}

pub(crate) fn views(dir: &Path) -> io::Result<BTreeMap<String, Value>> {
    let installed =
        crate::web_host_routes::resolve_cli_target("codex", std::env::var_os("PATH").as_deref())
            .is_some();
    Ok(load(dir)?
        .into_iter()
        .map(|(id, p)| {
            let view = p.view(&id, installed, &CodexEnvSecretLookup);
            (id, view)
        })
        .collect())
}

pub(crate) fn save(dir: &Path, body: &[u8]) -> Response {
    let req: Update = match parse_json_body_with_limit(body, MAX_BODY_BYTES) {
        Ok(req) => req,
        Err(resp) => return resp,
    };
    if codex_api_id(&req.id) != Some(&req.id)
        || fw_core::secrets::looks_like_raw_secret(&req.id, true)
        || (req.clear && !req.api_key.is_empty())
    {
        return error(400, "invalid_profile");
    }
    let unavailable = || error(503, "codex_api_store_unavailable");
    let Ok(_lock) =
        fw_core::storage::lock_sidecar(&dir.join("codex-api.lock"), LOCK_WAIT, LOCK_POLL)
    else {
        return unavailable();
    };
    let Ok(mut profiles) = load(dir) else {
        return unavailable();
    };
    if req.create == profiles.contains_key(&req.id) {
        return error(409, "profile_conflict");
    }
    if req.create && profiles.len() >= MAX_PROFILES {
        return error(400, "profile_limit");
    }
    let old = profiles.remove(&req.id);
    let mut profile = Profile {
        enabled: req.enabled,
        base_url: req.base_url,
        api_key_env: req.api_key_env,
        model: req.model.filter(|s| !s.is_empty()),
        saved: if req.clear {
            None
        } else if req.api_key.is_empty() {
            old.as_ref().and_then(|p| p.saved.clone())
        } else {
            Some(req.api_key.clone())
        },
    };
    if let Err(code) = profile.validate() {
        return error(400, code);
    }
    if let Some(key) = &profile.saved {
        if req.id.contains(key) {
            return error(400, "invalid_profile");
        }
        if req.api_key.is_empty() && old.is_some_and(|p| p.base_url != profile.base_url) {
            return error(400, "reenter_key_for_new_endpoint");
        }
    }
    profiles.insert(req.id, profile);
    let Ok(bytes) = serde_json::to_vec(&profiles) else {
        return unavailable();
    };
    #[cfg(windows)]
    let Ok(bytes) = dpapi(&bytes, true) else {
        return unavailable();
    };
    if bytes.len() > MAX_STORE_BYTES || storage::atomic_private(&dir.join(STORE), &bytes).is_err() {
        return unavailable();
    }
    json_response(200, &json!({"ok":true}))
}

// Bind the entire private document to the Windows login. No UI or machine-wide key.
#[cfg(windows)]
pub(crate) fn dpapi(bytes: &[u8], protect: bool) -> io::Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes
            .len()
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidData)?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input lives across the synchronous call. On success DPAPI owns the
    // returned buffer until we copy exactly cbData bytes and release it with LocalFree.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeEnv(&'static str);
    impl SecretLookup for FakeEnv {
        fn lookup(&self, name: &str) -> Option<String> {
            (name == self.0).then(|| "synthetic-environment-value".to_owned())
        }
    }

    #[test]
    fn codex_api_requires_enabled_cli_and_key_and_respects_explicit_env() {
        let mut p = Profile {
            enabled: true,
            base_url: CODEX_API_URL.into(),
            api_key_env: DEFAULT_ENV.into(),
            model: None,
            saved: None,
        };
        for name in [DEFAULT_ENV, OPENAI_ENV] {
            let env = FakeEnv(name);
            let key = p.key(&env).unwrap();
            assert!(!format!("{key:?} {key}").contains(key.expose()));
            let view = p.view(CODEX_API, true, &env);
            assert_eq!(view["auth_ready"], true);
            assert!(!view.to_string().contains(key.expose()));
            assert_eq!(p.view(CODEX_API, false, &env)["status"], "not_installed");
        }
        p.api_key_env = "CODEX_WORK_API_KEY".into();
        assert!(p.key(&FakeEnv(OPENAI_ENV)).is_none());
        assert!(p.key(&FakeEnv("CODEX_WORK_API_KEY")).is_some());
        p.base_url = "https://example.org/v1".into();
        assert!(p.key(&FakeEnv("CODEX_WORK_API_KEY")).is_none());
    }

    #[test]
    fn codex_api_rejects_unrelated_environment_keys() {
        let mut p = Profile {
            enabled: true,
            base_url: CODEX_API_URL.into(),
            api_key_env: String::new(),
            model: None,
            saved: None,
        };
        for name in [
            DEFAULT_ENV,
            OPENAI_ENV,
            "CODEX_WORK_API_KEY",
            "OPENAI_TEAM_API_KEY",
            "ORBIS_CODEX_2_API_KEY",
        ] {
            p.api_key_env = name.into();
            assert_eq!(p.validate(), Ok(()), "{name}");
        }
        for name in [
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "WORK_API_KEY",
            "CODEX__API_KEY",
            "ORBIS_CODEX_API_KEY",
        ] {
            p.api_key_env = name.into();
            assert_eq!(p.validate(), Err("expected_api_key_variable"), "{name}");
        }
    }

    #[test]
    fn codex_api_homes_are_private_and_profile_specific() {
        let dir = storage::tests::temp_root("codex-api-home");
        let p = Profile {
            enabled: true,
            base_url: CODEX_API_URL.into(),
            api_key_env: DEFAULT_ENV.into(),
            model: None,
            saved: Some("synthetic-profile-value".into()),
        };
        for id in [CODEX_API, "codex_api_work"] {
            let mut cmd = Command::new("codex");
            let _key = p.configure(&dir, id, &mut cmd).unwrap();
            let home = dir.join("codex-api-home").join(id);
            assert!(home.is_dir());
            assert!(
                cmd.get_envs()
                    .any(|(k, v)| k == "CODEX_HOME" && v == Some(home.as_os_str()))
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            }
        }
        assert!(
            p.configure(&dir, "../other", &mut Command::new("codex"))
                .is_err()
        );
    }

    #[test]
    fn codex_api_custom_profiles_cannot_redirect_existing_credentials() {
        let dir = storage::tests::temp_root("codex-api-private");
        std::fs::create_dir_all(&dir).unwrap();
        let key = "synthetic-endpoint-value";
        let mut data = json!({"id":"codex_api_work", "create":true, "enabled":true,
            "base_url":CODEX_API_URL, "api_key_env":DEFAULT_ENV, "api_key":key});
        let submit = |data: &Value| {
            let response = save(&dir, data.to_string().as_bytes());
            assert!(!String::from_utf8_lossy(&response.body).contains(key));
            response.status
        };
        assert_eq!(submit(&data), 200);
        assert_eq!(submit(&data), 409);
        data["create"] = json!(false);
        data["api_key"] = json!("");
        data["base_url"] = json!("https://example.org/v1");
        assert_eq!(submit(&data), 400);
        data["base_url"] = json!("https://user:pass@example.org/v1");
        data["api_key"] = json!(key);
        assert_eq!(submit(&data), 400);
        let views = views(&dir).unwrap();
        assert_eq!(views["codex_api_work"]["base_url"], CODEX_API_URL);
        assert_eq!(views[CODEX_API]["has_saved_key"], false);
        #[cfg(windows)]
        assert!(!String::from_utf8_lossy(&std::fs::read(dir.join(STORE)).unwrap()).contains(key));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.join(STORE))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }
    }
}
