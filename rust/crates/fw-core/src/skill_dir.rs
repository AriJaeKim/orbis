//! One shared default Fleet Watch skill directory for every binary.
//!
//! `fw-daemon`, `fleet-watch` and `fw-mcp` all resolve their default data folder here, so
//! a fresh install reads and writes the same place no matter which one starts first.
//! Explicit `--skill-dir` / `--state-dir` flags always win over this default.
//!
//! Order: `FW_SKILL_DIR`, then `FLEET_WATCH_SKILL_DIR` (first non-blank value), then
//! `<CLAUDE_CONFIG_DIR or ~/.claude>/skills/usage-ledger`. A pre-existing legacy
//! `~/.fleet-watch` folder is kept only while the canonical folder does not exist yet.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Environment variables that name the skill directory, highest priority first.
pub const SKILL_DIR_ENV_VARS: [&str; 2] = ["FW_SKILL_DIR", "FLEET_WATCH_SKILL_DIR"];
/// Overrides the `~/.claude` configuration root (same variable the Claude CLI honors).
pub const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
/// Home-directory variable on this platform.
pub const HOME_ENV: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
/// Skill folder below the Claude configuration root (`skills/usage-ledger`).
pub const SKILL_SUBDIR: [&str; 2] = ["skills", "usage-ledger"];
/// Folder name, below the skill directory, where `fw-daemon` keeps its state.
pub const DAEMON_STATE_SUBDIR: &str = "daemon";
/// Folder name, below the home directory, used by older `fleet-watch` releases.
pub const LEGACY_HOME_SUBDIR: &str = ".fleet-watch";

/// The skill directory named by `FW_SKILL_DIR` / `FLEET_WATCH_SKILL_DIR`, if any.
pub fn skill_dir_from_env() -> Option<PathBuf> {
    skill_dir_from(|name| std::env::var_os(name))
}

/// The default skill directory: environment override, else the canonical folder.
/// `None` only when neither an override nor a home directory is available.
pub fn default_skill_dir() -> Option<PathBuf> {
    resolve_default_skill_dir(|name| std::env::var_os(name), Path::is_dir)
}

/// The default `fw-daemon` state directory, `<default skill dir>/daemon`.
pub fn default_daemon_state_dir() -> Option<PathBuf> {
    default_skill_dir().map(|dir| dir.join(DAEMON_STATE_SUBDIR))
}

/// Pure form of [`skill_dir_from_env`] with an injected environment lookup.
pub fn skill_dir_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    SKILL_DIR_ENV_VARS.iter().find_map(|name| {
        let value = lookup(name)?;
        let text = value.to_str()?.trim();
        (!text.is_empty()).then(|| PathBuf::from(text))
    })
}

/// Pure form of [`default_skill_dir`] with injected environment and directory probes.
pub fn resolve_default_skill_dir(
    lookup: impl Fn(&str) -> Option<OsString>,
    is_dir: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(dir) = skill_dir_from(&lookup) {
        return Some(dir);
    }
    let home = lookup(HOME_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    let config_root = lookup(CLAUDE_CONFIG_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".claude")))?;
    let canonical = SKILL_SUBDIR.iter().fold(config_root, |dir, part| dir.join(part));
    if !is_dir(&canonical)
        && let Some(legacy) = home.map(|h| h.join(LEGACY_HOME_SUBDIR))
        && is_dir(&legacy)
    {
        return Some(legacy);
    }
    Some(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn fw_skill_dir_beats_fleet_watch_skill_dir_and_blank_values_are_skipped() {
        let both = env(&[("FW_SKILL_DIR", " /a "), ("FLEET_WATCH_SKILL_DIR", "/b")]);
        assert_eq!(skill_dir_from(both), Some(PathBuf::from("/a")));
        let blank_first = env(&[("FW_SKILL_DIR", "   "), ("FLEET_WATCH_SKILL_DIR", "/b")]);
        assert_eq!(skill_dir_from(blank_first), Some(PathBuf::from("/b")));
        assert_eq!(skill_dir_from(env(&[])), None);
    }

    #[test]
    fn env_override_wins_without_probing_the_filesystem() {
        let got = resolve_default_skill_dir(env(&[("FW_SKILL_DIR", "/x")]), |_| {
            unreachable!("override must not probe")
        });
        assert_eq!(got, Some(PathBuf::from("/x")));
    }

    #[test]
    fn default_is_claude_skills_usage_ledger_under_home_or_config_dir() {
        let canonical = |root: &str| Path::new(root).join("skills").join("usage-ledger");
        let home = resolve_default_skill_dir(env(&[(HOME_ENV, "/h")]), |_| false);
        assert_eq!(home, Some(canonical("/h/.claude")));
        let cfg = resolve_default_skill_dir(
            env(&[(HOME_ENV, "/h"), (CLAUDE_CONFIG_DIR_ENV, "/cfg")]),
            |_| false,
        );
        assert_eq!(cfg, Some(canonical("/cfg")));
        assert_eq!(resolve_default_skill_dir(env(&[]), |_| false), None);
    }

    #[test]
    fn legacy_home_folder_is_used_only_while_the_canonical_one_is_absent() {
        let legacy = Path::new("/h").join(LEGACY_HOME_SUBDIR);
        let canonical = Path::new("/h/.claude").join("skills").join("usage-ledger");
        let only_legacy =
            resolve_default_skill_dir(env(&[(HOME_ENV, "/h")]), |p| p == legacy.as_path());
        assert_eq!(only_legacy, Some(legacy.clone()));
        let both = resolve_default_skill_dir(env(&[(HOME_ENV, "/h")]), |_| true);
        assert_eq!(both, Some(canonical));
    }
}
