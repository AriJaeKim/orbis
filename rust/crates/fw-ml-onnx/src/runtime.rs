use fw_core::daemon_fs as storage;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

pub(crate) const ORT_DYLIB_SHA256_ENV: &str = "FW_ORT_DYLIB_SHA256";
const MAX_ORT_DYLIB_BYTES: u64 = 512 * 1024 * 1024;
const HASH_READ_CHUNK_BYTES: usize = 64 * 1024;

// only ordinary drive paths are accepted, excluding UNC, VerbatimUNC,
// DeviceNS and all other verbatim prefixes.
pub(crate) fn local_path(path: &Path) -> bool {
    let raw = path.as_os_str().as_encoded_bytes();
    if matches!(raw, [b'/' | b'\\', b'/' | b'\\', ..]) {
        return false;
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return false;
    }
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

pub(crate) fn parse_sha256_hex(raw: &str) -> Option<[u8; 32]> {
    let bytes = raw.trim().as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = [0_u8; 32];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        *slot = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(out)
}

pub(crate) fn parse_optional_sha256_var(
    raw: Result<String, std::env::VarError>,
) -> Result<Option<[u8; 32]>, ()> {
    match raw {
        Ok(value) => parse_sha256_hex(&value).map(Some).ok_or(()),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(()),
    }
}

/// Read an optional 64-hex SHA-256 digest pin from an environment variable.
/// Unset preserves the unpinned default; any malformed or non-UTF-8 value fails closed.
pub(crate) fn optional_sha256_env(name: &str) -> Result<Option<[u8; 32]>, ()> {
    parse_optional_sha256_var(std::env::var(name))
}

#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const DRIVE_RAMDISK: u32 = 6;

static ORT_INIT_RESULT: OnceLock<Result<PathBuf, ()>> = OnceLock::new();

fn verify_canonical_file_sha256(
    canonical: &Path,
    max_bytes: u64,
    expected: [u8; 32],
) -> Option<()> {
    let (mut file, _) = storage::regular(canonical, std::fs::OpenOptions::new().read(true)).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; HASH_READ_CHUNK_BYTES];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total = total.checked_add(n as u64)?;
        if total > max_bytes {
            return None;
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    (digest == expected).then_some(())
}

/// Verify that `runtime` is a local, non-redirected regular file and, when `pin`
/// is set, matches its expected SHA-256 digest. Returns the canonical path.
pub(crate) fn prepare_ort_runtime(runtime: &Path, pin: Option<[u8; 32]>) -> Option<PathBuf> {
    let canonical = verified_file(runtime)?;
    if let Some(expected) = pin {
        verify_canonical_file_sha256(&canonical, MAX_ORT_DYLIB_BYTES, expected)?;
    }
    Some(canonical)
}

/// Initialize the process-wide ONNX Runtime dynamic library at most once.
///
/// Enforces optional `FW_ORT_DYLIB_SHA256` pinning and passes the verified canonical
/// path to `ort::init_from`. Subsequent calls succeed only when `runtime`
/// canonicalizes to the same library path that initialized ORT.
pub(crate) fn init_ort_runtime(runtime: &Path) -> Option<()> {
    let pin = optional_sha256_env(ORT_DYLIB_SHA256_ENV).ok()?;
    let canonical = prepare_ort_runtime(runtime, pin)?;
    let res = ORT_INIT_RESULT.get_or_init(|| {
        let ok = std::panic::catch_unwind(|| {
            ort::init_from(&canonical)
                .ok()
                .is_some_and(|builder| builder.commit())
        })
        .unwrap_or(false);
        if ok { Ok(canonical.clone()) } else { Err(()) }
    });
    match res {
        Ok(loaded) if loaded == &canonical => Some(()),
        _ => None,
    }
}

/// Verify that `path` resolves to a local, non-redirected regular file, read up to
/// `limit` bytes from the canonical path, and check its SHA-256 digest when `pin` is set.
pub(crate) fn artifact(path: &Path, limit: usize, pin: Option<[u8; 32]>) -> Option<Vec<u8>> {
    let canonical = verified_file(path)?;
    let bytes = storage::read(&canonical, limit).ok()?;
    if pin.is_some_and(|expected| Sha256::digest(&bytes)[..] != expected) {
        return None;
    }
    Some(bytes)
}

#[cfg(windows)]
fn local_drive_type(kind: u32) -> bool {
    matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK)
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "asks Win32 for the drive type")]
fn drive_type(letter: u8) -> u32 {
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a NUL-terminated UTF-16 drive root valid for this call.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) }
}

#[cfg(windows)]
fn windows_local_file(
    path: &Path,
    resolve: impl Fn(u8) -> u32,
    inspect: impl FnOnce(&Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    use std::path::Prefix;
    let local = |p: &Path| {
        matches!(p.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(d) | Prefix::VerbatimDisk(d)
                if local_drive_type(resolve(d))))
    };
    // Only canonicalization may introduce a verbatim disk prefix.
    if !local_path(path) || !local(path) {
        return None;
    }
    let canonical = inspect(path)?;
    local(&canonical).then_some(canonical)
}

#[cfg(windows)]
pub(crate) fn verified_file(path: &Path) -> Option<PathBuf> {
    windows_local_file(path, drive_type, |p| {
        // Reject redirected ancestors and leaves before following any target.
        storage::verify_file_no_reparse(p).ok()?;
        p.canonicalize().ok()
    })
}

#[cfg(not(windows))]
pub(crate) fn verified_file(path: &Path) -> Option<PathBuf> {
    if !local_path(path) {
        return None;
    }
    storage::verify_file_no_reparse(path).ok()?;
    path.canonicalize().ok()
}

#[cfg(test)]
mod tests;
