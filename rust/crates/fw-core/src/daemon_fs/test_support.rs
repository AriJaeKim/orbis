use super::*;

#[cfg(windows)]
pub fn assert_owner_only_dacl(path: &Path) {
    let actual = private_file::test_support::dacl_sddl(path);
    let expected = private_file::owner_only_sddl().unwrap();
    assert!(actual == expected || actual == expected.replace("D:P(", "D:PAI("));
}

pub fn temp_root(prefix: &str) -> PathBuf {
    let base = std::env::temp_dir();
    #[cfg(target_os = "macos")]
    let base = fs::canonicalize(base).unwrap();
    let dir = base.join(format!("{prefix}-{}", nonce().unwrap()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Scoped temp directory, removed on drop (including during a panic unwind).
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        Self(temp_root(prefix))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn create_dir_redirect(link: &Path, target: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let status = crate::child_env::command("cmd", crate::child_env::Child::Tool)
            .creation_flags(0x08000000)
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("mklink /J failed: {status}")));
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
}

pub fn remove_dir_redirect(link: &Path) {
    #[cfg(windows)]
    let _ = fs::remove_dir(link);
    #[cfg(unix)]
    let _ = fs::remove_file(link);
}

pub struct RedirectGuard(pub PathBuf);
impl RedirectGuard {
    pub fn new(link: PathBuf, target: &Path) -> Self {
        create_dir_redirect(&link, target).unwrap();
        Self(link)
    }
}
impl Drop for RedirectGuard {
    fn drop(&mut self) {
        remove_dir_redirect(&self.0);
    }
}

pub struct RedirectFixture {
    pub root: PathBuf,
    pub target: PathBuf,
    pub link: PathBuf,
}

impl RedirectFixture {
    pub fn new(prefix: &str) -> Self {
        let root = temp_root(prefix);
        let target = root.join("target");
        let link = root.join("link");
        fs::create_dir(&target).unwrap();
        create_dir_redirect(&link, &target).unwrap();
        Self { root, target, link }
    }
}

impl Drop for RedirectFixture {
    fn drop(&mut self) {
        remove_dir_redirect(&self.link);
        let _ = fs::remove_dir_all(&self.root);
    }
}
