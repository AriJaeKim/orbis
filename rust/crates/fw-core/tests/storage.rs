use crate::common;
use fw_core::storage::*;
use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    path::Path,
    process::{Child, Stdio},
    thread,
    time::Duration,
};

#[test]
fn publish_read_and_rotate() {
    let t = common::Temp::new();
    let dir = open_verified_dir(&t.0).unwrap();
    dir.atomic_replace("state", b"one").unwrap();
    dir.atomic_replace("state", b"second").unwrap();
    assert_eq!(dir.bounded_read("state", 6).unwrap(), b"second");
    assert!(dir.bounded_read("state", 5).is_err());
    dir.rotating_append("log", "old", 2, b"ab").unwrap();
    dir.rotating_append("log", "old", 2, b"c").unwrap();
    assert!(!t.0.join("old").exists());
    dir.rotating_append("log", "old", 2, b"d").unwrap();
    assert_eq!(dir.bounded_read("old", 3).unwrap(), b"abc");
    assert_eq!(dir.bounded_read("log", 1).unwrap(), b"d");
    for invalid in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        r"a\b",
        "key:stream",
        "a\0b",
    ] {
        assert!(dir.atomic_replace(invalid, b"x").is_err(), "{invalid:?}")
    }
    assert!(dir.rotating_append("log", "log", 1, b"bad").is_err());
}
#[test]
fn hardlinks_rejected_at_every_write_boundary() {
    let t = common::Temp::new();
    let path = t.0.join("untouched");
    fs::write(&path, b"sentinel").unwrap();
    fs::hard_link(&path, t.0.join("link")).unwrap();
    let dir = open_verified_dir(&t.0).unwrap();
    assert!(dir.bounded_read("link", 20).is_err());
    assert!(dir.atomic_replace("link", b"bad").is_err());
    assert!(dir.rotating_append("link", "back", 100, b"bad").is_err());
    dir.atomic_replace("log", b"too big").unwrap();
    assert!(dir.rotating_append("log", "link", 1, b"bad").is_err());
    assert!(lock_sidecar(&t.0.join("link"), Duration::ZERO, Duration::ZERO).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"sentinel");
}
#[test]
fn redirected_directory_rejected() {
    let t = common::Temp::new();
    let real = t.0.join("real");
    let link = t.0.join("redirect");
    fs::create_dir(&real).unwrap();
    #[cfg(windows)]
    {
        assert!(
            std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&link)
                .arg(&real)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(open_verified_dir(&link).is_err());
    assert!(lock_sidecar(&link.join("sidecar"), Duration::ZERO, Duration::ZERO).is_err());
    assert!(!real.join("sidecar").exists());
    let reg = fw_core::providers::inspect(link.join("config.json").as_path(), |_| false);
    assert!(!reg.ok);
    assert_ne!(reg.source, Some("missing"));
}
#[cfg(unix)]
#[test]
fn symlink_and_dangling_leaf_rejected() {
    let t = common::Temp::new();
    let dir = open_verified_dir(&t.0).unwrap();
    let outside = t.0.join("other");
    std::os::unix::fs::symlink(&outside, t.0.join("link")).unwrap();
    assert!(dir.atomic_replace("link", b"bad").is_err());
    assert!(dir.rotating_append("link", "old", 0, b"bad").is_err());
    assert!(!outside.exists());
    fs::write(&outside, b"keep").unwrap();
    assert!(dir.bounded_read("link", 4).is_err());
    assert!(lock_sidecar(&t.0.join("link"), Duration::ZERO, Duration::ZERO).is_err());
}
#[cfg(unix)]
#[test]
fn opened_directory_pins_original_after_rename() {
    let t = common::Temp::new();
    let a = t.0.join("current");
    let moved = t.0.join("moved");
    fs::create_dir(&a).unwrap();
    let dir = open_verified_dir(&a).unwrap();
    fs::rename(&a, &moved).unwrap();
    fs::create_dir(&a).unwrap();
    dir.atomic_replace("file", b"pinned").unwrap();
    assert_eq!(fs::read(moved.join("file")).unwrap(), b"pinned");
    assert!(!a.join("file").exists());
}
// Explicit pipe handshake: an announced lock is held until the parent closes stdin.
// No timing assumptions about Python startup, and EOF releases a child on panic.
const PY_LOCK: &str = r#"import usage_lock as u
path,mode,action=sys.argv[1:]
guard={'os':lambda:u.os_lock(path+'.oslock',0), 'legacy':lambda:u.legacy_lock(path+'.lock',0), 'both':lambda:u.readings_lock(path,0)}[mode]()
try:
    with guard:
        print('held',flush=True)
        if action=='hold': sys.stdin.buffer.read(1)
except u.LockFailed: raise
except u.LockBusy:
    print('busy',flush=True)
"#;
fn python_holder(path: &Path, mode: &str) -> Child {
    let mut child = common::python(PY_LOCK)
        .arg(path)
        .args([mode, "hold"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "held");
    child
}
fn python_probe(path: &Path, mode: &str) -> String {
    let output = common::python(PY_LOCK)
        .arg(path)
        .args([mode, "probe"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
#[test]
fn python_holders_exclude_rust() {
    let t = common::Temp::new();
    let path = t.0.join("readings.csv");
    for mode in ["os", "legacy", "both"] {
        let mut child = python_holder(&path, mode);
        let result = lock_readings(&path, Duration::from_millis(80), LOCK_STALE);
        assert_eq!(
            result.err().expect("expected contention").kind(),
            ErrorKind::TimedOut,
            "{mode}"
        );
        child.stdin.take().unwrap().write_all(b"x").unwrap();
        assert!(child.wait().unwrap().success());
        drop(lock_readings(&path, Duration::ZERO, LOCK_STALE).unwrap());
    }
}
#[test]
fn rust_holder_excludes_python() {
    let t = common::Temp::new();
    let path = t.0.join("readings.csv");
    let guard = lock_readings(&path, Duration::ZERO, LOCK_STALE).unwrap();
    for mode in ["os", "legacy", "both"] {
        assert_eq!(python_probe(&path, mode), "busy")
    }
    let output=common::python("import usage_lock as u,os\npid,token,host=u._owner(sys.argv[1]+'.lock')\nassert pid==int(sys.argv[2]) and len(token)==32 and host==u.HOST").arg(&path).arg(std::process::id().to_string()).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(guard);
    assert_eq!(python_probe(&path, "both"), "held");
    assert!(t.0.join("readings.csv.oslock").is_file());
    assert!(!t.0.join("readings.csv.lock").exists());
}
#[cfg(windows)]
#[test]
fn windows_kernel_lock_covers_only_byte_zero() {
    let t = common::Temp::new();
    let path = t.0.join("lock");
    let _guard = lock_sidecar(&path, Duration::ZERO, Duration::ZERO).unwrap();
    let o = common::python(
        r#"import msvcrt
with open(sys.argv[1],'r+b') as f:
    f.seek(1)
    msvcrt.locking(f.fileno(),msvcrt.LK_NBLCK,1)
    f.seek(1)
    msvcrt.locking(f.fileno(),msvcrt.LK_UNLCK,1)"#,
    )
    .arg(path)
    .output()
    .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}
#[test]
fn failure_on_legacy_lock_releases_kernel_lock() {
    let t = common::Temp::new();
    let path = t.0.join("r");
    let legacy = t.0.join("r.lock");
    fs::write(&legacy, b"88 2020-01-01T00:00:00Z\n").unwrap();
    assert_eq!(
        lock_readings(&path, Duration::ZERO, LOCK_STALE)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::TimedOut
    );
    assert_eq!(python_probe(&path, "os"), "held");
}
#[test]
fn replacement_token_survives_guard_drop() {
    let t = common::Temp::new();
    let path = t.0.join("r");
    let guard = lock_readings(&path, Duration::ZERO, LOCK_STALE).unwrap();
    let legacy = t.0.join("r.lock");
    let record = "77 2020-01-01T00:00:00Z aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ?\n";
    fs::write(&legacy, record).unwrap();
    drop(guard);
    assert_eq!(fs::read_to_string(&legacy).unwrap(), record);
}
#[test]
fn stale_valid_empty_and_malformed_records() {
    let t = common::Temp::new();
    let path = t.0.join("r");
    let legacy = t.0.join("r.lock");
    for bytes in [
        "",
        "7 2020-01-01T00:00:00Z\n",
        "7 2020-01-01T00:00:00Z aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa other\n",
    ] {
        fs::write(&legacy, bytes).unwrap();
        fs::File::options()
            .write(true)
            .open(&legacy)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(31))
            .unwrap();
        drop(lock_readings(&path, Duration::ZERO, LOCK_STALE).unwrap());
        assert!(!legacy.exists());
    }
    fs::write(&legacy, "malformed").unwrap();
    thread::sleep(Duration::from_millis(5));
    assert_eq!(
        lock_readings(&path, Duration::ZERO, Duration::ZERO)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(fs::read(&legacy).unwrap(), b"malformed");
}
#[cfg(windows)]
#[test]
fn stale_partial_record_with_open_writer_is_retried() {
    let t = common::Temp::new();
    let path = t.0.join("r");
    let legacy = t.0.join("r.lock");
    let mut writer = fs::File::create(&legacy).unwrap();
    writer.write_all(b"partial").unwrap();
    writer
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    let error = lock_readings(&path, Duration::ZERO, LOCK_STALE)
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    drop(writer);
    assert_eq!(fs::read(&legacy).unwrap(), b"partial");
}
#[cfg(windows)]
#[test]
#[allow(unsafe_code, reason = "marks a file delete-pending through `SetFileInformationByHandle`")]
fn delete_pending_legacy_lock_is_retried_but_directory_is_refused() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };

    let t = common::Temp::new();
    let path = t.0.join("r");
    let legacy = t.0.join("r.lock");
    fs::write(&legacy, b"").unwrap();
    let held = fs::OpenOptions::new()
        .access_mode(DELETE)
        .open(&legacy)
        .unwrap();
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    assert_ne!(
        // SAFETY: `held` keeps its handle open with DELETE access, and `disposition` is
        // readable for the size passed and outlives the call.
        unsafe {
            SetFileInformationByHandle(
                held.as_raw_handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                size_of_val(&disposition) as u32,
            )
        },
        0
    );
    let error = lock_readings(&path, Duration::ZERO, LOCK_STALE)
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    drop(held);
    drop(lock_readings(&path, Duration::ZERO, LOCK_STALE).unwrap());

    fs::create_dir(&legacy).unwrap();
    let error = lock_readings(&path, Duration::ZERO, LOCK_STALE)
        .err()
        .unwrap();
    assert_ne!(error.kind(), ErrorKind::TimedOut);
    assert!(legacy.is_dir());
}
#[test]
fn python_crash_orphan_recovery_respects_namespace_and_mount() {
    let t = common::Temp::new();
    let path = t.0.join("r");
    let o = common::python(
        r#"import os,usage_lock as u
with u.readings_lock(sys.argv[1]):
    print(int(u.HOST!='?' and u._local(sys.argv[1])),flush=True)
    os._exit(0)"#,
    )
    .arg(&path)
    .output()
    .unwrap();
    assert!(o.status.success());
    let local = String::from_utf8(o.stdout).unwrap().trim() == "1";
    assert_eq!(
        lock_readings(&path, Duration::ZERO, LOCK_STALE).is_ok(),
        local
    );
    fs::write(
        t.0.join("r.lock"),
        "99999 2020-01-01T00:00:00Z aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa foreign\n",
    )
    .unwrap();
    assert_eq!(
        lock_readings(&path, Duration::ZERO, LOCK_STALE)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::TimedOut
    );
}

#[cfg(windows)]
#[test]
fn exit_259_is_dead_while_child_handle_is_held() {
    const CHILD: &str = "FW_STORAGE_EXIT_259_CHILD";
    if std::env::var_os(CHILD).is_some() {
        std::process::exit(259);
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "storage::exit_259_is_dead_while_child_handle_is_held",
        ])
        .env(CHILD, "1")
        .spawn()
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(259));
    assert!(process_dead(child.id()));
    assert!(!process_dead(std::process::id()));
}

#[cfg(windows)]
#[test]
fn posix_rename_replaces_file_with_open_reader() {
    use std::io::Read;
    let t = common::Temp::new();
    let dir = open_verified_dir(&t.0).unwrap();
    dir.atomic_replace("state", b"v1").unwrap();
    let mut reader = fs::File::open(t.0.join("state")).unwrap();

    // NTFS FileRenameInformationEx with POSIX semantics replaces an entry even while an
    // external reader holds the previous target open with FILE_SHARE_DELETE.
    dir.atomic_replace("state", b"v2").unwrap();
    assert_eq!(dir.bounded_read("state", 16).unwrap(), b"v2");
    let mut old_bytes = Vec::new();
    reader.read_to_end(&mut old_bytes).unwrap();
    assert_eq!(old_bytes, b"v1");

    dir.atomic_replace("log", b"aaa").unwrap();
    dir.atomic_replace("old", b"prev").unwrap();
    let mut backup_reader = fs::File::open(t.0.join("old")).unwrap();
    dir.rotating_append("log", "old", 2, b"b").unwrap();
    assert_eq!(dir.bounded_read("old", 16).unwrap(), b"aaa");
    assert_eq!(dir.bounded_read("log", 16).unwrap(), b"b");
    let mut prev_bytes = Vec::new();
    backup_reader.read_to_end(&mut prev_bytes).unwrap();
    assert_eq!(prev_bytes, b"prev");
}

#[cfg(windows)]
#[test]
fn posix_delete_unlinks_immediately_with_open_reader() {
    use std::io::Read;
    let t = common::Temp::new();
    let dir = open_verified_dir(&t.0).unwrap();
    dir.atomic_replace("target", b"original").unwrap();
    let mut reader = fs::File::open(t.0.join("target")).unwrap();

    // NTFS FileDispositionInformationEx with POSIX semantics unlinks the name as soon as
    // the cleanup handle closes, without waiting for external readers to drop.
    let removed = dir
        .remove_if_present_checked("target", 32, |data| {
            assert_eq!(data, b"original");
            Ok(())
        })
        .unwrap();
    assert!(removed);
    assert!(!dir.regular_exists("target").unwrap());
    assert!(dir.create_exclusive("target", b"recreated").unwrap());
    assert_eq!(dir.bounded_read("target", 32).unwrap(), b"recreated");
    let mut unlinked = Vec::new();
    reader.read_to_end(&mut unlinked).unwrap();
    assert_eq!(unlinked, b"original");
}

#[cfg(windows)]
#[test]
fn transient_av_sharing_violation_retries_and_recovers() {
    use std::{os::windows::fs::OpenOptionsExt, sync::mpsc};
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let t = common::Temp::new();
    let dir = open_verified_dir(&t.0).unwrap();
    dir.atomic_replace("log", b"abc").unwrap();
    dir.atomic_replace("old", b"old").unwrap();

    let blocked = t.0.join("old");
    let (tx, rx) = mpsc::channel();
    let holder = thread::spawn(move || {
        // Deny FILE_SHARE_DELETE to simulate a transient AV/Defender scan handle.
        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&blocked)
            .unwrap();
        tx.send(()).unwrap();
        thread::sleep(Duration::from_millis(20));
        drop(handle);
    });
    rx.recv().unwrap();
    dir.rotating_append("log", "old", 2, b"d").unwrap();
    holder.join().unwrap();
    assert_eq!(dir.bounded_read("old", 16).unwrap(), b"abc");
    assert_eq!(dir.bounded_read("log", 16).unwrap(), b"d");
}

#[cfg(windows)]
#[test]
fn persistent_sharing_violation_fails_within_backoff_bounds() {
    use std::{os::windows::fs::OpenOptionsExt, time::Instant};
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION},
        Storage::FileSystem::FILE_SHARE_READ,
    };
    let t = common::Temp::new();
    let dir = open_verified_dir(&t.0).unwrap();
    dir.atomic_replace("log", b"abc").unwrap();
    dir.atomic_replace("old", b"old").unwrap();
    let _blocker = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(t.0.join("old"))
        .unwrap();

    let started = Instant::now();
    let err = dir.rotating_append("log", "old", 2, b"d").unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        matches!(
            err.raw_os_error().and_then(|c| u32::try_from(c).ok()),
            Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
        ),
        "unexpected error: {err:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(40) && elapsed < Duration::from_secs(2),
        "backoff duration out of expected bounds: {elapsed:?}"
    );
    drop(_blocker);
    assert_eq!(dir.bounded_read("old", 16).unwrap(), b"old");
    assert_eq!(dir.bounded_read("log", 16).unwrap(), b"abc");
}

#[cfg(windows)]
#[test]
fn checked_replace_rechecks_before_every_rename_attempt() {
    use std::{cell::Cell, io, os::windows::fs::OpenOptionsExt, sync::mpsc};
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION},
        Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE},
    };
    let t = common::Temp::new();
    let dir = open_verified_dir(&t.0).unwrap();
    dir.atomic_replace("state", b"v1").unwrap();
    let target = t.0.join("state");
    // Shares write but not delete, so a newer edit can land while every rename fails.
    let blocker = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&target)
        .unwrap();

    // Persistent contention: one precondition check per rename, six in total.
    let checks = Cell::new(0);
    let err = dir
        .atomic_replace_checked("state", b"mine", || {
            checks.set(checks.get() + 1);
            Ok::<_, io::Error>(())
        })
        .unwrap_err();
    assert!(
        matches!(
            err.raw_os_error().and_then(|c| u32::try_from(c).ok()),
            Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
        ),
        "unexpected error: {err:?}"
    );
    assert_eq!(checks.get(), 6);

    // Transient contention: a newer edit lands after the first check and the holder leaves
    // during the backoff. The next check must see the edit and refuse the rename.
    let (tx, rx) = mpsc::channel();
    let holder = thread::spawn(move || {
        rx.recv().unwrap();
        thread::sleep(Duration::from_millis(30));
        drop(blocker);
    });
    checks.set(0);
    let err = dir
        .atomic_replace_checked("state", b"mine", || {
            checks.set(checks.get() + 1);
            if fs::read(&target)? != b"v1" {
                return Err(io::Error::other("conflict"));
            }
            fs::write(&target, b"newer")?;
            tx.send(()).unwrap();
            Ok(())
        })
        .unwrap_err();
    holder.join().unwrap();
    assert_eq!(err.to_string(), "conflict");
    assert_eq!(checks.get(), 2);
    assert_eq!(fs::read(&target).unwrap(), b"newer");
    assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1, "stage file left");
}
