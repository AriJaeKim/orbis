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
const AGY_DIR: &str = ".gemini/antigravity-cli";

pub(crate) enum Auth {
    ExplicitAgy,
    StandaloneAgy(PathBuf),
    T3 {
        home: PathBuf,
        source: PathBuf,
        provider: &'static str,
    },
}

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
        if single.replace(path).is_some() {
            return None;
        }
    }
    single
}

pub(crate) fn discover(program: &str, quota: &T3QuotaConfig) -> Option<Auth> {
    let home = env::home_dir()?;
    resolve(&home, program, quota, |key| env::var_os(key).is_some())
}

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
    if has_cache {
        let record = crate::model_catalog_routes::read_json(&cache)?;
        if record["instanceId"] != id
            || record["auth"]["status"] != "authenticated"
            || !crate::model_catalog_routes::ready(&record)
        {
            return None;
        }
    }
    let legacy = !has_cache && id == T3QuotaConfig::default().provider_instance_id(provider);
    let source = families
        .iter()
        .find_map(|family| instance_source(&root, provider, id, api, family, legacy))?;
    open_source(&source).ok()?;
    Some(Auth::T3 {
        home: home.to_path_buf(),
        source,
        provider,
    })
}

/// Kept by the caller until the entire child tree has been reaped.
pub(crate) struct PrivateHome(PathBuf, &'static str);

impl PrivateHome {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    fn configure(&self, cmd: &mut Command) {
        let root = self.path();
        match self.1 {
            "gemini" => {
                cmd.env("HOME", root)
                    .env("USERPROFILE", root)
                    .env("GEMINI_HOME", root.join(".gemini"))
                    .env("ANTIGRAVITY_APP_DATA_DIR", root.join(AGY_DIR))
                    .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
                    .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
                    .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
            }
            "codex" => {
                cmd.env("CODEX_HOME", root);
            }
            "claude" => {
                cmd.env("CLAUDE_CONFIG_DIR", root);
            }
            _ => unreachable!(),
        }
    }
}

impl Drop for PrivateHome {
    fn drop(&mut self) {
        if storage::verify_dir_no_reparse(&self.0).is_ok() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

impl Auth {
    pub(crate) fn configure(&self, cmd: &mut Command) -> io::Result<Option<PrivateHome>> {
        match self {
            Self::ExplicitAgy => Ok(None),
            Self::StandaloneAgy(home) => {
                cmd.env("HOME", home).env("USERPROFILE", home);
                Ok(None)
            }
            Self::T3 { .. } => {
                let guard = self.stage()?;
                guard.configure(cmd);
                Ok(Some(guard))
            }
        }
    }

    fn stage(&self) -> io::Result<PrivateHome> {
        let Self::T3 {
            home,
            source,
            provider,
        } = self
        else {
            return Err(storage::invalid("missing provider profile"));
        };
        let bytes = storage::read_bounded(open_source(source)?, MAX_AUTH_BYTES)?;
        if bytes.is_empty() || (*provider == "codex" && !subscription(&bytes)) {
            return Err(storage::invalid("unavailable provider subscription"));
        }
        let root = home.join(format!(".orbis-cli-{}", storage::nonce()?));
        storage::verify_dir_no_reparse(home)?;
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            let mut builder = builder;
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
            builder
        };
        builder.create(&root)?;
        let guard = PrivateHome(root, provider);
        let root = guard.path();
        let file = source
            .file_name()
            .ok_or_else(|| storage::invalid("missing auth file"))?;
        let target = match *provider {
            "gemini" => {
                let dir = root.join(AGY_DIR);
                storage::ensure_dir_no_reparse(&dir)?;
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
}

pub(crate) fn codex_home(quota: &T3QuotaConfig) -> io::Result<Option<PrivateHome>> {
    discover("codex", quota)
        .map(|auth| auth.stage())
        .transpose()
}

fn subscription(bytes: &[u8]) -> bool {
    let Ok(auth) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    auth["OPENAI_API_KEY"].is_null()
        && (auth["auth_mode"].is_null() || auth["auth_mode"] == "chatgpt")
        && auth["tokens"]["access_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty())
}

pub(crate) fn configure(
    cmd: &mut Command,
    program: &str,
    quota: &T3QuotaConfig,
) -> io::Result<Option<PrivateHome>> {
    match discover(program, quota) {
        Some(auth) => auth.configure(cmd),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests;
