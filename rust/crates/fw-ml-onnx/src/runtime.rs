use fw_core::daemon_fs as storage;
use std::{
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};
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

#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const DRIVE_RAMDISK: u32 = 6;

static ORT_INIT_RESULT: OnceLock<Result<PathBuf, ()>> = OnceLock::new();

/// Initialize the process-wide ONNX Runtime dynamic library at most once.
///
/// Subsequent calls succeed only when `runtime` canonicalizes to the same library
/// path that initialized ORT. Shared by both `OnnxGliClassClassifier` and `OrtBgeModel`.
pub(crate) fn init_ort_runtime(runtime: &Path) -> Option<()> {
    let canonical = runtime.canonicalize().ok()?;
    let res = ORT_INIT_RESULT.get_or_init(|| {
        let ok = std::panic::catch_unwind(|| {
            ort::init_from(runtime)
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

#[cfg(windows)]
fn local_drive_type(kind: u32) -> bool {
    matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK)
}

#[cfg(windows)]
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
) -> Option<&Path> {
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
    local(&inspect(path)?).then_some(path)
}

#[cfg(windows)]
pub(crate) fn verified_file(path: &Path) -> Option<&Path> {
    windows_local_file(path, drive_type, |p| {
        // Reject redirected ancestors and leaves before following any target.
        storage::verify_file_no_reparse(p).ok()?;
        p.canonicalize().ok()
    })
}

#[cfg(not(windows))]
pub(crate) fn verified_file(path: &Path) -> Option<&Path> {
    if !local_path(path) {
        return None;
    }
    storage::verify_file_no_reparse(path).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests;
