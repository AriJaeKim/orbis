//! Private CLI homes shared by daemon instances. A per-home OS lock survives
//! until cleanup and is released by the OS if the daemon crashes.
use super::*;

const PARENT: &str = ".orbis-provider-homes";
const PREFIX: &str = ".orbis-cli-";
const CREDENTIALS: &[&str] = &[
    "auth.json",
    ".credentials.json",
    ".gemini/antigravity-cli/antigravity-oauth-token",
    ".gemini/antigravity-cli/antigravity-oauth-token-unified",
    ".claude.json",
    "settings.json",
    "config.toml",
    ".gemini/config/mcp_config.json",
];

/// Kept by the caller until the entire child tree has been reaped.
pub(crate) struct PrivateHome {
    root: PathBuf,
    provider: &'static str,
    _active: HomeLock,
}

// Keep the lock outside the tree so Windows can remove the entire home
// while it is protected. A failed directory creation also drops this guard.
struct HomeLock {
    path: PathBuf,
    lock: Option<storage::FileLock>,
}

impl HomeLock {
    fn acquire(root: &Path) -> io::Result<Option<Self>> {
        let path = root.with_extension("lock");
        Ok(storage::lock(&path)?.map(|lock| Self {
            path,
            lock: Some(lock),
        }))
    }
}

impl Drop for HomeLock {
    fn drop(&mut self) {
        drop(self.lock.take());
        report(fs::remove_file(&self.path));
    }
}

impl PrivateHome {
    pub(crate) fn path(&self) -> &Path {
        &self.root
    }

    pub(super) fn stage_skills(&self, home: &Path, cwd: Option<&Path>, profile: SkillIndexProfile) -> io::Result<()> {
        if let Some(state) = crate::shared_skills::state_dir(home) {
            crate::shared_skills::stage(home, &state, self.provider, self.path(), cwd, profile)?;
        }
        Ok(())
    }

    pub(super) fn configure(&self, cmd: &mut Command) {
        let root = self.path();
        cmd.env("HOME", root).env("USERPROFILE", root);
        match self.provider {
            "gemini" => {
                cmd.env("GEMINI_HOME", root.join(".gemini"))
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

impl PrivateHome {
    pub(crate) fn create(home: &Path, provider: &'static str) -> io::Result<Self> {
        storage::verify_local_path(home, false)?;
        let parent = home.join(PARENT);
        storage::private_dir(&parent, true)?;
        let root = parent.join(format!("{PREFIX}{}", storage::nonce()?));
        let active =
            HomeLock::acquire(&root)?.ok_or_else(|| storage::invalid("provider home busy"))?;
        storage::private_dir(&root, false)?;
        Ok(Self {
            root,
            provider,
            _active: active,
        })
    }
}

impl Drop for PrivateHome {
    fn drop(&mut self) {
        cleanup(&self.root);
    }
}

fn warn(err: io::Error) {
    eprintln!("provider home cleanup failed ({:?})", err.kind());
}

fn remove_home(root: &Path) -> io::Result<()> {
    storage::verify_dir_no_reparse(root)?;
    // Remove bearer material first, even if a log or session file is locked.
    for name in CREDENTIALS {
        let file = root.join(name);
        if matches!(fs::symlink_metadata(&file), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            continue;
        }
        let parent_ok = !name.contains('/') || storage::verify_parent_no_reparse(&file).is_ok();
        if parent_ok && storage::regular_exists_no_follow(&file).unwrap_or(false) {
            let _ = fs::remove_file(file);
        }
    }
    fs::remove_dir_all(root)
}

fn cleanup(root: &Path) {
    #[cfg(windows)]
    for delay_ms in [25, 50, 100, 200] {
        match remove_home(root) {
            Err(e)
                if storage::is_windows_rename_lock(&e)
                    || e.kind() == io::ErrorKind::DirectoryNotEmpty =>
            {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            result => return report(result),
        }
    }
    report(remove_home(root))
}

fn report(result: io::Result<()>) {
    if let Err(err) = result
        && err.kind() != io::ErrorKind::NotFound
    {
        warn(err);
    }
}

/// Time between sweeps for homes whose run was killed before its own cleanup.
pub(crate) const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// [`sweep_stale`] at once and again `every` after that, off the heartbeat, until dropped.
pub(crate) fn sweep_periodically(
    home: PathBuf,
    every: std::time::Duration,
) -> crate::worker::Worker<()> {
    crate::worker::Worker::spawn("provider-home-sweep", every, move || sweep_stale(&home))
}

pub(crate) fn sweep_stale(home: &Path) {
    let parent = home.join(PARENT);
    let scan = || {
        storage::verify_local_path(&parent, false)?;
        storage::verify_dir_no_reparse(&parent)?;
        fs::read_dir(&parent)
    };
    let entries = match scan() {
        Ok(entries) => entries,
        Err(e) => return report(Err(e)),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                warn(e);
                continue;
            }
        };
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix(PREFIX)) else {
            continue;
        };
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let root = entry.path();
        if let Err(e) = storage::verify_dir_no_reparse(&root) {
            // Its own run may have removed it since the listing.
            report(Err(e));
            continue;
        }
        // Take the lock even if a partial cleanup removed the lock file.
        match HomeLock::acquire(&root) {
            Ok(Some(_exclusive)) => cleanup(&root),
            Ok(None) => (),
            Err(e) => warn(e),
        }
    }
}

// Only copy known non-secret preferences. Trust stays limited to existing
// operator-approved absolute paths, never an arbitrary prompt or upload cwd.
pub(super) fn agy_settings(home: &Path, dir: &Path) -> io::Result<()> {
    use serde_json::{Value, json};
    let source = open_source(&home.join(AGY_DIR).join("settings.json"))
        .and_then(|file| storage::read_bounded(file, MAX_AUTH_BYTES))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_default();
    let trusted: Vec<_> = source["trustedWorkspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|path| Path::new(path).is_absolute() && !path.contains(char::is_control))
        .collect();
    let mut settings = json!({"enableTerminalSandbox":false,"trustedWorkspaces":trusted});
    if let Some(mode @ ("plan" | "accept-edits" | "auto")) = source["agentMode"].as_str() {
        settings["agentMode"] = json!(mode);
    }
    storage::atomic_private_local(&dir.join("settings.json"), settings.to_string().as_bytes())
}

impl AsRef<std::path::Path> for PrivateHome {
    fn as_ref(&self) -> &std::path::Path {
        self.path()
    }
}
