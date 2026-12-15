//! Owner-only file policy for daemon tokens and credential stores.
//!
//! Unix: mode `0600`, forced even when an older copy of the file was looser.
//! Windows: the staged file is created with a protected DACL whose only entry
//! grants full access to the file's owner, so it inherits nothing from its
//! directory. The policy travels with the file through the atomic rename.
use std::fs::{File, OpenOptions, Permissions};
use std::io;
use std::path::Path;

#[cfg(unix)]
const OWNER_ONLY_MODE: u32 = 0o600;
/// Protected DACL (`P`) with one allow ACE: file-all access for Owner Rights.
#[cfg(windows)]
pub(super) const OWNER_ONLY_SDDL: &str = "D:P(A;;FA;;;OW)";

pub(crate) struct OwnerOnly {
    #[cfg(windows)]
    attributes: Box<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>,
}

impl OwnerOnly {
    #[cfg(not(windows))]
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {})
    }

    #[cfg(windows)]
    pub(crate) fn new() -> io::Result<Self> {
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        let sddl: Vec<u16> = OWNER_ONLY_SDDL.encode_utf16().chain(Some(0)).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated and outlives the call. On success the
        // system allocates `descriptor`; `Drop` releases it with `LocalFree`.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let attributes = Box::new(SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        });
        Ok(Self { attributes })
    }

    /// Mode to set after writing; `None` where the DACL carries the policy.
    pub(crate) fn permissions(&self) -> Option<Permissions> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            Some(Permissions::from_mode(OWNER_ONLY_MODE))
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Creates `path` (which must not exist) for writing under this policy.
    #[cfg(not(windows))]
    pub(crate) fn create_new(&self, options: &mut OpenOptions, path: &Path) -> io::Result<File> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(OWNER_ONLY_MODE);
        }
        options.open(path)
    }

    /// Creates `path` (which must not exist) for writing under this policy.
    /// The DACL is applied inside `CreateFileW`, so the file is never visible
    /// with inherited access, even before the first byte is written.
    #[cfg(windows)]
    pub(crate) fn create_new(&self, _options: &mut OpenOptions, path: &Path) -> io::Result<File> {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL,
        };
        /// No sharing: the staged file is private to this writer until renamed.
        const NO_SHARING: u32 = 0;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated and `self.attributes` (with its
        // descriptor) outlives the call.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                NO_SHARING,
                &*self.attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `handle` is a fresh, valid file handle owned by nobody else.
        Ok(unsafe { File::from_raw_handle(handle) })
    }
}

#[cfg(windows)]
impl Drop for OwnerOnly {
    fn drop(&mut self) {
        // SAFETY: the descriptor came from
        // `ConvertStringSecurityDescriptorToSecurityDescriptorW` and is freed once.
        unsafe { windows_sys::Win32::Foundation::LocalFree(self.attributes.lpSecurityDescriptor) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::{atomic, atomic_private, tests::temp_root};

    #[cfg(windows)]
    fn dacl_sddl(path: &std::path::Path) -> String {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
            SDDL_REVISION_1, SE_FILE_OBJECT,
        };
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut sd = std::ptr::null_mut();
        let mut text = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; every out-pointer is valid, and the
        // system-allocated descriptor and string are each freed once below.
        unsafe {
            let status = GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            );
            assert_eq!(status, 0, "GetNamedSecurityInfoW");
            let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                std::ptr::null_mut(),
            );
            assert_ne!(
                ok, 0,
                "ConvertSecurityDescriptorToStringSecurityDescriptorW"
            );
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            LocalFree(sd);
            out
        }
    }

    #[test]
    fn private_files_replace_looser_existing_files_with_owner_only_access() {
        let dir = temp_root("fw-private-file");
        let path = dir.join("local-api.json");
        #[cfg(unix)]
        let loose = {
            use std::os::unix::fs::PermissionsExt;
            const WORLD_READABLE: u32 = 0o644;
            Some(std::fs::Permissions::from_mode(WORLD_READABLE))
        };
        #[cfg(not(unix))]
        let loose = None;
        atomic(&path, b"old", loose).unwrap();
        #[cfg(windows)]
        assert_ne!(
            dacl_sddl(&path),
            super::OWNER_ONLY_SDDL,
            "fixture already private"
        );

        atomic_private(&path, b"{\"token\":\"t\"}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"token\":\"t\"}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            const PERMISSION_BITS: u32 = 0o777;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & PERMISSION_BITS;
            assert_eq!(mode, super::OWNER_ONLY_MODE);
        }
        #[cfg(windows)]
        assert_eq!(dacl_sddl(&path), super::OWNER_ONLY_SDDL);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
