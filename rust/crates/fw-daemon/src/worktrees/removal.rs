use super::*;
use crate::tokens::FileIdentity;
use fw_core::storage::{VerifiedDir, open_verified_dir};
use crate::worktrees::cleanup::{QuarantineGuard, quarantine_name, verify_backlink};

pub(in crate::worktrees) fn execute_quarantine_removal(
    canonical_repo: &Path, canonical_root: &Path, canonical_target: &Path,
    worktree_id: &str, wt_git_dir: PathBuf, contents: Option<Inventory>, identity: &Directory,
) -> Result<WorktreeRemoval, WorktreeError> {
    let (mut record, ticket_path, guard, pinned_admin, graveyard) = quarantine_for_graveyard(
        canonical_root, canonical_target, worktree_id, wt_git_dir, contents, identity,
    )?;
    if record.contents.is_some()
        && let Err(err) = record.preflight_hidden()
    {
        #[cfg(windows)]
        drop(pinned_admin);
        rollback_hidden(&record, &ticket_path);
        return Err(err);
    }
    // Unregister before returning so Git can immediately reuse the id and branch.
    if let Err(err) = unlink_pinned_admin(&record, pinned_admin) {
        return match err {
            AdminUnlinkError::BeforeUnlink(err) => { rollback_hidden(&record, &ticket_path); Err(err) }
            AdminUnlinkError::AfterPartialUnlink(err) => Err(err),
        };
    }
    record.admin_removed = true;
    // Unlink is irreversible. If persistence fails, recovery uses the conservative legacy path.
    if let Err(err) = write(&graveyard, &ticket_path, &record) {
        eprintln!("worktree graveyard ticket update failed for {}: {err}", ticket_path.display());
    }
    // Release external CARGO_TARGET_DIR slot only after quarantine rename and admin unlink succeed.
    release_cargo_target_slot(canonical_root, worktree_id, Some(canonical_target));
    crate::worktrees::cleanup::enqueue_graveyard_ticket(
        canonical_root.to_path_buf(), record, Some(ticket_path), true, guard,
    );
    Ok(WorktreeRemoval {
        id: worktree_id.to_owned(),
        path: path_for_git(canonical_target).to_string_lossy().into_owned(),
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

    pub(in crate::worktrees) fn capture_verified(path: &Path) -> io::Result<Self> {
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

#[cfg(windows)]
struct PinnedAdmin {
    files: Vec<(fs::File, bool)>,
    dirs: Vec<(usize, fs::File)>,
    dir_counts: Vec<(PathBuf, usize)>,
}

#[cfg(not(windows))]
struct PinnedAdmin;

pub(in crate::worktrees) fn inventory(root: &Path) -> Result<Inventory, WorktreeError> {
    inventory_except(root, None)
}

fn inventory_except(root: &Path, skip: Option<&Path>) -> Result<Inventory, WorktreeError> {
    verify_dir_no_reparse(root)?;
    inventory_except_verified(root, skip, false, None)
}

fn inventory_except_verified(
    root: &Path,
    skip: Option<&Path>,
    check_markers: bool,
    mut pinned_admin: Option<&mut PinnedAdmin>,
) -> Result<Inventory, WorktreeError> {
    let mut entries = Inventory::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        #[cfg(windows)]
        let mut dir_entry_count = 0usize;
        for entry in fs::read_dir(&dir)? {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            let entry = entry?;
            if check_markers && depth == 0 && is_admin_marker(&entry.file_name()) {
                return Err(WorktreeError::Conflict(
                    "locked worktree, submodule or Git operation in progress".into(),
                ));
            }
            #[cfg(windows)]
            {
                dir_entry_count += 1;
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
                let dir = directory_handle(&path, pinned_admin.is_some())?;
                #[cfg(unix)]
                let dir = crate::unix_dir::open(
                    &crate::unix_dir::probe(path.parent().unwrap())?,
                    path.file_name().unwrap(),
                )?;
                stack.push((path.clone(), depth + 1));
                dir
            } else {
                #[cfg(windows)]
                if pinned_admin.is_some() {
                    open_regular_for_delete(&path, true)?.0
                } else {
                    crate::storage::regular(&path, fs::File::options().read(true))?.0
                }
                #[cfg(not(windows))]
                {
                    let _ = &mut pinned_admin;
                    crate::storage::regular(&path, fs::File::options().read(true))?.0
                }
            };
            let relative = path.strip_prefix(root).map_err(io::Error::other)?;
            if !entries.insert(fingerprint(relative, &file, meta.is_dir())?) {
                return Err(io::Error::other("duplicate quarantine entry").into());
            }
            #[cfg(windows)]
            if let Some(pa) = pinned_admin.as_deref_mut() {
                if meta.is_dir() {
                    pa.dirs.push((depth + 1, file));
                } else {
                    pa.files.push((file, meta.permissions().readonly()));
                }
            }
        }
        #[cfg(windows)]
        if let Some(pa) = pinned_admin.as_deref_mut() {
            pa.dir_counts.push((dir, dir_entry_count));
        }
    }
    Ok(entries)
}

// Keep recovery authority outside the checkout in Git metadata.
pub(in crate::worktrees) const RECORD: &str = "orbis-quarantine.json";
pub(in crate::worktrees) const GRAVEYARD_DIR: &str = "orbis-graveyard";

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(in crate::worktrees) struct Record {
    pub(in crate::worktrees) original: PathBuf,
    pub(in crate::worktrees) hidden: PathBuf,
    pub(in crate::worktrees) admin: PathBuf,
    identity: FileIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contents: Option<Inventory>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    admin_removed: bool,
    admin_identity: FileIdentity,
    admin_contents: Inventory,
}

fn write(dir: &VerifiedDir, path: &Path, record: &Record) -> Result<(), WorktreeError> {
    let name = path.file_name().and_then(OsStr::to_str)
        .ok_or_else(|| io::Error::other("missing record name"))?;
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    dir.atomic_replace(name, &bytes)?;
    Ok(())
}

impl Record {
    pub(in crate::worktrees) fn write(
        admin: &Path, original: &Path, hidden: &Path, before: &Directory,
        contents: impl Into<Option<Inventory>>,
    ) -> Result<Self, WorktreeError> {
        let record = Self::build(admin, original, hidden, before, contents.into(), true, false, None)?;
        write(&open_verified_dir(admin)?, &admin.join(RECORD), &record)?;
        Ok(record)
    }

    #[allow(clippy::too_many_arguments, reason = "one private constructor shared by every record variant")]
    fn build(
        admin: &Path, original: &Path, hidden: &Path, before: &Directory,
        contents: Option<Inventory>, skip_record: bool, admin_verified: bool,
        #[cfg_attr(not(windows), allow(unused_mut, reason = "only Windows pins the admin handle"))]
        mut pinned_admin: Option<&mut PinnedAdmin>,
    ) -> Result<Self, WorktreeError> {
        if !admin_verified {
            verify_dir_no_reparse(admin)?;
        }
        #[cfg(windows)]
        let admin_identity = if let Some(pa) = pinned_admin.as_deref_mut() {
            let dir = directory_handle(admin, true)?;
            let id = identity_of(&dir)?;
            pa.dirs.push((0, dir));
            id
        } else {
            Directory::capture_verified(admin)?.identity
        };
        #[cfg(not(windows))]
        let admin_identity = Directory::capture_verified(admin)?.identity;
        let skip = skip_record.then(|| admin.join(RECORD));
        Ok(Self {
            original: original.into(),
            hidden: hidden.into(),
            admin: admin.into(),
            identity: before.identity,
            contents,
            admin_removed: false,
            admin_identity,
            // Admin metadata stays full-BLAKE3 verified; check case-insensitive markers in one pass.
            admin_contents: inventory_except_verified(admin, skip.as_deref(), true, pinned_admin)?,
        })
    }

    pub(in crate::worktrees) fn is_graveyard(&self) -> bool { self.contents.is_none() }

    pub(in crate::worktrees) fn admin_matches_identity(&self) -> io::Result<bool> {
        // A parked checkout can reuse every inode. Only resume a partial unlink with no gitdir.
        if self.admin_removed || entry_present(&self.original)? {
            return Ok(false);
        }
        match Directory::capture(&self.admin) {
            Ok(d) => Ok(d.identity == self.admin_identity && !entry_present(&self.admin.join("gitdir"))?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    pub(in crate::worktrees) fn preflight(&self) -> Result<bool, WorktreeError> {
        self.verify_admin()?;
        self.preflight_hidden()
    }

    pub(in crate::worktrees) fn preflight_hidden(&self) -> Result<bool, WorktreeError> {
        if !entry_present(&self.hidden)? {
            return Ok(false);
        }
        let _pin = self.pin_hidden()?;
        if let Some(contents) = &self.contents
            && !inventory(&self.hidden)?.is_subset(contents)
        {
            return Err(WorktreeError::Conflict("quarantine contents changed".into()));
        }
        Ok(true)
    }

    fn verify_admin_common(&self, partial_unlink: bool) -> Result<(), WorktreeError> {
        let id = self.original.file_name().and_then(OsStr::to_str)
            .ok_or_else(|| io::Error::other("missing worktree ID"))?;
        verify_worktree_absent(&self.original, id)?;
        verify_dir_no_reparse(&self.admin)?;
        check_admin_markers(&self.admin)?;
        if partial_unlink {
            if entry_present(&self.admin.join("gitdir"))? {
                return Err(WorktreeError::Conflict("registration backlink reappeared".into()));
            }
        } else {
            verify_backlink(&self.original, &self.admin)?;
        }
        Ok(())
    }

    fn verify_admin(&self) -> Result<Inventory, WorktreeError> {
        self.verify_admin_common(false)?;
        let (file, _) =
            crate::storage::regular(&self.admin.join(RECORD), fs::File::options().read(true))?;
        let mut expected = self.admin_contents.clone();
        expected.insert(fingerprint(Path::new(RECORD), &file, false)?);
        if Directory::capture(&self.admin)?.identity != self.admin_identity
            || Record::read(&self.admin)? != *self
            || inventory(&self.admin)? != expected
        {
            return Err(WorktreeError::Conflict("quarantine registration changed".into()));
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
        Self::read_file(&admin.join(RECORD))
    }
    pub(in crate::worktrees) fn read_file(path: &Path) -> io::Result<Self> {
        let bytes = crate::storage::read(path, 65536 + 2 * MAX_REMOVE_WALK_ENTRIES * 67)?;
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

fn rename_to_hidden(
    #[cfg(unix)] parent: &fs::File,
    #[cfg(windows)] pinned: &fs::File,
    target: &Path,
    id: &str,
    hidden: &Path,
    before: &Directory,
) -> Result<(), WorktreeError> {
    #[cfg(windows)]
    {
        let _ = (target, id, before);
        #[cfg(test)]
        attempt_swap(target);
        crate::volume::rename_directory(pinned, hidden)?;
        Ok(())
    }
    #[cfg(unix)]
    {
        use crate::unix_dir::{open, rename_exclusive};
        let _ = target;
        let source = OsStr::new(id);
        let dest = hidden.file_name().unwrap();
        if &Directory::from_handle(&open(parent, source)?)? != before {
            return Err(io::Error::other("target changed before rename").into());
        }
        #[cfg(test)]
        attempt_swap(target);
        rename_exclusive(parent, source, dest)?;
        if !open(parent, dest)
            .and_then(|f| identity_of(&f))
            .is_ok_and(|cur| cur == before.identity)
        {
            rename_exclusive(parent, dest, source)?;
            return Err(io::Error::other("target changed during rename").into());
        }
        Ok(())
    }
}

fn open_pinned_target(
    root: &Path, target: &Path, id: &str, before: &Directory, check_reparse: bool,
) -> Result<(fs::File, fs::File), WorktreeError> {
    verify_direct_child(root, target, id)?;
    if check_reparse { verify_dir_no_reparse(target)?; }
    #[cfg(windows)]
    let (parent, pinned) = (pin_directory(root)?, directory_handle(target, true)?);
    #[cfg(unix)]
    let (parent, pinned) = {
        let p = crate::unix_dir::open_root(root)?;
        let d = crate::unix_dir::open(&p, OsStr::new(id))?;
        (p, d)
    };
    if &Directory::from_handle(&pinned)? != before { return Err(io::Error::other("target changed").into()); }
    Ok((parent, pinned))
}

/// Orphans may only be unlinked empty. Never recurse through an untrusted name.
pub(in crate::worktrees) fn quarantine(
    root: &Path, target: &Path, id: &str, registered: Option<(PathBuf, Inventory)>,
    before: &Directory,
) -> Result<Option<(Record, QuarantineGuard)>, WorktreeError> {
    let hidden = root.join(quarantine_name()?);
    let (parent, pinned) = open_pinned_target(root, target, id, before, true)?;
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    let Some((admin, contents)) = registered else {
        #[cfg(unix)]
        crate::unix_dir::unlink(&parent, OsStr::new(id), &pinned)?;
        #[cfg(windows)]
        {
            let _ = &parent;
            crate::volume::mark_for_deletion(&pinned)?;
        }
        return Ok(None);
    };
    let guard = QuarantineGuard::acquire(&hidden)
        .ok_or_else(|| WorktreeError::Conflict("quarantine in flight".into()))?;
    let record = Record::write(&admin, target, &hidden, before, contents)?;
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    rename_to_hidden(
        #[cfg(unix)] &parent,
        #[cfg(windows)] &pinned,
        target, id, &hidden, before,
    )?;
    Ok(Some((record, guard)))
}

fn quarantine_for_graveyard(
    root: &Path, target: &Path, id: &str, admin: PathBuf,
    contents: Option<Inventory>, before: &Directory,
) -> Result<(Record, PathBuf, QuarantineGuard, PinnedAdmin, VerifiedDir), WorktreeError> {
    let name = quarantine_name()?;
    let hidden = root.join(&name);
    let (parent, pinned) = open_pinned_target(root, target, id, before, contents.is_some())?;
    let _ = (&parent, &pinned);
    let guard = QuarantineGuard::acquire_canonical(&hidden)
        .ok_or_else(|| WorktreeError::Conflict("quarantine in flight".into()))?;
    let registrations = admin.parent().ok_or_else(|| io::Error::other("missing registry"))?;
    let common_git = registrations.parent().ok_or_else(|| io::Error::other("missing common git dir"))?;
    let graveyard_dir = common_git.join(GRAVEYARD_DIR);
    if !matches!(fs::symlink_metadata(&graveyard_dir), Ok(m) if m.is_dir() && !is_reparse_or_symlink(&m)) {
        crate::storage::ensure_dir_no_reparse(&graveyard_dir)?;
    }
    let ticket_path = graveyard_dir.join(format!("{name}.json"));
    #[cfg(windows)]
    let mut pinned_admin = PinnedAdmin { files: Vec::new(), dirs: Vec::new(), dir_counts: Vec::new() };
    #[cfg(not(windows))]
    let mut pinned_admin = PinnedAdmin;
    let record = Record::build(
        &admin, target, &hidden, before, contents, false, true, Some(&mut pinned_admin),
    )?;
    let graveyard = open_verified_dir(&graveyard_dir)?;
    write(&graveyard, &ticket_path, &record)?;
    if let Err(err) = rename_to_hidden(
        #[cfg(unix)] &parent,
        #[cfg(windows)] &pinned,
        target, id, &hidden, before,
    ) {
        let _ = crate::storage::remove_if_present(&ticket_path);
        return Err(err);
    }
    Ok((record, ticket_path, guard, pinned_admin, graveyard))
}

fn rollback_hidden(record: &Record, ticket_path: &Path) {
    match entry_present(&record.original) {
        Ok(false) => {}
        Ok(true) => {
            eprintln!("worktree quarantine rollback skipped for {}: original already exists", record.original.display());
            return;
        }
        Err(err) => {
            eprintln!("worktree quarantine rollback failed for {}: {err}", record.original.display());
            return;
        }
    }
    let restored = (|| -> io::Result<()> {
        #[cfg(windows)]
        {
            let h = directory_handle(&record.hidden, true)?;
            if identity_of(&h)? != record.identity { return Err(io::Error::other("changed")); }
            crate::volume::rename_directory(&h, &record.original)
        }
        #[cfg(unix)]
        {
            let root = record.original.parent().ok_or_else(|| io::Error::other("no root"))?;
            let parent = crate::unix_dir::open_root(root)?;
            let src = record.hidden.file_name().ok_or_else(|| io::Error::other("no hidden"))?;
            let dst = record.original.file_name().ok_or_else(|| io::Error::other("no orig"))?;
            let h = crate::unix_dir::open(&parent, src)?;
            if identity_of(&h)? != record.identity { return Err(io::Error::other("changed")); }
            crate::unix_dir::rename_exclusive(&parent, src, dst)
        }
    })();
    match restored {
        Ok(()) => {
            if let Err(err) = crate::storage::remove_if_present(ticket_path) {
                eprintln!("worktree quarantine rollback restored {} but failed to remove ticket: {err}", record.original.display());
            }
        }
        Err(err) => {
            eprintln!("worktree quarantine rollback failed for {}: {err}", record.original.display());
        }
    }
}

enum AdminUnlinkError {
    BeforeUnlink(WorktreeError),
    AfterPartialUnlink(WorktreeError),
}

/// Synchronous admin unregistration right after quarantine rename under the same workspace lease.
/// On Windows, reuses the write-denied handles pinned during `Record::build` (zero re-opens/re-walks).
fn unlink_pinned_admin(record: &Record, pinned: PinnedAdmin) -> Result<(), AdminUnlinkError> {
    let before = AdminUnlinkError::BeforeUnlink;
    #[cfg(windows)]
    {
        let id = record.original.file_name().and_then(OsStr::to_str)
            .ok_or_else(|| before(io::Error::other("missing worktree ID").into()))?;
        verify_worktree_absent(&record.original, id).map_err(before)?;
        let mut checked_root = false;
        for (dir_path, expected_count) in &pinned.dir_counts {
            let is_root = dir_path == &record.admin;
            checked_root |= is_root;
            let mut count = 0usize;
            for entry in fs::read_dir(dir_path).map_err(|e| before(e.into()))? {
                let entry = entry.map_err(|e| before(e.into()))?;
                if is_root && is_admin_marker(&entry.file_name()) {
                    return Err(before(WorktreeError::Conflict(
                        "locked worktree, submodule or Git operation in progress".into(),
                    )));
                }
                if is_reparse_or_symlink(&entry.metadata().map_err(|e| before(e.into()))?) {
                    return Err(before(WorktreeError::ForbiddenPath(
                        "unsafe quarantine registration entry".into(),
                    )));
                }
                count += 1;
            }
            if count != *expected_count {
                return Err(before(WorktreeError::Conflict("quarantine registration changed".into())));
            }
        }
        if !checked_root {
            check_admin_markers(&record.admin).map_err(before)?;
        }
        let mut unlinked_any = false;
        let fail = |unlinked: bool, err: io::Error| {
            if unlinked { AdminUnlinkError::AfterPartialUnlink(err.into()) } else { before(err.into()) }
        };
        for (file, readonly) in pinned.files {
            if let Err(err) = delete_open_regular(&file, readonly) { return Err(fail(unlinked_any, err)); }
            unlinked_any = true;
        }
        let mut dirs = pinned.dirs;
        dirs.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, dir) in dirs {
            if let Err(err) = crate::volume::mark_for_deletion(&dir) { return Err(fail(unlinked_any, err)); }
            unlinked_any = true;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = pinned;
        let registrations = record.admin.parent()
            .ok_or_else(|| before(io::Error::other("missing registry").into()))?;
        verify_dir_no_reparse(registrations).map_err(|e| before(e.into()))?;
        record.verify_admin_common(false).map_err(before)?;
        let cur_id = Directory::capture(&record.admin).map_err(|e| before(e.into()))?.identity;
        if cur_id != record.admin_identity || inventory(&record.admin).map_err(before)? != record.admin_contents {
            return Err(before(WorktreeError::Conflict("quarantine registration changed".into())));
        }
        remove_tree(registrations, &record.admin, record.admin_identity, Some(&record.admin_contents))
            .map_err(AdminUnlinkError::AfterPartialUnlink)
    }
}

fn verify_admin_without_record(record: &Record) -> Result<(), WorktreeError> {
    let registrations = record.admin.parent().ok_or_else(|| io::Error::other("missing registry"))?;
    verify_dir_no_reparse(registrations)?;
    record.verify_admin_common(true)?;
    if Directory::capture(&record.admin)?.identity != record.admin_identity
        || !inventory(&record.admin)?.is_subset(&record.admin_contents)
    {
        return Err(WorktreeError::Conflict("quarantine registration changed".into()));
    }
    Ok(())
}

fn remove_admin_without_record(record: &Record) -> Result<(), WorktreeError> {
    let registrations = record.admin.parent().ok_or_else(|| io::Error::other("missing registry"))?;
    verify_dir_no_reparse(registrations)?;
    #[cfg(windows)]
    let _registry_pin = pin_directory(registrations)?;
    verify_admin_without_record(record)?;
    remove_tree(registrations, &record.admin, record.admin_identity, Some(&record.admin_contents))
}

fn drain_hidden_tree(root: &Path, record: &Record, present: bool) -> Result<(), WorktreeError> {
    if present { remove_tree(root, &record.hidden, record.identity, record.contents.as_ref())?; }
    if entry_present(&record.hidden)? {
        return Err(WorktreeError::Conflict("quarantine still present".into()));
    }
    Ok(())
}

pub(in crate::worktrees) fn drain_graveyard_ticket(
    root: &Path, record: &Record, ticket_path: &Path, admin_removed: bool,
) -> Result<(), WorktreeError> {
    #[cfg(windows)]
    let _root_pin = pin_directory(root)?;
    if !admin_removed && record.admin_matches_identity()? { verify_admin_without_record(record)?; }
    drain_hidden_tree(root, record, record.preflight_hidden()?)?;
    if !admin_removed && record.admin_matches_identity()? { remove_admin_without_record(record)?; }
    crate::storage::remove_if_present(ticket_path)?;
    Ok(())
}

pub(in crate::worktrees) fn resume_quarantine(root: &Path, record: &Record) -> Result<(), WorktreeError> {
    #[cfg(windows)]
    let _root_pin = pin_directory(root)?;
    let admin = &record.admin;
    let registrations = admin.parent().ok_or_else(|| io::Error::other("missing registry"))?;
    verify_dir_no_reparse(registrations)?;
    #[cfg(windows)]
    let _registry_pin = pin_directory(registrations)?;
    drain_hidden_tree(root, record, record.preflight()?)?;
    let metadata = record.verify_admin()?;
    remove_tree(registrations, admin, record.admin_identity, Some(&metadata))
}

#[cfg(windows)]
pub(in crate::worktrees) fn remove_tree(
    _root: &Path, target: &Path, identity: FileIdentity, contents: Option<&Inventory>,
) -> Result<(), WorktreeError> {
    verify_dir_no_reparse(target.parent().ok_or_else(|| io::Error::other("missing parent"))?)?;
    let mut pins = Vec::new();
    let mut stack = vec![(target.to_path_buf(), false, 0)];
    let mut left = MAX_REMOVE_WALK_ENTRIES;
    while let Some((path, visited, depth)) = stack.pop() {
        crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
        let m = fs::symlink_metadata(&path)?;
        if depth > MAX_REMOVE_WALK_DEPTH {
            return Err(WorktreeError::ForbiddenPath("unsafe quarantine entry".into()));
        }
        if is_reparse_or_symlink(&m) {
            if depth > 0 && contents.is_none() && !visited {
                crate::volume::unlink_reparse_point(&path)?;
                continue;
            }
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
            if depth > 0 { verify_entry(contents, relative, &pinned, true)?; }
            else if identity_of(&pinned)? != identity {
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
fn open_regular_for_delete(path: &Path, read_data: bool) -> io::Result<(fs::File, fs::Metadata)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_WRITE_ATTRIBUTES,
    };
    let mut options = fs::File::options();
    let access = DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES
        | if read_data { FILE_READ_DATA } else { 0 };
    options.access_mode(access).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    crate::storage::regular(path, &mut options)
}

#[cfg(windows)]
fn delete_open_regular(file: &fs::File, readonly: bool) -> io::Result<()> {
    match crate::volume::mark_for_deletion(file) {
        Ok(()) => Ok(()),
        Err(err) if readonly => {
            let mut perms = file.metadata()?.permissions();
            #[expect(clippy::permissions_set_readonly_false, reason = "Windows attributes only")]
            perms.set_readonly(false);
            file.set_permissions(perms)?;
            crate::volume::mark_for_deletion(file).map_err(|_| err)
        }
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn remove_regular_file(
    path: &Path, relative: &Path, contents: Option<&Inventory>,
) -> Result<(), WorktreeError> {
    let (file, meta) = open_regular_for_delete(path, contents.is_some())?;
    verify_entry(contents, relative, &file, false)?;
    Ok(delete_open_regular(&file, meta.permissions().readonly())?)
}

#[cfg(windows)]
fn pin_directory(path: &Path) -> io::Result<fs::File> { directory_handle(path, false) }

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
    if !m.is_dir() || is_reparse_or_symlink(&m) { return Err(io::Error::other("unsafe directory")); }
    Ok(file)
}

#[cfg(unix)]
pub(in crate::worktrees) fn remove_tree(
    root: &Path, target: &Path, identity: FileIdentity, contents: Option<&Inventory>,
) -> Result<(), WorktreeError> {
    use crate::unix_dir::{EntryKind, entries, graveyard_entries, open, open_regular, open_root, unlink, unlink_symlink};
    fn walk(
        dir: &fs::File, relative: &Path, depth: usize, left: &mut usize, contents: Option<&Inventory>,
    ) -> Result<(), WorktreeError> {
        let charge = || -> Result<(), WorktreeError> {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            if depth >= MAX_REMOVE_WALK_DEPTH || *left == 0 {
                return Err(io::Error::other("walk limit").into());
            }
            *left -= 1;
            Ok(())
        };
        let children = if contents.is_some() {
            entries(dir, charge)?.into_iter()
                .map(|(n, d)| (n, if d { EntryKind::Dir } else { EntryKind::File })).collect()
        } else {
            graveyard_entries(dir, charge)?
        };
        for (name, kind) in children {
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            let child = name.as_os_str();
            if matches!(kind, EntryKind::Symlink) { unlink_symlink(dir, child)?; continue; }
            let is_dir = matches!(kind, EntryKind::Dir);
            let next = relative.join(child);
            let pinned = if is_dir { open(dir, child)? } else { open_regular(dir, child)? };
            verify_entry(contents, &next, &pinned, is_dir)?;
            if is_dir { walk(&pinned, &next, depth + 1, left, contents)?; }
            crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
            unlink(dir, child, &pinned)?;
        }
        Ok(())
    }
    let parent = open_root(root)?;
    let name = target.file_name().ok_or_else(|| io::Error::other("missing child"))?;
    let dir = open(&parent, name)?;
    if identity_of(&dir)? != identity {
        return Err(io::Error::other("directory replaced").into());
    }
    walk(&dir, Path::new(""), 0, &mut { MAX_REMOVE_WALK_ENTRIES }, contents)?;
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    Ok(unlink(&parent, name, &dir)?)
}
