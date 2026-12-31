//! One small private file with its own wrapped key, in the same encrypted envelope as
//! browser auth but with an independent lifetime. Turning login on or off never touches it.
use super::*;

pub(super) struct SealedFile {
    pub dir: &'static str,
    pub data: &'static str,
    pub key: &'static str,
    /// Binds the wrapped key to this one use.
    pub context: &'static str,
}

fn private_read(dir: &Path, file: &str) -> io::Result<Vec<u8>> {
    let path = dir.join(file);
    storage::repair_private_acl(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::symlink_metadata(&path)?.permissions().mode() & PERMISSIONS != KEY_MODE {
            return Err(invalid("sealed file must be private"));
        }
    }
    read(dir, file)
}

impl SealedFile {
    pub fn path(&self, root: &Path) -> PathBuf {
        root.join(self.dir).join(self.data)
    }

    pub fn exists(&self, root: &Path) -> io::Result<bool> {
        storage::verify_dir_no_reparse(&root.join(self.dir))?;
        storage::regular_exists_no_follow(&self.path(root))
    }

    /// Callers hold the lock. A key file from an older build is read but never rewritten:
    /// 0.6.0 cannot read a wrapped key, so a rollback or a daemon sharing this state would
    /// lose its data. Only a new key is wrapped.
    fn key(&self, root: &Path, dir: &Path) -> io::Result<Zeroizing<Key>> {
        let stored = Zeroizing::new(private_read(dir, self.key)?);
        unwrap_key(root, self.context, &stored)
    }

    fn read_locked(&self, root: &Path, dir: &Path) -> io::Result<Vec<u8>> {
        let mut data = private_read(dir, self.data)?;
        let key = self.key(root, dir)?;
        Ok(open(&key, &mut data)?.to_vec())
    }

    fn write_locked(&self, root: &Path, dir: &Path, bytes: &[u8]) -> io::Result<()> {
        let key = if storage::regular_exists_no_follow(&dir.join(self.key))? {
            self.key(root, dir)?
        } else {
            let key = Zeroizing::new(random()?);
            let wrapped = SecretKeyVault::new(root).wrap(self.context, &*key)?;
            storage::atomic_private(&dir.join(self.key), &wrapped)?;
            key
        };
        storage::atomic_private(&dir.join(self.data), &seal(&key, bytes)?)
    }

    fn create_dir(&self, root: &Path) -> io::Result<PathBuf> {
        storage::ensure_dir_no_reparse(root)?;
        let dir = root.join(self.dir);
        storage::private_dir(&dir, true)?;
        Ok(dir)
    }

    pub fn load(&self, root: &Path) -> io::Result<Option<Vec<u8>>> {
        if !self.exists(root)? {
            return Ok(None);
        }
        let dir = root.join(self.dir);
        let _guard = lock(&dir)?;
        self.read_locked(root, &dir).map(Some)
    }

    /// Replace the content without reading it, so a damaged file can be written again.
    pub fn save(&self, root: &Path, bytes: &[u8]) -> io::Result<()> {
        let dir = self.create_dir(root)?;
        let _guard = lock(&dir)?;
        self.write_locked(root, &dir, bytes)
    }

    /// Read, change and write under one lock. `change` returns the new content, or `None`
    /// to leave the file as it is.
    pub fn update<T>(
        &self,
        root: &Path,
        change: impl FnOnce(Option<Vec<u8>>) -> io::Result<(Option<Vec<u8>>, T)>,
    ) -> io::Result<T> {
        let dir = self.create_dir(root)?;
        let _guard = lock(&dir)?;
        let old = if storage::regular_exists_no_follow(&dir.join(self.data))? {
            Some(self.read_locked(root, &dir)?)
        } else {
            None
        };
        let (new, out) = change(old)?;
        if let Some(bytes) = new {
            self.write_locked(root, &dir, &bytes)?;
        }
        Ok(out)
    }
}
