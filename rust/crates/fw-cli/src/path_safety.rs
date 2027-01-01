//! Fail-closed filesystem path validation and bounded reads.
//!
//! Enforces symlink, junction, Windows reparse-point, Windows device-path,
//! traversal (`..`), and size-limit checks without following links.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::Duration;

const LOCK_RETRY_ATTEMPTS: usize = 4;
const LOCK_RETRY_BASE_MS: u64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadErrorKind {
    Missing,
    UnsafePath,
    TooLarge,
    Unreadable,
    ChangedDuringRead,
}

impl ReadErrorKind {
    pub fn as_code(self) -> &'static str {
        match self {
            ReadErrorKind::Missing => "missing",
            ReadErrorKind::UnsafePath => "unsafe_path",
            ReadErrorKind::TooLarge => "too_large",
            ReadErrorKind::Unreadable => "unreadable",
            ReadErrorKind::ChangedDuringRead => "changed_during_read",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TailReadResult {
    pub bytes: Vec<u8>,
    pub total_size: u64,
    pub truncated_head: bool,
}

#[cfg(windows)]
fn is_windows_device_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches(['.', ' ']);
    let stem = trimmed.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(windows)]
pub fn is_windows_device_path(path: &Path) -> bool {
    use std::path::Prefix;

    let s = path.to_string_lossy();
    if s.starts_with(r"\\") || s.starts_with("//") || s.starts_with(r"\/") || s.starts_with(r"/\") {
        return true;
    }
    for (idx, comp) in path.components().enumerate() {
        match comp {
            Component::Normal(part) => {
                let text = part.to_string_lossy();
                if text.contains(':') {
                    return true;
                }
                if is_windows_device_name(&text) {
                    return true;
                }
            }
            Component::Prefix(prefix)
                if idx > 0 || !matches!(prefix.kind(), Prefix::Disk(_)) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[cfg(not(windows))]
pub fn is_windows_device_path(_path: &Path) -> bool {
    false
}

/// Whether one `symlink_metadata` result names a link. On Windows every reparse point
/// (symlink, junction, mount point, cloud placeholder) counts: `symlink_metadata` opens
/// with `FILE_FLAG_OPEN_REPARSE_POINT`, so its attributes describe the entry itself.
#[cfg(windows)]
fn is_link_meta(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || meta.file_type().is_symlink()
}

#[cfg(not(windows))]
fn is_link_meta(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Read one path component's metadata exactly once, without following links, and decide
/// from that single result. `Ok(Some(meta))` is a non-link entry whose `meta` the caller
/// reuses (no second lookup that a swap could slip between); `Ok(None)` means missing;
/// a symlink or reparse point is `UnsafePath`.
fn inspect_component(part: &Path) -> Result<Option<fs::Metadata>, ReadErrorKind> {
    match fs::symlink_metadata(part) {
        Ok(meta) if is_link_meta(&meta) => Err(ReadErrorKind::UnsafePath),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ReadErrorKind::Unreadable),
    }
}

/// `Ok(true)` for a symlink or reparse point, `Ok(false)` for any other entry, decided
/// from a single [`inspect_component`] lookup.
pub fn is_reparse_or_symlink(path: &Path) -> Result<bool, ReadErrorKind> {
    match inspect_component(path) {
        Ok(Some(_)) => Ok(false),
        Ok(None) => Err(ReadErrorKind::Missing),
        Err(ReadErrorKind::UnsafePath) => Ok(true),
        Err(other) => Err(other),
    }
}

fn reject_raw_path(raw: &Path) -> Result<PathBuf, ReadErrorKind> {
    let raw_str = raw.to_str().ok_or(ReadErrorKind::UnsafePath)?;
    if raw_str.trim().is_empty() || raw_str.contains('\0') {
        return Err(ReadErrorKind::UnsafePath);
    }
    for comp in raw.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(ReadErrorKind::UnsafePath);
        }
    }
    if is_windows_device_path(raw) {
        return Err(ReadErrorKind::UnsafePath);
    }
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        #[cfg(windows)]
        {
            if let Some(Component::Prefix(_)) = raw.components().next() {
                return Err(ReadErrorKind::UnsafePath);
            }
        }
        std::env::current_dir()
            .map_err(|_| ReadErrorKind::Unreadable)?
            .join(raw)
    };
    if is_windows_device_path(&abs) {
        return Err(ReadErrorKind::UnsafePath);
    }
    Ok(abs)
}

/// Resolve only the installed ledger link for implicit status and pace reads.
/// The resulting root and every file below it still undergo normal path checks.
pub(crate) fn default_dashboard_dir() -> PathBuf {
    let dir = crate::default_skill_dir();
    if !dir.is_absolute()
        || !dir.ends_with(PathBuf::from_iter(fw_core::skill_dir::SKILL_SUBDIR))
        || is_reparse_or_symlink(&dir) != Ok(true)
        || fw_core::skill_dir::skill_dir_from_env().is_some()
        || fw_core::skill_dir::default_skill_dir().as_ref() != Some(&dir)
        || dir.parent().is_none_or(|p| prepare_safe_path(p, true).is_err())
    {
        return dir;
    }
    let Ok(resolved) = fs::canonicalize(&dir) else {
        return dir;
    };
    // Windows canonicalization returns a verbatim path. Convert local drives only.
    #[cfg(windows)]
    if matches!(
        resolved.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_))
    ) {
        if let Some(local) = resolved.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            return PathBuf::from(local);
        }
    }
    resolved
}

/// Inspect every ancestor and the target itself without following symlinks or reparse points.
/// Returns `(abs_path, exists)` or `Err(ReadErrorKind)`.
pub fn prepare_safe_path(raw: &Path, require_dir: bool) -> Result<(PathBuf, bool), ReadErrorKind> {
    let abs = reject_raw_path(raw)?;
    let mut chain: Vec<PathBuf> = abs.ancestors().map(Path::to_path_buf).collect();
    chain.reverse();

    let mut missing_seen = false;
    let mut last_is_dir = false;
    for part in &chain {
        if is_windows_device_path(part) {
            return Err(ReadErrorKind::UnsafePath);
        }
        match inspect_component(part)? {
            Some(meta) => last_is_dir = meta.file_type().is_dir(),
            None => {
                missing_seen = true;
                last_is_dir = false;
            }
        }
    }

    if missing_seen {
        if require_dir {
            return Err(ReadErrorKind::Missing);
        }
        return Ok((abs, false));
    }
    if require_dir && !last_is_dir {
        return Err(ReadErrorKind::UnsafePath);
    }
    Ok((abs, true))
}

/// Verify that `target` is inside `root` and that no component from `root` to `target` is a link.
pub fn verify_under_root(target: &Path, root: &Path) -> Result<PathBuf, ReadErrorKind> {
    let abs_target = reject_raw_path(target)?;
    let rel = abs_target
        .strip_prefix(root)
        .map_err(|_| ReadErrorKind::UnsafePath)?;

    let check_part = |part: &Path| -> Result<(), ReadErrorKind> {
        if is_windows_device_path(part) {
            return Err(ReadErrorKind::UnsafePath);
        }
        match is_reparse_or_symlink(part) {
            Ok(true) => Err(ReadErrorKind::UnsafePath),
            Ok(false) => Ok(()),
            Err(other) => Err(other),
        }
    };

    let mut cur = root.to_path_buf();
    check_part(&cur)?;
    for comp in rel.components() {
        cur.push(comp);
        check_part(&cur)?;
    }
    Ok(abs_target)
}

fn verify_path_links(safe_path: &Path, root: Option<&Path>) -> Result<(), ReadErrorKind> {
    match root {
        Some(r) => {
            verify_under_root(safe_path, r)?;
            Ok(())
        }
        None => {
            let (_, exists) = prepare_safe_path(safe_path, false)?;
            if !exists {
                return Err(ReadErrorKind::Missing);
            }
            Ok(())
        }
    }
}

fn is_retryable_io_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
        err.kind() == std::io::ErrorKind::PermissionDenied
            || err.raw_os_error().is_some_and(|code| {
                let code = code as u32;
                code == ERROR_SHARING_VIOLATION || code == ERROR_LOCK_VIOLATION
            })
    }
    #[cfg(not(windows))]
    {
        err.kind() == std::io::ErrorKind::PermissionDenied
    }
}

fn retry_sleep(attempt: usize) {
    thread::sleep(Duration::from_millis(LOCK_RETRY_BASE_MS * (attempt as u64 + 1)));
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WinHandleInfo {
    attributes: u32,
    volume_serial: u32,
    file_index: u64,
    file_size: u64,
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "reads file identity through `GetFileInformationByHandle`")]
fn win_handle_info(file: &File) -> std::io::Result<WinHandleInfo> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    // SAFETY: `BY_HANDLE_FILE_INFORMATION` holds only integers, so all-zero bytes are valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file.as_raw_handle()` is a valid open Win32 handle for the duration of the call,
    // and `&mut info` points to valid writable storage for BY_HANDLE_FILE_INFORMATION.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(WinHandleInfo {
        attributes: info.dwFileAttributes,
        volume_serial: info.dwVolumeSerialNumber,
        file_index: ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64),
        file_size: ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64),
    })
}

#[cfg(windows)]
fn win_path_handle_info(path: &Path) -> std::io::Result<WinHandleInfo> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let mut opts = OpenOptions::new();
    opts.access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    let handle = opts.open(path)?;
    win_handle_info(&handle)
}

#[derive(Debug)]
enum OpenNoFollowError {
    UnsafePath,
    Io(std::io::Error),
}

fn open_nofollow_readonly(path: &Path) -> Result<File, OpenNoFollowError> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path).map_err(|e| {
        #[cfg(unix)]
        if e.raw_os_error() == Some(libc::ELOOP) {
            return OpenNoFollowError::UnsafePath;
        }
        OpenNoFollowError::Io(e)
    })?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        let info = win_handle_info(&file).map_err(OpenNoFollowError::Io)?;
        if (info.attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(OpenNoFollowError::UnsafePath);
        }
    }
    Ok(file)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    volume_serial: u32,
    #[cfg(windows)]
    file_index: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    identity: FileIdentity,
    modified_ns: Option<i128>,
}

fn file_identity(file: &File, meta: &fs::Metadata) -> Result<FileIdentity, ReadErrorKind> {
    #[cfg(unix)]
    {
        let _ = file;
        use std::os::unix::fs::MetadataExt;
        Ok(FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(windows)]
    {
        let _ = meta;
        let info = win_handle_info(file).map_err(|_| ReadErrorKind::Unreadable)?;
        Ok(FileIdentity {
            volume_serial: info.volume_serial,
            file_index: info.file_index,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (file, meta);
        Ok(FileIdentity {})
    }
}

fn fingerprint(meta: &fs::Metadata, identity: FileIdentity) -> FileFingerprint {
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128);
    FileFingerprint {
        len: meta.len(),
        identity,
        modified_ns,
    }
}

fn is_regular_file(meta: &fs::Metadata) -> bool {
    meta.file_type().is_file() && !meta.file_type().is_symlink()
}

enum BeforeError {
    Kind(ReadErrorKind),
    Retryable,
}

fn inspect_before(safe_path: &Path) -> Result<(u64, FileIdentity), BeforeError> {
    let before = match fs::symlink_metadata(safe_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(BeforeError::Kind(ReadErrorKind::Missing));
        }
        Err(e) if is_retryable_io_error(&e) => return Err(BeforeError::Retryable),
        Err(_) => return Err(BeforeError::Kind(ReadErrorKind::Unreadable)),
    };
    if !is_regular_file(&before) {
        return Err(BeforeError::Kind(ReadErrorKind::UnsafePath));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((
            before.len(),
            FileIdentity {
                dev: before.dev(),
                ino: before.ino(),
            },
        ))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        };
        let info = match win_path_handle_info(safe_path) {
            Ok(i) => i,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(BeforeError::Kind(ReadErrorKind::Missing));
            }
            Err(e) if is_retryable_io_error(&e) => return Err(BeforeError::Retryable),
            Err(_) => return Err(BeforeError::Kind(ReadErrorKind::Unreadable)),
        };
        if (info.attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) != 0 {
            return Err(BeforeError::Kind(ReadErrorKind::UnsafePath));
        }
        Ok((
            info.file_size,
            FileIdentity {
                volume_serial: info.volume_serial,
                file_index: info.file_index,
            },
        ))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok((before.len(), FileIdentity {}))
    }
}

/// Read a regular file with bounded size, retrying transient sharing violations.
pub fn read_bytes_safe(path: &Path, root: Option<&Path>, max_bytes: usize) -> Result<Vec<u8>, ReadErrorKind> {
    let safe_path = match root {
        Some(r) => verify_under_root(path, r)?,
        None => {
            let (abs, exists) = prepare_safe_path(path, false)?;
            if !exists {
                return Err(ReadErrorKind::Missing);
            }
            abs
        }
    };

    for attempt in 0..LOCK_RETRY_ATTEMPTS {
        verify_path_links(&safe_path, root)?;

        let (before_len, before_id) = match inspect_before(&safe_path) {
            Ok(v) => v,
            Err(BeforeError::Kind(k)) => return Err(k),
            Err(BeforeError::Retryable) => {
                if attempt + 1 == LOCK_RETRY_ATTEMPTS {
                    return Err(ReadErrorKind::Unreadable);
                }
                retry_sleep(attempt);
                continue;
            }
        };
        if before_len > max_bytes as u64 {
            return Err(ReadErrorKind::TooLarge);
        }

        let mut file = match open_nofollow_readonly(&safe_path) {
            Ok(f) => f,
            Err(OpenNoFollowError::UnsafePath) => return Err(ReadErrorKind::UnsafePath),
            Err(OpenNoFollowError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ReadErrorKind::Missing);
            }
            Err(OpenNoFollowError::Io(e)) if is_retryable_io_error(&e) => {
                if attempt + 1 == LOCK_RETRY_ATTEMPTS {
                    return Err(ReadErrorKind::Unreadable);
                }
                retry_sleep(attempt);
                continue;
            }
            Err(OpenNoFollowError::Io(_)) => return Err(ReadErrorKind::Unreadable),
        };

        let initial = file.metadata().map_err(|_| ReadErrorKind::Unreadable)?;
        if !is_regular_file(&initial) {
            return Err(ReadErrorKind::UnsafePath);
        }
        let initial_id = file_identity(&file, &initial)?;
        if before_id != initial_id {
            return Err(ReadErrorKind::ChangedDuringRead);
        }
        if initial.len() > max_bytes as u64 {
            return Err(ReadErrorKind::TooLarge);
        }
        let initial_fp = fingerprint(&initial, initial_id);

        let mut buf = Vec::with_capacity((initial.len() as usize).min(max_bytes) + 1);
        let mut limited = (&mut file).take((max_bytes as u64).saturating_add(1));
        if let Err(e) = limited.read_to_end(&mut buf) {
            if is_retryable_io_error(&e) && attempt + 1 < LOCK_RETRY_ATTEMPTS {
                retry_sleep(attempt);
                continue;
            }
            return Err(ReadErrorKind::Unreadable);
        }
        if buf.len() > max_bytes {
            return Err(ReadErrorKind::TooLarge);
        }

        let final_meta = file.metadata().map_err(|_| ReadErrorKind::Unreadable)?;
        let final_id = file_identity(&file, &final_meta)?;
        if initial_fp != fingerprint(&final_meta, final_id) {
            return Err(ReadErrorKind::ChangedDuringRead);
        }
        verify_path_links(&safe_path, root)?;
        return Ok(buf);
    }

    Err(ReadErrorKind::Unreadable)
}

/// Read at most the last `max_tail_bytes` of a regular file under `root`.
pub fn read_tail_bytes_safe(
    path: &Path,
    root: &Path,
    max_tail_bytes: usize,
) -> Result<TailReadResult, ReadErrorKind> {
    let safe_path = verify_under_root(path, root)?;

    for attempt in 0..LOCK_RETRY_ATTEMPTS {
        verify_under_root(&safe_path, root)?;
        let (_before_len, before_id) = match inspect_before(&safe_path) {
            Ok(v) => v,
            Err(BeforeError::Kind(k)) => return Err(k),
            Err(BeforeError::Retryable) => {
                if attempt + 1 == LOCK_RETRY_ATTEMPTS {
                    return Err(ReadErrorKind::Unreadable);
                }
                retry_sleep(attempt);
                continue;
            }
        };

        let mut file = match open_nofollow_readonly(&safe_path) {
            Ok(f) => f,
            Err(OpenNoFollowError::UnsafePath) => return Err(ReadErrorKind::UnsafePath),
            Err(OpenNoFollowError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ReadErrorKind::Missing);
            }
            Err(OpenNoFollowError::Io(e)) if is_retryable_io_error(&e) => {
                if attempt + 1 == LOCK_RETRY_ATTEMPTS {
                    return Err(ReadErrorKind::Unreadable);
                }
                retry_sleep(attempt);
                continue;
            }
            Err(OpenNoFollowError::Io(_)) => return Err(ReadErrorKind::Unreadable),
        };

        let initial = file.metadata().map_err(|_| ReadErrorKind::Unreadable)?;
        if !is_regular_file(&initial) {
            return Err(ReadErrorKind::UnsafePath);
        }
        let initial_id = file_identity(&file, &initial)?;
        if before_id != initial_id {
            return Err(ReadErrorKind::ChangedDuringRead);
        }
        let initial_fp = fingerprint(&initial, initial_id);
        let total_size = initial.len();
        let start = total_size.saturating_sub(max_tail_bytes as u64);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return Err(ReadErrorKind::Unreadable);
        }
        let mut bytes = Vec::with_capacity((total_size - start) as usize);
        if let Err(e) = (&mut file).take(max_tail_bytes as u64).read_to_end(&mut bytes) {
            if is_retryable_io_error(&e) && attempt + 1 < LOCK_RETRY_ATTEMPTS {
                retry_sleep(attempt);
                continue;
            }
            return Err(ReadErrorKind::Unreadable);
        }
        let final_meta = file.metadata().map_err(|_| ReadErrorKind::Unreadable)?;
        let final_id = file_identity(&file, &final_meta)?;
        if initial_fp != fingerprint(&final_meta, final_id) {
            return Err(ReadErrorKind::ChangedDuringRead);
        }
        verify_under_root(&safe_path, root)?;
        return Ok(TailReadResult {
            bytes,
            total_size,
            truncated_head: start > 0,
        });
    }

    Err(ReadErrorKind::Unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir {
        path: PathBuf,
        junctions: Vec<PathBuf>,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "fw-path-safety-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test temp dir");
            Self {
                path,
                junctions: Vec::new(),
            }
        }

        fn create_dir_link(&mut self, link: &Path, target: &Path) {
            #[cfg(windows)]
            {
                let status = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(link)
                    .arg(target)
                    .output()
                    .expect("run mklink /J");
                assert!(
                    status.status.success(),
                    "mklink /J failed: {}",
                    String::from_utf8_lossy(&status.stderr)
                );
                self.junctions.push(link.to_path_buf());
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(target, link).expect("create dir symlink");
                let _ = &mut self.junctions;
            }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            for j in self.junctions.drain(..) {
                let _ = fs::remove_dir(&j);
            }
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn inspect_component_returns_single_metadata_result() {
        let td = TestDir::new("inspect-single");
        let dir = td.path.join("d");
        let file = td.path.join("f.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, b"{}").unwrap();

        let meta = inspect_component(&dir).unwrap().expect("dir exists");
        assert!(meta.file_type().is_dir());
        let meta = inspect_component(&file).unwrap().expect("file exists");
        assert!(meta.file_type().is_file());
        assert!(inspect_component(&td.path.join("missing"))
            .unwrap()
            .is_none());

        // prepare_safe_path decides dir-ness from that same single result.
        assert_eq!(prepare_safe_path(&dir, true), Ok((dir.clone(), true)));
        assert_eq!(prepare_safe_path(&file, false), Ok((file.clone(), true)));
        assert_eq!(
            prepare_safe_path(&file, true),
            Err(ReadErrorKind::UnsafePath)
        );
        let missing = dir.join("nope.json");
        assert_eq!(prepare_safe_path(&missing, false), Ok((missing.clone(), false)));
        assert_eq!(prepare_safe_path(&missing, true), Err(ReadErrorKind::Missing));
    }

    #[test]
    fn inspect_component_and_prepare_reject_dir_link() {
        let mut td = TestDir::new("inspect-link");
        let real = td.path.join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("x.json"), b"{}").unwrap();
        let link = td.path.join("link");
        td.create_dir_link(&link, &real);

        assert!(matches!(
            inspect_component(&link),
            Err(ReadErrorKind::UnsafePath)
        ));
        assert_eq!(is_reparse_or_symlink(&link), Ok(true));
        assert_eq!(is_reparse_or_symlink(&real), Ok(false));
        assert_eq!(
            is_reparse_or_symlink(&td.path.join("missing")),
            Err(ReadErrorKind::Missing)
        );
        assert_eq!(
            prepare_safe_path(&link, true),
            Err(ReadErrorKind::UnsafePath)
        );
        assert_eq!(
            prepare_safe_path(&link.join("x.json"), false),
            Err(ReadErrorKind::UnsafePath)
        );
        assert_eq!(
            prepare_safe_path(&link.join("missing.json"), false),
            Err(ReadErrorKind::UnsafePath)
        );
    }

    #[test]
    fn rejects_parent_traversal() {
        let res = prepare_safe_path(Path::new("../escape.json"), false);
        assert_eq!(res.unwrap_err(), ReadErrorKind::UnsafePath);
    }

    #[test]
    fn rejects_nul_byte() {
        let res = prepare_safe_path(Path::new("bad\0path.json"), false);
        assert_eq!(res.unwrap_err(), ReadErrorKind::UnsafePath);
    }

    #[test]
    fn verify_under_root_top_down_rejects_linked_intermediate_with_missing_leaf() {
        let mut td = TestDir::new("topdown");
        let root = td.path.join("root");
        let outside = td.path.join("outside");
        let real_sub = root.join("real");
        fs::create_dir_all(&real_sub).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let linked_sub = root.join("linked");
        td.create_dir_link(&linked_sub, &outside);

        let missing_via_link = linked_sub.join("nonexistent.json");
        assert_eq!(
            verify_under_root(&missing_via_link, &root),
            Err(ReadErrorKind::UnsafePath)
        );
        assert_eq!(
            read_bytes_safe(&missing_via_link, Some(&root), 1024),
            Err(ReadErrorKind::UnsafePath)
        );

        let missing_via_real = real_sub.join("nonexistent.json");
        assert_eq!(
            verify_under_root(&missing_via_real, &root),
            Err(ReadErrorKind::Missing)
        );
    }

    #[test]
    fn file_identity_matches_same_file_and_differs_across_files() {
        let td = TestDir::new("fileid");
        let a = td.path.join("a.json");
        let b = td.path.join("b.json");
        fs::write(&a, b"alpha").unwrap();
        fs::write(&b, b"beta").unwrap();

        let (len_a, id_a_before) = match inspect_before(&a) {
            Ok(v) => v,
            Err(_) => panic!("inspect_before failed for a"),
        };
        assert_eq!(len_a, 5);

        let file_a = open_nofollow_readonly(&a).expect("open a");
        let meta_a = file_a.metadata().unwrap();
        let id_a_open = file_identity(&file_a, &meta_a).unwrap();
        assert_eq!(id_a_before, id_a_open);

        let (_len_b, id_b_before) = match inspect_before(&b) {
            Ok(v) => v,
            Err(_) => panic!("inspect_before failed for b"),
        };
        assert_ne!(id_a_open, id_b_before);
    }

    #[test]
    fn read_bytes_safe_with_root_none_checks_links_and_reads_regular() {
        let mut td = TestDir::new("root-none");
        let real = td.path.join("real");
        let outside = td.path.join("outside");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let good_file = real.join("ok.json");
        fs::write(&good_file, b"{\"ok\":true}").unwrap();
        assert_eq!(
            read_bytes_safe(&good_file, None, 1024).unwrap(),
            b"{\"ok\":true}"
        );

        let outside_file = outside.join("secret.json");
        fs::write(&outside_file, b"secret").unwrap();
        let linked = real.join("linkdir");
        td.create_dir_link(&linked, &outside);

        assert_eq!(
            verify_path_links(&linked.join("secret.json"), None),
            Err(ReadErrorKind::UnsafePath)
        );
        assert_eq!(
            read_bytes_safe(&linked.join("secret.json"), None, 1024),
            Err(ReadErrorKind::UnsafePath)
        );
    }

    #[test]
    fn retryable_io_errors_cover_permission_and_windows_lock_codes() {
        assert!(is_retryable_io_error(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied"
        )));
        assert!(!is_retryable_io_error(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing"
        )));
        #[cfg(windows)]
        {
            assert!(is_retryable_io_error(&std::io::Error::from_raw_os_error(32)));
            assert!(is_retryable_io_error(&std::io::Error::from_raw_os_error(33)));
            assert!(!is_retryable_io_error(&std::io::Error::from_raw_os_error(2)));
        }
    }

    #[cfg(windows)]
    #[test]
    fn retries_transient_windows_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;

        let td = TestDir::new("sharing-retry");
        let root = td.path.join("root");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("locked.json");
        fs::write(&path, b"transient-lock-payload").unwrap();

        let exclusive = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .expect("acquire exclusive handle");

        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            drop(exclusive);
        });

        let data = read_bytes_safe(&path, Some(&root), 1024).expect("should retry and succeed");
        releaser.join().unwrap();
        assert_eq!(data, b"transient-lock-payload");
    }

    #[cfg(windows)]
    #[test]
    fn open_nofollow_readonly_rejects_file_symlink_when_supported() {
        let td = TestDir::new("win-symlink");
        let target = td.path.join("target.json");
        let link = td.path.join("link.json");
        fs::write(&target, b"payload").unwrap();

        // Standard Windows accounts without Developer Mode may not hold SeCreateSymbolicLinkPrivilege.
        if std::os::windows::fs::symlink_file(&target, &link).is_ok() {
            assert!(matches!(
                open_nofollow_readonly(&link),
                Err(OpenNoFollowError::UnsafePath)
            ));
            assert_eq!(
                read_bytes_safe(&link, None, 1024),
                Err(ReadErrorKind::UnsafePath)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_nofollow_readonly_rejects_unix_file_symlink() {
        let td = TestDir::new("unix-symlink");
        let target = td.path.join("target.json");
        let link = td.path.join("link.json");
        fs::write(&target, b"payload").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(matches!(
            open_nofollow_readonly(&link),
            Err(OpenNoFollowError::UnsafePath)
        ));
        assert_eq!(
            read_bytes_safe(&link, None, 1024),
            Err(ReadErrorKind::UnsafePath)
        );
    }

    #[cfg(windows)]
    #[test]
    fn detects_windows_device_paths() {
        assert!(is_windows_device_path(Path::new(r"\\.\NUL")));
        assert!(is_windows_device_path(Path::new(r"\\?\C:\tmp\normal.json")));
        assert!(is_windows_device_path(Path::new(r"\\server\share\file.json")));
        assert!(is_windows_device_path(Path::new(r"\/.\NUL")));
        assert!(is_windows_device_path(Path::new(r"/\.\NUL")));
        assert!(is_windows_device_path(Path::new(r"\/?\C:\tmp\normal.json")));
        assert!(is_windows_device_path(Path::new(r"/\?\C:\tmp\normal.json")));
        assert!(is_windows_device_path(Path::new(r"\/server\share\file.json")));
        assert!(is_windows_device_path(Path::new(r"/\server\share\file.json")));
        assert!(is_windows_device_path(Path::new(r"C:\tmp\CON.json")));
        assert!(is_windows_device_path(Path::new(r"C:\tmp\file.json:stream")));
        assert!(is_windows_device_path(Path::new("file.json:stream")));
        assert!(is_windows_device_path(Path::new(":stream")));
        assert!(is_windows_device_path(Path::new(r"sub\file.json:stream")));
        assert_eq!(
            prepare_safe_path(Path::new("file.json:stream"), false).unwrap_err(),
            ReadErrorKind::UnsafePath
        );
        assert!(!is_windows_device_path(Path::new(r"C:\tmp\normal.json")));
        assert!(!is_windows_device_path(Path::new("normal.json")));
        assert!(!is_windows_device_path(Path::new(r"sub\normal.json")));
    }
}
