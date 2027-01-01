//! Bounded, read-only, symlink/reparse-point/device-path safe local source reader.
//!
//! Mirrors the safety invariants of `mcp_sources.py`:
//! - Never writes, creates, or locks files.
//! - Rejects symlinks, Windows junctions/reparse points, and Windows device paths.
//! - Enforces a strict byte cap (`MAX_SOURCE_BYTES = 4 MiB`).
//! - Detects concurrent file modification during reads (`changed_during_read`).

use crate::strict_json::{parse_strict_bytes, MAX_FILE_JSON_DEPTH};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

/// Win32 `FILE_ATTRIBUTE_REPARSE_POINT`: set on symlinks, junctions and other
/// reparse points. Defined once here so every reparse check shares it.
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

pub const MAX_SOURCE_BYTES: usize = 4 << 20;
pub const CLAUDE_METER_FILE: &str = "claude_meter.json";
pub const DAEMON_STATUS_FILE: &str = "status.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    Ok,
    Missing,
    Unreadable,
    UnsafePath,
    ChangedDuringRead,
    TooLarge,
    Malformed,
}

impl SourceState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::Unreadable => "unreadable",
            Self::UnsafePath => "unsafe_path",
            Self::ChangedDuringRead => "changed_during_read",
            Self::TooLarge => "too_large",
            Self::Malformed => "malformed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ByteRead {
    pub bytes: Option<Vec<u8>>,
    pub state: SourceState,
    pub mtime: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct JsonRead {
    pub value: Option<Value>,
    pub state: SourceState,
    pub digest: Option<String>,
    pub mtime: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct DaemonSnapshot {
    pub claude: Option<Value>,
    pub claude_state: SourceState,
    pub status: Option<Value>,
    pub status_state: SourceState,
}

/// Detect Windows reserved device paths and DOS device names (`CON`, `NUL`, `PRN`, `COM1`, pipes, etc.).
pub fn is_windows_device_path(path: &Path) -> bool {
    static VOLUME_SUBPATH: OnceLock<Regex> = OnceLock::new();
    let volume_re = VOLUME_SUBPATH.get_or_init(|| {
        Regex::new(r"^volume\{[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\}\\[^\\]").unwrap()
    });

    let raw = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let mut name = raw.as_str();
    let owned_unc: String;
    if let Some(rest) = name.strip_prefix(r"\\?\") {
        if let Some(unc_rest) = rest.strip_prefix(r"unc\") {
            owned_unc = format!(r"\\{unc_rest}");
            name = owned_unc.as_str();
        } else {
            let bytes = rest.as_bytes();
            let drive_ok = bytes.len() >= 3
                && bytes[0].is_ascii_lowercase()
                && bytes[1] == b':'
                && bytes[2] == b'\\';
            if !drive_ok && !volume_re.is_match(rest) {
                return true;
            }
            name = rest;
        }
    }
    if name.starts_with(r"\\.\") || name.starts_with(r"\??\") {
        return true;
    }
    if let Some(rest) = name.strip_prefix(r"\\") {
        // UNC: \\server\share\...
        let mut parts = rest.split('\\');
        let _server = parts.next();
        if let Some(share) = parts.next() {
            let clean_share = share.trim_end_matches([' ', '.']);
            if clean_share == "pipe" || clean_share == "mailslot" {
                return true;
            }
        }
    }
    let leaf = name.rsplit('\\').next().unwrap_or(name);
    let stem = leaf
        .split(':')
        .next()
        .unwrap_or("")
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    is_dos_device_stem(stem)
}

fn is_dos_device_stem(stem: &str) -> bool {
    matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || is_numbered_dos_device(stem, "com")
        || is_numbered_dos_device(stem, "lpt")
}

fn is_numbered_dos_device(stem: &str, prefix: &str) -> bool {
    if let Some(rest) = stem.strip_prefix(prefix) {
        let mut chars = rest.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            return ch.is_ascii_digit() || matches!(ch, '\u{00b9}' | '\u{00b2}' | '\u{00b3}');
        }
    }
    false
}

fn is_reparse_or_symlink(path: &Path) -> Result<bool, std::io::Error> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0))
    }
    #[cfg(not(windows))]
    {
        Ok(meta.file_type().is_symlink())
    }
}

fn has_parent_dir(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

/// Verify that `path` is lexically under `root` (with no `..` components) and no component
/// between `root` and `path` (inclusive) is a symlink or Windows reparse point.
pub fn is_safe_under_root(path: &Path, root: &Path) -> bool {
    if has_parent_dir(path) {
        return false;
    }
    let mut cur: Option<&Path> = Some(path);
    while let Some(part) = cur {
        match is_reparse_or_symlink(part) {
            Ok(true) => return false,
            Ok(false) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if part == root {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if part == root {
            return true;
        }
        cur = part.parent();
    }
    false
}

/// Verify that no component of `path` is a symlink or Windows reparse point.
///
/// When `root` is `Some(r)`, enforces `is_safe_under_root(path, r)`.
/// When `root` is `None`, anchors at the filesystem path root and checks every component
/// from `path` up to the path root.
pub fn is_safe_path(path: &Path, root: Option<&Path>) -> bool {
    if let Some(r) = root {
        return is_safe_under_root(path, r);
    }
    if has_parent_dir(path) {
        return false;
    }
    let anchored: Cow<'_, Path> = if path.is_absolute() {
        Cow::Borrowed(path)
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return false;
        };
        Cow::Owned(cwd.join(path))
    };
    if has_parent_dir(&anchored) {
        return false;
    }
    let mut cur: Option<&Path> = Some(&anchored);
    let mut reached_root = false;
    while let Some(part) = cur {
        let is_root = part.parent().is_none();
        match is_reparse_or_symlink(part) {
            Ok(true) => return false,
            Ok(false) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if is_root {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if is_root {
            reached_root = true;
            break;
        }
        cur = part.parent();
    }
    reached_root
}

/// Resolve an absolute existing directory root safely (refuses relative paths and non-directories).
pub fn resolve_skill_root(skill_root: &Path) -> Option<PathBuf> {
    if !skill_root.is_absolute() {
        return None;
    }
    if cfg!(windows) && is_windows_device_path(skill_root) {
        return None;
    }
    let resolved = fs::canonicalize(skill_root).ok()?;
    let meta = fs::symlink_metadata(&resolved).ok()?;
    if !meta.is_dir() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
    }
    Some(resolved)
}

fn metadata_mtime_secs(meta: &Metadata) -> Option<f64> {
    let modified = meta.modified().ok()?;
    match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => Some(d.as_secs_f64()),
        Err(_) => None,
    }
}

fn metadata_mtime_key(meta: &Metadata) -> Option<(i128, u32)> {
    let modified = meta.modified().ok()?;
    match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => Some((d.as_secs() as i128, d.subsec_nanos())),
        Err(e) => {
            let d = e.duration();
            Some((-(d.as_secs() as i128), d.subsec_nanos()))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    volume: u64,
    index: u64,
}

impl FileIdentity {
    fn matches(self, other: Self) -> bool {
        self.index != 0 && other.index != 0 && self == other
    }
}

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms, reason = "types keep their Win32 names, such as HANDLE")]
#[allow(unsafe_code, reason = "audited FFI module: reads file identity through kernel32")]
mod win_identity {
    use super::FileIdentity;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::ptr;

    type HANDLE = *mut c_void;
    type BOOL = i32;
    type DWORD = u32;

    const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
    const FILE_READ_ATTRIBUTES: DWORD = 0x0080;
    const FILE_SHARE_READ: DWORD = 0x0000_0001;
    const FILE_SHARE_WRITE: DWORD = 0x0000_0002;
    const FILE_SHARE_DELETE: DWORD = 0x0000_0004;
    const OPEN_EXISTING: DWORD = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: DWORD = 0x0200_0000;
    pub const FILE_FLAG_OPEN_REPARSE_POINT: DWORD = 0x0020_0000;
    use super::FILE_ATTRIBUTE_REPARSE_POINT;
    const FILE_ATTRIBUTE_DIRECTORY: DWORD = 0x0010;
    const FILE_TYPE_DISK: DWORD = 0x0001;

    #[repr(C)]
    #[derive(Default)]
    struct FILETIME {
        dw_low_date_time: DWORD,
        dw_high_date_time: DWORD,
    }

    #[repr(C)]
    #[derive(Default)]
    struct BY_HANDLE_FILE_INFORMATION {
        dw_file_attributes: DWORD,
        ft_creation_time: FILETIME,
        ft_last_access_time: FILETIME,
        ft_last_write_time: FILETIME,
        dw_volume_serial_number: DWORD,
        n_file_size_high: DWORD,
        n_file_size_low: DWORD,
        n_number_of_links: DWORD,
        n_file_index_high: DWORD,
        n_file_index_low: DWORD,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: DWORD,
            dw_share_mode: DWORD,
            lp_security_attributes: *mut c_void,
            dw_creation_disposition: DWORD,
            dw_flags_and_attributes: DWORD,
            h_template_file: HANDLE,
        ) -> HANDLE;
        fn GetFileInformationByHandle(
            h_file: HANDLE,
            lp_file_information: *mut BY_HANDLE_FILE_INFORMATION,
        ) -> BOOL;
        fn GetFileType(h_file: HANDLE) -> DWORD;
        fn CloseHandle(h_object: HANDLE) -> BOOL;
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: self.0 is a valid Win32 handle opened by CreateFileW.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn query_handle(handle: HANDLE) -> io::Result<(FileIdentity, bool)> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: handle is valid for the duration of this call; info is initialized.
        let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: handle is valid for the duration of this call.
        let ftype = unsafe { GetFileType(handle) };
        let id = FileIdentity {
            volume: u64::from(info.dw_volume_serial_number),
            index: (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low),
        };
        let is_regular_non_reparse = ftype == FILE_TYPE_DISK
            && (info.dw_file_attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY))
                == 0;
        Ok((id, is_regular_non_reparse))
    }

    pub fn stat_path_identity(path: &Path) -> io::Result<(FileIdentity, bool)> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains embedded NUL",
            ));
        }
        wide.push(0);
        // SAFETY: wide is NUL-terminated UTF-16; returned handle is checked and wrapped in OwnedHandle.
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let guard = OwnedHandle(raw);
        query_handle(guard.0)
    }

    pub fn handle_identity(file: &File) -> io::Result<(FileIdentity, bool)> {
        query_handle(file.as_raw_handle() as HANDLE)
    }
}

fn stat_path_identity(path: &Path) -> io::Result<(FileIdentity, bool)> {
    #[cfg(windows)]
    {
        win_identity::stat_path_identity(path)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        Ok((
            FileIdentity {
                volume: meta.dev(),
                index: meta.ino(),
            },
            meta.file_type().is_file(),
        ))
    }
}

fn handle_identity(file: &File) -> io::Result<(FileIdentity, bool)> {
    #[cfg(windows)]
    {
        win_identity::handle_identity(file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok((
            FileIdentity {
                volume: meta.dev(),
                index: meta.ino(),
            },
            meta.file_type().is_file(),
        ))
    }
}

/// Cache only regular, identifiable files under the same no-link rules as read_bytes.
pub(crate) fn cache_stamp(path: &Path, root: &Path) -> Option<(std::time::SystemTime, u64, u64, u64)> {
    if !is_safe_under_root(path, root) {
        return None;
    }
    let (id, regular) = stat_path_identity(path).ok()?;
    let meta = fs::symlink_metadata(path).ok()?;
    if !regular || id.index == 0 || !meta.is_file() {
        return None;
    }
    Some((meta.modified().ok()?, meta.len(), id.volume, id.index))
}

fn is_transient_share_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION (32) or ERROR_LOCK_VIOLATION (33)
        if matches!(err.raw_os_error(), Some(32) | Some(33)) {
            return true;
        }
    }
    false
}

fn open_readonly(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(win_identity::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

/// Read one bounded regular file safely with transient retry on Windows sharing violations.
pub fn read_bytes(path: &Path, root: Option<&Path>, max_bytes: usize) -> ByteRead {
    if cfg!(windows) && is_windows_device_path(path) {
        return ByteRead {
            bytes: None,
            state: SourceState::UnsafePath,
            mtime: None,
        };
    }

    for attempt in 0..4u32 {
        if !is_safe_path(path, root) {
            return ByteRead {
                bytes: None,
                state: SourceState::UnsafePath,
                mtime: None,
            };
        }
        let (before_id, before_is_regular) = match stat_path_identity(path) {
            Ok(v) => v,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Missing,
                    mtime: None,
                };
            }
            Err(err) if is_transient_share_error(&err) => {
                if attempt == 3 {
                    return ByteRead {
                        bytes: None,
                        state: SourceState::Unreadable,
                        mtime: None,
                    };
                }
                thread::sleep(Duration::from_millis(50 * u64::from(attempt + 1)));
                continue;
            }
            Err(_) => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Unreadable,
                    mtime: None,
                };
            }
        };

        if !before_is_regular {
            return ByteRead {
                bytes: None,
                state: SourceState::UnsafePath,
                mtime: None,
            };
        }

        let mut file = match open_readonly(path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Missing,
                    mtime: None,
                };
            }
            Err(err) if is_transient_share_error(&err) => {
                if attempt == 3 {
                    return ByteRead {
                        bytes: None,
                        state: SourceState::Unreadable,
                        mtime: None,
                    };
                }
                thread::sleep(Duration::from_millis(50 * u64::from(attempt + 1)));
                continue;
            }
            Err(_) => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Unreadable,
                    mtime: None,
                };
            }
        };

        let (initial_id, initial_is_regular) = match handle_identity(&file) {
            Ok(v) => v,
            Err(_) => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Unreadable,
                    mtime: None,
                };
            }
        };
        let initial = match file.metadata() {
            Ok(m) => m,
            Err(_) => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Unreadable,
                    mtime: None,
                };
            }
        };
        if !initial_is_regular || !initial.file_type().is_file() {
            return ByteRead {
                bytes: None,
                state: SourceState::UnsafePath,
                mtime: None,
            };
        }
        if !before_id.matches(initial_id) {
            return ByteRead {
                bytes: None,
                state: SourceState::ChangedDuringRead,
                mtime: None,
            };
        }
        if !is_safe_path(path, root)
            || !matches!(stat_path_identity(path), Ok((mid_id, true)) if initial_id.matches(mid_id))
        {
            return ByteRead {
                bytes: None,
                state: SourceState::ChangedDuringRead,
                mtime: None,
            };
        }

        let cap = max_bytes.saturating_add(1);
        let mut buf = Vec::new();
        if let Err(err) = file.by_ref().take(cap as u64).read_to_end(&mut buf) {
            if is_transient_share_error(&err) && attempt < 3 {
                thread::sleep(Duration::from_millis(50 * u64::from(attempt + 1)));
                continue;
            }
            return ByteRead {
                bytes: None,
                state: SourceState::Unreadable,
                mtime: None,
            };
        }

        let (final_id, final_is_regular) = match handle_identity(&file) {
            Ok(v) => v,
            Err(_) => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Unreadable,
                    mtime: None,
                };
            }
        };
        let final_meta = match file.metadata() {
            Ok(m) => m,
            Err(_) => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::Unreadable,
                    mtime: None,
                };
            }
        };
        let (path_after_id, after_is_regular) = match stat_path_identity(path) {
            Ok(v) => v,
            Err(_) => {
                return ByteRead {
                    bytes: None,
                    state: SourceState::ChangedDuringRead,
                    mtime: None,
                };
            }
        };

        if !is_safe_path(path, root)
            || !final_is_regular
            || !after_is_regular
            || !initial_id.matches(final_id)
            || !initial_id.matches(path_after_id)
            || initial.len() != final_meta.len()
            || metadata_mtime_key(&initial) != metadata_mtime_key(&final_meta)
        {
            return ByteRead {
                bytes: None,
                state: SourceState::ChangedDuringRead,
                mtime: None,
            };
        }

        if buf.len() > max_bytes {
            return ByteRead {
                bytes: None,
                state: SourceState::TooLarge,
                mtime: metadata_mtime_secs(&final_meta),
            };
        }

        return ByteRead {
            bytes: Some(buf),
            state: SourceState::Ok,
            mtime: metadata_mtime_secs(&final_meta),
        };
    }

    ByteRead {
        bytes: None,
        state: SourceState::Unreadable,
        mtime: None,
    }
}

/// Failure modes for append-only writes to a regular file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendFileError {
    Missing,
    UnsafePath,
    ChangedDuringWrite,
    Io(String),
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(win_identity::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

/// Append `payload` to an existing plain regular file without following symlinks or reparse points.
///
/// Verifies path safety and file identity before and after open (TOCTOU-hardened), retries
/// transient Windows sharing violations, and flushes data to disk.
pub fn append_regular_file(path: &Path, payload: &[u8]) -> Result<(), AppendFileError> {
    use std::io::Write;

    if cfg!(windows) && is_windows_device_path(path) {
        return Err(AppendFileError::UnsafePath);
    }

    const APPEND_RETRY_ATTEMPTS: u32 = 4;
    const APPEND_RETRY_STEP_MS: u64 = 50;

    for attempt in 0..APPEND_RETRY_ATTEMPTS {
        if !is_safe_path(path, None) {
            return Err(AppendFileError::UnsafePath);
        }
        let (before_id, before_is_regular) = match stat_path_identity(path) {
            Ok(v) => v,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(AppendFileError::Missing);
            }
            Err(err) if is_transient_share_error(&err) && attempt + 1 < APPEND_RETRY_ATTEMPTS => {
                thread::sleep(Duration::from_millis(
                    APPEND_RETRY_STEP_MS * u64::from(attempt + 1),
                ));
                continue;
            }
            Err(err) => return Err(AppendFileError::Io(err.to_string())),
        };
        if !before_is_regular {
            return Err(AppendFileError::UnsafePath);
        }

        let mut file = match open_append(path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(AppendFileError::Missing);
            }
            Err(err) if is_transient_share_error(&err) && attempt + 1 < APPEND_RETRY_ATTEMPTS => {
                thread::sleep(Duration::from_millis(
                    APPEND_RETRY_STEP_MS * u64::from(attempt + 1),
                ));
                continue;
            }
            Err(err) => return Err(AppendFileError::Io(err.to_string())),
        };

        let (opened_id, opened_is_regular) =
            handle_identity(&file).map_err(|e| AppendFileError::Io(e.to_string()))?;
        let opened_meta = file
            .metadata()
            .map_err(|e| AppendFileError::Io(e.to_string()))?;
        if !opened_is_regular || !opened_meta.file_type().is_file() {
            return Err(AppendFileError::UnsafePath);
        }
        if !before_id.matches(opened_id) {
            return Err(AppendFileError::ChangedDuringWrite);
        }
        if !is_safe_path(path, None)
            || !matches!(stat_path_identity(path), Ok((mid_id, true)) if opened_id.matches(mid_id))
        {
            return Err(AppendFileError::ChangedDuringWrite);
        }

        file.write_all(payload)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_data())
            .map_err(|e| AppendFileError::Io(e.to_string()))?;
        return Ok(());
    }

    Err(AppendFileError::Io(
        "could not open file for append after retries".to_owned(),
    ))
}

/// Read one bounded JSON object file and compute its SHA-256 hex digest.
pub fn read_json_object(path: &Path, root: Option<&Path>) -> JsonRead {
    let raw = read_bytes(path, root, MAX_SOURCE_BYTES);
    let Some(bytes) = raw.bytes else {
        return JsonRead {
            value: None,
            state: raw.state,
            digest: None,
            mtime: raw.mtime,
        };
    };
    let digest = hex::encode(Sha256::digest(&bytes));
    match parse_strict_bytes(&bytes, MAX_FILE_JSON_DEPTH) {
        Ok(val @ Value::Object(_)) => JsonRead {
            value: Some(val),
            state: SourceState::Ok,
            digest: Some(digest),
            mtime: raw.mtime,
        },
        _ => JsonRead {
            value: None,
            state: SourceState::Malformed,
            digest: Some(digest),
            mtime: raw.mtime,
        },
    }
}

/// Read `daemon/claude_meter.json` and `daemon/status.json` using two-pass observed stability
/// with one retry, retaining each independently stable source.
pub fn snapshot_daemon_sources(skill_root: &Path) -> DaemonSnapshot {
    let Some(root) = resolve_skill_root(skill_root) else {
        return DaemonSnapshot {
            claude: None,
            claude_state: SourceState::Unreadable,
            status: None,
            status_state: SourceState::Unreadable,
        };
    };

    let read_one = |name: &str| read_json_object(&root.join("daemon").join(name), Some(&root));
    let mut claude_settled: Option<JsonRead> = None;
    let mut status_settled: Option<JsonRead> = None;

    for _attempt in 0..2 {
        let c1 = if claude_settled.is_none() {
            Some(read_one(CLAUDE_METER_FILE))
        } else {
            None
        };
        let s1 = if status_settled.is_none() {
            Some(read_one(DAEMON_STATUS_FILE))
        } else {
            None
        };

        if let Some(first) = c1 {
            let second = if matches!(first.state, SourceState::Unreadable | SourceState::UnsafePath)
            {
                first.clone()
            } else {
                read_one(CLAUDE_METER_FILE)
            };
            if first.state == second.state
                && first.digest == second.digest
                && second.state != SourceState::ChangedDuringRead
            {
                claude_settled = Some(second);
            }
        }
        if let Some(first) = s1 {
            let second = if matches!(first.state, SourceState::Unreadable | SourceState::UnsafePath)
            {
                first.clone()
            } else {
                read_one(DAEMON_STATUS_FILE)
            };
            if first.state == second.state
                && first.digest == second.digest
                && second.state != SourceState::ChangedDuringRead
            {
                status_settled = Some(second);
            }
        }

        if claude_settled.is_some() && status_settled.is_some() {
            break;
        }
    }

    let c = claude_settled.unwrap_or(JsonRead {
        value: None,
        state: SourceState::ChangedDuringRead,
        digest: None,
        mtime: None,
    });
    let s = status_settled.unwrap_or(JsonRead {
        value: None,
        state: SourceState::ChangedDuringRead,
        digest: None,
        mtime: None,
    });

    DaemonSnapshot {
        claude: if c.state == SourceState::Ok {
            c.value
        } else {
            None
        },
        claude_state: c.state,
        status: if s.state == SourceState::Ok {
            s.value
        } else {
            None
        },
        status_state: s.state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    static SRC_TEST_ID: AtomicUsize = AtomicUsize::new(0);

    struct LocalTmp(PathBuf);

    impl LocalTmp {
        fn new(label: &str) -> Self {
            let n = SRC_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let base = {
                let raw = std::env::temp_dir();
                #[cfg(unix)]
                {
                    fs::canonicalize(&raw).unwrap_or(raw)
                }
                #[cfg(not(unix))]
                {
                    raw
                }
            };
            let dir = base.join(format!(
                "fw_mcp_src_test_{}_{}_{}",
                std::process::id(),
                label,
                n
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for LocalTmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_os_file_identity_distinguishes_same_size_and_mtime() {
        let tmp = LocalTmp::new("file_id");
        let a = tmp.0.join("a.txt");
        let b = tmp.0.join("b.txt");
        fs::write(&a, b"same-content").expect("write a");
        fs::write(&b, b"same-content").expect("write b");

        // Force identical mtime on both files so length+mtime would falsely match.
        let fixed_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::OpenOptions::new()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(fixed_time)
            .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&b)
            .unwrap()
            .set_modified(fixed_time)
            .unwrap();

        let (id_a, reg_a) = stat_path_identity(&a).expect("stat a");
        let (id_b, reg_b) = stat_path_identity(&b).expect("stat b");
        assert!(reg_a && reg_b);
        assert_ne!(id_a.index, 0);
        assert_ne!(id_b.index, 0);
        assert!(
            !id_a.matches(id_b),
            "distinct files with identical length and mtime must have distinct OS file identities"
        );

        let f_a = open_readonly(&a).expect("open a");
        let (handle_a, h_reg_a) = handle_identity(&f_a).expect("handle identity a");
        assert!(h_reg_a);
        assert!(id_a.matches(handle_a));
    }

    #[test]
    fn test_read_bytes_without_root_rejects_parent_dir_and_reparse_components() {
        let tmp = LocalTmp::new("reparse_no_root");
        let target_dir = tmp.0.join("real");
        fs::create_dir_all(&target_dir).expect("create real dir");
        let real_file = target_dir.join("queue.md");
        fs::write(&real_file, b"# To-Do\n").expect("write queue");

        // Regular path with root=None succeeds
        let ok = read_bytes(&real_file, None, MAX_SOURCE_BYTES);
        assert_eq!(ok.state, SourceState::Ok);
        assert_eq!(ok.bytes.as_deref(), Some(b"# To-Do\n".as_slice()));

        // ParentDir traversal rejected even with root=None
        let dotdot = target_dir.join("..").join("real").join("queue.md");
        assert!(!is_safe_path(&dotdot, None));
        let bad_dotdot = read_bytes(&dotdot, None, MAX_SOURCE_BYTES);
        assert_eq!(bad_dotdot.state, SourceState::UnsafePath);

        // Missing file under clean dir returns Missing (not UnsafePath)
        let missing = read_bytes(&target_dir.join("missing.md"), None, MAX_SOURCE_BYTES);
        assert_eq!(missing.state, SourceState::Missing);

        // Reparse point / symlink ancestor MUST be rejected even when root=None
        let link_dir = tmp.0.join("link_dir");
        #[cfg(windows)]
        let link_created = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link_dir.to_string_lossy(),
                &target_dir.to_string_lossy(),
            ])
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let link_created = std::os::unix::fs::symlink(&target_dir, &link_dir).is_ok();

        if link_created {
            let via_link = link_dir.join("queue.md");
            let blocked = read_bytes(&via_link, None, MAX_SOURCE_BYTES);
            let missing_via_link = read_bytes(&link_dir.join("nope.md"), None, MAX_SOURCE_BYTES);
            // Always remove the junction/symlink itself (never recursively through it).
            #[cfg(windows)]
            let _ = fs::remove_dir(&link_dir);
            #[cfg(unix)]
            let _ = fs::remove_file(&link_dir);

            assert_eq!(blocked.state, SourceState::UnsafePath);
            assert_eq!(missing_via_link.state, SourceState::UnsafePath);
        }
    }
}
