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

fn key(root: &Path, dir: &Path) -> io::Result<Zeroizing<Key>> {
    unwrap_key(root, LINKS_CONTEXT, &private_read(dir, LINKS_KEY)?)
}

pub(crate) fn load(root: &Path) -> io::Result<Option<Vec<u8>>> {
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

pub(crate) fn save(root: &Path, bytes: &[u8]) -> io::Result<()> {
    storage::ensure_dir_no_reparse(root)?;
    let dir = root.join("peer-links");
    storage::private_dir(&dir, true)?;
    let _guard = lock(&dir)?;
    let path = dir.join(LINKS_KEY);
    let key = if storage::regular_exists_no_follow(&path)? {
        key(root, &dir)?
    } else {
        let key = Zeroizing::new(random()?);
        let wrapped = SecretKeyVault::new(root).wrap(LINKS_CONTEXT, &*key)?;
        storage::atomic_private(&path, &wrapped)?;
        key
    };
    storage::atomic_private(&dir.join(LINKS), &seal(&key, bytes)?)
}
