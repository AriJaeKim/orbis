use super::config::load_skill_config;
use crate::{
    storage::invalid,
    web_host_routes::{
        WEB_UI_DIR_ENV, WebHostConfig, has_parent_dir_component, validate_dir_path,
        validate_regular_file_path,
    },
};
use serde_json::Value;
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

/// Key in the skill's `config.json` that holds the Stage-1 web host config.
pub const WEB_HOST_CONFIG_KEY: &str = "daemon_web_host";

/// Switch and validated asset paths for the Stage-1 web host
/// (`daemon_web_host` in `config.json`, e.g.
/// `{"enabled": true, "ui_dir": "...", "index_html_path": "...", "apk_path": "...", "uploads_dir": "..."}`,
/// or `FW_WEB_UI_DIR` env override).
///
/// On unless `enabled` is `false`, so a fresh install with the HTTP API on serves its UI.
/// An `enabled` value that is not a boolean leaves it off. When enabled, all configured paths are validated fail-closed (no `..` traversal, no symlinks or
/// Windows reparse points, and regular-file / directory checks). Explicit
/// `index_html_path` always takes top precedence; when `daemon_web_host` is enabled
/// without an explicit `index_html_path` or `ui_dir`, bundled `web/index.html` is
/// auto-discovered beside the installed executable first, then the skill directory,
/// remaining executable ancestors, or workspace root.
pub const BUNDLED_WEB_UI_DIR: &str = "web";
/// Entry HTML filename for the bundled OSS Orbis web UI (`web/index.html`).
pub const BUNDLED_WEB_UI_INDEX_FILENAME: &str = "index.html";
/// Maximum ancestor directories walked upward from the executable when auto-discovering
/// a bundled `web/index.html` (covers `<install>/web/index.html`, `<install>/bin/fw-daemon`,
/// Cargo workspace binaries at `<repo>/rust/target/<profile>/[deps/]fw-daemon`, and nested
/// Cargo build-dir test binaries at `<repo>/rust/target/<profile>/build/<crate>/<hash>/out/<bin>`).
const MAX_BUNDLED_WEB_UI_EXE_ANCESTOR_DEPTH: usize = 8;
/// Leading exe ancestors (`<install>/bin` and `<install>`) treated as the installed layout and
/// checked before `skill_dir`.
const BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH: usize = 2;
/// Maximum ancestor directories walked upward from the current working directory when
/// auto-discovering a bundled `web/index.html` (covers `<repo>`, `<repo>/rust`,
/// `<repo>/rust/crates`, and `<repo>/rust/crates/<crate>`).
const MAX_BUNDLED_WEB_UI_CWD_ANCESTOR_DEPTH: usize = 4;

fn bundled_web_ui_candidate(root: &Path) -> Option<PathBuf> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let candidate = root
        .join(BUNDLED_WEB_UI_DIR)
        .join(BUNDLED_WEB_UI_INDEX_FILENAME);
    validate_regular_file_path(&candidate).ok()?;
    Some(candidate)
}

/// Auto-discover a bundled `web/index.html`, validating each candidate fail-closed
/// (regular file, no traversal, no symlink/reparse point). Precedence:
///
/// 1. the installed layout beside the executable (`<exe dir>/web` and
///    `<exe dir>/../web`, i.e. `<install>/bin/fw-daemon` with `<install>/web/index.html`),
///    so a staging/dev install serves its own UI rather than one in a shared `skill_dir`;
/// 2. `skill_dir/web/index.html`;
/// 3. the remaining `exe_path` ancestors (Cargo workspace binaries and test binaries);
/// 4. `cwd` ancestors.
pub fn discover_bundled_web_ui_index_from(
    skill_dir: &Path,
    exe_path: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let exe_ancestor_candidate = |skip: usize, take: usize| {
        exe_path.and_then(|exe| {
            exe.ancestors()
                .skip(1 + skip)
                .take(take)
                .find_map(bundled_web_ui_candidate)
        })
    };
    if let Some(found) = exe_ancestor_candidate(0, BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH) {
        return Some(found);
    }
    if let Some(found) = bundled_web_ui_candidate(skill_dir) {
        return Some(found);
    }
    if let Some(found) = exe_ancestor_candidate(
        BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH,
        MAX_BUNDLED_WEB_UI_EXE_ANCESTOR_DEPTH - BUNDLED_WEB_UI_INSTALL_ADJACENT_DEPTH,
    ) {
        return Some(found);
    }
    if let Some(working_dir) = cwd {
        let mut cursor = Some(working_dir);
        for _ in 0..MAX_BUNDLED_WEB_UI_CWD_ANCESTOR_DEPTH {
            let Some(dir) = cursor else {
                break;
            };
            if let Some(found) = bundled_web_ui_candidate(dir) {
                return Some(found);
            }
            cursor = dir.parent();
        }
    }
    None
}

/// Auto-discover a bundled `web/index.html` relative to `skill_dir`, the running
/// executable, or the current working directory.
pub fn discover_bundled_web_ui_index(skill_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let cwd = std::env::current_dir().ok();
    discover_bundled_web_ui_index_from(skill_dir, exe.as_deref(), cwd.as_deref())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebHostRuntimeConfig {
    pub enabled: bool,
    pub index_html_path: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    pub apk_path: Option<PathBuf>,
    pub uploads_dir: Option<PathBuf>,
}

impl WebHostRuntimeConfig {
    fn resolve_path(skill_dir: &Path, key: &str, raw: &Value) -> io::Result<Option<PathBuf>> {
        match raw {
            Value::Null => Ok(None),
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err(invalid(format!(
                        "{WEB_HOST_CONFIG_KEY}.{key} must be a non-empty path string"
                    )));
                }
                let path = PathBuf::from(trimmed);
                if has_parent_dir_component(&path) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{WEB_HOST_CONFIG_KEY}.{key} must not contain '..'"),
                    ));
                }
                if path.is_absolute() {
                    Ok(Some(path))
                } else if !path.has_root()
                    && !matches!(
                        path.components().next(),
                        Some(std::path::Component::Prefix(_))
                    )
                {
                    Ok(Some(skill_dir.join(path)))
                } else {
                    Err(invalid(format!(
                        "{WEB_HOST_CONFIG_KEY}.{key} must be an absolute or skill-relative path"
                    )))
                }
            }
            _ => Err(invalid(format!(
                "{WEB_HOST_CONFIG_KEY}.{key} must be a path string or null"
            ))),
        }
    }

    /// Read `daemon_web_host` from a parsed `config.json`, resolving relative paths
    /// from `skill_dir` and validating all configured paths fail-closed.
    pub fn from_config(config: &Value, skill_dir: &Path) -> io::Result<Self> {
        Self::from_config_with_env(config, skill_dir, None)
    }

    /// Read `daemon_web_host` from a parsed `config.json` with an optional
    /// `FW_WEB_UI_DIR` environment override, resolving relative paths from `skill_dir`
    /// and validating all configured paths fail-closed.
    ///
    /// Explicit `index_html_path` takes top precedence. When `daemon_web_host` is
    /// enabled without an explicit `index_html_path` or `ui_dir`, bundled
    /// `web/index.html` is auto-discovered relative to `skill_dir`, `current_exe`,
    /// or `current_dir`.
    pub fn from_config_with_env(
        config: &Value,
        skill_dir: &Path,
        env_ui_dir: Option<&OsStr>,
    ) -> io::Result<Self> {
        let exe = std::env::current_exe().ok();
        let cwd = std::env::current_dir().ok();
        Self::from_config_with_env_and_roots(
            config,
            skill_dir,
            env_ui_dir,
            exe.as_deref(),
            cwd.as_deref(),
        )
    }

    /// Deterministic counterpart to [`Self::from_config_with_env`] with injectable
    /// executable and working-directory roots for bundled `web/index.html` discovery.
    pub fn from_config_with_env_and_roots(
        config: &Value,
        skill_dir: &Path,
        env_ui_dir: Option<&OsStr>,
        exe_path: Option<&Path>,
        cwd: Option<&Path>,
    ) -> io::Result<Self> {
        let env_ui_dir = match env_ui_dir {
            Some(raw) => {
                let text = raw
                    .to_str()
                    .ok_or_else(|| invalid(format!("{WEB_UI_DIR_ENV} must be valid UTF-8")))?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Self::resolve_path(skill_dir, "ui_dir", &Value::String(trimmed.to_owned()))?
                }
            }
            None => None,
        };
        let section = &config[WEB_HOST_CONFIG_KEY];
        if section["enabled"] == Value::Bool(false) {
            return Ok(Self::default());
        }
        let config_enabled = (section.is_null() || section.is_object())
            && matches!(section["enabled"], Value::Null | Value::Bool(true));
        if !config_enabled && env_ui_dir.is_none() {
            return Ok(Self::default());
        }
        let obj = section.as_object();
        let explicit_index_html_path = match obj.and_then(|m| m.get("index_html_path")) {
            Some(v) if config_enabled => Self::resolve_path(skill_dir, "index_html_path", v)?,
            _ => None,
        };
        let config_ui_dir = match obj.and_then(|m| m.get("ui_dir")) {
            Some(v) if config_enabled => Self::resolve_path(skill_dir, "ui_dir", v)?,
            _ => None,
        };
        let apk_path = match obj.and_then(|m| m.get("apk_path")) {
            Some(v) if config_enabled => Self::resolve_path(skill_dir, "apk_path", v)?,
            _ => None,
        };
        let uploads_dir = match obj.and_then(|m| m.get("uploads_dir")) {
            Some(v) if config_enabled => Self::resolve_path(skill_dir, "uploads_dir", v)?,
            _ => None,
        };
        let ui_dir = env_ui_dir.or(config_ui_dir);
        let index_html_path = explicit_index_html_path.or_else(|| {
            if ui_dir.is_none() {
                discover_bundled_web_ui_index_from(skill_dir, exe_path, cwd)
            } else {
                None
            }
        });
        let cfg = Self {
            enabled: true,
            index_html_path,
            ui_dir,
            apk_path,
            uploads_dir,
        };
        cfg.validate_paths()?;
        Ok(cfg)
    }

    /// Load `daemon_web_host` from `<skill_dir>/config.json`.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        Self::from_config_with_env(
            &load_skill_config(skill_dir),
            skill_dir,
            std::env::var_os(WEB_UI_DIR_ENV).as_deref(),
        )
    }

    /// Fail-closed validation of all configured files and directories.
    pub fn validate_paths(&self) -> io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if let Some(ref path) = self.index_html_path {
            validate_regular_file_path(path).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("{WEB_HOST_CONFIG_KEY}.index_html_path: {e}"),
                )
            })?;
        }
        if let Some(ref path) = self.ui_dir {
            validate_dir_path(path).map_err(|e| {
                io::Error::new(e.kind(), format!("{WEB_HOST_CONFIG_KEY}.ui_dir: {e}"))
            })?;
        }
        if let Some(ref path) = self.apk_path {
            validate_regular_file_path(path).map_err(|e| {
                io::Error::new(e.kind(), format!("{WEB_HOST_CONFIG_KEY}.apk_path: {e}"))
            })?;
        }
        if let Some(ref path) = self.uploads_dir {
            validate_dir_path(path).map_err(|e| {
                io::Error::new(e.kind(), format!("{WEB_HOST_CONFIG_KEY}.uploads_dir: {e}"))
            })?;
        }
        Ok(())
    }

    /// Build a validated [`WebHostConfig`] when enabled, or `Ok(None)` when disabled.
    pub fn build_web_host_config(&self) -> io::Result<Option<WebHostConfig>> {
        if !self.enabled {
            return Ok(None);
        }
        self.validate_paths()?;
        let mut cfg = WebHostConfig::new();
        cfg.bundled_web_ui = self.index_html_path.is_none() && self.ui_dir.is_none();
        if let Some(ref path) = self.index_html_path {
            cfg = cfg.with_web_ui_index_path(path);
        }
        if let Some(ref path) = self.ui_dir {
            cfg = cfg.with_ui_dir(path);
        }
        if let Some(ref path) = self.apk_path {
            cfg = cfg.with_apk_download_path(path);
        }
        if let Some(ref path) = self.uploads_dir {
            cfg = cfg.with_uploads_dir(path);
        }
        Ok(Some(cfg))
    }
}
