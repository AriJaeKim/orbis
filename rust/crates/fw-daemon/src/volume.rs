//! Windows volume classification before opening a managed directory.
use std::path::{Component, Path, Prefix};

pub(crate) fn drive_type(path: &Path) -> u32 {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return 0;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return 0;
    };
    if !path.is_absolute() {
        return 0;
    }
    let root = [letter as u16, 58, 92, 0];
    // SAFETY: root is a live, NUL-terminated UTF-16 drive root.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) }
}
