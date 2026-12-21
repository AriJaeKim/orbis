//! Same encrypted envelope as browser auth, independent key and lifetime.
use super::*;

const LINKS: &str = "links.enc";
const LINKS_KEY: &str = "links.key";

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

fn key(dir: &Path) -> io::Result<Key> {
    wrap(&private_read(dir, LINKS_KEY)?, false)?
        .try_into()
        .map_err(|_| invalid("invalid link key"))
}

pub(crate) fn load(root: &Path) -> io::Result<Option<Vec<u8>>> {
    let dir = root.join("peer-links");
    storage::verify_dir_no_reparse(&dir)?;
    if !storage::regular_exists_no_follow(&dir.join(LINKS))? {
        return Ok(None);
    }
    let _guard = lock(&dir)?;
    let mut data = private_read(&dir, LINKS)?;
    Ok(Some(open(&key(&dir)?, &mut data)?.to_vec()))
}

pub(crate) fn save(root: &Path, bytes: &[u8]) -> io::Result<()> {
    storage::ensure_dir_no_reparse(root)?;
    let dir = root.join("peer-links");
    storage::private_dir(&dir, true)?;
    let _guard = lock(&dir)?;
    let path = dir.join(LINKS_KEY);
    let key = if storage::regular_exists_no_follow(&path)? {
        key(&dir)?
    } else {
        let key = random()?;
        storage::atomic_private(&path, &wrap(&key, true)?)?;
        key
    };
    storage::atomic_private(&dir.join(LINKS), &seal(&key, bytes)?)
}
