//! Whether an `agy` binary accepts delegate runs, remembered per build. Request handlers ask
//! this synchronously, so it must not start the CLI on every call.
use crate::gemini::{Cli, Identity, SystemCli};
use hashlink::LinkedHashMap;
use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Limit for one check on a request path. The background meter waits longer.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a timed-out or failed check counts as unverified before it runs again.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Builds remembered at once. Updates and per-version install paths would otherwise pile up.
const MAX_ENTRIES: usize = 32;

static CACHE: LazyLock<VerifyCache> = LazyLock::new(VerifyCache::default);

pub(super) fn verified_agy(exe: &Path) -> bool {
    exe.file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("agy"))
        // Sign-in settings can change without a new binary, so they are never cached.
        && crate::t3_provider::discover("agy", None).is_ok()
        && CACHE.check(exe, Instant::now, probe)
}

/// The answer from `agy --help`, or `None` when the run did not give one.
fn probe(exe: &Path) -> Option<bool> {
    match SystemCli::new(None)
        .with_help_timeout(VERIFY_TIMEOUT)
        .help(exe)
    {
        Ok((true, help)) => Some(advertises_agy_modes(&help)),
        _ => None,
    }
}

struct Entry {
    id: Identity,
    verified: bool,
    /// Set when the check gave no answer.
    retry_at: Option<Instant>,
}

/// Least recently asked about first.
#[derive(Default)]
struct VerifyCache(Mutex<LinkedHashMap<PathBuf, Entry>>);

impl VerifyCache {
    /// The lock is held through `probe`, so concurrent callers share one run.
    fn check(
        &self,
        exe: &Path,
        clock: impl Fn() -> Instant,
        probe: impl FnOnce(&Path) -> Option<bool>,
    ) -> bool {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(id) = Identity::of(exe) else {
            return false;
        };
        if let Some(entry) = entries.to_back(exe)
            && entry.id == id
            && entry.retry_at.is_none_or(|at| clock() < at)
        {
            return entry.verified;
        }
        let answer = probe(exe);
        // Replaced while it ran: the answer may belong to either build.
        if Identity::of(exe).as_ref() != Some(&id) {
            entries.remove(exe);
            return false;
        }
        let verified = answer == Some(true);
        let retry_at = answer.is_none().then(|| clock() + RETRY_AFTER);
        entries.insert(
            exe.to_path_buf(),
            Entry {
                id,
                verified,
                retry_at,
            },
        );
        while entries.len() > MAX_ENTRIES {
            entries.pop_front();
        }
        verified
    }
}

fn advertises_agy_modes(help: &str) -> bool {
    help.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some("--mode") && ["plan", "accept-edits", "auto"].iter().all(|mode|
            line.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|token| token == *mode))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use std::{cell::Cell, fs, thread};

    #[test]
    fn agy_help_requires_the_complete_mode_vocabulary() {
        assert!(advertises_agy_modes("  --mode   Set mode (accept-edits, auto, plan)"));
        for help in ["", "--model plan auto accept-edits", "--mode auto accept-edits",
            "--mode plan automatic accept-edits", "--mode unsupported\n--other plan auto accept-edits"] {
            assert!(!advertises_agy_modes(help));
        }
    }

    #[test]
    fn one_build_is_checked_once_and_a_failed_check_is_retried_later() {
        assert_eq!(VERIFY_TIMEOUT, Duration::from_secs(5));
        let dir = temp_root("fw-agy-verify");
        let exe = dir.join("agy.exe");
        fs::write(&exe, b"one").unwrap();
        let (cache, runs, now) = (VerifyCache::default(), Cell::new(0), Cell::new(Instant::now()));
        let check = |answer| {
            cache.check(&exe, || now.get(), |_| {
                runs.set(runs.get() + 1);
                answer
            })
        };
        assert!(check(Some(true)));
        now.set(now.get() + RETRY_AFTER * 100);
        assert!(check(None), "an answer lasts as long as the build");
        assert_eq!(runs.get(), 1);

        // A new size is a new build, and a refusal lasts too.
        fs::write(&exe, b"second").unwrap();
        assert!(!check(Some(false)));
        assert!(!check(Some(true)));
        assert_eq!(runs.get(), 2);

        // No answer: unverified without another run until the wait is over.
        fs::write(&exe, b"third build").unwrap();
        assert!(!check(None));
        assert!(!check(Some(true)));
        assert_eq!(runs.get(), 3);
        now.set(now.get() + RETRY_AFTER);
        assert!(check(Some(true)));
        assert_eq!(runs.get(), 4);

        // Same size, new modification time.
        let file = fs::File::options().write(true).open(&exe).unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))
            .unwrap();
        drop(file);
        assert!(!check(Some(false)));
        assert_eq!(runs.get(), 5);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_build_replaced_during_its_check_is_not_trusted() {
        let dir = temp_root("fw-agy-verify-swap");
        let exe = dir.join("agy.exe");
        fs::write(&exe, b"one").unwrap();
        let cache = VerifyCache::default();
        let swapped = cache.check(&exe, Instant::now, |exe| {
            fs::write(exe, b"replaced").unwrap();
            Some(true)
        });
        assert!(!swapped);
        assert!(cache.check(&exe, Instant::now, |_| Some(true)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_callers_share_one_run() {
        let dir = temp_root("fw-agy-verify-shared");
        let exe = dir.join("agy.exe");
        fs::write(&exe, b"one").unwrap();
        let cache = VerifyCache::default();
        let runs = Mutex::new(0);
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    assert!(cache.check(&exe, Instant::now, |_| {
                        *runs.lock().unwrap() += 1;
                        thread::sleep(Duration::from_millis(50));
                        Some(true)
                    }));
                });
            }
        });
        assert_eq!(*runs.lock().unwrap(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_least_recently_asked_build_is_forgotten_at_the_cap() {
        let dir = temp_root("fw-agy-verify-cap");
        let exes: Vec<PathBuf> = (0..=MAX_ENTRIES)
            .map(|n| {
                let exe = dir.join(format!("agy-{n}.exe"));
                fs::write(&exe, b"one").unwrap();
                exe
            })
            .collect();
        let (cache, runs) = (VerifyCache::default(), Cell::new(0));
        let check = |n: usize| {
            cache.check(&exes[n], Instant::now, |_| {
                runs.set(runs.get() + 1);
                Some(true)
            })
        };
        for n in 0..MAX_ENTRIES {
            assert!(check(n));
        }
        // Asking about the oldest again makes the second oldest next to go.
        assert!(check(0) && check(MAX_ENTRIES));
        assert_eq!(runs.get(), MAX_ENTRIES + 1);
        assert_eq!(cache.0.lock().unwrap().len(), MAX_ENTRIES);
        assert!(check(0));
        assert_eq!(runs.get(), MAX_ENTRIES + 1);
        assert!(check(1));
        assert_eq!(runs.get(), MAX_ENTRIES + 2);
        assert_eq!(cache.0.lock().unwrap().len(), MAX_ENTRIES);
        fs::remove_dir_all(dir).unwrap();
    }
}
