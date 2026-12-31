//! Verify the actual security descriptor on the open handle. Success from
//! setting a DACL alone does not establish that the volume enforces it.
use super::{File, denied, io};
use std::{os::windows::io::AsRawHandle, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetSecurityDescriptorControl, GetTokenInformation, IsValidAcl, IsValidSid,
        OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    },
    Storage::FileSystem::FILE_ALL_ACCESS,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub(super) fn verify_owner_acl(file: &File, directory: bool) -> io::Result<()> {
    let mut token = null_mut();
    // TOKEN_USER followed by a SID (at most SECURITY_MAX_SID_SIZE = 68 bytes).
    let mut user = [0usize; 32];
    let mut len = 0;
    // SAFETY: process pseudo-handle is valid. The aligned output buffer and
    // returned TOKEN_USER SID live through both EqualSid calls below.
    let sid = unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(denied());
        }
        let ok = GetTokenInformation(
            token,
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut len,
        );
        CloseHandle(token);
        if ok == 0 || (len as usize) < size_of::<TOKEN_USER>() {
            return Err(denied());
        }
        (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid
    };
    let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
    let (mut control, mut revision, mut ace) = (0, 0, null_mut());
    // SAFETY: GetSecurityInfo owns the returned descriptor, owner and ACL
    // together. Check the ACL and ACE layout before accessing the SID. Free
    // the descriptor once, after the final use of its interior pointers.
    let valid = unsafe {
        if GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd,
        ) != 0
            || sd.is_null()
        {
            return Err(denied());
        }
        let flags = if directory {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        let valid = !owner.is_null()
            && IsValidSid(owner) != 0
            && EqualSid(owner, sid) != 0
            && GetSecurityDescriptorControl(sd, &mut control, &mut revision) != 0
            && control & SE_DACL_PROTECTED != 0
            && !acl.is_null()
            && IsValidAcl(acl) != 0
            && (*acl).AceCount == 1
            && GetAce(acl, 0, &mut ace) != 0
            && !ace.is_null()
            && {
                let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
                let header = (*allowed).Header;
                // ACCESS_ALLOWED_ACE_TYPE = 0. SID starts at offset eight.
                header.AceType == 0
                    && u32::from(header.AceFlags) == flags
                    && header.AceSize >= 16
                    && (*allowed).Mask == FILE_ALL_ACCESS
                    && {
                        let trustee = std::ptr::addr_of!((*allowed).SidStart)
                            .cast_mut()
                            .cast::<u8>();
                        let required = 16 + 4 * u16::from(*trustee.add(1));
                        header.AceSize >= required
                            && IsValidSid(trustee.cast()) != 0
                            && EqualSid(trustee.cast(), sid) != 0
                    }
            };
        LocalFree(sd);
        valid
    };
    if valid { Ok(()) } else { Err(denied()) }
}
