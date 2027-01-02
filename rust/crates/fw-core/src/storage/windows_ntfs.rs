#![allow(
    unsafe_code,
    reason = "audited FFI module: NT POSIX rename and disposition syscalls"
)]
use super::{check, unsafe_path};
use std::{
    fs::File,
    io,
    marker::PhantomData,
    mem::{offset_of, size_of},
    os::windows::io::AsRawHandle,
    time::Duration,
};
use windows_sys::{
    Wdk::Storage::FileSystem as nt,
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
            ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED, ERROR_SHARING_VIOLATION,
        },
        System::{IO::IO_STATUS_BLOCK, SystemInformation::GetTickCount64},
    },
};

/// Maximum attempts (1 initial + 5 retries) for transient Windows AV/Defender sharing errors.
const AV_RETRY_MAX_ATTEMPTS: u32 = 6;
/// Initial exponential backoff delay in milliseconds before jitter.
const AV_BACKOFF_BASE_MS: u64 = 4;
/// Upper bound on any single exponential backoff delay in milliseconds (including jitter).
const AV_BACKOFF_CAP_MS: u64 = 64;

fn is_posix_info_unsupported(err: &io::Error) -> bool {
    err.raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        .is_some_and(|code| {
            matches!(
                code,
                ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION
            )
        })
}

fn is_transient_av_error(err: &io::Error) -> bool {
    err.raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        .is_some_and(|code| {
            matches!(
                code,
                ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_ACCESS_DENIED
            )
        })
}

/// Compute a bounded exponential backoff with equal jitter in `[exp/2, exp]`, capped at
/// `AV_BACKOFF_CAP_MS` and always at least 1 ms.
fn av_backoff_delay(attempt: u32, jitter: u8) -> Duration {
    let exp_ms = AV_BACKOFF_BASE_MS
        .saturating_mul(1u64 << attempt.min(10))
        .min(AV_BACKOFF_CAP_MS);
    let half = exp_ms / 2;
    let offset = ((exp_ms - half) * u64::from(jitter)) / 255;
    Duration::from_millis((half + offset).clamp(1, AV_BACKOFF_CAP_MS))
}

fn jitter_byte() -> u8 {
    let mut byte = [0u8; 1];
    if getrandom::fill(&mut byte).is_ok() {
        byte[0]
    } else {
        // SAFETY: GetTickCount64 takes no arguments and has no preconditions.
        unsafe { GetTickCount64() as u8 }
    }
}

/// One attempt with the POSIX info class. An unsupported filesystem gets the legacy class in
/// the same attempt, and `use_posix` stays false for any later attempt by the caller.
fn posix_or_legacy(
    use_posix: &mut bool,
    op: &mut impl FnMut(bool) -> io::Result<()>,
) -> io::Result<()> {
    if *use_posix {
        match op(true) {
            Err(err) if is_posix_info_unsupported(&err) => *use_posix = false,
            res => return res,
        }
    }
    op(false)
}

/// The delay after failed attempt number `attempt`, counted from zero.
pub(super) fn retry_delay(attempt: u32) -> Duration {
    av_backoff_delay(attempt, jitter_byte())
}

/// Attempt an NTFS POSIX info-class operation, falling back for the remainder of this call
/// to the legacy info class when unsupported, and retrying transient AV/sharing errors with
/// bounded exponential backoff and jitter.
fn run_with_posix_fallback_and_backoff(
    mut op: impl FnMut(bool) -> io::Result<()>,
    mut sleep_fn: impl FnMut(Duration),
    mut jitter_fn: impl FnMut() -> u8,
) -> io::Result<()> {
    let mut use_posix = true;
    let mut attempt = 0u32;
    loop {
        match posix_or_legacy(&mut use_posix, &mut op) {
            Ok(()) => return Ok(()),
            Err(err) if attempt + 1 < AV_RETRY_MAX_ATTEMPTS && is_transient_av_error(&err) => {
                sleep_fn(av_backoff_delay(attempt, jitter_fn()));
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

/// A `FILE_RENAME_INFORMATION` record. Its `RootDirectory` field holds the parent's raw
/// handle, so the record borrows the parent for `'a`.
struct RenameRecord<'a> {
    // usize storage provides the alignment of HANDLE in the variable-length NT record.
    buf: Vec<usize>,
    /// Byte length passed to the kernel, never more than `buf` holds.
    info_len: u32,
    parent: PhantomData<&'a File>,
}

impl<'a> RenameRecord<'a> {
    fn new(parent: &'a File, dst: &str) -> io::Result<Self> {
        let name: Vec<u16> = dst.encode_utf16().collect();
        let name_bytes = u32::try_from(name.len().checked_mul(2).ok_or_else(unsafe_path)?)
            .map_err(|_| unsafe_path())?;
        let offset = offset_of!(nt::FILE_RENAME_INFORMATION, FileName);
        // The documented minimum is the whole structure plus the name.
        let bytes = size_of::<nt::FILE_RENAME_INFORMATION>()
            .checked_add(name_bytes as usize)
            .ok_or_else(unsafe_path)?;
        let info_len = u32::try_from(bytes).map_err(|_| unsafe_path())?;
        let mut buf = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let raw = buf.as_mut_ptr().cast::<nt::FILE_RENAME_INFORMATION>();
        // SAFETY: `buf` is zeroed, usize-aligned, and at least `bytes` long (covering the
        // header and all of `name`), so the field writes and non-overlapping copy stay in
        // bounds. `'a` keeps the handle stored in `RootDirectory` open as long as the record.
        unsafe {
            (*raw).RootDirectory = parent.as_raw_handle();
            (*raw).FileNameLength = name_bytes;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                buf.as_mut_ptr().cast::<u8>().add(offset).cast(),
                name.len(),
            );
        }
        Ok(Self {
            buf,
            info_len,
            parent: PhantomData,
        })
    }

    /// Issue one rename of `file`, which must be a synchronous handle from `open()`.
    fn set(&mut self, file: &File, posix: bool) -> io::Result<()> {
        let raw = self.buf.as_mut_ptr().cast::<nt::FILE_RENAME_INFORMATION>();
        // SAFETY: `new` built `buf` with usize alignment and length `>= info_len`, and `'a`
        // keeps the parent handle open. `file` is synchronous, so the kernel finishes reading
        // `buf` and writing `IO_STATUS_BLOCK` before returning.
        unsafe {
            (*raw).Anonymous.Flags = 0;
            let class = if posix {
                (*raw).Anonymous.Flags =
                    nt::FILE_RENAME_REPLACE_IF_EXISTS | nt::FILE_RENAME_POSIX_SEMANTICS;
                nt::FileRenameInformationEx
            } else {
                (*raw).Anonymous.ReplaceIfExists = true;
                nt::FileRenameInformation
            };
            check(nt::NtSetInformationFile(
                file.as_raw_handle(),
                &mut IO_STATUS_BLOCK::default(),
                raw.cast(),
                self.info_len,
                class,
            ))
        }
    }
}

/// One rename attempt, for a caller that rechecks its preconditions and backs off itself.
pub(super) fn rename_once(parent: &File, file: &File, dst: &str) -> io::Result<()> {
    let mut record = RenameRecord::new(parent, dst)?;
    posix_or_legacy(&mut true, &mut |posix| record.set(file, posix))
}

/// Rename with bounded backoff, for a caller that has no retry loop of its own.
pub(super) fn rename(parent: &File, file: &File, dst: &str) -> io::Result<()> {
    let mut record = RenameRecord::new(parent, dst)?;
    run_with_posix_fallback_and_backoff(
        |posix| record.set(file, posix),
        std::thread::sleep,
        jitter_byte,
    )
}

fn set_disposition(file: &File, posix: bool) -> io::Result<()> {
    if posix {
        let disposition = nt::FILE_DISPOSITION_INFORMATION_EX {
            Flags: nt::FILE_DISPOSITION_DELETE | nt::FILE_DISPOSITION_POSIX_SEMANTICS,
        };
        // SAFETY: `file` keeps the handle open and `disposition` is readable for the size
        // passed. Callers pass synchronous handles from `open()`, so the kernel is done
        // with both temporaries when the call returns.
        check(unsafe {
            nt::NtSetInformationFile(
                file.as_raw_handle(),
                &mut IO_STATUS_BLOCK::default(),
                (&disposition as *const nt::FILE_DISPOSITION_INFORMATION_EX).cast(),
                size_of_val(&disposition) as u32,
                nt::FileDispositionInformationEx,
            )
        })
    } else {
        let disposition = nt::FILE_DISPOSITION_INFORMATION { DeleteFile: true };
        // SAFETY: `file` keeps the handle open and `disposition` is readable for the size
        // passed. Callers pass synchronous handles from `open()`, so the kernel is done
        // with both temporaries when the call returns.
        check(unsafe {
            nt::NtSetInformationFile(
                file.as_raw_handle(),
                &mut IO_STATUS_BLOCK::default(),
                (&disposition as *const nt::FILE_DISPOSITION_INFORMATION).cast(),
                size_of_val(&disposition) as u32,
                nt::FileDispositionInformation,
            )
        })
    }
}

pub(super) fn remove(file: &File) -> io::Result<()> {
    run_with_posix_fallback_and_backoff(
        |posix| set_disposition(file, posix),
        std::thread::sleep,
        jitter_byte,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Mode, VerifiedDir, unique_token};
    use windows_sys::Win32::Foundation::{
        ERROR_DELETE_PENDING, ERROR_DISK_FULL, ERROR_FILE_NOT_FOUND,
    };

    fn os_err(code: u32) -> io::Error {
        io::Error::from_raw_os_error(code as i32)
    }

    #[test]
    fn error_classification_separates_fallback_and_transient_av_errors() {
        for code in [
            ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_FUNCTION,
        ] {
            let err = os_err(code);
            assert!(
                is_posix_info_unsupported(&err),
                "expected unsupported: {code}"
            );
            assert!(!is_transient_av_error(&err), "must not retry: {code}");
        }
        for code in [
            ERROR_SHARING_VIOLATION,
            ERROR_LOCK_VIOLATION,
            ERROR_ACCESS_DENIED,
        ] {
            let err = os_err(code);
            assert!(is_transient_av_error(&err), "expected transient AV: {code}");
            assert!(
                !is_posix_info_unsupported(&err),
                "must not fallback: {code}"
            );
        }
        for code in [ERROR_FILE_NOT_FOUND, ERROR_DISK_FULL, ERROR_DELETE_PENDING] {
            let err = os_err(code);
            assert!(!is_posix_info_unsupported(&err));
            assert!(!is_transient_av_error(&err));
        }
    }

    #[test]
    fn av_backoff_delay_is_exponential_jittered_and_bounded() {
        assert_eq!(av_backoff_delay(0, 0), Duration::from_millis(2));
        assert_eq!(av_backoff_delay(0, 255), Duration::from_millis(4));
        assert_eq!(av_backoff_delay(1, 0), Duration::from_millis(4));
        assert_eq!(av_backoff_delay(1, 255), Duration::from_millis(8));
        assert_eq!(av_backoff_delay(4, 0), Duration::from_millis(32));
        assert_eq!(
            av_backoff_delay(4, 255),
            Duration::from_millis(AV_BACKOFF_CAP_MS)
        );
        for attempt in 0..16 {
            let lo = av_backoff_delay(attempt, 0);
            let mid = av_backoff_delay(attempt, 128);
            let hi = av_backoff_delay(attempt, 255);
            assert!(lo >= Duration::from_millis(1));
            assert!(hi <= Duration::from_millis(AV_BACKOFF_CAP_MS));
            assert!(lo < hi && lo <= mid && mid <= hi);
        }
    }

    #[test]
    fn fallback_sticks_to_legacy_and_retries_stay_strictly_bounded() {
        for code in [
            ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_FUNCTION,
        ] {
            let mut calls = Vec::new();
            let mut sleeps = Vec::new();
            run_with_posix_fallback_and_backoff(
                |posix| {
                    calls.push(posix);
                    if posix { Err(os_err(code)) } else { Ok(()) }
                },
                |d| sleeps.push(d),
                || 128,
            )
            .unwrap();
            assert_eq!(calls, vec![true, false]);
            assert!(sleeps.is_empty());
        }

        // Unsupported on attempt 0 + two transient AV errors -> stays legacy and recovers.
        let mut calls = Vec::new();
        let mut sleeps = Vec::new();
        run_with_posix_fallback_and_backoff(
            |posix| {
                calls.push(posix);
                match calls.len() {
                    1 => Err(os_err(ERROR_NOT_SUPPORTED)),
                    2 => Err(os_err(ERROR_SHARING_VIOLATION)),
                    3 => Err(os_err(ERROR_ACCESS_DENIED)),
                    _ => Ok(()),
                }
            },
            |d| sleeps.push(d),
            || 255,
        )
        .unwrap();
        assert_eq!(calls, vec![true, false, false, false]);
        assert_eq!(
            sleeps,
            vec![Duration::from_millis(4), Duration::from_millis(8)]
        );

        // Persistent sharing violation stops after AV_RETRY_MAX_ATTEMPTS.
        let mut calls = Vec::new();
        let mut sleeps = Vec::new();
        let err = run_with_posix_fallback_and_backoff(
            |posix| {
                calls.push(posix);
                Err(os_err(ERROR_SHARING_VIOLATION))
            },
            |d| sleeps.push(d),
            || 255,
        )
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        assert_eq!(calls.len(), AV_RETRY_MAX_ATTEMPTS as usize);
        assert_eq!(sleeps.len(), (AV_RETRY_MAX_ATTEMPTS - 1) as usize);
        assert_eq!(
            sleeps.iter().copied().sum::<Duration>(),
            Duration::from_millis(124)
        );

        // Non-transient error fails immediately with zero sleeps and no legacy fallback.
        let mut calls = Vec::new();
        let mut sleeps = Vec::new();
        let err = run_with_posix_fallback_and_backoff(
            |posix| {
                calls.push(posix);
                Err(os_err(ERROR_FILE_NOT_FOUND))
            },
            |d| sleeps.push(d),
            || 0,
        )
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_FILE_NOT_FOUND as i32));
        assert_eq!(calls, vec![true]);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn single_attempt_falls_back_but_never_retries() {
        let mut calls = Vec::new();
        let err = posix_or_legacy(&mut true, &mut |posix| {
            calls.push(posix);
            Err(os_err(ERROR_SHARING_VIOLATION))
        })
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        assert_eq!(calls, vec![true]);

        let mut calls = Vec::new();
        posix_or_legacy(&mut true, &mut |posix| {
            calls.push(posix);
            if posix {
                Err(os_err(ERROR_NOT_SUPPORTED))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(calls, vec![true, false]);
    }

    #[test]
    fn handle_to_unlinked_file_reports_interrupted() {
        let root = std::env::temp_dir().join(format!("fw-ntfs-gone-{}", unique_token().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let dir = VerifiedDir::strict(&root).unwrap();
        dir.atomic_replace("gone", b"payload").unwrap();

        let reader = super::super::open(&dir.handle, "gone", Mode::Read).unwrap();
        let cleanup = super::super::open(&dir.handle, "gone", Mode::Cleanup).unwrap();
        remove(&cleanup).unwrap();
        drop(cleanup);
        let err = super::super::id(&reader, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted, "{err:?}");

        drop((reader, dir));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_rename_and_disposition_fallback_paths_work_on_real_files() {
        let root = std::env::temp_dir().join(format!("fw-ntfs-legacy-{}", unique_token().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let dir = VerifiedDir::strict(&root).unwrap();
        dir.atomic_replace("src", b"payload").unwrap();
        dir.atomic_replace("dst", b"stale").unwrap();

        let staged = super::super::open(&dir.handle, "src", Mode::Rotate).unwrap();
        let mut record = RenameRecord::new(&dir.handle, "dst").unwrap();
        assert_eq!(
            record.info_len as usize,
            size_of::<nt::FILE_RENAME_INFORMATION>() + 2 * "dst".len()
        );
        record.set(&staged, false).unwrap();
        drop(staged);
        assert!(!root.join("src").exists());
        assert_eq!(std::fs::read(root.join("dst")).unwrap(), b"payload");

        let cleanup = super::super::open(&dir.handle, "dst", Mode::Cleanup).unwrap();
        set_disposition(&cleanup, false).unwrap();
        drop(cleanup);
        assert!(!root.join("dst").exists());

        drop(dir);
        std::fs::remove_dir_all(root).unwrap();
    }
}
