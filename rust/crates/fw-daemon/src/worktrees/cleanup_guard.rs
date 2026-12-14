use super::*;
pub(super) fn conflict() -> WorktreeError {
    WorktreeError::Conflict("worktree activity or ownership uncertain".into())
}
pub(super) fn key(p: &Path) -> Option<PathBuf> {
    let resolved = fw_core::shared_checkout_guard::canonicalize_nearest_ancestor(p).ok()?;
    Some(path_for_git(&resolved))
}

fn claim_key(path: &Path) -> Option<PathBuf> {
    // Slot keys use slash-separated, case-folded paths, including Windows
    // spellings supplied by other clients.
    let raw = path.to_str()?.replace('\\', "/");
    let plain = raw.strip_prefix("//?/").unwrap_or(&raw);
    let unc = plain.strip_prefix("UNC/").filter(|_| plain != raw);
    let path = unc.map_or_else(|| plain.to_owned(), |rest| format!("//{rest}"));
    slots::normalize_conflict_key(key(Path::new(&path))?.to_str()?).map(PathBuf::from)
}

pub(super) fn overlaps(target: &Path, raw: &str) -> bool {
    let Some(a) = claim_key(target) else {
        return true;
    };
    let raw_path = Path::new(raw);
    if raw_path
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return true;
    }
    let Some(b) = claim_key(raw_path) else {
        return true;
    };
    a.starts_with(&b)
        || b.starts_with(&a)
        || target
            .file_name()
            .is_some_and(|id| id.eq_ignore_ascii_case(raw))
}

pub(in crate::worktrees) fn verify_backlink(
    target: &Path,
    admin: &Path,
) -> Result<(), WorktreeError> {
    let bytes = storage::read(&admin.join("gitdir"), MAX_REV_PARSE_PATH_BYTES)?;
    let pointer = std::str::from_utf8(&bytes)
        .map_err(|_| conflict())?
        .trim_end_matches(['\r', '\n']);
    if pointer.is_empty()
        || pointer.contains(['\r', '\n', '\0'])
        || key(&path_for_git(admin).join(pointer)).ok_or_else(conflict)?
            != key(&target.join(".git")).ok_or_else(conflict)?
    {
        return Err(conflict());
    }
    Ok(())
}

pub(in crate::worktrees) fn verify_registration(
    target: &Path,
    admin: &Path,
) -> Result<(), WorktreeError> {
    verify_backlink(target, admin)?;
    let bytes = storage::read(&target.join(".git"), MAX_REV_PARSE_PATH_BYTES)?;
    let pointer = std::str::from_utf8(&bytes)
        .map_err(|_| conflict())?
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("gitdir: ")
        .ok_or_else(conflict)?;
    if pointer.is_empty() || pointer.contains(['\r', '\n', '\0']) {
        return Err(conflict());
    }
    let target_admin = path_for_git(target).join(pointer);
    local(&target_admin)?;
    storage::verify_dir_no_reparse(&target_admin)?;
    if fs::canonicalize(&target_admin).map_err(|_| conflict())? != admin {
        return Err(conflict());
    }
    Ok(())
}
pub(super) fn claimed(dir: &Path, target: &Path) -> bool {
    for file in [slots::INPUT_FILE, slots::OUTPUT_FILE] {
        let p = dir.join(file);
        if matches!(fs::symlink_metadata(&p),Err(e) if e.kind()==io::ErrorKind::NotFound) {
            continue;
        }
        let Some(value) = storage::read(&p, 65536)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        else {
            return true;
        };
        let Some(keys) = value["snapshot"]["active_conflict_keys"].as_array() else {
            return true;
        };
        if keys
            .iter()
            .any(|v| v.as_str().is_none_or(|s| overlaps(target, s)))
        {
            return true;
        }
    }
    false
}
pub(super) fn idle(path: &Path, ttl: Duration, depth: usize, left: &mut usize) -> bool {
    if remaining(ttl).is_err() || depth > MAX_REMOVE_WALK_DEPTH || *left == 0 {
        return false;
    }
    *left -= 1;
    let Ok(m) = fs::symlink_metadata(path) else {
        return false;
    };
    if path.file_name().is_some_and(|n| {
        let n = n.to_string_lossy().to_ascii_lowercase();
        (n == ".git" && (depth > 1 || !m.is_file()))
            || matches!(
                n.as_str(),
                "locked" | ".lock" | ".claim" | ".orbis-claim" | ".orbis-lock"
            )
            || (n.ends_with(".lock") && n != "cargo.lock" && n != "yarn.lock")
            || n.ends_with(".claim")
    }) || storage::is_reparse_or_symlink(&m)
        || m.modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_none_or(|age| age < ttl)
    {
        return false;
    }
    #[cfg(unix)]
    if m.is_dir() {
        let Some(parent) = path.parent() else {
            return false;
        };
        if crate::unix_dir::probe(parent)
            .and_then(|dir| crate::unix_dir::same_mount(&dir, &crate::unix_dir::probe(path)?))
            .is_err()
        {
            return false;
        }
    }
    m.is_file()
        || (m.is_dir()
            && fs::read_dir(path).is_ok_and(|mut entries| {
                entries.all(|e| e.is_ok_and(|e| idle(&e.path(), ttl, depth + 1, left)))
            }))
}

#[cfg(any(windows, test))]
pub(super) fn local_drive(kind: u32) -> bool {
    matches!(kind, 3 | 6)
}
#[cfg(test)]
thread_local! {
    pub(super) static NONLOCAL_VOLUME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
pub(in crate::worktrees) fn local(path: &Path) -> Result<(), WorktreeError> {
    #[cfg(test)]
    if NONLOCAL_VOLUME.get() {
        return Err(conflict());
    }
    #[cfg(windows)]
    if !local_drive(crate::volume::drive_type(path)) {
        return Err(conflict());
    }
    if path_for_git(path)
        .to_string_lossy()
        .replace('\\', "/")
        .starts_with("//")
    {
        return Err(conflict());
    }
    Ok(())
}
