use super::*;
use crate::tokens::{FileIdentity, file_identity};
use crate::worktrees::cleanup::{
    QUARANTINE_PREFIX, QuarantineGuard, verify_backlink, verify_registration,
};

/// Remove a clean linked checkout under the managed root.
pub fn remove_worktree(
    repo_path: &Path, worktree_root: &Path, worktree_id: &str,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options(repo_path, worktree_root, worktree_id, false)
}

/// Allow dirty files only on explicit request, after containment verification.
pub fn remove_worktree_with_options(
    repo_path: &Path, worktree_root: &Path, worktree_id: &str, force: bool,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options_and_timeout(
        repo_path, worktree_root, worktree_id, force, None, DEFAULT_GIT_TIMEOUT,
    )
}

pub(in crate::worktrees) fn remove_worktree_with_options_and_timeout(
    repo_path: &Path, worktree_root: &Path, worktree_id: &str, force: bool,
    bridge_db: Option<&Path>, timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    let canonical_root = crate::worktrees::validation::validate_removal_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;
    with_lifecycle_workspace(&canonical_repo, &candidate, bridge_db, || {
        remove_worktree_locked(&canonical_repo, &canonical_root, &candidate, worktree_id, force, timeout)
    })
}

pub(in crate::worktrees) fn remove_worktree_locked(
    canonical_repo: &Path, canonical_root: &Path, candidate: &Path,
    worktree_id: &str, force: bool, timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_locked_with_admin(
        canonical_repo, canonical_root, candidate, worktree_id, force, timeout, None,
    )
}

pub(in crate::worktrees) fn remove_worktree_locked_with_admin(
    canonical_repo: &Path, canonical_root: &Path, candidate: &Path,
    worktree_id: &str, force: bool, timeout: Duration, known_admin: Option<PathBuf>,
) -> Result<WorktreeRemoval, WorktreeError> {
    let fast_repo = known_admin.is_some() || repo_has_regular_dot_git_dir(canonical_repo);
    if !fast_repo {
        verify_repo_root(canonical_repo, timeout)?;
    }

    let sym_meta = match fs::symlink_metadata(candidate) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(format!("worktree '{worktree_id}' does not exist")));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&sym_meta) {
        return Err(WorktreeError::ForbiddenPath("worktree target is a symlink or reparse point".into()));
    }
    if !sym_meta.is_dir() {
        return Err(WorktreeError::InvalidInput("worktree target is not a directory".into()));
    }
    let identity = if known_admin.is_some() {
        Directory::capture_verified(candidate)?
    } else {
        Directory::capture(candidate)?
    };
    let canonical_target = if known_admin.is_some() { candidate.to_path_buf() } else { fs::canonicalize(candidate)? };
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;
    if canonical_target == canonical_repo {
        return Err(WorktreeError::ForbiddenPath("refusing to remove primary repository".into()));
    }
    let dot_git_meta = match fs::symlink_metadata(canonical_target.join(".git")) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound("target directory is not a linked git worktree".into()));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&dot_git_meta) || !dot_git_meta.is_file() {
        return Err(WorktreeError::ForbiddenPath(
            "target directory does not contain a regular linked-worktree .git file".into(),
        ));
    }

    // Verify the linked worktree registration in `canonical_repo` and resolve its metadata dir.
    let wt_git_dir = match known_admin {
        Some(dir) => dir,
        None if fast_repo => {
            registered_worktree_metadata(canonical_repo, &canonical_target, timeout)?
        }
        None => resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?,
    };

    verify_registration(&canonical_target, &wt_git_dir)?;

    // Refuse fail-closed if ANY nested symlink or NTFS reparse point exists anywhere inside.
    // On forced teardown of huge trees, precheck synchronously up to 16 entries and complete
    // the full reparse walk in the graveyard worker before unlinking any entry.
    if force {
        verify_tree_no_reparse_fast(
            &canonical_target,
            MAX_REMOVE_WALK_ENTRIES,
            MAX_REMOVE_WALK_DEPTH,
            true,
            Some(16),
        )?;
    } else {
        crate::worktrees::validation::verify_tree_no_reparse_bounded(
            &canonical_target,
            MAX_REMOVE_WALK_ENTRIES,
            MAX_REMOVE_WALK_DEPTH,
            false,
        )?;
    }

    if !force {
        check_admin_markers(&wt_git_dir)?;
    }
    if entry_present(&canonical_target.join(".gitmodules"))? {
        return Err(WorktreeError::Conflict("submodule worktree".into()));
    }
    if !force {
        let mut drivers = BTreeSet::new();
        collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
        collect_filter_drivers(
            removal_command(&wt_git_dir, &canonical_target),
            &mut drivers,
            timeout,
        )?;
        check_ignored_untracked(&wt_git_dir, &canonical_target, timeout)?;
        crate::worktrees::git::check_removal_index(
            &wt_git_dir,
            &canonical_target,
            &drivers,
            timeout,
        )?;
        let mut status = removal_command(&wt_git_dir, &canonical_target);
        neutralize_filter_drivers(&mut status, &drivers);
        status.args([
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ]);
        let out = run_git_bounded_with_timeout(
            status,
            MAX_COMMAND_STDOUT_BYTES,
            MAX_STDERR_BYTES,
            timeout,
        )?;
        if !out.status.success() || out.stdout_truncated || !out.stdout.is_empty() {
            return Err(WorktreeError::Conflict(
                "dirty or unreadable worktree".into(),
            ));
        }
        verify_registration(&canonical_target, &wt_git_dir)?;
    }
    release_cargo_target_slot(canonical_root, worktree_id, Some(&canonical_target));
    let (record, guard) = quarantine_pinned(
        canonical_root,
        &canonical_target,
        worktree_id,
        wt_git_dir,
        &identity,
    )?;
    crate::worktrees::cleanup::enqueue_graveyard(canonical_root.to_path_buf(), record, guard);

    Ok(WorktreeRemoval {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        removed: true,
    })
}

#[derive(PartialEq)]
pub(in crate::worktrees) struct Directory {
    identity: FileIdentity,
    modified: std::time::SystemTime,
}

impl Directory {
    #[cfg(test)]
    pub(in crate::worktrees) fn identity(&self) -> FileIdentity {
        self.identity
    }

    pub(in crate::worktrees) fn capture(path: &Path) -> io::Result<Self> {
        verify_dir_no_reparse(path)?;
        Self::capture_verified(path)
    }

    fn capture_verified(path: &Path) -> io::Result<Self> {
        #[cfg(windows)]
        let file = pin_directory(path)?;
        #[cfg(unix)]
        let file = crate::unix_dir::probe(path)?;
        Self::from_handle(&file)
    }

    fn from_handle(file: &fs::File) -> io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            return Err(io::Error::other("unsafe directory"));
        }
        Ok(Self {
            identity: identity_of(file)?,
            modified: meta.modified()?,
        })
    }
}

fn identity_of(file: &fs::File) -> io::Result<FileIdentity> {
    file_identity(file, &file.metadata()?).ok_or_else(|| io::Error::other("missing file ID"))
}

// Hash the relative name, type, file ID and bytes. The record discloses
// neither file names nor file contents. A partial walk can only lose entries.
type Inventory = BTreeSet<String>;
fn fingerprint(
    relative: &Path,
    mut file: &fs::File,
    directory: bool,
) -> Result<String, WorktreeError> {
    use std::io::Read;
    let meta = file.metadata()?;
    let expected_type = if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    if is_reparse_or_symlink(&meta) || !expected_type {
        return Err(io::Error::other("unsafe inventory entry").into());
    }
    let relative = relative.as_os_str().as_encoded_bytes();
    let mut hash = blake3::Hasher::new();
    hash.update(&(relative.len() as u64).to_le_bytes());
    hash.update(relative);
    hash.update(&[u8::from(directory)]);
    let id = identity_of(file)?;
    if !directory {
        let mut buf = [0; 4096];
        let mut left = meta.len();
        while left > 0 {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            let n = left.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n])?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        let after = file.metadata()?;
        if after.len() != meta.len() || after.modified()? != meta.modified()? {
            return Err(io::Error::other("file changed during inventory").into());
        }
    }
    hash.update(&serde_json::to_vec(&id).map_err(io::Error::other)?);
    Ok(hash.finalize().to_hex().to_string())
}

pub(in crate::worktrees) fn inventory(root: &Path) -> Result<Inventory, WorktreeError> {
    inventory_except(root, None)
}

fn inventory_except(root: &Path, skip: Option<&Path>) -> Result<Inventory, WorktreeError> {
    verify_dir_no_reparse(root)?;
    inventory_except_verified(root, skip, false)
}

fn inventory_except_verified(
    root: &Path, skip: Option<&Path>, check_markers: bool,
) -> Result<Inventory, WorktreeError> {
    let mut entries = Inventory::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            let entry = entry?;
            if check_markers
                && depth == 0
                && entry.file_name().to_str().is_some_and(|s| ADMIN_MARKERS.contains(&s))
            {
                return Err(WorktreeError::Conflict(
                    "locked worktree, submodule or Git operation in progress".into(),
                ));
            }
            let path = entry.path();
            if Some(path.as_path()) == skip { continue; }
            let meta = fs::symlink_metadata(&path)?;
            if entries.len() >= MAX_REMOVE_WALK_ENTRIES
                || depth >= MAX_REMOVE_WALK_DEPTH
                || is_reparse_or_symlink(&meta)
                || !(meta.is_file() || meta.is_dir())
            {
                return Err(io::Error::other("unsafe quarantine inventory").into());
            }
            let file = if meta.is_dir() {
                #[cfg(windows)]
                let dir = pin_directory(&path)?;
                #[cfg(unix)]
                let dir = crate::unix_dir::open(
                    &crate::unix_dir::probe(path.parent().unwrap())?,
                    path.file_name().unwrap(),
                )?;
                stack.push((path.clone(), depth + 1));
                dir
            } else {
                open_regular_in_verified_dir(&path)?
            };
            let relative = path.strip_prefix(root).map_err(io::Error::other)?;
            if !entries.insert(fingerprint(relative, &file, meta.is_dir())?) {
                return Err(io::Error::other("duplicate quarantine entry").into());
            }
        }
    }
    Ok(entries)
}

fn open_regular_in_verified_dir(path: &Path) -> io::Result<fs::File> {
    let mut opts = fs::File::options();
    opts.read(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK); }
    #[cfg(windows)]
    { use std::os::windows::fs::OpenOptionsExt; opts.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT); }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unsafe inventory entry"));
    }
    Ok(file)
}

// Keep recovery authority outside the checkout in its own Git registration.
pub(in crate::worktrees) const RECORD: &str = "orbis-quarantine.json";

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(in crate::worktrees) struct Record {
    pub(in crate::worktrees) original: PathBuf,
    pub(in crate::worktrees) hidden: PathBuf,
    pub(in crate::worktrees) admin: PathBuf,
    identity: FileIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contents: Option<Inventory>,
    admin_identity: FileIdentity,
    admin_contents: Inventory,
}

impl Record {
    pub(in crate::worktrees) fn write(
        admin: &Path, original: &Path, hidden: &Path, before: &Directory, contents: Inventory,
    ) -> Result<Self, WorktreeError> {
        Self::write_inner(admin, original, hidden, before, Some(contents))
    }

    pub(in crate::worktrees) fn write_pinned(
        admin: &Path, original: &Path, hidden: &Path, before: &Directory,
    ) -> Result<Self, WorktreeError> {
        Self::write_inner(admin, original, hidden, before, None)
    }

    fn write_inner(
        admin: &Path, original: &Path, hidden: &Path, before: &Directory, contents: Option<Inventory>,
    ) -> Result<Self, WorktreeError> {
        let pinned = contents.is_none();
        if !pinned {
            check_admin_markers(admin)?;
        }
        let admin_identity = if pinned {
            Directory::capture_verified(admin)?.identity
        } else {
            Directory::capture(admin)?.identity
        };
        let record = Self {
            original: original.into(),
            hidden: hidden.into(),
            admin: admin.into(),
            identity: before.identity,
            contents,
            admin_identity,
            // Admin metadata stays full-BLAKE3 verified; check paused-op markers in the same pass.
            admin_contents: inventory_except_verified(admin, Some(&admin.join(RECORD)), pinned)?,
        };
        let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        if pinned {
            crate::worktrees::cleanup::write_record_fast_verified(&admin.join(RECORD), &bytes)?;
        } else {
            crate::storage::atomic(&admin.join(RECORD), &bytes, None)?;
        }
        Ok(record)
    }

    pub(in crate::worktrees) fn is_graveyard(&self) -> bool {
        self.contents.is_none()
    }

    pub(in crate::worktrees) fn preflight(&self) -> Result<bool, WorktreeError> {
        self.verify_admin()?;
        if !entry_present(&self.hidden)? {
            return Ok(false);
        }
        let _pin = self.pin_hidden()?;
        if let Some(contents) = &self.contents
            && !inventory(&self.hidden)?.is_subset(contents)
        {
            return Err(WorktreeError::Conflict(
                "quarantine contents changed".into(),
            ));
        }
        Ok(true)
    }

    fn verify_admin(&self) -> Result<Inventory, WorktreeError> {
        let id = self
            .original
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| io::Error::other("missing worktree ID"))?;
        verify_worktree_absent(&self.original, id)?;
        verify_dir_no_reparse(&self.admin)?;
        check_admin_markers(&self.admin)?;
        verify_backlink(&self.original, &self.admin)?;
        // The record cannot include its own fingerprint. Bind the verified
        // record to this walk and require every other entry to match the saved set.
        let (file, _) =
            crate::storage::regular(&self.admin.join(RECORD), fs::File::options().read(true))?;
        let mut expected = self.admin_contents.clone();
        expected.insert(fingerprint(Path::new(RECORD), &file, false)?);
        if Directory::capture(&self.admin)?.identity != self.admin_identity
            || Record::read(&self.admin)? != *self
            || inventory(&self.admin)? != expected
        {
            return Err(WorktreeError::Conflict(
                "quarantine registration changed".into(),
            ));
        }
        Ok(expected)
    }

    pub(in crate::worktrees) fn pin_hidden(&self) -> io::Result<fs::File> {
        verify_dir_no_reparse(&self.hidden)?;
        #[cfg(windows)]
        let file = pin_directory(&self.hidden)?;
        #[cfg(unix)]
        let file = crate::unix_dir::probe(&self.hidden)?;
        if !file.metadata()?.is_dir() || identity_of(&file)? != self.identity {
            return Err(io::Error::other("directory replaced"));
        }
        Ok(file)
    }
    pub(in crate::worktrees) fn read(admin: &Path) -> io::Result<Self> {
        let bytes = crate::storage::read(
            &admin.join(RECORD),
            65536 + 2 * MAX_REMOVE_WALK_ENTRIES * 67,
        )?;
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }
}

#[cfg(test)]
thread_local! {
    pub(in crate::worktrees) static SWAP_AT_RENAME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn attempt_swap(target: &Path) {
    if let Some(away) = SWAP_AT_RENAME.take() {
        let moved = fs::rename(target, away);
        #[cfg(windows)]
        assert!(
            moved.is_err(),
            "the Windows handle must deny a competing rename"
        );
        #[cfg(unix)]
        {
            moved.unwrap();
            fs::create_dir(target).unwrap();
            fs::write(target.join("keep"), "replacement").unwrap();
        }
    }
}

/// Orphans may only be unlinked empty. Never recurse through an untrusted name.
pub(in crate::worktrees) fn quarantine(
    root: &Path, target: &Path, id: &str, registered: Option<(PathBuf, Inventory)>,
    before: &Directory,
) -> Result<Option<(Record, QuarantineGuard)>, WorktreeError> {
    quarantine_inner(root, target, id, registered.map(|(a, inv)| (a, Some(inv))), before)
}

fn quarantine_pinned(
    root: &Path, target: &Path, id: &str, admin: PathBuf, before: &Directory,
) -> Result<(Record, QuarantineGuard), WorktreeError> {
    quarantine_inner(root, target, id, Some((admin, None)), before)?
        .ok_or_else(|| io::Error::other("missing quarantine").into())
}

fn quarantine_inner(
    root: &Path,
    target: &Path,
    id: &str,
    registered: Option<(PathBuf, Option<Inventory>)>,
    before: &Directory,
) -> Result<Option<(Record, QuarantineGuard)>, WorktreeError> {
    verify_direct_child(root, target, id)?;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("randomness unavailable"))?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    let name = format!(
        "{QUARANTINE_PREFIX}{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    let hidden = root.join(name);
    let pinned_fast = matches!(&registered, Some((_, None)));
    if !pinned_fast {
        verify_dir_no_reparse(target)?;
    }
    #[cfg(windows)]
    let _root_pin = pin_directory(root)?;
    #[cfg(windows)]
    let pinned = directory_handle(target, true)?;
    #[cfg(unix)]
    let parent = crate::unix_dir::open_root(root)?;
    #[cfg(unix)]
    let pinned = crate::unix_dir::open(&parent, OsStr::new(id))?;
    if &Directory::from_handle(&pinned)? != before {
        return Err(io::Error::other("target changed").into());
    }
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    let Some((admin, contents)) = registered else {
        #[cfg(unix)]
        crate::unix_dir::unlink(&parent, OsStr::new(id), &pinned)?;
        #[cfg(windows)]
        crate::volume::mark_for_deletion(&pinned)?;
        return Ok(None);
    };
    let guard = if pinned_fast {
        QuarantineGuard::acquire_canonical(&hidden)
    } else {
        QuarantineGuard::acquire(&hidden)
    }
    .ok_or_else(|| WorktreeError::Conflict("quarantine in flight".into()))?;
    let record = match contents {
        Some(inv) => Record::write(&admin, target, &hidden, before, inv)?,
        None => Record::write_pinned(&admin, target, &hidden, before)?,
    };
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    #[cfg(all(test, windows))]
    attempt_swap(target);
    #[cfg(windows)]
    crate::volume::rename_directory(&pinned, &hidden)?;
    #[cfg(unix)]
    {
        use crate::unix_dir::{open, rename_exclusive};
        let source = OsStr::new(id);
        let dest = hidden.file_name().unwrap();
        // POSIX rename takes names. Keep the parent and inspected inode open,
        // check on both sides, and never overwrite another occupant on rollback.
        if &Directory::from_handle(&open(&parent, source)?)? != before {
            return Err(io::Error::other("target changed before rename").into());
        }
        #[cfg(test)]
        attempt_swap(target);
        rename_exclusive(&parent, source, dest)?;
        if !open(&parent, dest)
            .and_then(|f| identity_of(&f))
            .is_ok_and(|id| id == before.identity)
        {
            rename_exclusive(&parent, dest, source)?;
            return Err(io::Error::other("target changed during rename").into());
        }
    }
    Ok(Some((record, guard)))
}

pub(in crate::worktrees) fn resume_quarantine(
    root: &Path,
    record: &Record,
) -> Result<(), WorktreeError> {
    #[cfg(windows)]
    let _root_pin = pin_directory(root)?;
    // Never pass the original checkout path to a recursive Git command: it can be reused.
    let admin = &record.admin;
    let registrations = admin
        .parent()
        .ok_or_else(|| io::Error::other("missing registry"))?;
    verify_dir_no_reparse(registrations)?;
    #[cfg(windows)]
    let _registry_pin = pin_directory(registrations)?;
    if record.preflight()? {
        if record.contents.is_none() {
            verify_tree_no_reparse_fast(
                &record.hidden,
                MAX_REMOVE_WALK_ENTRIES,
                MAX_REMOVE_WALK_DEPTH,
                true,
                None,
            )?;
        }
        remove_tree(root, &record.hidden, record.identity, record.contents.as_ref())?;
    }
    if entry_present(&record.hidden)? {
        return Err(WorktreeError::Conflict("quarantine still present".into()));
    }
    let metadata = record.verify_admin()?;
    remove_tree(registrations, admin, record.admin_identity, Some(&metadata))
}

fn verify_entry(
    contents: Option<&Inventory>, relative: &Path, file: &fs::File, directory: bool,
) -> Result<(), WorktreeError> {
    if let Some(contents) = contents {
        if !contents.contains(&fingerprint(relative, file, directory)?) {
            return Err(WorktreeError::Conflict("quarantine entry changed".into()));
        }
    } else {
        // Handle-pinned FileIdentity check (zero file content reads).
        let meta = file.metadata()?;
        let expected_type = if directory { meta.is_dir() } else { meta.is_file() };
        if is_reparse_or_symlink(&meta) || !expected_type {
            return Err(WorktreeError::ForbiddenPath("unsafe quarantine entry".into()));
        }
        let _id = identity_of(file)?;
    }
    Ok(())
}

#[cfg(windows)]
pub(in crate::worktrees) fn remove_tree(
    _root: &Path, target: &Path, identity: FileIdentity, contents: Option<&Inventory>,
) -> Result<(), WorktreeError> {
    let mut pins = Vec::new();
    let mut stack = vec![(target.to_path_buf(), false, 0)];
    let mut left = MAX_REMOVE_WALK_ENTRIES;
    while let Some((path, visited, depth)) = stack.pop() {
        crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
        verify_dir_no_reparse(path.parent().unwrap())?;
        let m = fs::symlink_metadata(&path)?;
        if is_reparse_or_symlink(&m) || depth > MAX_REMOVE_WALK_DEPTH {
            return Err(WorktreeError::ForbiddenPath("unsafe quarantine entry".into()));
        }
        if depth == 0 && !m.is_dir() { return Err(io::Error::other("directory replaced").into()); }
        let relative = path.strip_prefix(target).map_err(io::Error::other)?;
        if m.is_file() && !visited {
            remove_regular_file(&path, relative, contents)?
        } else if !m.is_dir() {
            return Err(io::Error::other("unexpected quarantine entry").into());
        } else if visited {
            let pinned = pins.pop().ok_or_else(|| io::Error::other("missing directory handle"))?;
            crate::volume::mark_for_deletion(&pinned)?;
        } else {
            let pinned = directory_handle(&path, true)?;
            if depth > 0 {
                verify_entry(contents, relative, &pinned, true)?;
            } else if identity_of(&pinned)? != identity {
                return Err(io::Error::other("directory replaced").into());
            }
            pins.push(pinned);
            let entries = fs::read_dir(&path)?;
            stack.push((path, true, depth));
            for e in entries {
                crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
                left = left.checked_sub(1).ok_or_else(|| io::Error::other("walk limit"))?;
                stack.push((e?.path(), false, depth + 1));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn remove_regular_file(
    path: &Path, relative: &Path, contents: Option<&Inventory>,
) -> Result<(), WorktreeError> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_WRITE_ATTRIBUTES,
    };
    let mut options = fs::File::options();
    let access = DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES
        | if contents.is_some() { FILE_READ_DATA } else { 0 };
    options.access_mode(access).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    // regular sets FILE_FLAG_OPEN_REPARSE_POINT and validates the open handle.
    let (file, meta) = crate::storage::regular(path, &mut options)?;
    verify_entry(contents, relative, &file, false)?;
    match crate::volume::mark_for_deletion(&file) {
        Ok(()) => Ok(()),
        Err(err) if meta.permissions().readonly() => {
            let mut perms = meta.permissions();
            #[expect(clippy::permissions_set_readonly_false, reason = "Windows attributes only")]
            perms.set_readonly(false);
            file.set_permissions(perms)?;
            Ok(crate::volume::mark_for_deletion(&file).map_err(|_| err)?)
        }
        Err(err) => Err(err.into()),
    }
}

// Keep ancestors open without FILE_SHARE_DELETE until their children are gone.
#[cfg(windows)]
fn pin_directory(path: &Path) -> io::Result<fs::File> {
    directory_handle(path, false)
}

#[cfg(windows)]
fn directory_handle(path: &Path, delete: bool) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | if delete { DELETE } else { 0 })
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_dir() || is_reparse_or_symlink(&m) {
        return Err(io::Error::other("unsafe directory"));
    }
    Ok(file)
}

#[cfg(unix)]
pub(in crate::worktrees) fn remove_tree(
    root: &Path,
    target: &Path,
    identity: FileIdentity,
    contents: Option<&Inventory>,
) -> Result<(), WorktreeError> {
    use crate::unix_dir::{entries, open, open_regular, open_root, unlink};
    fn walk(
        dir: &fs::File,
        relative: &Path,
        depth: usize,
        left: &mut usize,
        contents: Option<&Inventory>,
    ) -> Result<(), WorktreeError> {
        let children = entries(dir, || -> Result<(), WorktreeError> {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            if depth >= MAX_REMOVE_WALK_DEPTH || *left == 0 {
                return Err(io::Error::other("walk limit").into());
            }
            *left -= 1;
            Ok(())
        })?;
        for (name, is_dir) in children {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            let child = name.as_os_str();
            let next = relative.join(child);
            let pinned = if is_dir {
                open(dir, child)?
            } else {
                open_regular(dir, child)?
            };
            verify_entry(contents, &next, &pinned, is_dir)?;
            if is_dir {
                walk(&pinned, &next, depth + 1, left, contents)?;
            }
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            unlink(dir, child, &pinned)?;
        }
        Ok(())
    }
    let parent = open_root(root)?;
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::other("missing child"))?;
    let dir = open(&parent, name)?;
    if identity_of(&dir)? != identity {
        return Err(io::Error::other("directory replaced").into());
    }
    walk(
        &dir,
        Path::new(""),
        0,
        &mut { MAX_REMOVE_WALK_ENTRIES },
        contents,
    )?;
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    Ok(unlink(&parent, name, &dir)?)
}
