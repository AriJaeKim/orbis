//! Bound local metadata before asking gix to open it. Unsupported layouts go
//! back to the caller's isolated, deadline-limited Git runner.
use super::{Instant, Path, Repository};
use crate::storage::{VerifiedDir, plain, read_verified as read};
use gix::bstr::ByteSlice;
use std::{fs, io, path::PathBuf};

const POINTER: usize = 4096;
const MAX_PACKED: u64 = 8 << 20;
const MAX_CONFIG: u64 = 1 << 20;

fn small(path: &Path, limit: u64) -> Option<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && plain(&m) && m.len() <= limit => Some(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(false),
        _ => None,
    }
}

fn pointer(path: &Path, prefix: &str) -> Option<PathBuf> {
    let bytes = read(path, POINTER).ok()?;
    let raw = std::str::from_utf8(&bytes)
        .ok()?
        .trim_end_matches(['\r', '\n'])
        .strip_prefix(prefix)?;
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    // Only leading parent components can be resolved without crossing an
    // unchecked directory. Git normally writes "../.." to commondir.
    let mut base = path.parent()?;
    let mut relative = Path::new(raw);
    while let Ok(rest) = relative.strip_prefix("..") {
        base = base.parent()?;
        relative = rest;
    }
    // Windows absolute() collapses interior parents before strict verification.
    if relative
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    let dir = std::path::absolute(base.join(relative)).ok()?;
    VerifiedDir::strict(&dir).ok()?;
    dir.canonicalize().ok()
}

fn check_head(admin: &Path, common: &Path, linked_record: bool) -> Option<()> {
    small(&admin.join("config.worktree"), MAX_CONFIG)?;
    let bytes = read(&admin.join("HEAD"), POINTER).ok()?;
    if let Some(name) = std::str::from_utf8(&bytes)
        .ok()?
        .trim_end()
        .strip_prefix("ref: ")
    {
        name.strip_prefix("refs/")?;
        let reference = gix::refs::FullName::try_from(name).ok()?;
        let dir = if reference
            .category()
            .is_some_and(|c| c.is_worktree_private())
        {
            admin
        } else {
            common
        };
        check_loose(&dir.join(name))?;
    } else if !linked_record {
        // In a registry, gix skips corrupt detached HEADs without losing
        // unrelated healthy worktrees. A direct lookup must fail instead.
        gix::ObjectId::from_hex(bytes.trim_ascii()).ok()?;
    }
    Some(())
}

pub(super) fn check_loose(path: &Path) -> Option<()> {
    if small(path, POINTER as u64)? {
        // A symbolic chain would make gix open further unchecked loose files.
        let bytes = read(path, POINTER).ok()?;
        gix::ObjectId::from_hex(bytes.trim_ascii()).ok()?;
    }
    Some(())
}

fn check_admin(admin: &Path) -> Option<PathBuf> {
    let ptr = admin.join("commondir");
    let common = if small(&ptr, POINTER as u64)? {
        small(&admin.join("gitdir"), POINTER as u64)?.then_some(())?;
        pointer(&ptr, "")?
    } else {
        admin.to_owned()
    };
    small(&common.join("config"), MAX_CONFIG)?;
    small(&common.join("packed-refs"), MAX_PACKED)?;
    if common.join("reftable").try_exists().ok()? {
        return None;
    }
    check_head(admin, &common, false)?;
    Some(common)
}

pub(super) fn check_worktree_admin(admin: &Path, worktree: &Path) -> Option<()> {
    VerifiedDir::strict(admin).ok()?;
    check_admin(admin)?;
    VerifiedDir::strict(worktree).ok()?;
    Some(())
}

pub(super) fn checkout_common(root: &Path) -> Option<PathBuf> {
    let marker = root.join(".git");
    let meta = marker.symlink_metadata().ok()?;
    if !plain(&meta) {
        return None;
    }
    let admin = if meta.is_dir() {
        marker
    } else {
        pointer(&marker, "gitdir: ")?
    };
    check_admin(&admin)
}

impl Repository {
    pub fn private_head(admin: &Path) -> Option<String> {
        VerifiedDir::strict(admin).ok()?;
        check_admin(admin)?;
        Self::from_git_dir(admin)?.head()
    }

    /// Probe inputs are simple validated ref names or hex OIDs. Leave revision
    /// expressions and unusual symbolic refs to the Git fallback.
    pub fn hot_commit(&self, name: &str) -> Option<String> {
        // gix can retain the linked worktree's relative "../.." spelling.
        let common = self.common_dir().canonicalize().ok()?;
        let admin = self.git_dir().canonicalize().ok()?;
        if name == "HEAD" {
            check_head(&admin, &common, false)?;
        } else {
            if !name.is_ascii()
                || name.starts_with("worktrees/")
                || name.starts_with("main-worktree/")
                || name
                    .split(['/', '\\'])
                    .any(|part| part.is_empty() || part == "." || part == "..")
            {
                return None;
            }
            gix::validate::reference::name_partial(name.as_bytes().as_bstr()).ok()?;
            // gix omits the leading refs/ when the input already looks full.
            let prefix = if name.starts_with("refs/") {
                ""
            } else {
                "refs/"
            };
            let candidates =
                ["", "tags/", "heads/", "remotes/"].map(|kind| format!("{prefix}{kind}{name}"));
            for candidate in [name.to_owned()]
                .into_iter()
                .chain(candidates)
                .chain([format!("{prefix}remotes/{name}/HEAD")])
            {
                // Partial names can expand into private refs too (e.g. bisect/foo).
                check_loose(&common.join(&candidate))?;
                if admin != common {
                    check_loose(&admin.join(&candidate))?;
                }
            }
        }
        self.commit(name)
    }
}

pub(super) fn check_registry(common: &Path, deadline: Instant) -> Option<()> {
    let canonical = common.canonicalize().ok()?;
    let common = canonical.as_path();
    check_head(common, common, false)?;
    let registry = common.join("worktrees");
    if !registry.try_exists().ok()? {
        return Some(());
    }
    let _pin = VerifiedDir::strict(&registry).ok()?;
    let entries = match fs::read_dir(&registry) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    for (i, entry) in entries.enumerate() {
        if i >= 4096 || Instant::now() >= deadline {
            return None;
        }
        let admin = entry.ok()?.path();
        let _admin = VerifiedDir::strict(&admin).ok()?;
        small(&admin.join("gitdir"), POINTER as u64)?;
        if small(&admin.join("commondir"), POINTER as u64)?
            && pointer(&admin.join("commondir"), "")? != canonical
        {
            return None;
        }
        if small(&admin.join("HEAD"), POINTER as u64)? {
            check_head(&admin, common, true)?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> PathBuf {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("git-read-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn reject_oversize_or_symbolic_metadata_before_open() {
        let temp = fixture();
        let admin = temp.join(".git");
        fs::create_dir_all(admin.join("refs/heads")).unwrap();
        let head = admin.join("HEAD");
        let branch = admin.join("refs/heads/topic");
        fs::write(&head, "ref: refs/heads/topic\n").unwrap();
        fs::write(&branch, "1".repeat(40)).unwrap();
        assert_eq!(check_admin(&admin), Some(admin.clone()));
        fs::write(&branch, "ref: refs/heads/other\n").unwrap();
        assert!(check_admin(&admin).is_none());
        fs::write(&branch, "2".repeat(40)).unwrap();
        fs::write(&head, vec![b'x'; POINTER + 1]).unwrap();
        assert!(check_admin(&admin).is_none());
        fs::write(&head, "ref: refs/heads/topic\n").unwrap();
        fs::File::create(admin.join("packed-refs"))
            .unwrap()
            .set_len(MAX_PACKED + 1)
            .unwrap();
        assert!(check_admin(&admin).is_none());
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn relative_worktree_pointers_have_a_size_limit() {
        let temp = fixture();
        let admin = temp.join("worktrees/topic");
        fs::create_dir_all(&admin).unwrap();
        let ptr = admin.join("commondir");
        fs::write(&ptr, "../..\n").unwrap();
        assert_eq!(pointer(&ptr, ""), temp.canonicalize().ok());
        fs::write(&ptr, vec![b'x'; POINTER + 1]).unwrap();
        assert!(pointer(&ptr, "").is_none());
        fs::remove_dir_all(temp).unwrap();
    }
}
