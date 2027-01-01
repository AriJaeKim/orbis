use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
};
use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::*};

pub(super) struct Runner(OwnedHandle);
impl Runner {
    #[allow(unsafe_code, reason = "waits on the owned process handle through Win32")]
    pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
        let handle = self.0.as_raw_handle();
        let mut code = 0;
        // SAFETY: self.0 keeps the process handle from CreateProcessW open, with wait access.
        if unsafe { WaitForSingleObject(handle, INFINITE) } != WAIT_OBJECT_0
            // SAFETY: the same owned handle has query access and code is writable for the call.
            || unsafe { GetExitCodeProcess(handle, &mut code) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(ExitStatus::from_raw(code))
    }
}

// Canonical filesystem paths cannot contain double quotes. A trailing backslash
// (e.g. a drive root) must be doubled before the closing quote.
fn quoted(path: &[u16], args: &mut Vec<u16>) {
    args.push(34);
    args.extend_from_slice(path);
    args.extend(std::iter::repeat_n(
        92,
        path.iter().rev().take_while(|c| **c == 92).count(),
    ));
    args.push(34)
}

fn build_command_line(exe: &[u16], dir: &Path, staging: bool) -> Vec<u16> {
    let mut args = Vec::new();
    quoted(exe, &mut args);
    for arg in super::run_child_args(dir, staging) {
        args.push(b' ' as u16);
        let wide: Vec<u16> = arg.encode_wide().collect();
        if arg == dir.as_os_str() {
            quoted(&wide, &mut args);
        } else {
            args.extend_from_slice(&wide);
        }
    }
    args.push(0);
    args
}

#[allow(unsafe_code, reason = "starts the process through CreateProcessW")]
pub(super) fn spawn(runner: &Path, dir: &Path, staging: bool) -> io::Result<Runner> {
    crate::storage::verify_dir_no_reparse(dir)?;
    crate::storage::verify_file_no_reparse(runner)?;
    let mut exe: Vec<_> = runner.canonicalize()?.as_os_str().encode_wide().collect();
    let canonical_dir = dir.canonicalize()?;
    let mut args = build_command_line(&exe, &canonical_dir, staging);
    exe.push(0);
    // SAFETY: STARTUPINFOW holds only integers and raw pointers or handles; all-zero is valid.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of_val(&startup) as u32;
    // SAFETY: PROCESS_INFORMATION holds only handles and integers; all-zero is valid.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // bInheritHandles=FALSE is essential: even with redirected stdio, inheriting
    // an outer caller's pipe handles prevents its JSON reader from observing EOF.
    // SAFETY: exe and args are NUL-terminated UTF-16 buffers, and args is mutable as the API
    // requires. startup has cb set and info is writable; all outlive the call. The remaining
    // pointers are optional and null.
    if unsafe {
        CreateProcessW(
            exe.as_ptr(),
            args.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateProcessW succeeded, so both handles are open and owned by this caller.
    // Each is wrapped exactly once.
    unsafe {
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(Runner(OwnedHandle::from_raw_handle(info.hProcess)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::RedirectFixture;

    #[test]
    fn spawn_rejects_redirected_dir_and_runner_parent() {
        let f = RedirectFixture::new("fw-win-child-reparse");
        let fake_exe = f.target.join("fw-daemon.exe");
        std::fs::write(&fake_exe, b"not-an-exe").unwrap();

        // Redirected state dir is rejected before canonicalize/CreateProcessW.
        let err = spawn(&fake_exe, &f.link, false)
            .err()
            .expect("redirected dir must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Redirected runner parent is also rejected.
        let err = spawn(&f.link.join("fw-daemon.exe"), &f.target, false)
            .err()
            .expect("redirected runner parent must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn build_command_line_includes_staging_flag_only_when_enabled() {
        let exe: Vec<u16> = r"C:\fw\fw-daemon.exe".encode_utf16().collect();
        let dir = Path::new(r"C:\fw\daemon\staging");

        let prod_wide = build_command_line(&exe, dir, false);
        assert_eq!(prod_wide.last(), Some(&0));
        let prod = String::from_utf16(&prod_wide[..prod_wide.len() - 1]).unwrap();
        assert_eq!(
            prod,
            r#""C:\fw\fw-daemon.exe" --background-run --state-dir "C:\fw\daemon\staging""#
        );

        let staging_wide = build_command_line(&exe, dir, true);
        assert_eq!(staging_wide.last(), Some(&0));
        let staging = String::from_utf16(&staging_wide[..staging_wide.len() - 1]).unwrap();
        assert_eq!(
            staging,
            r#""C:\fw\fw-daemon.exe" --background-run --state-dir "C:\fw\daemon\staging" --staging"#
        );
    }
}
