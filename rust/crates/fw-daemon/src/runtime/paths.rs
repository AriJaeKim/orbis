use crate::storage::{regular_exists_no_follow, verify_parent_no_reparse};
use std::path::{Path, PathBuf};

pub(crate) fn default_runtime_fw_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".fleet-watch"))
}

pub(crate) fn default_skills_dirs_from_home(home: Option<&Path>, skill_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home_dir) = home.filter(|p| !p.as_os_str().is_empty()) {
        dirs.push(home_dir.join("Documents").join(".agents").join("skills"));
        dirs.push(home_dir.join(".agents").join("skills"));
    }
    if !skill_dir.as_os_str().is_empty() {
        let local_skills = skill_dir.join(".agents").join("skills");
        if !dirs.contains(&local_skills) {
            dirs.push(local_skills);
        }
    }
    if let Some(home) = home.filter(|p| !p.as_os_str().is_empty()) {
        for relative in [
            ".claude/skills",
            ".codex/skills",
            ".gemini/skills",
            ".gemini/config/skills",
        ] {
            dirs.push(home.join(relative));
        }
    }
    dirs
}

pub(super) fn default_skills_dirs(skill_dir: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    default_skills_dirs_from_home(home.as_deref(), skill_dir)
}

pub(crate) fn detect_local_rag_index(
    fw_dir: Option<&Path>,
    daemon_dir: &Path,
    skill_dir: &Path,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for db_name in ["symbols.sqlite3", "docs.sqlite3"] {
        if let Some(fdir) = fw_dir {
            candidates.push(fdir.join("index").join(db_name));
        }
        candidates.push(daemon_dir.join("index").join(db_name));
        candidates.push(skill_dir.join("index").join(db_name));
    }
    candidates.into_iter().find(|path| {
        verify_parent_no_reparse(path).is_ok()
            && match regular_exists_no_follow(path) {
                Ok(true) => true,
                Ok(false) => crate::store_quarantine::has_snapshot(path).unwrap_or(false),
                Err(_) => false,
            }
    })
}
