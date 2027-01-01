//! Owner-only file policy for daemon tokens and credential stores.
//!
//! Unix: mode `0600`, forced even when an older copy of the file was looser.
//! Windows: the staged file is created with a protected DACL whose only entry
//! grants full access to the current process's `TokenUser` SID, so it inherits
//! nothing from its directory and stays readable by both elevated (Session 0
//! `S4U`) and non-elevated processes of the same user account. The policy
//! travels with the file through the atomic rename.
#![allow(unsafe_code, reason = "audited FFI module: owner-only files through the Win32 security API")]
use std::fs::{File, OpenOptions, Permissions};
use std::io;
use std::path::Path;

#[cfg(unix)]
const OWNER_ONLY_MODE: u32 = 0o600;

/// Protected DACL (`P`) with one allow ACE granting file-all access to the
/// current process's `TokenUser` SID (`D:P(A;;FA;;;<user_sid>)`). Using the
/// explicit user SID rather than `OW` (`Owner Rights`) prevents elevated
/// Session 0 writes (whose default file owner is `BUILTIN\Administrators`)
/// from locking out non-elevated processes of the same user.
#[cfg(windows)]
pub(super) fn owner_only_sddl() -> io::Result<String> {
    static CACHED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(sddl) = CACHED.get() {
        return Ok(sddl.clone());
    }
    let sid = current_user_sid_string()?;
    let sddl = format!("D:P(A;;FA;;;{sid})");
    let _ = CACHED.set(sddl.clone());
    Ok(sddl)
}

#[cfg(windows)]
fn current_user_sid_string() -> io::Result<String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid handle from `OpenProcessToken`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `raw_token` is a valid out-pointer.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(raw_token);

    let mut needed: u32 = 0;
    // SAFETY: First call queries required buffer size for `TokenUser`.
    let _ =
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
        return Err(err);
    }

    let mut buf = vec![0u8; needed as usize];
    // SAFETY: `buf` has at least `needed` bytes and stays alive while reading `TOKEN_USER`.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if buf.len() < std::mem::size_of::<TOKEN_USER>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short TokenUser buffer",
        ));
    }
    // SAFETY: `GetTokenInformation(TokenUser)` initializes a `TOKEN_USER` header at `buf.as_ptr()`.
    let user_sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
    let mut sid_ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: `user_sid` points inside `buf`; on success `sid_ptr` is freed via `LocalFree`.
    let ok = unsafe { ConvertSidToStringSidW(user_sid, &mut sid_ptr) };
    if ok == 0 || sid_ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
    let sid = unsafe {
        let len = (0..).take_while(|&i| *sid_ptr.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(sid_ptr, len));
        LocalFree(sid_ptr.cast());
        text
    };
    Ok(sid)
}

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
        Self::from_sddl(&owner_only_sddl()?)
    }

    #[cfg(windows)]
    fn from_sddl(sddl_text: &str) -> io::Result<Self> {
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        let sddl: Vec<u16> = sddl_text.encode_utf16().chain(Some(0)).collect();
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

    /// Re-applies this user-only protected DACL to an existing regular file
    /// (Windows only; no-op on Unix). Used at startup to migrate legacy `OW`
    /// files written under Session 0 to the process `TokenUser` SID.
    #[cfg(not(windows))]
    pub(crate) fn repair_existing(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn repair_existing(&self, path: &Path) -> io::Result<()> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
        use windows_sys::Win32::Security::{
            ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
            PROTECTED_DACL_SECURITY_INFORMATION,
        };
        let mut dacl_present: i32 = 0;
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut dacl_defaulted: i32 = 0;
        // SAFETY: `self.attributes.lpSecurityDescriptor` is a valid security descriptor owned by `self`.
        let ok = unsafe {
            GetSecurityDescriptorDacl(
                self.attributes.lpSecurityDescriptor,
                &mut dacl_present,
                &mut dacl,
                &mut dacl_defaulted,
            )
        };
        if ok == 0 || dacl_present == 0 || dacl.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated and `dacl` remains valid for the duration of the call.
        let status = unsafe {
            SetNamedSecurityInfoW(
                wide.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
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

/// Create atomically with an inheritable owner-only policy. Only the shared
/// staging parent may already exist, in which case restore its policy.
pub fn private_dir(path: &Path, reuse: bool) -> io::Result<()> {
    super::verify_parent_no_reparse(path)?;
    #[cfg(windows)]
    let policy = OwnerOnly::from_sddl(&format!("D:P(A;OICI;FA;;;{})", current_user_sid_string()?))?;
    #[cfg(windows)]
    let result = {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: The path and security descriptor remain valid until return.
        if unsafe { CreateDirectoryW(wide.as_ptr(), &*policy.attributes) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    #[cfg(unix)]
    let result = {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(any(unix, windows)))]
    let result = Err(super::invalid("unsupported filesystem"));
    match result {
        Err(e) if reuse && e.kind() == io::ErrorKind::AlreadyExists => {
            super::verify_dir_no_reparse(path)?;
            #[cfg(windows)]
            policy.repair_existing(path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        other => other,
    }
}

#[cfg(all(windows, any(test, feature = "test-support")))]
pub(super) mod test_support {
    pub(in crate::daemon_fs) fn dacl_sddl(path: &std::path::Path) -> String {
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
}

#[cfg(test)]
mod tests {
    use super::super::{atomic, atomic_private, tests::temp_root};
    #[cfg(windows)]
    use super::test_support::dacl_sddl;

    #[test]
    fn t3_provider_directory_is_private_at_creation_and_on_reuse() {
        let tmp = super::super::tests::TempDir::new("private-directory");
        let dir = tmp.path().join("private");
        for reuse in [false, true] {
            super::private_dir(&dir, reuse).unwrap();
            #[cfg(windows)]
            {
                let expected = format!(
                    "D:P(A;OICI;FA;;;{})",
                    super::current_user_sid_string().unwrap()
                );
                let acl = dacl_sddl(&dir);
                assert!(acl == expected || acl == expected.replace("D:P(", "D:PAI("));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        assert!(super::private_dir(&dir, false).is_err());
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
        let expected_sddl = super::owner_only_sddl().unwrap();
        #[cfg(windows)]
        assert_ne!(dacl_sddl(&path), expected_sddl, "fixture already private");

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
        {
            assert_eq!(dacl_sddl(&path), expected_sddl);
            let loose_path = dir.join("legacy-auth.enc");
            atomic(&loose_path, b"cipher", None).unwrap();
            assert_ne!(dacl_sddl(&loose_path), expected_sddl);
            super::super::repair_private_acl(&loose_path).unwrap();
            let repaired = dacl_sddl(&loose_path);
            let expected_ai = expected_sddl.replacen("D:P(", "D:PAI(", 1);
            assert!(
                repaired == expected_sddl || repaired == expected_ai,
                "unexpected repaired DACL: {repaired}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
