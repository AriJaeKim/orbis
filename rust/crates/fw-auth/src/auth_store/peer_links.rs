//! Same encrypted envelope as browser auth, independent key and lifetime.
use super::*;

const LINKS: &str = "links.enc";
const LINKS_KEY: &str = "links.key";
const LINKS_CONTEXT: &str = "peer-links/links.key";

fn private_read(dir: &Path, file: &str) -> io::Result<Vec<u8>> {
    let path = dir.join(file);
    storage::repair_private_acl(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::symlink_metadata(&path)?.permissions().mode() & PERMISSIONS != KEY_MODE {
            return Err(invalid("peer file must be private"));
        }
    }
    read(dir, file)
}

/// Callers hold the store lock. A key file from an older build is read but never rewritten:
/// 0.6.0 cannot read a wrapped key, so a rollback or a daemon sharing this state would lose
/// its links. Only a new key is wrapped.
fn key(root: &Path, dir: &Path) -> io::Result<Zeroizing<Key>> {
    let stored = Zeroizing::new(private_read(dir, LINKS_KEY)?);
    unwrap_key(root, LINKS_CONTEXT, &stored)
}

fn write_key(root: &Path, dir: &Path, key: &Key) -> io::Result<()> {
    let wrapped = SecretKeyVault::new(root).wrap(LINKS_CONTEXT, key)?;
    storage::atomic_private(&dir.join(LINKS_KEY), &wrapped)
}

pub fn load(root: &Path) -> io::Result<Option<Vec<u8>>> {
    let dir = root.join("peer-links");
    storage::verify_dir_no_reparse(&dir)?;
    if !storage::regular_exists_no_follow(&dir.join(LINKS))? {
        return Ok(None);
    }
    let _guard = lock(&dir)?;
    let mut data = private_read(&dir, LINKS)?;
    let key = key(root, &dir)?;
    Ok(Some(open(&key, &mut data)?.to_vec()))
}

pub fn save(root: &Path, bytes: &[u8]) -> io::Result<()> {
    storage::ensure_dir_no_reparse(root)?;
    let dir = root.join("peer-links");
    storage::private_dir(&dir, true)?;
    let _guard = lock(&dir)?;
    let key = if storage::regular_exists_no_follow(&dir.join(LINKS_KEY))? {
        key(root, &dir)?
    } else {
        let key = Zeroizing::new(random()?);
        write_key(root, &dir, &key)?;
        key
    };
    storage::atomic_private(&dir.join(LINKS), &seal(&key, bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn link_key_from_an_older_build_is_never_rewritten() {
        let temp = TempDir::new("peer-link-key");
        let root = temp.path();
        let path = root.join("peer-links").join(LINKS_KEY);
        save(root, b"one").unwrap();
        let wrapped = fs::read(&path).unwrap();
        assert!(SecretKeyVault::is_wrapped(&wrapped), "a new key is wrapped");
        let plain = unwrap_key(root, LINKS_CONTEXT, &wrapped).unwrap();
        let old = SecretKeyVault::old_format(&*plain);
        assert!(!SecretKeyVault::is_wrapped(&old));

        storage::atomic_private(&path, &old).unwrap();
        assert_eq!(load(root).unwrap().unwrap(), b"one");
        assert_eq!(fs::read(&path).unwrap(), old, "load keeps the old format");
        save(root, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), old, "save keeps the old format");
        assert_eq!(load(root).unwrap().unwrap(), b"two");
    }
}
