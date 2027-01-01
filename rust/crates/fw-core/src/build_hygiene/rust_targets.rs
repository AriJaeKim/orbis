use super::*;

pub(super) fn claim(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.read(true).write(true).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !config::plain(&meta) {
        return Err(reject("invalid Cargo lock"));
    }
    file.try_lock().map_err(|_| reject("active Cargo lock"))?;
    Ok(file)
}

#[cfg(windows)]
pub(super) fn probe_image(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_DATA,
    };
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("dll"))
    {
        // DELETE alone can succeed for a mapped image. Opening for write
        // also checks the image section, without modifying the file.
        fs::OpenOptions::new()
            .access_mode(DELETE | FILE_WRITE_DATA)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|_| reject("in-use or inaccessible executable"))?;
    }
    Ok(())
}

fn retired(name: &str) -> bool {
    name.strip_prefix(".orbis-retiring-")
        .is_some_and(|token| token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn clean(
    path: &Path,
    target: &Path,
    age: u64,
    excluded_dirs: &[String],
    budget: &Budget<'_>,
    report: &mut BuildHygieneReport,
) -> io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| reject("missing target parent"))?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| reject("invalid target"))?;
    checked(target, excluded_dirs)?;
    if !checked(&parent.join("Cargo.toml"), excluded_dirs)?.is_file() {
        return Err(reject("missing Cargo manifest"));
    }
    let dir = crate::storage::open_verified_dir(parent)?;
    let original = dir.open_subdir(name)?;
    let id = original.dir_id()?;
    let _pin = dir.pin_subdir(name, &original)?;
    let inventory = inspect(target, age, true, excluded_dirs, budget)?;
    let retry = retired(name);
    let empty_retired = retry
        && inventory.cargo_marker.is_none()
        && !inventory.entries.is_empty()
        && inventory.entries.iter().all(|(_, is_dir)| *is_dir);
    // A retirement name alone cannot establish ownership after an interruption,
    // except for an empty directory shell left after final Cargo marker removal.
    if inventory.cargo_marker.is_none() && !empty_retired {
        return Err(reject("unrecognized Cargo output"));
    }
    worktrees::untracked_target(path, target, excluded_dirs, budget)?;
    if report.dry_run {
        report.record(target, inventory.bytes, true);
        return Ok(());
    }
    let destination = if retry {
        target.to_owned()
    } else {
        sibling(target, "retiring")?
    };
    let leaf = destination
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| reject("invalid retirement name"))?;
    let rename = |from: &str, to: &str| {
        #[cfg(unix)]
        return dir.rename_exclusive(from, to);
        #[cfg(windows)]
        fs::rename(parent.join(from), parent.join(to))
    };
    dir.verify_subdir(name, &original)?;
    budget.check()?;
    // Reserve both the second traversal and deletion before moving anything.
    // Skip an oversized target without zeroing the shared budget so smaller
    // targets and worktrees later in the sweep can still make progress.
    if budget.left.get() <= inventory.entries.len().saturating_mul(2) {
        return Err(reject("target exceeds remaining sweep budget"));
    }
    let count = inventory.entries.len();
    drop(inventory.entries);
    // Keep the share-delete pin across rename. On Windows the ordinary
    // directory handle and open children can veto the rename.
    drop(original);
    #[cfg(windows)]
    drop(inventory.locks);
    if !retry {
        rename(name, leaf)?;
    }
    #[cfg(not(windows))]
    drop(inventory.locks);
    let recheck = || -> io::Result<Inventory> {
        budget.check()?;
        let current = dir.open_subdir(leaf)?;
        if current.dir_id()? != id {
            return Err(reject("retired directory replaced"));
        }
        // Reacquire all Cargo locks, including any created during retirement.
        let second = inspect(&destination, age, true, excluded_dirs, budget)?;
        let valid_state = if empty_retired {
            second.cargo_marker.is_none() && second.entries.iter().all(|(_, is_dir)| *is_dir)
        } else {
            second.cargo_marker.is_some()
        };
        if second.entries.len() != count || second.bytes != inventory.bytes || !valid_state {
            return Err(reject("target changed during retirement"));
        }
        worktrees::untracked_target(path, &destination, excluded_dirs, budget)?;
        dir.verify_subdir(leaf, &current)?;
        drop(current);
        budget.charge(second.entries.len())?;
        budget.check()?;
        if crate::storage::open_verified_dir(&destination)?.dir_id()? != id {
            return Err(reject("changed or stopped"));
        }
        Ok(second)
    };
    let locked = match recheck() {
        Ok(locked) => locked,
        Err(e) if retry => return Err(e),
        Err(e) => {
            // Never overwrite a new target or move an unverified replacement.
            if crate::storage::open_verified_dir(&destination)
                .and_then(|d| d.dir_id())
                .ok()
                == Some(id)
                && rename(leaf, name).is_ok()
            {
                return Err(e);
            }
            report.partial(&destination, e);
            return Ok(());
        }
    };
    // Delete only inventoried leaves, children first. A late directory or
    // redirect cannot cause an unbounded recursive walk into new contents.
    let remove = || -> io::Result<()> {
        let retired = dir.open_subdir(leaf)?;
        if retired.dir_id()? != id {
            return Err(reject("retired directory replaced"));
        }
        // Keep one proven marker and its ancestors until every other entry
        // is gone. Empty retirement shells contain only subdirectories.
        let marker = if empty_retired {
            None
        } else {
            Some(
                locked
                    .cargo_marker
                    .as_ref()
                    .ok_or_else(|| reject("missing Cargo marker"))?,
            )
        };
        let remove_entry = |(item, is_dir): &(PathBuf, bool)| -> io::Result<()> {
            let _parent = crate::storage::VerifiedDir::strict(item.parent().unwrap())?;
            let meta = fs::symlink_metadata(item)?;
            check_entry(item, &meta, excluded_dirs)?;
            if *is_dir {
                fs::remove_dir(item)?;
            } else {
                fs::remove_file(item)?;
            }
            Ok(())
        };
        let mut last = Vec::new();
        for (i, entry) in locked.entries.iter().skip(1).rev().enumerate() {
            if i % 128 == 0 || budget.exhausted() {
                budget.check()?;
            }
            if marker.is_some_and(|m| m.starts_with(&entry.0)) {
                last.push(entry);
            } else {
                remove_entry(entry)?;
            }
        }
        budget.check()?;
        dir.verify_subdir(leaf, &retired)?;
        for entry in last {
            remove_entry(entry)?;
        }
        dir.verify_subdir(leaf, &retired)?;
        drop(retired);
        fs::remove_dir(&destination)
    };
    match remove() {
        Ok(()) => report.record(target, inventory.bytes, true),
        Err(e) => report.partial(&destination, e),
    }
    Ok(())
}

pub(super) fn clean_old_rust_targets(
    path: &Path,
    age: u64,
    excluded_dirs: &[String],
    budget: &Budget<'_>,
    report: &mut BuildHygieneReport,
) {
    for relative in ["rust", "desktop/src-tauri"] {
        if budget.exhausted() {
            break;
        }
        let parent = path.join(relative);
        let entries = match checked(&parent, excluded_dirs).and_then(|_| fs::read_dir(&parent)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                report.skip(&parent, e);
                continue;
            }
            Ok(entries) => entries,
        };
        // Snapshot before renaming so a failed retirement is retried only on
        // the next sweep. Refuse to operate on an incomplete enumeration.
        let candidates = entries
            .map(|entry| budget.charge(1).and(entry))
            .filter_map(|entry| match entry {
                Ok(entry)
                    if entry
                        .file_name()
                        .to_str()
                        .is_some_and(|s| s == "target" || retired(s)) =>
                {
                    Some(Ok(entry.path()))
                }
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            })
            .collect::<io::Result<Vec<_>>>();
        match candidates {
            Ok(items) => {
                for target in items {
                    if budget.exhausted() {
                        break;
                    }
                    if let Err(e) = clean(path, &target, age, excluded_dirs, budget, report) {
                        report.skip(&target, e);
                    }
                }
            }
            Err(e) => report.skip(&parent, e),
        }
    }
}
