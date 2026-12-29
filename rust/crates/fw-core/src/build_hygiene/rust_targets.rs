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

fn clean(
    path: &Path,
    relative: &str,
    age: u64,
    stopped: &impl Fn() -> bool,
    report: &mut BuildHygieneReport,
) -> io::Result<()> {
    let target = path.join(relative);
    match checked(&target) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if meta.is_dir() => (),
        _ => return Err(reject("redirect or invalid target")),
    }
    if !checked(&target.with_file_name("Cargo.toml"))?.is_file() {
        return Err(reject("missing Cargo manifest"));
    }
    let inventory = inspect(&target, age, true)?;
    if !inventory.cargo {
        return Err(reject("unrecognized Cargo output"));
    }
    worktrees::untracked_target(path, relative)?;
    if !report.dry_run {
        checked(&target)?;
        if stopped() {
            return Err(reject("stopped"));
        }
        // Retire under a random sibling name so new builds use a fresh directory.
        // Windows refuses to rename a tree containing open handles, including
        // our own probes. An intervening Cargo handle also vetoes the rename.
        #[cfg(windows)]
        drop(inventory.locks);
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| reject("randomness unavailable"))?;
        let retired = target.with_file_name(format!(
            ".orbis-retiring-{:032x}",
            u128::from_le_bytes(nonce)
        ));
        fs::rename(&target, &retired)?;
        #[cfg(windows)]
        {
            match inspect(&retired, age, true) {
                Ok(second) if second.cargo && second.bytes == inventory.bytes && !stopped() => (),
                _ => {
                    // Windows does not replace an existing destination directory.
                    fs::rename(&retired, &target)?;
                    return Err(reject("target changed during retirement"));
                }
            }
        }
        fs::remove_dir_all(retired)?;
    }
    report.record(&target, inventory.bytes, true);
    Ok(())
}

pub(super) fn clean_old_rust_targets(
    path: &Path,
    age: u64,
    stopped: &impl Fn() -> bool,
    report: &mut BuildHygieneReport,
) {
    for relative in ["rust/target", "desktop/src-tauri/target"] {
        if let Err(error) = clean(path, relative, age, stopped, report) {
            report.skip(&path.join(relative), error);
        }
    }
}
