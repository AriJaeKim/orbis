#![forbid(unsafe_code)]
//! T3 owns the source profiles. A CLI can rotate tokens and write sessions even on
//! a read-only probe, so never give a child a writable home inside T3.
use crate::{storage, t3_quota::T3QuotaConfig, threads::validate_id};
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const MAX_AUTH_BYTES: usize = 256 * 1024;
const AGY_TOKEN: &str = "antigravity-oauth-token";
pub(crate) const AGY_DIR: &str = ".gemini/antigravity-cli";

pub(crate) use crate::ports::provider::Auth;

/// The Windows handle check compares the exact verbatim path. Format it without
/// canonicalizing through a junction or accepting a remote/verbatim input.
pub(crate) fn open_source(path: &Path) -> io::Result<fs::File> {
    storage::verify_local_path(path, false)?;
    storage::verify_file_no_reparse(path)?;
    #[cfg(windows)]
    let verbatim = {
        let mut prefix = std::ffi::OsString::from(r"\\?\");
        prefix.push(path.components().collect::<PathBuf>());
        PathBuf::from(prefix)
    };
    #[cfg(windows)]
    let path = verbatim.as_path();
    storage::open_local_file(path)
}

pub(crate) fn native_oauth_ready(provider: &str) -> bool {
    let dir = |key: &str| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    match provider {
        "codex" => dir("CODEX_HOME")
            .or_else(|| home.map(|h| h.join(".codex")))
            .is_some_and(|d| present(&d.join("auth.json"))),
        "claude" => {
            env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_some_and(|v| !v.is_empty())
                || dir("CLAUDE_CONFIG_DIR")
                    .or_else(|| home.map(|h| h.join(".claude")))
                    .is_some_and(|d| present(&d.join(".credentials.json")))
        }
        _ => false,
    }
}

fn present(path: &Path) -> bool {
    storage::verify_file_no_reparse(path).is_ok()
        && fs::symlink_metadata(path).is_ok_and(|m| m.len() > 0)
}

fn agy_token(dir: &Path) -> Option<PathBuf> {
    let unified = dir.join("antigravity-oauth-token-unified");
    if storage::verify_file_no_reparse(&dir.join("antigravity-oauth-token-unified-session")).is_ok()
    {
        return present(&unified).then_some(unified);
    }
    let token = dir.join(AGY_TOKEN);
    present(&token).then_some(token)
}

fn source_at(provider: &str, dir: &Path) -> Option<PathBuf> {
    match provider {
        "gemini" => agy_token(&dir.join("antigravity-acp"))
            .or_else(|| agy_token(&dir.join("antigravity-cli")))
            .or_else(|| agy_token(&dir.join("usage-home").join(AGY_DIR))),
        "codex" => ["auth.json", ".codex/auth.json"]
            .map(|p| dir.join(p))
            .into_iter()
            .find(|p| present(p)),
        "claude" => [".credentials.json", ".claude/.credentials.json"]
            .map(|p| dir.join(p))
            .into_iter()
            .find(|p| present(p)),
        _ => None,
    }
}

fn instance_source(
    root: &Path,
    provider: &str,
    id: &str,
    api: &str,
    family: &str,
    allow_legacy: bool,
    caches: &Path,
) -> Option<PathBuf> {
    let dir = root.join(family);
    storage::verify_dir_no_reparse(&dir).ok()?;
    let hash = hex::encode(Sha256::digest(id.as_bytes()));
    let api_hash = hex::encode(Sha256::digest(api.as_bytes()));
    for name in [id, &hash] {
        if let Some(path) = source_at(provider, &dir.join(name)) {
            return Some(path);
        }
    }
    if !allow_legacy {
        return None;
    }
    let mut single = None;
    for entry in fs::read_dir(&dir).ok()? {
        let entry = entry.ok()?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if validate_id(&name).is_err() || name.eq_ignore_ascii_case(api) || api_hash == name {
            continue;
        }
        let Some(path) = source_at(provider, &entry.path()) else {
            continue;
        };
        // Older profiles had opaque directory names. Never guess between accounts
        // or use a different named instance for an explicit mapping.
        if name.len() == hash.len()
            || name.starts_with("codex_")
            || name.starts_with("claudeAgent_")
        {
            continue;
        }
        if !eligible_cache(provider, &caches.join(format!("{name}.json")), &name) {
            return None;
        }
        if single.replace(path).is_some() {
            return None;
        }
    }
    single
}

fn subscription_type(provider: &str, kind: &serde_json::Value) -> bool {
    let kind = match kind {
        serde_json::Value::Null => "",
        serde_json::Value::String(s) => s,
        _ => return false,
    };
    match kind.to_ascii_lowercase().as_str() {
        "" | "oauth" => true,
        "oauth-personal" | "oauth-business" => provider == "gemini",
        "subscription" => matches!(provider, "codex" | "claude"),
        "chatgpt" => provider == "codex",
        "claude.ai" | "claude pro" | "claude max" | "claude team" | "claude enterprise" => {
            provider == "claude"
        }
        _ => false,
    }
}

fn eligible_cache(provider: &str, path: &Path, id: &str) -> bool {
    crate::model_catalog_routes::read_json(path).is_some_and(|record| {
        let auth = &record["auth"];
        record["instanceId"] == id
            && auth["status"] == "authenticated"
            && subscription_type(provider, &auth["type"])
            && crate::model_catalog_routes::ready(&record)
    })
}

mod environment;
pub(crate) use environment::{discover, resolve_delegate_env};

fn resolve(
    home: &Path,
    program: &str,
    quota: &T3QuotaConfig,
    set: impl Fn(&str) -> bool,
) -> Option<Auth> {
    storage::verify_local_path(home, false).ok()?;
    let provider = match program {
        "agy" | "gemini" | "antigravity" => {
            if [
                "GEMINI_HOME",
                "ANTIGRAVITY_APP_DATA_DIR",
                "AGY_HOME",
                "AGY_CONFIG_DIR",
            ]
            .into_iter()
            .any(&set)
            {
                return Some(Auth::ExplicitAgy);
            }
            if [
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_APPLICATION_CREDENTIALS",
            ]
            .into_iter()
            .any(&set)
            {
                return None;
            }
            for dir in [home.join(".agy"), home.to_path_buf()] {
                if agy_token(&dir.join(AGY_DIR)).is_some() {
                    return Some(Auth::StandaloneAgy(dir));
                }
            }
            "gemini"
        }
        "codex"
            if ![
                "CODEX_HOME",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL",
                "CODEX_API_KEY",
            ]
            .into_iter()
            .any(&set)
                && !present(&home.join(".codex/auth.json")) =>
        {
            "codex"
        }
        "claude"
            if ![
                "CLAUDE_CONFIG_DIR",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
                "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_USE_VERTEX",
            ]
            .into_iter()
            .any(&set)
                && !present(&home.join(".claude/.credentials.json")) =>
        {
            "claude"
        }
        _ => return None,
    };
    let id = quota.provider_instance_id(provider);
    let t3 = home.join(".t3");
    let root = t3.join("userdata/providers");
    let api = quota.provider_instance_id(fw_core::providers::CODEX_API);
    if provider == "codex"
        && (id.eq_ignore_ascii_case(api)
            || id.eq_ignore_ascii_case(fw_core::providers::CODEX_API_T3))
    {
        return None;
    }
    let families: &[&str] = match provider {
        "claude" => &["claudeAgent", "claude"],
        "gemini" => &["antigravity"],
        "codex" => &["codex"],
        _ => return None,
    };
    validate_id(id).ok()?;
    let cache = t3.join("caches").join(format!("{id}.json"));
    storage::verify_parent_no_reparse(&cache).ok()?;
    let has_cache = storage::regular_exists_no_follow(&cache).ok()?;
    if has_cache && !eligible_cache(provider, &cache, id) {
        return None;
    }
    let legacy = !has_cache && id == T3QuotaConfig::default().provider_instance_id(provider);
    let source = families.iter().find_map(|family| {
        instance_source(&root, provider, id, api, family, legacy, &t3.join("caches"))
    })?;
    open_source(&source).ok()?;
    Some(Auth::T3 {
        home: home.to_path_buf(),
        source,
        provider,
    })
}

mod staging;
#[cfg(test)]
pub(crate) use staging::sweep_stale;
pub(crate) use staging::{PrivateHome, SWEEP_EVERY, sweep_periodically};

use crate::shared_skills::SkillIndexProfile;

impl Auth {
    /// Changes when another account signs in or the credential file is replaced.
    pub(crate) fn fingerprint(&self) -> String {
        let (label, file) = match self {
            Self::ExplicitAgy => return "explicit".into(),
            Self::StandaloneAgy(home) => ("standalone", agy_token(&home.join(AGY_DIR))),
            Self::T3 { source, .. } => ("t3", Some(source.clone())),
        };
        let stamp = file
            .as_deref()
            .and_then(|path| fs::metadata(path).ok())
            .map(|meta| (meta.len(), meta.modified().ok()));
        format!("{label}:{file:?}:{stamp:?}")
    }

    pub(crate) fn configure(&self, cmd: &mut Command) -> io::Result<Option<PrivateHome>> {
        self.configure_profile(cmd, SkillIndexProfile::Global)
    }

    pub(crate) fn configure_profile(&self, cmd: &mut Command, profile: SkillIndexProfile) -> io::Result<Option<PrivateHome>> {
        match self {
            Self::ExplicitAgy => Ok(None),
            Self::StandaloneAgy(home) => {
                cmd.env("HOME", home).env("USERPROFILE", home);
                Ok(None)
            }
            Self::T3 { .. } => {
                let guard = self.stage(cmd.get_current_dir(), profile)?;
                guard.configure(cmd);
                Ok(Some(guard))
            }
        }
    }

    pub(crate) fn configure_auth_only(&self, cmd: &mut Command) -> io::Result<Option<PrivateHome>> {
        match self {
            Self::ExplicitAgy => Ok(None),
            Self::StandaloneAgy(home) => {
                cmd.env("HOME", home).env("USERPROFILE", home);
                Ok(None)
            }
            Self::T3 { .. } => {
                let guard = self.stage_auth_only()?;
                guard.configure(cmd);
                Ok(Some(guard))
            }
        }
    }

    pub(crate) fn oauth_ready(&self) -> bool {
        self.credential().is_ok()
    }

    fn credential(&self) -> io::Result<Vec<u8>> {
        let Self::T3 {
            source, provider, ..
        } = self
        else {
            return Err(storage::invalid("missing provider profile"));
        };
        let bytes = storage::read_bounded(open_source(source)?, MAX_AUTH_BYTES)?;
        if *provider == "gemini" && !bytes.is_empty() {
            return Ok(bytes);
        }
        subscription(provider, &bytes)
            .ok_or_else(|| storage::invalid("unavailable provider subscription"))
    }

    fn stage_auth_only(&self) -> io::Result<PrivateHome> {
        let Self::T3 {
            home,
            source,
            provider,
        } = self
        else {
            return Err(storage::invalid("missing provider profile"));
        };
        let bytes = self.credential()?;
        let guard = PrivateHome::create(home, provider)?;
        let root = guard.path();
        let file = source
            .file_name()
            .ok_or_else(|| storage::invalid("missing auth file"))?;
        let target = match *provider {
            "gemini" => {
                let dir = root.join(AGY_DIR);
                storage::ensure_dir_no_reparse(&dir)?;
                staging::agy_settings(home, &dir)?;
                if file != AGY_TOKEN {
                    storage::atomic_private_local(
                        &dir.join("antigravity-oauth-token-unified-session"),
                        b"",
                    )?;
                }
                dir.join(file)
            }
            "codex" | "claude" => root.join(file),
            _ => return Err(storage::invalid("unknown provider")),
        };
        storage::atomic_private_local(&target, &bytes)?;
        Ok(guard)
    }

    fn stage(&self, cwd: Option<&Path>, profile: SkillIndexProfile) -> io::Result<PrivateHome> {
        let Self::T3 { home, provider, .. } = self else {
            return Err(storage::invalid("missing provider profile"));
        };
        let guard = self.stage_auth_only()?;
        crate::mcp_manager::stage_enabled_for_provider(home, provider, guard.path())?;
        guard.stage_skills(home, cwd, profile)?;
        Ok(guard)
    }
}

pub(crate) fn codex_home(quota: Option<&T3QuotaConfig>) -> io::Result<Option<PrivateHome>> {
    discover("codex", quota)?
        .map(|auth| auth.stage_auth_only())
        .transpose()
}

/// Project only the fields used to authenticate a subscription. Never give a
/// child T3's single-use refresh token, including camelCase and nested copies.
fn subscription(provider: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let mut auth: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let (section, access, fields, metadata): (&str, &str, &[&str], &[&str]) = match provider {
        "codex"
            if auth["OPENAI_API_KEY"].is_null()
                && (auth["auth_mode"].is_null() || auth["auth_mode"] == "chatgpt") =>
        {
            (
                "tokens",
                "access_token",
                &["access_token", "account_id", "id_token"],
                &["auth_mode", "last_refresh"],
            )
        }
        "claude" => (
            "claudeAiOauth",
            "accessToken",
            &[
                "accessToken",
                "expiresAt",
                "scopes",
                "subscriptionType",
                "rateLimitTier",
            ],
            &[],
        ),
        _ => return None,
    };
    if auth[section][access].as_str()?.trim().is_empty() {
        return None;
    }
    auth.as_object_mut()?
        .retain(|k, v| k == section || (metadata.contains(&k.as_str()) && v.is_string()));
    auth[section].as_object_mut()?.retain(|k, v| {
        fields.contains(&k.as_str())
            && (v.is_string()
                || v.is_number()
                || (k == "scopes"
                    && v.as_array()
                        .is_some_and(|a| a.iter().all(serde_json::Value::is_string))))
    });
    if provider == "codex" {
        // Codex TokenData requires both fields, even without refresh authority.
        if auth["tokens"]["id_token"].as_str()?.trim().is_empty() {
            return None;
        }
        auth["tokens"]["refresh_token"] = "".into();
    }
    serde_json::to_vec(&auth).ok()
}

pub(crate) fn configure(
    cmd: &mut Command,
    program: &str,
    quota: Option<&T3QuotaConfig>,
) -> io::Result<Option<PrivateHome>> {
    match discover(program, quota)? {
        Some(auth) => auth.configure(cmd),
        None => Ok(None),
    }
}

pub(crate) fn configure_auth_only(
    cmd: &mut Command,
    program: &str,
    quota: Option<&T3QuotaConfig>,
) -> io::Result<Option<PrivateHome>> {
    match discover(program, quota)? {
        Some(auth) => auth.configure_auth_only(cmd),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests;
