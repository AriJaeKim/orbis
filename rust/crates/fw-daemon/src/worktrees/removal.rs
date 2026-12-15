use super::*;
use crate::tokens::{FileIdentity, file_identity};
use crate::worktrees::cleanup::{verify_backlink, verify_registration};

/// Remove a clean linked checkout under the managed root.
pub fn remove_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options(repo_path, worktree_root, worktree_id, false)
}

/// Allow dirty files only on explicit request, after containment verification.
pub fn remove_worktree_with_options(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options_and_timeout(
        repo_path,
        worktree_root,
        worktree_id,
        force,
        None,
        DEFAULT_GIT_TIMEOUT,
    )
}

pub(in crate::worktrees) fn remove_worktree_with_options_and_timeout(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
    bridge_db: Option<&Path>,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    let canonical_root = crate::worktrees::validation::validate_removal_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;

    with_lifecycle_workspace(&canonical_repo, &candidate, bridge_db, || {
        remove_worktree_locked(
            &canonical_repo,
            &canonical_root,
            &candidate,
            worktree_id,
            force,
            timeout,
        )
    })
}

pub(in crate::worktrees) fn remove_worktree_locked(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    force: bool,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    verify_repo_root(canonical_repo, timeout)?;

    let sym_meta = match fs::symlink_metadata(candidate) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(format!(
                "worktree '{worktree_id}' does not exist"
            )));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&sym_meta) {
        return Err(WorktreeError::ForbiddenPath(
            "worktree target is a symlink or reparse point".into(),
        ));
    }
    if !sym_meta.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "worktree target is not a directory".into(),
        ));
    }

    let identity = Directory::capture(candidate)?;
    let canonical_target = fs::canonicalize(candidate)?;
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;
    if canonical_target == canonical_repo {
        return Err(WorktreeError::ForbiddenPath(
            "refusing to remove primary repository".into(),
        ));
    }

    // Linked git worktrees always contain a regular `.git` file (not a `.git` directory or link).
    let dot_git = canonical_target.join(".git");
    let dot_git_meta = match fs::symlink_metadata(&dot_git) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(
                "target directory is not a linked git worktree".into(),
            ));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&dot_git_meta) || !dot_git_meta.is_file() {
        return Err(WorktreeError::ForbiddenPath(
            "target directory does not contain a regular linked-worktree .git file".into(),
        ));
    }

    // Verify the linked worktree registration in `canonical_repo` and resolve its metadata dir.
    let wt_git_dir =
        resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?;

    verify_registration(&canonical_target, &wt_git_dir)?;

    // Refuse fail-closed if ANY nested symlink or NTFS reparse point exists anywhere inside.
    verify_tree_no_reparse_bounded(
        &canonical_target,
        MAX_REMOVE_WALK_ENTRIES,
        MAX_REMOVE_WALK_DEPTH,
        force,
    )?;

    check_admin_markers(&wt_git_dir)?;
    if entry_present(&canonical_target.join(".gitmodules"))? {
        return Err(WorktreeError::Conflict("submodule worktree".into()));
    }
    let mut drivers = BTreeSet::new();
    collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
    collect_filter_drivers(
        removal_command(&wt_git_dir, &canonical_target),
        &mut drivers,
        timeout,
    )?;
    let contents = inventory(&canonical_target)?;
    if !force {
        // Check ignored files after capture. Late additions outside that inventory
        // will fail the quarantine preflight and the per-entry checks.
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
    }
    verify_registration(&canonical_target, &wt_git_dir)?;
    let (record, _guard) = quarantine(
        canonical_root,
        &canonical_target,
        worktree_id,
        Some((wt_git_dir, contents)),
        &identity,
    )?
    .ok_or_else(|| io::Error::other("missing quarantine"))?;
    resume_quarantine(canonical_root, &record)?;

    Ok(WorktreeRemoval {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        removed: true,
    })
}

pub(in crate::worktrees) fn entry_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

pub(in crate::worktrees) fn check_admin_markers(admin: &Path) -> Result<(), WorktreeError> {
    for marker in [
        "modules",
        "locked",
        "index.lock",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "AUTO_MERGE",
    ] {
        if entry_present(&admin.join(marker))? {
            return Err(WorktreeError::Conflict(
                "locked worktree, submodule or Git operation in progress".into(),
            ));
        }
    }
    Ok(())
}

pub(in crate::worktrees) const QUARANTINE_PREFIX: &str = ".orbis-gc-deleting-";

/// Process-wide set of quarantine directories currently being deleted by a live owner.
fn in_flight() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static SET: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    SET.get_or_init(Default::default)
}

/// RAII registration of one quarantine path. Whoever holds it owns the deletion; a concurrent
/// manual removal or cleanup pass must skip the path instead of racing its file handles.
#[derive(Debug)]
pub(in crate::worktrees) struct QuarantineGuard(PathBuf);
impl QuarantineGuard {
    /// `None` when another owner already registered this path.
    pub(in crate::worktrees) fn acquire(path: &Path) -> Option<Self> {
        // Normalize the parent so `root` spellings (verbatim prefix, 8.3, links) share one key.
        let key = match (path.parent().map(fs::canonicalize), path.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        };
        let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        set.insert(key.clone()).then(|| Self(key))
    }
}
impl Drop for QuarantineGuard {
    fn drop(&mut self) {
        in_flight()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}
#[derive(PartialEq)]
pub(in crate::worktrees) struct Directory {
    identity: FileIdentity,
    modified: std::time::SystemTime,
}

impl Directory {
    pub(in crate::worktrees) fn capture(path: &Path) -> io::Result<Self> {
        verify_dir_no_reparse(path)?;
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
        let mut buf = [0; 32768];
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
    let mut entries = Inventory::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        verify_dir_no_reparse(&dir)?;
        for entry in fs::read_dir(dir)? {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            let path = entry?.path();
            if Some(path.as_path()) == skip {
                continue;
            }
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
                crate::storage::regular(&path, fs::File::options().read(true))?.0
            };
            let relative = path.strip_prefix(root).map_err(io::Error::other)?;
            if !entries.insert(fingerprint(relative, &file, meta.is_dir())?) {
                return Err(io::Error::other("duplicate quarantine entry").into());
            }
        }
    }
    Ok(entries)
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
    contents: Inventory,
    admin_identity: FileIdentity,
    admin_contents: Inventory,
}

impl Record {
    pub(in crate::worktrees) fn write(
        admin: &Path,
        original: &Path,
        hidden: &Path,
        before: &Directory,
        contents: Inventory,
    ) -> Result<Self, WorktreeError> {
        check_admin_markers(admin)?;
        let record = Self {
            original: original.into(),
            hidden: hidden.into(),
            admin: admin.into(),
            identity: before.identity,
            contents,
            admin_identity: Directory::capture(admin)?.identity,
            // A retry may replace a record left by an interrupted rename.
            admin_contents: inventory_except(admin, Some(&admin.join(RECORD)))?,
        };
        crate::storage::atomic(
            &admin.join(RECORD),
            &serde_json::to_vec(&record).map_err(io::Error::other)?,
            None,
        )?;
        Ok(record)
    }
    pub(in crate::worktrees) fn preflight(&self) -> Result<bool, WorktreeError> {
        self.verify_admin()?;
        if !entry_present(&self.hidden)? {
            return Ok(false);
        }
        let _pin = self.pin_hidden()?;
        if !inventory(&self.hidden)?.is_subset(&self.contents) {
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
    root: &Path,
    target: &Path,
    id: &str,
    registered: Option<(PathBuf, Inventory)>,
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
    verify_dir_no_reparse(target)?;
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
    let guard = QuarantineGuard::acquire(&hidden)
        .ok_or_else(|| WorktreeError::Conflict("quarantine in flight".into()))?;
    let record = Record::write(&admin, target, &hidden, before, contents)?;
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
        remove_tree(root, &record.hidden, record.identity, &record.contents)?;
    }
    if entry_present(&record.hidden)? {
        return Err(WorktreeError::Conflict("quarantine still present".into()));
    }
    let metadata = record.verify_admin()?;
    remove_tree(registrations, admin, record.admin_identity, &metadata)
}

fn verify_entry(
    contents: &Inventory,
    relative: &Path,
    file: &fs::File,
    directory: bool,
) -> Result<(), WorktreeError> {
    if !contents.contains(&fingerprint(relative, file, directory)?) {
        return Err(WorktreeError::Conflict("quarantine entry changed".into()));
    }
    Ok(())
}

#[cfg(windows)]
fn remove_tree(
    _root: &Path,
    target: &Path,
    identity: FileIdentity,
    contents: &Inventory,
) -> Result<(), WorktreeError> {
    let mut pins = Vec::new();
    let mut stack = vec![(target.to_path_buf(), false, 0)];
    let mut left = MAX_REMOVE_WALK_ENTRIES;
    while let Some((path, visited, depth)) = stack.pop() {
        crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
        verify_dir_no_reparse(path.parent().unwrap())?;
        let m = fs::symlink_metadata(&path)?;
        if is_reparse_or_symlink(&m) || depth > MAX_REMOVE_WALK_DEPTH {
            return Err(WorktreeError::ForbiddenPath(
                "unsafe quarantine entry".into(),
            ));
        }
        if depth == 0 && !m.is_dir() {
            return Err(io::Error::other("directory replaced").into());
        }
        let relative = path.strip_prefix(target).map_err(io::Error::other)?;
        if m.is_file() && !visited {
            remove_regular_file(&path, relative, contents)?
        } else if !m.is_dir() {
            return Err(io::Error::other("unexpected quarantine entry").into());
        } else if visited {
            let pinned = pins
                .pop()
                .ok_or_else(|| io::Error::other("missing directory handle"))?;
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
                left = left
                    .checked_sub(1)
                    .ok_or_else(|| io::Error::other("walk limit"))?;
                stack.push((e?.path(), false, depth + 1));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn remove_regular_file(
    path: &Path,
    relative: &Path,
    contents: &Inventory,
) -> Result<(), WorktreeError> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES,
    };
    let mut options = fs::File::options();
    options
        .access_mode(DELETE | FILE_READ_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ);
    // regular sets FILE_FLAG_OPEN_REPARSE_POINT and validates the open handle.
    let (file, meta) = crate::storage::regular(path, &mut options)?;
    verify_entry(contents, relative, &file, false)?;
    let mut perms = meta.permissions();
    if perms.readonly() {
        #[expect(clippy::permissions_set_readonly_false, reason = "Windows attributes only")]
        perms.set_readonly(false);
        file.set_permissions(perms)?;
    }
    Ok(crate::volume::mark_for_deletion(&file)?)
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
fn remove_tree(
    root: &Path,
    target: &Path,
    identity: FileIdentity,
    contents: &Inventory,
) -> Result<(), WorktreeError> {
    use crate::unix_dir::{entries, open, open_regular, open_root, unlink};
    fn walk(
        dir: &fs::File,
        relative: &Path,
        depth: usize,
        left: &mut usize,
        contents: &Inventory,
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

#[cfg(test)]
#[test]
fn destructive_walk_rechecks_replaced_files_and_directories() {
    use crate::worktrees::tests::TempGitFixture;
    for directory in [false, true] {
        let fixture = TempGitFixture::new("fw-replaced-child");
        let root = fs::canonicalize(&fixture.worktree_root).unwrap();
        let target = root.join("tree");
        fs::create_dir(&target).unwrap();
        let child = target.join("child");
        let create = || {
            if directory {
                fs::create_dir(&child).unwrap();
            } else {
                fs::write(&child, b"same bytes").unwrap();
            }
        };
        create();
        let contents = inventory(&target).unwrap();
        let identity = Directory::capture(&target).unwrap().identity;
        fs::rename(&child, root.join("old")).unwrap();
        create();
        assert!(remove_tree(&root, &target, identity, &contents).is_err());
        assert!(child.exists());
    }
}
