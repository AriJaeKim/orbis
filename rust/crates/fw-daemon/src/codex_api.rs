//! Explicit, opt-in Codex API profiles. Only the private store contains credentials.
//! Public views are built from an allowlist, never by redacting the persisted document.
use crate::{
    key_vault::SecretKeyVault,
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
use fw_http_proto::{Response, error, json_response, parse_json_body_with_limit};
use fw_meters::{Provider, credential_pool::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};
use zeroize::Zeroizing;

const STORE: &str = "codex-api.private";
const STORE_CONTEXT: &str = STORE;
const MAX_PROFILES: usize = 32;
const MAX_KEY_BYTES: usize = 4096;
pub(crate) const MAX_BODY_BYTES: usize = 8192;
const MAX_STORE_BYTES: usize = MAX_PROFILES * MAX_BODY_BYTES;
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_POLL: Duration = Duration::from_millis(25);
const DEFAULT_ENV: &str = "CODEX_API_KEY";
const OPENAI_ENV: &str = "OPENAI_API_KEY";

type Profiles = BTreeMap<String, Profile>;

/// Key health per state folder, in memory only. The pool keeps digests, never keys.
static POOLS: LazyLock<Mutex<BTreeMap<PathBuf, CredentialPool>>> = LazyLock::new(Mutex::default);

fn with_pool<T>(dir: &Path, run: impl FnOnce(&mut CredentialPool) -> T) -> T {
    let mut pools = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
    run(pools
        .entry(dir.to_path_buf())
        .or_insert_with(|| CredentialPool::new(Provider::Codex)))
}

fn epoch_s() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp()).unwrap_or_default()
}

/// How long a rate-limited key rests. The CLI does not pass on the provider's reset time.
const RATE_LIMIT_REST_S: u64 = 60;

/// Rest the key of a failed run when the provider refused it. Only the CLI's own error
/// reports count, never reply text. A single run keeps its error: the next one rotates.
pub(crate) fn report_run_failure(dir: &Path, used: &ResolvedSecret, stderr: &[u8], stdout: &[u8]) {
    let mut report = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let stdout = String::from_utf8_lossy(stdout);
    for line in stdout.lines().filter(|line| {
        serde_json::from_str::<Value>(line)
            .is_ok_and(|event| matches!(event["type"].as_str(), Some("error" | "turn.failed")))
    }) {
        report.push('\n');
        report.push_str(&line.to_ascii_lowercase());
    }
    let says = |markers: &[&str]| markers.iter().any(|marker| report.contains(marker));
    if says(&["invalid_api_key", "incorrect api key"]) {
        rest_key(dir, used, None);
    } else if says(&["429 too many requests", "rate limit", "rate_limit", "insufficient_quota"]) {
        rest_key(dir, used, Some(epoch_s().saturating_add(RATE_LIMIT_REST_S)));
    }
}

/// Rest every profile that holds this key until the given time, or until the key is
/// replaced. A key that was already replaced is left alone.
fn rest_key(dir: &Path, used: &ResolvedSecret, until_epoch_s: Option<u64>) {
    for (id, profile) in load(dir).unwrap_or_default() {
        let Some(key) = profile.key(&CodexEnvSecretLookup) else {
            continue;
        };
        if key.expose() != used.expose() {
            continue;
        }
        let (model, now) = (profile.pool_model(), epoch_s());
        with_pool(dir, |pool| {
            let entry = pool.register(&id, key.expose().as_bytes());
            match until_epoch_s {
                Some(until) => {
                    pool.cooldown(&entry, model, now, until, CooldownReason::RateLimited)
                }
                None => pool.mark_dead(&entry, DeadReason::Invalid),
            }
        });
    }
}

// No Debug on persisted records or submitted bodies.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    enabled: bool,
    pub(crate) base_url: String,
    api_key_env: String,
    pub(crate) model: Option<String>,
    #[serde(default, with = "saved_key")]
    saved: Option<Zeroizing<String>>,
}

/// The pinned `zeroize` build has no serde support.
mod saved_key {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use zeroize::Zeroizing;

    pub(super) fn serialize<S: Serializer>(
        key: &Option<Zeroizing<String>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        key.as_ref().map(|key| key.as_str()).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Zeroizing<String>>, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?.map(Zeroizing::new))
    }

    pub(super) fn submitted<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(deserializer).map(Zeroizing::new)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    id: String,
    enabled: bool,
    base_url: String,
    api_key_env: String,
    model: Option<String>,
    #[serde(default, deserialize_with = "saved_key::submitted")]
    api_key: Zeroizing<String>,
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
        if let Some(key) = self.saved.as_deref()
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
        let value = self.saved.as_deref().cloned().or_else(|| {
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

    fn pool_model(&self) -> &str {
        self.model.as_deref().unwrap_or_default()
    }

    /// This profile's key, or while that key is resting, the key of the first healthy
    /// profile with the same endpoint and model. The caller has already pinned both, and
    /// a key must never reach an endpoint it was not saved for. With no healthy peer the
    /// requested profile is used and the provider decides.
    fn healthy_key(
        &self,
        dir: &Path,
        id: &str,
        key: ResolvedSecret,
    ) -> Result<(String, ResolvedSecret), &'static str> {
        let now = epoch_s();
        let check = |id: &str, key: &ResolvedSecret| {
            let bytes = key.expose().as_bytes();
            with_pool(dir, |pool| {
                let entry = pool.register(id, bytes);
                let healthy = pool.health(&entry, self.pool_model(), now) == Some(Health::Healthy);
                (entry, healthy)
            })
        };
        let (mut entry, healthy) = check(id, &key);
        let mut chosen = (id.to_owned(), key);
        if !healthy {
            let peers = load(dir).unwrap_or_default().into_iter().filter(|(peer, profile)| {
                peer != id
                    && profile.enabled
                    && profile.base_url == self.base_url
                    && profile.model == self.model
            });
            for (peer, profile) in peers {
                let Some(key) = profile.key(&CodexEnvSecretLookup) else {
                    continue;
                };
                let (peer_entry, healthy) = check(&peer, &key);
                if healthy {
                    (entry, chosen) = (peer_entry, (peer, key));
                    break;
                }
            }
        }
        if entry.id() != chosen.0 || !entry.matches_auth(chosen.1.expose().as_bytes()) {
            return Err("codex_api_key_mismatch");
        }
        Ok(chosen)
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
        let key = self
            .key(&CodexEnvSecretLookup)
            .ok_or("codex_api_key_missing")?;
        // Only canonical, single-component profile IDs may become directory names.
        if codex_api_id(id) != Some(id) {
            return Err("invalid_profile");
        }
        let (id, key) = self.healthy_key(dir, id, key)?;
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
            let bytes = SecretKeyVault::new(dir).decrypt(STORE_CONTEXT, &bytes)?;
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
    if let Some(key) = profile.saved.as_deref() {
        if req.id.contains(key) {
            return error(400, "invalid_profile");
        }
        if req.api_key.is_empty() && old.is_some_and(|p| p.base_url != profile.base_url) {
            return error(400, "reenter_key_for_new_endpoint");
        }
    }
    profiles.insert(req.id, profile);
    let Ok(bytes) = serde_json::to_vec(&profiles).map(Zeroizing::new) else {
        return unavailable();
    };
    let Ok(bytes) = SecretKeyVault::new(dir).wrap(STORE_CONTEXT, &bytes) else {
        return unavailable();
    };
    if bytes.len() > MAX_STORE_BYTES || storage::atomic_private(&dir.join(STORE), &bytes).is_err() {
        return unavailable();
    }
    json_response(200, &json!({"ok":true}))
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
            saved: Some(Zeroizing::new("synthetic-profile-value".into())),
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

    #[test]
    fn credential_pool_rotates_past_rate_limited_profile_and_verifies_auth_digest() {
        let dir = storage::tests::temp_root("codex-api-pool");
        std::fs::create_dir_all(&dir).unwrap();
        let add = |id: &str, url: &str, key: &str| {
            let body = json!({"id":id, "create":true, "enabled":true, "base_url":url,
                "api_key_env":DEFAULT_ENV, "api_key":key});
            assert_eq!(save(&dir, body.to_string().as_bytes()).status, 200, "{id}");
        };
        // Sorted first, but it points elsewhere and must never be picked.
        add("codex_api_aa", "https://example.org/v1", "synthetic-other-endpoint");
        add("codex_api_bb", CODEX_API_URL, "synthetic-key-bb");
        add("codex_api_cc", CODEX_API_URL, "synthetic-key-cc");
        let run = || {
            let mut cmd = Command::new("codex");
            let requested = profile(&dir, "codex_api_bb").unwrap();
            let key = requested.configure(&dir, "codex_api_bb", &mut cmd).unwrap();
            let env = |name: &str| {
                let value = cmd.get_envs().find(|(k, _)| *k == name).unwrap().1.unwrap();
                value.to_str().unwrap().to_owned()
            };
            assert_eq!(env(DEFAULT_ENV), key.expose());
            assert_eq!(env("OPENAI_BASE_URL"), CODEX_API_URL);
            let home = env("CODEX_HOME");
            (Path::new(&home).file_name().unwrap().to_str().unwrap().to_owned(), key)
        };
        let (id, bb) = run();
        assert_eq!((id.as_str(), bb.expose()), ("codex_api_bb", "synthetic-key-bb"));

        // A reply that mentions a limit, or another failure, changes nothing.
        let reply = br#"{"type":"item.completed","text":"429 Too Many Requests"}"#;
        report_run_failure(&dir, &bb, b"request timed out", reply);
        rest_key(&dir, &bb, Some(1));
        assert_eq!(run().0, "codex_api_bb");
        // The provider's refusal moves the next run to the peer.
        let refused = br#"{"type":"turn.failed","error":{"message":"429 Too Many Requests"}}"#;
        report_run_failure(&dir, &bb, b"", refused);
        let (id, cc) = run();
        assert_eq!((id.as_str(), cc.expose()), ("codex_api_cc", "synthetic-key-cc"));
        // With no healthy peer the requested profile is used, never the other endpoint.
        report_run_failure(&dir, &cc, b"Incorrect API key provided", b"");
        assert_eq!(run().0, "codex_api_bb");

        let mut pool = CredentialPool::new(Provider::Codex);
        let entry = pool.register("codex_api_bb", bb.expose().as_bytes());
        assert!(entry.matches_auth(b"synthetic-key-bb") && !entry.matches_auth(b"replaced"));
        for shown in [format!("{entry:?} {entry}"), format!("{pool:?} {pool}")] {
            assert!(!shown.contains("synthetic"), "{shown}");
        }
    }
}
