//! Capture once per session and share the snapshot with review forks. Each
//! file has an independent budget and revision. Commits affect future loads only.
//! Writers must cooperate on the sidecar lock: a filesystem rename cannot
//! compare content atomically against an editor that ignores the lock.
use crate::{
    redact::scrub_for_export,
    storage::{LOCK_WAIT, VerifiedDir, lock_sidecar},
};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Per file, both before and after redaction. Reject rather than truncate
/// so reviewing a replacement never silently discards an unseen tail.
pub const MAX_BYTES: usize = 16 * 1024;
/// Each nonblank Markdown line, including a heading, counts as one entry.
pub const MAX_ENTRIES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Memory,
    User,
}

impl Section {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Memory => "MEMORY.md",
            Self::User => "USER.md",
        }
    }
}

#[derive(Debug)]
pub enum MemoryError {
    Conflict,
    TooLarge,
    TooManyEntries,
    InvalidUtf8,
    Io(io::Error),
}

impl From<io::Error> for MemoryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

struct Document {
    text: String,
    revision: Option<[u8; 32]>,
}

pub struct CuratedMemorySnapshot {
    root: PathBuf,
    memory: Document,
    user: Document,
}

fn read(dir: &VerifiedDir, section: Section) -> Result<Option<Vec<u8>>, MemoryError> {
    match dir.bounded_read(section.filename(), MAX_BYTES) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(MemoryError::TooLarge),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(MemoryError::Conflict),
        Err(e) => Err(e.into()),
    }
}

fn fingerprint(bytes: Option<&[u8]>) -> Option<[u8; 32]> {
    bytes.map(|b| Sha256::digest(b).into())
}

fn validate(text: &str) -> Result<(), MemoryError> {
    if text.len() > MAX_BYTES {
        return Err(MemoryError::TooLarge);
    }
    if text.lines().filter(|line| !line.trim().is_empty()).count() > MAX_ENTRIES {
        return Err(MemoryError::TooManyEntries);
    }
    Ok(())
}

fn prepare(text: &str) -> Result<String, MemoryError> {
    validate(text)?;
    let safe = scrub_for_export(text, None);
    validate(&safe)?;
    Ok(safe)
}

impl CuratedMemorySnapshot {
    /// Requires an absolute, existing, link-free directory. Missing files
    /// contribute empty text but have a different revision from empty files.
    pub fn load(root: &Path) -> Result<Self, MemoryError> {
        let dir = VerifiedDir::strict(root)?;
        let capture = |section| -> Result<Document, MemoryError> {
            let bytes = read(&dir, section)?;
            let raw = bytes.as_deref().unwrap_or_default();
            Ok(Document {
                text: prepare(std::str::from_utf8(raw).map_err(|_| MemoryError::InvalidUtf8)?)?,
                revision: fingerprint(bytes.as_deref()),
            })
        };
        Ok(Self {
            root: root.to_owned(),
            memory: capture(Section::Memory)?,
            user: capture(Section::User)?,
        })
    }

    fn document(&self, section: Section) -> &Document {
        match section {
            Section::Memory => &self.memory,
            Section::User => &self.user,
        }
    }

    pub fn text(&self, section: Section) -> &str {
        &self.document(section).text
    }

    /// SHA-256 of the original bytes, before redaction.
    pub fn revision(&self, section: Section) -> Option<[u8; 32]> {
        self.document(section).revision
    }

    /// Stage a full replacement in memory. Only previewed, scrubbed text
    /// can be persisted. No filesystem access occurs until commit.
    pub fn stage(
        &self,
        section: Section,
        replacement: &str,
    ) -> Result<StagedUpdate<'_>, MemoryError> {
        Ok(StagedUpdate {
            base: self,
            section,
            after: prepare(replacement)?,
        })
    }
}

#[must_use]
pub struct StagedUpdate<'a> {
    base: &'a CuratedMemorySnapshot,
    section: Section,
    after: String,
}

pub struct Preview<'a> {
    pub section: Section,
    pub before: &'a str,
    pub after: &'a str,
}

impl StagedUpdate<'_> {
    pub fn preview(&self) -> Preview<'_> {
        Preview {
            section: self.section,
            before: self.base.text(self.section),
            after: &self.after,
        }
    }

    pub fn commit(self) -> Result<(), MemoryError> {
        let lock = lock_sidecar(
            &self.base.root.join(".curated-memory.lock"),
            LOCK_WAIT,
            Duration::from_millis(25),
        )?;
        let dir = lock.directory();
        dir.atomic_replace_checked(
            self.section.filename(),
            self.after.as_bytes(),
            || match read(dir, self.section) {
                Ok(bytes) if fingerprint(bytes.as_deref()) == self.base.revision(self.section) => {
                    Ok(())
                }
                Ok(_) | Err(MemoryError::TooLarge) => Err(MemoryError::Conflict),
                Err(e) => Err(e),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Section::*, *};
    use std::{fs, sync::Barrier, thread};

    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new() -> Self {
            let mut id = [0; 16];
            getrandom::fill(&mut id).unwrap();
            let temp = std::env::temp_dir();
            #[cfg(unix)]
            let temp = temp.canonicalize().unwrap();
            let path = temp.join(format!("orbis-memory-{id:02x?}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn load(&self) -> CuratedMemorySnapshot {
            CuratedMemorySnapshot::load(&self.0).unwrap()
        }
        fn write(&self, section: Section, data: impl AsRef<[u8]>) {
            fs::write(self.0.join(section.filename()), data).unwrap();
        }
        fn assert_no_stage(&self) {
            assert!(
                fs::read_dir(&self.0).unwrap().all(|f| !f
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp"))
            );
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preview_and_commit_leave_session_frozen() {
        let root = Sandbox::new();
        root.write(Memory, "old");
        root.write(User, "style");
        let snapshot = root.load();
        root.write(User, "new style");
        let update = snapshot.stage(Memory, "new 🦀").unwrap();
        let view = update.preview();
        assert_eq!(
            (view.section, view.before, view.after),
            (Memory, "old", "new 🦀")
        );
        assert_eq!(root.load().text(Memory), "old");
        update.commit().unwrap();
        assert_eq!(snapshot.text(Memory), "old");
        assert_eq!(snapshot.text(User), "style");
        let next = root.load();
        assert_eq!(next.text(Memory), "new 🦀");
        assert_eq!(next.text(User), "new style");
        root.assert_no_stage();
    }

    #[test]
    fn redaction_does_not_hide_conflicts() {
        let root = Sandbox::new();
        let secret = |c: &str| format!("note sk-{}", c.repeat(32));
        root.write(User, secret("a"));
        let base = root.load();
        assert_eq!(
            base.revision(User),
            Some(Sha256::digest(secret("a")).into())
        );
        let update = base.stage(User, &secret("b")).unwrap();
        assert_eq!(update.preview().before, "note <redacted>");
        assert_eq!(update.preview().after, "note <redacted>");
        root.write(User, secret("c"));
        assert!(matches!(update.commit(), Err(MemoryError::Conflict)));
        let path = root.0.join(User.filename());
        assert_eq!(fs::read_to_string(&path).unwrap(), secret("c"));
        root.assert_no_stage();
        root.load()
            .stage(User, &secret("b"))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "note <redacted>");
    }

    #[test]
    fn creation_deletion_and_oversized_replacement_conflict() {
        let root = Sandbox::new();
        let missing = root.load();
        assert_eq!(missing.revision(Memory), None);
        root.write(Memory, "");
        let empty = root.load();
        assert!(matches!(
            missing.stage(Memory, "x").unwrap().commit(),
            Err(MemoryError::Conflict)
        ));
        fs::remove_file(root.0.join(Memory.filename())).unwrap();
        assert!(matches!(
            empty.stage(Memory, "x").unwrap().commit(),
            Err(MemoryError::Conflict)
        ));
        root.write(Memory, vec![0; MAX_BYTES + 1]);
        assert!(matches!(
            empty.stage(Memory, "x").unwrap().commit(),
            Err(MemoryError::Conflict)
        ));
        root.assert_no_stage();
    }

    #[test]
    fn concurrent_forks_have_one_winner() {
        let root = Sandbox::new();
        let a = root.load();
        let b = root.load();
        let barrier = Barrier::new(2);
        let run = |snapshot: &CuratedMemorySnapshot, value: &str| {
            let update = snapshot.stage(User, value).unwrap();
            barrier.wait();
            update.commit()
        };
        let results = thread::scope(|s| {
            let first = s.spawn(|| run(&a, "a"));
            let second = run(&b, "b");
            (first.join().unwrap(), second)
        });
        match results {
            (Ok(()), Err(MemoryError::Conflict)) => assert_eq!(root.load().text(User), "a"),
            (Err(MemoryError::Conflict), Ok(())) => assert_eq!(root.load().text(User), "b"),
            other => panic!("{other:?}"),
        }
        root.assert_no_stage();
    }

    #[test]
    fn bounds_and_encoding_apply_before_prompt_or_write() {
        let root = Sandbox::new();
        let base = root.load();
        let bytes = "é".repeat(MAX_BYTES / 2);
        let entries = "- x\n\n".repeat(MAX_ENTRIES);
        for valid in [&bytes, &entries] {
            root.write(Memory, valid);
            assert_eq!(root.load().text(Memory), valid);
            assert!(base.stage(Memory, valid).is_ok());
        }
        for invalid in [bytes + "x", entries + "# extra"] {
            root.write(Memory, &invalid);
            assert!(CuratedMemorySnapshot::load(&root.0).is_err());
            assert!(base.stage(Memory, &invalid).is_err());
        }
        root.write(Memory, [255]);
        assert!(matches!(
            CuratedMemorySnapshot::load(&root.0),
            Err(MemoryError::InvalidUtf8)
        ));
    }

    #[test]
    fn rejects_traversal() {
        let root = Sandbox::new();
        assert!(CuratedMemorySnapshot::load(&root.0.join("..")).is_err());
        assert!(CuratedMemorySnapshot::load(Path::new(".")).is_err());
    }

    #[test]
    fn rejects_redirected_root() {
        let root = Sandbox::new();
        let outside = Sandbox::new();
        let link = root.0.join("redirect");
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&link)
                .arg(&outside.0)
                .output()
                .unwrap()
                .status
                .success()
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside.0, &link).unwrap();
        assert!(CuratedMemorySnapshot::load(&link).is_err());
    }

    #[test]
    fn rejects_link_substituted_after_capture() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;
        let root = Sandbox::new();
        let outside = Sandbox::new();
        outside.write(User, "untouched");
        let base = root.load();
        let target = outside.0.join(User.filename());
        let link = root.0.join(Memory.filename());
        let result = symlink(&target, &link);
        #[cfg(windows)]
        if result
            .as_ref()
            .is_err_and(|e| e.raw_os_error() == Some(1314))
        {
            fs::hard_link(&target, &link).unwrap();
        } else {
            result.unwrap();
        }
        #[cfg(unix)]
        result.unwrap();
        assert!(CuratedMemorySnapshot::load(&root.0).is_err());
        assert!(base.stage(Memory, "changed").unwrap().commit().is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "untouched");
    }
}
