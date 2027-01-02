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
