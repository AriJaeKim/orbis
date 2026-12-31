//! Same encrypted envelope as browser auth, independent key and lifetime.
use super::*;

const LINKS_KEY: &str = "links.key";
const LINKS_CONTEXT: &str = "peer-links/links.key";
const FILE: sealed_file::SealedFile = sealed_file::SealedFile {
    dir: "peer-links",
    data: "links.enc",
    key: LINKS_KEY,
    context: LINKS_CONTEXT,
};

pub fn load(root: &Path) -> io::Result<Option<Vec<u8>>> {
    FILE.load(root)
}

pub fn save(root: &Path, bytes: &[u8]) -> io::Result<()> {
    FILE.save(root, bytes)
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
