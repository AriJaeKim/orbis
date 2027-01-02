use super::*;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use std::{
    cell::RefCell,
    collections::HashSet,
    marker::PhantomData,
    path::PathBuf,
    rc::Rc,
    sync::LazyLock,
    time::{Instant, SystemTime},
};

pub const LOCK_WAIT: Duration = Duration::from_secs(5);
pub const LOCK_STALE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);
static HOST: LazyLock<String> = LazyLock::new(|| {
    platform::host()
        .filter(|s| {
            s.len() <= 120
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c))
        })
        .unwrap_or_else(|| "?".into())
});
/// Whole-second clock skew allowed between a recorded and a re-queried process
/// start time. Linux derives start times from a boot time that can jitter by one
/// second, so only a larger difference proves the PID was reused.
pub const START_TIME_TOLERANCE_S: u64 = 1;
/// Separates the host from the owner's start time in the record's fourth field.
/// Neither host alphabet (Rust `HOST`, Python `usage_lock.HOST`) contains it, and
/// keeping four fields leaves the record readable by older Rust and Python readers.
const START_SEP: char = '@';
const START_DIGITS_MAX: usize = 20;
/// This process's start time, queried once. `None` when the host cannot report it.
static START: LazyLock<Option<u64>> = LazyLock::new(|| platform::start_time_s(std::process::id()));
type Identity = (u64, u64);
thread_local! {static HELD:RefCell<HashSet<Identity>>=RefCell::default();}

#[must_use = "keep this guard alive throughout the protected transaction"]
pub struct SidecarLock {
    _file: File,
    dir: VerifiedDir,
    id: Identity,
    _thread: PhantomData<Rc<()>>,
}
impl SidecarLock {
    pub(crate) fn directory(&self) -> &VerifiedDir {
        &self.dir
    }
}
impl Drop for SidecarLock {
    fn drop(&mut self) {
        // Explicit platform unlock releases the OS lock immediately even if a
        // concurrent fork() in another thread briefly duplicated this fd before execve().
        let _ = platform::unlock(&self._file);
        HELD.with(|held| held.borrow_mut().remove(&self.id));
    }
}

fn parent_and_name(path: &Path) -> io::Result<(PathBuf, &str)> {
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(unsafe_path());
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(unsafe_path)?;
    component(name)?;
    let absolute = absolute_path(path)?;
    Ok((absolute.parent().ok_or_else(unsafe_path)?.to_owned(), name))
}
fn deadline(wait: Duration) -> io::Result<Instant> {
    Instant::now()
        .checked_add(wait)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid wait"))
}
fn pause(end: Instant, poll: Duration) -> io::Result<()> {
    let remaining = end.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "lock is held by another writer",
        ));
    }
    std::thread::sleep(remaining.min(poll));
    Ok(())
}
fn take(dir: VerifiedDir, name: &str, end: Instant, poll: Duration) -> io::Result<SidecarLock> {
    loop {
        let acquired = (|| {
            let file = dir.open_file(name, Mode::Sidecar)?;
            let id = platform::id(&file, false)?;
            if HELD.with(|h| h.borrow().contains(&id)) {
                return Err(io::Error::other("this thread already holds the sidecar"));
            }
            platform::try_lock(&file)?;
            dir.verify(name, &file)?;
            HELD.with(|h| h.borrow_mut().insert(id));
            Ok((file, id))
        })();
        match acquired {
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || sharing(&e)
                    || e.kind() == io::ErrorKind::NotFound =>
            {
                pause(end, poll)?
            }
            Ok((file, id)) => {
                return Ok(SidecarLock {
                    _file: file,
                    dir,
                    id,
                    _thread: PhantomData,
                });
            }
            Err(error) => return Err(error),
        }
    }
}
/// Lock byte zero (Windows) or flock the stable sidecar (Unix). Keep this guard
/// through compare and replace; removing the sidecar would split the lock domain.
pub fn lock_sidecar(path: &Path, wait: Duration, poll: Duration) -> io::Result<SidecarLock> {
    let end = deadline(wait)?;
    let (parent, name) = parent_and_name(path)?;
    take(VerifiedDir::strict(&parent)?, name, end, poll)
}

#[must_use = "keep both locks until the readings update has been published"]
pub struct ReadingsLock {
    sidecar: SidecarLock,
    name: String,
    token: String,
    identity: Identity,
}
struct Record<'a> {
    pid: Option<u32>,
    token: Option<&'a str>,
    host: Option<&'a str>,
    /// The owner's whole-second UNIX start time; `None` in older records or when
    /// the writer's host could not report it.
    start_time_s: Option<u64>,
}
/// Whole-second UNIX start time of process `pid`, or `None` when it is not running,
/// not visible, or the host cannot report it. Never guesses `0`.
pub fn process_start_time_s(pid: u32) -> Option<u64> {
    platform::start_time_s(pid)
}
/// This process's start time as recorded in its lock files; see [`process_start_time_s`].
pub fn own_start_time_s() -> Option<u64> {
    *START
}
/// True only when both start times are known and differ by more than
/// [`START_TIME_TOLERANCE_S`]: the live PID then belongs to a different process.
/// An unknown start time on either side never proves reuse (fail closed).
pub fn start_time_mismatch(recorded: Option<u64>, current: Option<u64>) -> bool {
    matches!((recorded, current), (Some(a), Some(b)) if a.abs_diff(b) > START_TIME_TOLERANCE_S)
}
/// The recorded owner is gone when its PID has ended, or when the PID is live but
/// started at a different time (PID reuse). Probes are injected for tests.
fn owner_gone(
    pid: u32,
    recorded: Option<u64>,
    dead: impl Fn(u32) -> bool,
    start: impl Fn(u32) -> Option<u64>,
) -> bool {
    dead(pid) || start_time_mismatch(recorded, start(pid))
}
fn host_field(host: &str, start: Option<u64>) -> String {
    match start {
        Some(s) => format!("{host}{START_SEP}{s}"),
        None => host.to_owned(),
    }
}
fn split_host(field: &str) -> Option<(&str, Option<u64>)> {
    let Some((host, start)) = field.split_once(START_SEP) else {
        return Some((field, None));
    };
    if start.is_empty()
        || start.len() > START_DIGITS_MAX
        || !start.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some((host, Some(start.parse().ok()?)))
}
fn parse_record(bytes: &[u8]) -> Option<Record<'_>> {
    if bytes.len() > 256 {
        return None;
    }
    let parts: Vec<_> = std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}')
        .split_whitespace()
        .collect();
    if !(2..=4).contains(&parts.len())
        || parts[0].is_empty()
        || !parts[0].bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let timestamp = parts[1];
    if DateTime::parse_from_rfc3339(timestamp).is_err()
        && ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"]
            .iter()
            .all(|fmt| NaiveDateTime::parse_from_str(timestamp, fmt).is_err())
        && NaiveDate::parse_from_str(timestamp, "%Y-%m-%d").is_err()
    {
        return None;
    }
    let token = parts.get(2).copied();
    if token.is_some_and(|s| {
        s.len() != 32
            || !s
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    }) {
        return None;
    }
    let (host, start_time_s) = match parts.get(3) {
        Some(field) => {
            let (host, start) = split_host(field)?;
            (Some(host), start)
        }
        None => (None, None),
    };
    Some(Record {
        pid: parts[0]
            .parse()
            .ok()
            .filter(|&p| p > 0 && parts[0].len() <= 10),
        token,
        host,
        start_time_s,
    })
}
fn record_bytes(file: &File) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(257).read_to_end(&mut bytes)?;
    Ok(bytes)
}
fn lock_contention(error: &io::Error) -> bool {
    #[cfg(windows)]
    if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_DELETE_PENDING as i32) {
        return true;
    }
    sharing(error)
}
impl Drop for ReadingsLock {
    fn drop(&mut self) {
        let _ = (|| -> io::Result<()> {
            let file = self.sidecar.dir.open_file(&self.name, Mode::Cleanup)?;
            let bytes = record_bytes(&file)?;
            if platform::id(&file, false)? == self.identity
                && parse_record(&bytes).and_then(|r| r.token) == Some(&self.token)
            {
                self.sidecar.dir.verify(&self.name, &file)?;
                platform::remove(&self.sidecar.dir.handle, &self.name, &file)?;
            }
            Ok(())
        })();
    }
}
fn recover(dir: &VerifiedDir, parent: &Path, name: &str, stale: Duration) -> io::Result<bool> {
    let initial = dir.open_file(name, Mode::Read)?;
    let before = initial.metadata()?;
    let Some(age) = SystemTime::now().duration_since(before.modified()?).ok() else {
        return Ok(false);
    };
    let bytes = record_bytes(&initial)?;
    let record = parse_record(&bytes);
    if age <= stale {
        let orphan = record.as_ref().is_some_and(|r| {
            HOST.as_str() != "?"
                && r.host == Some(&HOST)
                && r.pid.is_some_and(|pid| {
                    owner_gone(pid, r.start_time_s, platform::dead, platform::start_time_s)
                })
                && platform::local(&dir.handle, parent)
        });
        if !orphan {
            return Ok(false);
        }
    }
    // Retain the initial descriptor so its file ID cannot be recycled between inspections.
    let cleanup = dir.open_file(name, Mode::Cleanup)?;
    let after = cleanup.metadata()?;
    if platform::id(&initial, false)? != platform::id(&cleanup, false)?
        || before.len() != after.len()
        || before.modified()? != after.modified()?
        || bytes != record_bytes(&cleanup)?
    {
        return Ok(false);
    }
    dir.verify(name, &cleanup)?;
    if !bytes.is_empty() && record.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "stale legacy lock record is unreadable",
        ));
    }
    platform::remove(&dir.handle, name, &cleanup)?;
    Ok(true)
}
/// Take the kernel lock and the legacy writer record within one wait budget.
/// The input names the readings file; both sidecar names are derived here.
pub fn lock_readings(path: &Path, wait: Duration, stale: Duration) -> io::Result<ReadingsLock> {
    let end = deadline(wait)?;
    let (parent, base) = parent_and_name(path)?;
    let dir = VerifiedDir::strict(&parent)?;
    let sidecar = take(dir, &format!("{base}.oslock"), end, POLL)?;
    let dir = &sidecar.dir;
    let name = format!("{base}.lock");
    let token = unique_token()?;
    loop {
        match dir.open_file(&name, Mode::Legacy) {
            Ok(mut file) => {
                let identity = platform::id(&file, false)?;
                let initialized = writeln!(
                    file,
                    "{} {} {} {}",
                    std::process::id(),
                    Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
                    token,
                    host_field(&HOST, *START)
                )
                .and_then(|_| dir.verify(&name, &file));
                if let Err(e) = initialized {
                    if dir.verify(&name, &file).is_ok() {
                        let _ = platform::remove(&dir.handle, &name, &file);
                    }
                    return Err(e);
                }
                return Ok(ReadingsLock {
                    sidecar,
                    name,
                    token,
                    identity,
                });
            }
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    || lock_contention(&e)
                    || cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied =>
            {
                match recover(dir, &parent, &name, stale) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    // Interrupted: the record was unlinked between open and query.
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::Interrupted
                        ) || lock_contention(&e) => {}
                    Err(e) => return Err(e),
                }
                pause(end, POLL)?
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_owner_requires_well_formed_record() {
        assert!(
            parse_record(b"42 2020-01-02T00:00:00Z")
                .unwrap()
                .token
                .is_none()
        );
        let full = b"42 2020-01-02T00:00:00Z aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa host";
        let r = parse_record(full).unwrap();
        assert_eq!(r.pid, Some(42));
        assert_eq!(r.host, Some("host"));
        for bad in [
            b"42 invalid".as_slice(),
            b"42 2020-01-02T00:00:00Z short host",
            &[b' '; 257],
        ] {
            assert!(parse_record(bad).is_none());
        }
    }

    const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn record_round_trips_pid_and_start_time() {
        let line = format!(
            "42 2020-01-02T00:00:00Z {TOKEN} {}\n",
            host_field("host", Some(1_700_000_000))
        );
        let r = parse_record(line.as_bytes()).unwrap();
        assert_eq!(r.pid, Some(42));
        assert_eq!(r.token, Some(TOKEN));
        assert_eq!(r.host, Some("host"));
        assert_eq!(r.start_time_s, Some(1_700_000_000));
        // Four fields stay four: older Rust and Python readers keep parsing it.
        assert_eq!(line.split_whitespace().count(), 4);
        // Unknown start time writes the old format exactly.
        assert_eq!(host_field("host", None), "host");
    }

    #[test]
    fn old_records_without_start_time_still_parse() {
        let line = format!("42 2020-01-02T00:00:00Z {TOKEN} host");
        let r = parse_record(line.as_bytes()).unwrap();
        assert_eq!((r.host, r.start_time_s), (Some("host"), None));
        let r = parse_record(b"42 2020-01-02T00:00:00Z").unwrap();
        assert_eq!((r.pid, r.host, r.start_time_s), (Some(42), None, None));
    }

    #[test]
    fn malformed_start_time_rejects_record() {
        for host in ["host@", "host@-1", "host@1x", "host@123456789012345678901"] {
            let line = format!("42 2020-01-02T00:00:00Z {TOKEN} {host}");
            assert!(parse_record(line.as_bytes()).is_none(), "{host}");
        }
    }

    #[test]
    fn live_pid_with_different_start_time_is_reused_and_stale() {
        let alive = |_| false;
        assert!(owner_gone(7, Some(1_000), alive, |_| Some(1_002)));
        assert!(owner_gone(7, Some(1_002), alive, |_| Some(1_000)));
    }

    #[test]
    fn live_pid_with_matching_start_time_is_alive() {
        let alive = |_| false;
        assert!(!owner_gone(7, Some(1_000), alive, |_| Some(1_000)));
        // Within the one-second tolerance either way.
        assert!(!owner_gone(7, Some(1_000), alive, |_| Some(1_001)));
        assert!(!owner_gone(7, Some(1_001), alive, |_| Some(1_000)));
    }

    #[test]
    fn unknown_start_time_fails_closed() {
        let alive = |_| false;
        assert!(!owner_gone(7, None, alive, |_| Some(1_000)));
        assert!(!owner_gone(7, Some(1_000), alive, |_| None));
        assert!(!owner_gone(7, None, alive, |_| None));
        // A dead PID is stale whatever its start time.
        assert!(owner_gone(7, None, |_| true, |_| None));
    }

    #[test]
    fn own_process_start_time_matches_itself() {
        let me = std::process::id();
        let first = process_start_time_s(me);
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        assert!(first.is_some_and(|s| s > 0));
        #[cfg(target_os = "macos")]
        {
            assert_eq!(process_start_time_s(0), None);
            assert_eq!(process_start_time_s(u32::MAX), None);
        }
        assert!(!start_time_mismatch(first, process_start_time_s(me)));
        assert!(!owner_gone(
            me,
            own_start_time_s(),
            platform::dead,
            process_start_time_s
        ));
    }

    #[test]
    fn sidecar_lock_unlocks_on_drop_even_with_duplicated_handle() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let dir = TempDirGuard(base.join(format!(
            "fw-sidecar-unlock-{}-{nanos}",
            std::process::id(),
        )));
        std::fs::create_dir_all(&dir.0).unwrap();
        let lock_path = dir.0.join("state.lock");
        let guard = lock_sidecar(&lock_path, Duration::ZERO, Duration::ZERO)
            .expect("initial sidecar lock should succeed");
        let dup = guard._file.try_clone().unwrap();
        assert!(
            lock_sidecar(&lock_path, Duration::ZERO, Duration::ZERO).is_err(),
            "second sidecar lock must fail while held"
        );
        drop(guard);
        let reacquired = lock_sidecar(&lock_path, Duration::ZERO, Duration::ZERO)
            .expect("platform::unlock on drop must release sidecar lock despite duplicated handle");
        drop(reacquired);
        drop(dup);
    }
}
