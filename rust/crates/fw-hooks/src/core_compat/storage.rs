//! OS-interoperable sidecar locks, atomic JSON replacement, bounded snapshot reader
//! (`mcp_sources.py` parity), and handle-relative verified directory storage (`gate_storage.py` parity).
#![allow(unsafe_code, reason = "audited FFI module: file locks and handle-relative storage on libc and Win32")]

use crate::core_compat::json::{parse_strict, JsonLimits, NonFinitePolicy};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MCP_MAX_BYTES: usize = 4 << 20;
pub const SOURCE_NAMES: [&str; 2] = ["claude_meter.json", "status.json"];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum LockError {
    Busy,
    Io(io::Error),
}

impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        LockError::Io(e)
    }
}

/// Exclusive OS lock held on byte 0 of a persistent sidecar file.
/// Interoperable with Python `msvcrt.locking(fd, LK_NBLCK, 1)` on Windows
/// (`LockFileEx` byte 0) and `fcntl.flock(LOCK_EX | LOCK_NB)` on Unix.
/// The sidecar file is never removed.
pub struct SidecarLock {
    file: File,
}

impl Drop for SidecarLock {
    fn drop(&mut self) {
        let _ = unlock_file(&self.file);
    }
}

/// Check that a prospective leaf is either absent or a regular non-reparse file.
/// Allows symlinks/junctions on ancestor directories (e.g. linked skill directories).
pub fn check_leaf_regular(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
    }
    Ok(())
}

/// Acquire an exclusive non-blocking OS lock on byte 0 of `lock_path`, retrying every `poll`
/// until `wait` elapses. Refuses directories, symlinks, and Windows reparse points.
pub fn lock_sidecar(
    lock_path: &Path,
    wait: Duration,
    poll: Duration,
) -> Result<SidecarLock, LockError> {
    check_leaf_regular(lock_path)?;
    let file = open_lock_file(lock_path)?;
    verify_opened_lock_regular(&file)?;

    let deadline = Instant::now() + wait;
    loop {
        match try_lock_file(&file) {
            Ok(()) => return Ok(SidecarLock { file }),
            Err(LockError::Busy) => {
                if Instant::now() >= deadline {
                    return Err(LockError::Busy);
                }
                thread::sleep(poll);
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(unix)]
fn open_lock_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(windows)]
fn open_lock_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(unix)]
fn verify_opened_lock_regular(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular lock file",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_opened_lock_regular(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT,
    };
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` holds only integers, so all-zero bytes are valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file` keeps its handle open for the call and `info` is a writable out-pointer.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular lock file",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn try_lock_file(file: &File) -> Result<(), LockError> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `file` keeps its descriptor open for the call. `flock` takes no pointers.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        #[allow(
            unreachable_patterns,
            reason = "EAGAIN and EWOULDBLOCK are the same value on some Unix targets"
        )]
        Some(libc::EAGAIN) | Some(libc::EWOULDBLOCK) => Err(LockError::Busy),
        _ => Err(LockError::Io(err)),
    }
}

#[cfg(unix)]
fn unlock_file(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `file` keeps its descriptor open for the call. `flock` takes no pointers.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn try_lock_file(file: &File) -> Result<(), LockError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    // SAFETY: all-zero bytes are a valid `OVERLAPPED`: integers and a null event handle,
    // which here means offset 0 and no completion event.
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: `file` keeps its handle open. The handle is synchronous and the lock fails
    // immediately, so the kernel does not use `ov` after the call returns.
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle() as HANDLE,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut ov,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        Err(LockError::Busy)
    } else {
        Err(LockError::Io(err))
    }
}

#[cfg(windows)]
fn unlock_file(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    use windows_sys::Win32::System::IO::OVERLAPPED;

    // SAFETY: all-zero bytes are a valid `OVERLAPPED`: integers and a null event handle,
    // which here means offset 0 and no completion event.
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: `file` keeps its handle open. The handle is synchronous, so the kernel
    // does not use `ov` after the call returns.
    let ok = unsafe { UnlockFileEx(file.as_raw_handle() as HANDLE, 0, 1, 0, &mut ov) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Write `data` to a per-call temp file `<name>.<unique>.tmp` in `path`'s parent directory
/// and atomically replace `path`, retrying on transient Windows sharing/permission conflicts.
/// Always cleans up the temp file on failure.
pub fn atomic_write_bytes(
    path: &Path,
    data: &[u8],
    check_leaf: bool,
    retries: usize,
    retry_base_ms: u64,
) -> io::Result<()> {
    if check_leaf {
        check_leaf_regular(path)?;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing filename"))?;

    let (mut tmp_file, tmp_path) = create_unique_temp(parent, base)?;
    let write_res = (|| -> io::Result<()> {
        tmp_file.write_all(data)?;
        tmp_file.flush()?;
        drop(tmp_file);
        for i in 0..retries {
            match replace_file(&tmp_path, path) {
                Ok(()) => return Ok(()),
                Err(e) if is_retryable_replace_error(&e) && i + 1 < retries => {
                    thread::sleep(Duration::from_millis(retry_base_ms * (i as u64 + 1)));
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "replace retries exhausted",
        ))
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn create_unique_temp(parent: &Path, base: &str) -> io::Result<(File, PathBuf)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let name = format!("{base}.{pid}-{nanos:08x}-{seq}.tmp");
        let tmp_path = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(f) => return Ok((f, tmp_path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file",
    ))
}

fn is_retryable_replace_error(err: &io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
        err.kind() == io::ErrorKind::PermissionDenied
            || err.raw_os_error().is_some_and(|code| {
                code == ERROR_ACCESS_DENIED as i32 || code == ERROR_SHARING_VIOLATION as i32
            })
    }
    #[cfg(not(windows))]
    {
        err.kind() == io::ErrorKind::PermissionDenied
    }
}

#[cfg(unix)]
fn replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    fs::rename(src, dst)
}

#[cfg(windows)]
fn replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    // MoveFileExW(MOVEFILE_REPLACE_EXISTING) matches Python's `os.replace` on Windows.
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};
    let mut src_w: Vec<u16> = src.as_os_str().encode_wide().collect();
    src_w.push(0);
    let mut dst_w: Vec<u16> = dst.as_os_str().encode_wide().collect();
    dst_w.push(0);
    // SAFETY: `src_w` and `dst_w` are NUL-terminated UTF-16 buffers that outlive the call.
    let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Expand a leading `~` or `~/` or `~\` using `USERPROFILE` / `HOME`.
pub fn expand_user(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Return an absolute path without resolving symlinks/junctions (matching Python `os.path.abspath`).
pub fn abspath(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalize a path and strip Windows verbatim `\\?\` prefix for ordinary drive paths
/// so display paths and root comparisons match Python `Path.resolve()`.
pub fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let canon = fs::canonicalize(path)?;
    Ok(strip_verbatim_prefix(canon))
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            let b = rest.as_bytes();
            if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

// ---------------------------------------------------------------- mcp_sources parity

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadState {
    Ok,
    Missing,
    Unreadable,
    UnsafePath,
    ChangedDuringRead,
    TooLarge,
    Malformed,
}

impl ReadState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReadState::Ok => "ok",
            ReadState::Missing => "missing",
            ReadState::Unreadable => "unreadable",
            ReadState::UnsafePath => "unsafe_path",
            ReadState::ChangedDuringRead => "changed_during_read",
            ReadState::TooLarge => "too_large",
            ReadState::Malformed => "malformed",
        }
    }
}

pub(crate) fn is_windows_device_path(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    static VOL_RE: OnceLock<Regex> = OnceLock::new();
    let vol_re = VOL_RE.get_or_init(|| {
        Regex::new(r"^volume\{[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\}\\[^\\]").unwrap()
    });
    let mut name = path.to_string_lossy().replace('/', "\\").to_lowercase();
    if let Some(rest) = name.strip_prefix(r"\\?\") {
        let rest_owned = rest.to_owned();
        if let Some(unc) = rest_owned.strip_prefix(r"unc\") {
            name = format!(r"\\{unc}");
        } else {
            let b = rest_owned.as_bytes();
            let drive = b.len() >= 3 && b[0].is_ascii_lowercase() && b[1] == b':' && b[2] == b'\\';
            if !drive && !vol_re.is_match(&rest_owned) {
                return true;
            }
            name = rest_owned;
        }
    }
    if name.starts_with(r"\\.\") || name.starts_with(r"\??\") {
        return true;
    }
    if let Some(rest) = name.strip_prefix(r"\\") {
        let mut parts = rest.split('\\');
        let _server = parts.next();
        if let Some(share) = parts.next() {
            let trimmed = share.trim_end_matches([' ', '.']);
            if trimmed == "pipe" || trimmed == "mailslot" {
                return true;
            }
        }
    }
    let basename = name.rsplit('\\').next().unwrap_or("");
    let before_colon = basename.split(':').next().unwrap_or("");
    let leaf = before_colon
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    if matches!(leaf, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") {
        return true;
    }
    for prefix in ["com", "lpt"] {
        if let Some(suffix) = leaf.strip_prefix(prefix) {
            if matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            ) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn path_eq_for_root(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

pub(crate) fn safe_under_root(path: &Path, root: &Path) -> bool {
    let mut cur: Option<&Path> = Some(path);
    while let Some(part) = cur {
        let is_root = path_eq_for_root(part, root);
        match fs::symlink_metadata(part) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return false;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return false;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if is_root {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if is_root {
            return true;
        }
        cur = part.parent();
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
}

#[cfg(unix)]
fn stat_path_nofollow(path: &Path) -> io::Result<(bool, FileStamp)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    let is_reg = meta.file_type().is_file();
    let mtime_ns = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
    Ok((
        is_reg,
        FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ns,
        },
    ))
}

#[cfg(unix)]
fn stat_file(file: &File) -> io::Result<(bool, FileStamp)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    let is_reg = meta.file_type().is_file();
    let mtime_ns = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
    Ok((
        is_reg,
        FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ns,
        },
    ))
}

#[cfg(windows)]
fn stat_handle(handle: windows_sys::Win32::Foundation::HANDLE) -> io::Result<(bool, FileStamp)> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT,
    };
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` holds only integers, so all-zero bytes are valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a writable out-pointer. Both callers hold `handle` open for the
    // call, and the API only reads metadata through it.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let is_reg =
        info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0;
    let ino = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    let size = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
    let mtime_ticks = ((info.ftLastWriteTime.dwHighDateTime as u64) << 32)
        | (info.ftLastWriteTime.dwLowDateTime as u64);
    Ok((
        is_reg,
        FileStamp {
            dev: info.dwVolumeSerialNumber as u64,
            ino,
            size,
            mtime_ns: mtime_ticks as i128,
        },
    ))
}

#[cfg(windows)]
fn stat_path_nofollow(path: &Path) -> io::Result<(bool, FileStamp)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call. The
    // security attributes and template handle may be null.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let res = stat_handle(handle);
    // SAFETY: `CreateFileW` returned this valid handle, this function is its only owner,
    // and nothing uses it afterwards.
    unsafe {
        CloseHandle(handle);
    }
    res
}

#[cfg(windows)]
fn stat_file(file: &File) -> io::Result<(bool, FileStamp)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    stat_handle(file.as_raw_handle() as HANDLE)
}

fn same_file(a: FileStamp, b: FileStamp) -> bool {
    a.ino != 0 && b.ino != 0 && a.dev == b.dev && a.ino == b.ino
}

fn matches_path(path: &Path, opened: FileStamp) -> bool {
    stat_path_nofollow(path)
        .map(|(_, st)| same_file(st, opened))
        .unwrap_or(false)
}

fn open_source_readonly(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)
    }
    #[cfg(windows)]
    {
        OpenOptions::new().read(true).open(path)
    }
}

/// Bounded regular-file read with identity/stability verification (`mcp_sources.read_bytes`).
pub fn read_bytes_bounded(
    path: &Path,
    root: Option<&Path>,
    max_bytes: usize,
) -> (Option<Vec<u8>>, ReadState) {
    if is_windows_device_path(path) {
        return (None, ReadState::UnsafePath);
    }
    for attempt in 0..4 {
        if let Some(r) = root {
            if !safe_under_root(path, r) {
                return (None, ReadState::UnsafePath);
            }
        }
        let (before_reg, before) = match stat_path_nofollow(path) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (None, ReadState::Missing),
            Err(e) if is_retryable_replace_error(&e) => {
                if attempt == 3 {
                    return (None, ReadState::Unreadable);
                }
                thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
                continue;
            }
            Err(_) => return (None, ReadState::Unreadable),
        };
        if !before_reg {
            return (None, ReadState::UnsafePath);
        }
        let file = match open_source_readonly(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (None, ReadState::Missing),
            Err(e) if is_retryable_replace_error(&e) => {
                if attempt == 3 {
                    return (None, ReadState::Unreadable);
                }
                thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
                continue;
            }
            Err(_) => return (None, ReadState::Unreadable),
        };
        let (init_reg, initial) = match stat_file(&file) {
            Ok(v) => v,
            Err(_) => return (None, ReadState::Unreadable),
        };
        if !init_reg {
            return (None, ReadState::UnsafePath);
        }
        if !same_file(before, initial) {
            return (None, ReadState::ChangedDuringRead);
        }
        if let Some(r) = root {
            if !safe_under_root(path, r) || !matches_path(path, initial) {
                return (None, ReadState::ChangedDuringRead);
            }
        }
        let mut raw = Vec::new();
        if let Err(e) = (&file).take((max_bytes + 1) as u64).read_to_end(&mut raw) {
            if is_retryable_replace_error(&e) && attempt < 3 {
                thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
                continue;
            }
            return (None, ReadState::Unreadable);
        }
        let (_, final_st) = match stat_file(&file) {
            Ok(v) => v,
            Err(_) => return (None, ReadState::Unreadable),
        };
        if root.is_some_and(|r| !safe_under_root(path, r))
            || !matches_path(path, initial)
            || !same_file(initial, final_st)
            || initial.size != final_st.size
            || initial.mtime_ns != final_st.mtime_ns
        {
            return (None, ReadState::ChangedDuringRead);
        }
        if raw.len() > max_bytes {
            return (None, ReadState::TooLarge);
        }
        return (Some(raw), ReadState::Ok);
    }
    (None, ReadState::Unreadable)
}

/// Bounded JSON object read with SHA-256 byte digest (`mcp_sources.read_file`).
pub fn read_json_object(
    path: &Path,
    root: Option<&Path>,
    preserve_nonfinite: bool,
) -> (Option<Value>, ReadState, Option<String>) {
    let (raw_opt, state) = read_bytes_bounded(path, root, MCP_MAX_BYTES);
    let Some(raw) = raw_opt else {
        return (None, state, None);
    };
    let mut hasher = Sha256::new();
    hasher.update(&raw);
    let digest = format!("{:x}", hasher.finalize());

    let limits = JsonLimits {
        max_bytes: MCP_MAX_BYTES,
        max_depth: 128,
        allow_bom: false,
        reject_duplicate_keys: true,
        non_finite: if preserve_nonfinite {
            NonFinitePolicy::Preserve
        } else {
            NonFinitePolicy::Null
        },
        max_int_digits: None,
        reject_out_of_range_ints: false,
    };
    match parse_strict(&raw, limits) {
        Ok(v) if v.is_object() => (Some(v), ReadState::Ok, Some(digest)),
        _ => (None, ReadState::Malformed, Some(digest)),
    }
}

pub struct SourceSnapshot {
    pub claude: Option<Value>,
    pub status: Option<Value>,
    pub claude_state: ReadState,
    pub status_state: ReadState,
    pub stable: bool,
}

/// Exact parity with `mcp_sources.snapshot(skill_root)`.
pub fn snapshot_sources(skill_root: &Path) -> Result<SourceSnapshot, io::Error> {
    if !skill_root.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "absolute configured skill root required",
        ));
    }
    let root = match resolve_path(skill_root) {
        Ok(r) if r.is_dir() => r,
        _ => {
            return Ok(SourceSnapshot {
                claude: None,
                status: None,
                claude_state: ReadState::Unreadable,
                status_state: ReadState::Unreadable,
                stable: false,
            });
        }
    };

    let mut pending: Vec<&'static str> = SOURCE_NAMES.to_vec();
    let mut settled: HashMap<&'static str, (Option<Value>, ReadState, Option<String>)> =
        HashMap::new();

    for _attempt in 0..2 {
        let mut first = HashMap::new();
        for &name in &pending {
            let p = root.join("daemon").join(name);
            first.insert(name, read_json_object(&p, Some(&root), true));
        }
        let mut second = HashMap::new();
        for &name in &pending {
            let f_state = first[name].1;
            if matches!(f_state, ReadState::Unreadable | ReadState::UnsafePath) {
                second.insert(
                    name,
                    (first[name].0.clone(), f_state, first[name].2.clone()),
                );
            } else {
                let p = root.join("daemon").join(name);
                second.insert(name, read_json_object(&p, Some(&root), true));
            }
        }
        for &name in &pending {
            let (_, fs, ref fd) = first[name];
            let (_, ss, ref sd) = second[name];
            if fs == ss && fd == sd && ss != ReadState::ChangedDuringRead {
                settled.insert(name, second.remove(name).unwrap());
            }
        }
        pending.retain(|name| !settled.contains_key(name));
        if pending.is_empty() {
            break;
        }
    }
    for &name in &pending {
        settled.insert(name, (None, ReadState::ChangedDuringRead, None));
    }

    let (claude_val, claude_state, _) = settled.remove("claude_meter.json").unwrap();
    let (status_val, status_state, _) = settled.remove("status.json").unwrap();
    Ok(SourceSnapshot {
        claude: if claude_state == ReadState::Ok {
            claude_val
        } else {
            None
        },
        status: if status_state == ReadState::Ok {
            status_val
        } else {
            None
        },
        claude_state,
        status_state,
        stable: pending.is_empty(),
    })
}

// ---------------------------------------------------------------- gate_storage parity (VerifiedDir)

fn validate_component(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid gate storage component",
        ));
    }
    Ok(())
}

#[path = "verified_replace.rs"]
mod verified_replace;

/// Handle-pinned verified directory matching `gate_storage.py` + `gate_storage_windows.py`.
/// Refuses reparse points/symlinks on the directory itself and hardlinked/redirected leaves.
#[derive(Debug)]
pub struct VerifiedDir {
    #[cfg(unix)]
    fd: libc::c_int,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl Drop for VerifiedDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: `fd` was opened for this value, which is its only owner, and `drop` runs once.
        unsafe {
            libc::close(self.fd);
        }
        #[cfg(windows)]
        // SAFETY: `handle` was opened for this value, which is its only owner, and `drop` runs once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

fn validate_directory_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "gate storage requires an absolute directory",
        ));
    }
    Ok(())
}

/// Pin every component of the supplied directory without resolving links.
pub(crate) fn open_verified_dir_nofollow(path: &Path) -> io::Result<VerifiedDir> {
    validate_directory_path(path)?;
    open_verified_dir_platform(path)
}

pub fn open_verified_dir(path: &Path) -> io::Result<VerifiedDir> {
    validate_directory_path(path)?;
    // Resolve parent once (installed skill paths can have junctioned ancestors),
    // then open the daemon directory itself without following it.
    let target = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => resolve_path(parent)?.join(name),
        _ => path.to_path_buf(),
    };
    open_verified_dir_platform(&target)
}

#[cfg(unix)]
fn open_verified_dir_platform(path: &Path) -> io::Result<VerifiedDir> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    fn posix_dir_ok(fd: libc::c_int) -> io::Result<()> {
        // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `st` is a writable `stat`. Callers pass the descriptor of a live `VerifiedDir`.
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if st.st_ino == 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unverified gate storage object",
            ));
        }
        Ok(())
    }

    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_DIRECTORY;
    let root_c = CString::new("/").unwrap();
    // SAFETY: `root_c` is a live NUL-terminated string. Without `O_CREAT` no mode is read.
    let root_fd = unsafe { libc::open(root_c.as_ptr(), flags) };
    if root_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut dir = VerifiedDir { fd: root_fd };
    posix_dir_ok(dir.fd)?;

    for comp in path.components() {
        if let Component::Normal(name) = comp {
            let c_name = CString::new(name.as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
            // SAFETY: `dir` keeps its descriptor open and `c_name` is a live NUL-terminated
            // string. Without `O_CREAT` no mode is read.
            let next = unsafe { libc::openat(dir.fd, c_name.as_ptr(), flags) };
            if next < 0 {
                return Err(io::Error::last_os_error());
            }
            dir = VerifiedDir { fd: next };
            posix_dir_ok(dir.fd)?;
        }
    }
    Ok(dir)
}

#[cfg(unix)]
impl VerifiedDir {
    fn posix_leaf_info(st: &libc::stat) -> io::Result<((u64, u64), u64)> {
        if st.st_ino == 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFREG || st.st_nlink != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unverified gate storage object",
            ));
        }
        #[allow(
            clippy::unnecessary_cast,
            reason = "the widths and signs of these `stat` fields differ between Unix targets"
        )]
        Ok(((st.st_dev as u64, st.st_ino as u64), st.st_size as u64))
    }

    fn leaf(&self, name: &str) -> io::Result<Option<((u64, u64), u64)>> {
        use std::ffi::CString;
        validate_component(name)?;
        let c_name = CString::new(name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in component"))?;
        // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `self` keeps its descriptor open, `c_name` is a live NUL-terminated string,
        // and `st` is a writable `stat`.
        let rc =
            unsafe { libc::fstatat(self.fd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(err);
        }
        Ok(Some(Self::posix_leaf_info(&st)?))
    }

    fn verify_leaf(&self, name: &str, identity: (u64, u64)) -> io::Result<()> {
        match self.leaf(name)? {
            Some((id, _)) if id == identity => Ok(()),
            _ => Err(io::Error::other("gate storage file changed")),
        }
    }

    pub fn append_rotating(
        &self,
        name: &str,
        keep: &str,
        limit: usize,
        text: &str,
    ) -> io::Result<()> {
        use std::ffi::CString;
        use std::os::unix::io::FromRawFd;
        validate_component(name)?;
        validate_component(keep)?;
        if name == keep {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid gate log rotation settings",
            ));
        }
        let c_name = CString::new(name).unwrap();
        let c_keep = CString::new(keep).unwrap();

        if let Some((cur_id, cur_size)) = self.leaf(name)? {
            if cur_size > limit as u64 {
                // SAFETY: `self` keeps its descriptor open and `c_name` is a live NUL-terminated string.
                let rfd = unsafe {
                    libc::openat(
                        self.fd,
                        c_name.as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                        0o600,
                    )
                };
                if rfd < 0 {
                    return Err(io::Error::last_os_error());
                }
                let rotate_res = (|| -> io::Result<()> {
                    // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    // SAFETY: `rfd` stays open until this closure returns and `st` is a writable `stat`.
                    if unsafe { libc::fstat(rfd, &mut st) } != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let (id, _) = Self::posix_leaf_info(&st)?;
                    if id != cur_id {
                        return Err(io::Error::other("gate log changed before rotation"));
                    }
                    let _ = self.leaf(keep)?;
                    self.verify_leaf(name, id)?;
                    // SAFETY: `self` keeps its descriptor open, and `c_name` and `c_keep` are live
                    // NUL-terminated strings that the call only reads.
                    if unsafe { libc::renameat(self.fd, c_name.as_ptr(), self.fd, c_keep.as_ptr()) }
                        != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                })();
                // SAFETY: `rfd` came from `openat` above, has no other owner, and is not used again.
                unsafe { libc::close(rfd) };
                rotate_res?;
            }
        }

        // SAFETY: `self` keeps its descriptor open and `c_name` is a live NUL-terminated
        // string. `O_CREAT` gets its mode argument.
        let afd = unsafe {
            libc::openat(
                self.fd,
                c_name.as_ptr(),
                libc::O_WRONLY
                    | libc::O_CREAT
                    | libc::O_APPEND
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK,
                0o600,
            )
        };
        if afd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` just returned this non-negative descriptor and nothing else owns
        // it, so `file` becomes its only owner.
        let mut file = unsafe { File::from_raw_fd(afd) };
        // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `file` keeps `afd` open and `st` is a writable `stat`.
        if unsafe { libc::fstat(afd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let (id, _) = Self::posix_leaf_info(&st)?;
        self.verify_leaf(name, id)?;
        file.write_all(text.as_bytes())
    }
}

#[cfg(windows)]
mod win_gate {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, WriteFile, BY_HANDLE_FILE_INFORMATION, DELETE,
        FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        OPEN_EXISTING, SYNCHRONIZE,
    };

    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const FILE_OPEN: u32 = 1;
    const FILE_OPEN_IF: u32 = 3;
    const FILE_DIRECTORY_FILE: u32 = 0x01;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_RENAME_INFORMATION: u32 = 10;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: HANDLE,
        object_name: *mut UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        status: isize,
        information: usize,
    }

    #[repr(C)]
    struct FileRenameInfo {
        replace_if_exists: u8,
        root_directory: HANDLE,
        file_name_length: u32,
        file_name: [u16; 1],
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtCreateFile(
            file_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            allocation_size: *const i64,
            file_attributes: u32,
            share_access: u32,
            create_disposition: u32,
            create_options: u32,
            ea_buffer: *mut c_void,
            ea_length: u32,
        ) -> NTSTATUS;

        fn NtSetInformationFile(
            file_handle: HANDLE,
            io_status_block: *mut IoStatusBlock,
            file_information: *const c_void,
            length: u32,
            file_information_class: u32,
        ) -> NTSTATUS;

        fn RtlNtStatusToDosError(status: NTSTATUS) -> u32;
    }

    fn nt_err(status: NTSTATUS) -> io::Error {
        // SAFETY: the call converts one integer status and touches no caller memory.
        let dos = unsafe { RtlNtStatusToDosError(status) };
        io::Error::from_raw_os_error(dos as i32)
    }

    fn verified_info(handle: HANDLE, directory: bool) -> io::Result<((u32, u64), u64)> {
        // SAFETY: `BY_HANDLE_FILE_INFORMATION` holds only integers, so all-zero bytes are valid.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a writable out-pointer. Every caller holds `handle` open for the
        // call, and the API only reads metadata through it.
        let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let is_reparse = (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        if is_reparse || is_dir != directory || (!directory && info.nNumberOfLinks != 1) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "redirected_or_ambiguous_leaf",
            ));
        }
        let index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
        if index == 0 {
            return Err(io::Error::other("gate storage file ID unavailable"));
        }
        let size = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
        Ok(((info.dwVolumeSerialNumber, index), size))
    }

    pub(super) fn open_at(
        parent: HANDLE,
        name: &str,
        access: u32,
        share: u32,
        disposition: u32,
        directory: bool,
    ) -> io::Result<HANDLE> {
        validate_component(name)?;
        let mut utf16: Vec<u16> = name.encode_utf16().collect();
        let byte_len = utf16.len() * 2;
        if byte_len > 65532 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid gate storage component",
            ));
        }
        let mut ustr = UnicodeString {
            length: byte_len as u16,
            maximum_length: byte_len as u16,
            buffer: utf16.as_mut_ptr(),
        };
        let mut attrs = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: parent,
            object_name: &mut ustr,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        let options = FILE_OPEN_REPARSE_POINT
            | FILE_SYNCHRONOUS_IO_NONALERT
            | if directory {
                FILE_DIRECTORY_FILE
            } else {
                FILE_NON_DIRECTORY_FILE
            };
        // SAFETY: `attrs`, `ustr` and the `utf16` buffer they point to all outlive the call,
        // `byte_len` is the exact size of that buffer, and `handle` and `iosb` are writable.
        // `FILE_SYNCHRONOUS_IO_NONALERT` means the kernel is done with `iosb` on return.
        // Callers keep `parent` open for the call.
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                access | SYNCHRONIZE,
                &mut attrs,
                &mut iosb,
                std::ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                share,
                disposition,
                options,
                std::ptr::null_mut(),
                0,
            )
        };
        if status < 0 {
            return Err(nt_err(status));
        }
        Ok(handle)
    }

    pub fn open_dir(path: &Path) -> io::Result<VerifiedDir> {
        let mut comps = path.components().peekable();
        let mut anchor = PathBuf::new();
        while let Some(c) = comps.peek() {
            match c {
                Component::Prefix(_) | Component::RootDir => {
                    anchor.push(c.as_os_str());
                    comps.next();
                }
                _ => break,
            }
        }
        if anchor.as_os_str().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing anchor",
            ));
        }
        let mut wide: Vec<u16> = anchor.as_os_str().encode_wide().collect();
        wide.push(0);
        let access = FILE_READ_ATTRIBUTES | FILE_TRAVERSE;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call. The
        // security attributes and template handle may be null.
        let mut handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                share,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        if let Err(e) = verified_info(handle, true) {
            // SAFETY: `handle` is open, owned only by this function, and not used after the return.
            unsafe { CloseHandle(handle) };
            return Err(e);
        }
        for comp in comps {
            let Component::Normal(os_name) = comp else {
                continue;
            };
            let name = os_name.to_str().ok_or_else(|| {
                // SAFETY: `handle` is open, owned only by this function, and `?` returns right
                // after this closure, so it is not used again.
                unsafe { CloseHandle(handle) };
                io::Error::new(io::ErrorKind::InvalidInput, "non-utf8 path component")
            })?;
            let next = match open_at(handle, name, access, share, FILE_OPEN, true) {
                Ok(h) => h,
                Err(e) => {
                    // SAFETY: `handle` is open, owned only by this function, and not used after the return.
                    unsafe { CloseHandle(handle) };
                    return Err(e);
                }
            };
            // SAFETY: `next` is open, so the parent is no longer needed. This function is its
            // only owner, and the next line replaces the closed value.
            unsafe { CloseHandle(handle) };
            handle = next;
            if let Err(e) = verified_info(handle, true) {
                // SAFETY: `handle` is open, owned only by this function, and not used after the return.
                unsafe { CloseHandle(handle) };
                return Err(e);
            }
        }
        Ok(VerifiedDir { handle })
    }

    pub fn leaf(dir: HANDLE, name: &str) -> io::Result<Option<((u32, u64), u64)>> {
        let h = match open_at(
            dir,
            name,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            false,
        ) {
            Ok(h) => h,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let res = verified_info(h, false);
        // SAFETY: `open_at` returned this handle to this function alone, and it is not used again.
        unsafe { CloseHandle(h) };
        res.map(Some)
    }

    fn verify_leaf(dir: HANDLE, name: &str, identity: (u32, u64)) -> io::Result<()> {
        match leaf(dir, name)? {
            Some((id, _)) if id == identity => Ok(()),
            _ => Err(io::Error::other("gate storage file changed")),
        }
    }

    #[cfg(test)]
    pub(super) fn rename_name_offset() -> usize {
        std::mem::offset_of!(FileRenameInfo, file_name)
    }

    #[cfg(test)]
    pub(super) fn rename_align() -> usize {
        std::mem::align_of::<FileRenameInfo>()
    }

    pub(super) fn build_rename_buffer(
        dir: HANDLE,
        destination: &str,
    ) -> io::Result<(Vec<u64>, usize)> {
        validate_component(destination)?;
        let utf16: Vec<u16> = destination.encode_utf16().collect();
        let name_bytes = utf16.len() * 2;
        if name_bytes > 65532 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid gate storage component",
            ));
        }
        let name_offset = std::mem::offset_of!(FileRenameInfo, file_name);
        let total = std::mem::size_of::<FileRenameInfo>().max(name_offset + name_bytes);
        const {
            assert!(std::mem::align_of::<u64>() >= std::mem::align_of::<FileRenameInfo>());
        }
        let words = total.div_ceil(std::mem::size_of::<u64>());
        let mut buf = vec![0u64; words];
        let info = buf.as_mut_ptr().cast::<FileRenameInfo>();
        // SAFETY: `buf` is zeroed, aligned for `FileRenameInfo` (asserted above) and at
        // least `total` bytes long, which covers both the structure and the name at
        // `name_offset`. Writing fields one by one keeps the zeroed padding initialized.
        // `utf16` holds `name_bytes` readable bytes in a separate allocation.
        unsafe {
            (*info).replace_if_exists = 1;
            (*info).root_directory = dir;
            (*info).file_name_length = name_bytes as u32;
            std::ptr::copy_nonoverlapping(
                utf16.as_ptr().cast::<u8>(),
                buf.as_mut_ptr().cast::<u8>().add(name_offset),
                name_bytes,
            );
        }
        Ok((buf, total))
    }

    pub(super) fn replace(dir: HANDLE, handle: HANDLE, destination: &str) -> io::Result<()> {
        let (buf, total) = build_rename_buffer(dir, destination)?;
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        // SAFETY: `buf` is 8-byte aligned, holds at least `total` bytes laid out as the
        // rename structure, and outlives the call. `iosb` is writable. `open_at` opens
        // handles for synchronous I/O, so the kernel is done with both on return.
        let status = unsafe {
            NtSetInformationFile(
                handle,
                &mut iosb,
                buf.as_ptr() as *const c_void,
                total as u32,
                FILE_RENAME_INFORMATION,
            )
        };
        if status < 0 {
            return Err(nt_err(status));
        }
        Ok(())
    }

    pub fn append_rotating(
        dir: HANDLE,
        name: &str,
        keep: &str,
        limit: usize,
        text: &str,
    ) -> io::Result<()> {
        validate_component(name)?;
        validate_component(keep)?;
        if name.eq_ignore_ascii_case(keep) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid gate log rotation settings",
            ));
        }
        if let Some((cur_id, cur_size)) = leaf(dir, name)? {
            if cur_size > limit as u64 {
                let rh = open_at(
                    dir,
                    name,
                    FILE_READ_ATTRIBUTES | DELETE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    FILE_OPEN,
                    false,
                )?;
                let rot_res = (|| -> io::Result<()> {
                    let (id, _) = verified_info(rh, false)?;
                    if id != cur_id {
                        return Err(io::Error::other("gate log changed before rotation"));
                    }
                    let _ = leaf(dir, keep)?;
                    verify_leaf(dir, name, id)?;
                    replace(dir, rh, keep)
                })();
                // SAFETY: `open_at` returned `rh` to this function alone, and it is not used again.
                unsafe { CloseHandle(rh) };
                rot_res?;
            }
        }
        let ah = open_at(
            dir,
            name,
            FILE_READ_ATTRIBUTES | FILE_APPEND_DATA,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_OPEN_IF,
            false,
        )?;
        let app_res = (|| -> io::Result<()> {
            let (id, _) = verified_info(ah, false)?;
            verify_leaf(dir, name, id)?;
            let bytes = text.as_bytes();
            let mut written: u32 = 0;
            // SAFETY: `ah` is open until after this closure, `bytes` is readable for the length
            // passed, and `written` is writable. A null OVERLAPPED is valid because `open_at`
            // opens the handle for synchronous I/O.
            let ok = unsafe {
                WriteFile(
                    ah,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written as usize != bytes.len() {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        // SAFETY: `open_at` returned `ah` to this function alone, and it is not used again.
        unsafe { CloseHandle(ah) };
        app_res
    }
}

#[cfg(windows)]
fn open_verified_dir_platform(path: &Path) -> io::Result<VerifiedDir> {
    win_gate::open_dir(path)
}

#[cfg(windows)]
impl VerifiedDir {
    pub fn append_rotating(
        &self,
        name: &str,
        keep: &str,
        limit: usize,
        text: &str,
    ) -> io::Result<()> {
        win_gate::append_rotating(self.handle, name, keep, limit, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn win_file_rename_info_buffer_is_8_byte_aligned_and_well_formed() {
        use windows_sys::Win32::Foundation::HANDLE;
        let sentinel = 0x1234usize as HANDLE;
        let name_offset = win_gate::rename_name_offset();
        let required_align = win_gate::rename_align();
        for dest in ["a", "log.1", "dispatch_gate_hook.log.1"] {
            let (buf, total) = win_gate::build_rename_buffer(sentinel, dest).unwrap();
            let addr = buf.as_ptr() as usize;
            assert_eq!(addr % 8, 0, "buffer not 8-byte aligned for {dest}");
            assert_eq!(
                addr % required_align,
                0,
                "buffer not aligned for FileRenameInfo ({required_align}) for {dest}"
            );
            assert!(buf.len() * std::mem::size_of::<u64>() >= total);
            let expected_utf16: Vec<u16> = dest.encode_utf16().collect();
            let expected_bytes = expected_utf16.len() * 2;
            // SAFETY: `buf` outlives the slice and holds at least `total` bytes (asserted above).
            // The vector starts zeroed and only whole fields are written over it, so every
            // byte, padding included, is initialized.
            let raw_bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), total) };
            assert_eq!(raw_bytes[0], 1);
            let name_slice = &raw_bytes[name_offset..name_offset + expected_bytes];
            let actual_utf16: Vec<u16> = name_slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_ne_bytes(*c))
                .collect();
            assert_eq!(actual_utf16, expected_utf16);
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_open_verified_dir_closes_fd_on_nul_component() {
        use std::ffi::{CString, OsStr};
        use std::os::unix::ffi::OsStrExt;
        let dev_null = CString::new("/dev/null").unwrap();
        // SAFETY: `dev_null` is a live NUL-terminated string. Without `O_CREAT` no mode is read.
        let probe_before = unsafe { libc::open(dev_null.as_ptr(), libc::O_RDONLY) };
        assert!(probe_before >= 0);
        // SAFETY: `open` above returned this descriptor, and it is not used as a file again.
        unsafe { libc::close(probe_before) };

        // Canonicalize temp_dir so symlinked ancestors (e.g. macOS `/tmp` -> `/private/tmp`)
        // do not fail early with NotADirectory before reaching the NUL component.
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let bad = base.join(OsStr::from_bytes(b"bad\0dir"));
        for _ in 0..128 {
            let err = open_verified_dir_platform(&bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        // SAFETY: `dev_null` is a live NUL-terminated string. Without `O_CREAT` no mode is read.
        let probe_after = unsafe { libc::open(dev_null.as_ptr(), libc::O_RDONLY) };
        assert!(probe_after >= 0);
        // SAFETY: `open` above returned this descriptor, and it is not used as a file again.
        unsafe { libc::close(probe_after) };
        assert!(
            probe_after < probe_before + 64,
            "fd leaked on CString::new error: before={probe_before} after={probe_after}"
        );
    }
}
