"""The readings lock: one OS lock every readings.csv writer takes (--reading, --reset-at, --window-end,
--remove-reading and usage_meters.record), plus the old readings.csv.lock file for writers from older versions.

  os_lock(path)                 an OS lock on path (a sidecar such as readings.csv.oslock): byte 0 with
                                msvcrt.locking(LK_NBLCK) on Windows, flock(LOCK_EX | LOCK_NB) elsewhere
  legacy_lock(path)             the older lock: path (readings.csv.lock) made by an exclusive create, holding this
                                writer's pid and a random token; one older than `stale` s is broken
  readings_lock(readings)       both for readings.csv: the OS lock on readings.csv.oslock first, then
                                readings.csv.lock, within one wait

Each is a context manager and raises LockBusy when its wait (LOCK_WAIT_S, 5 s) runs out; it retries every 50 ms.

The OS lock is the strict one. The kernel drops it when its holder closes the file or dies, so there is nothing
stale to break: a live writer, however slow, is never overlapped by another writer of this version. The sidecar
file is created when missing and never deleted (deleting it would let two writers lock two different files). On
POSIX a writer that locked a file which was then unlinked or replaced closes it and tries again.

readings.csv.lock is only for an update's mixed window, when a daemon or window started before the update still
runs the older code, which takes nothing but that file. Against such a writer this lock is as safe as the older
one was, no more: the older code breaks a lock file older than 30 s. A writer removes the file on exit only when
it still holds its own token. A file a writer of this version left behind is broken at once by the next one (which
holds the OS lock) only when it names this writer's pid namespace (HOST, see _host), sits on a disk of this
kernel's own (_local) and the pid in it has ended. While that pid may still run (say the sidecar was deleted under
it), for a file from another namespace (Windows and WSL sharing one readings.csv through /mnt/c, two WSL distros,
two containers or two machines on a shared folder: their OS locks need not exclude each other, and a pid from
there means nothing here), for a file on a network or shared-folder mount (clones of one machine can share a
tag, see _host), when this writer cannot name its own namespace (HOST is '?'), and for an older version's file,
the break waits 30 s, as before. A later release drops the file once every install is past this one.

While it waits, a writer on Windows reads the file's owner only once the cheap checks pass (HOST is known, the disk
is local), and it opens the file sharing delete access (_open_shared), so the holder, an older version's
included, can still remove it: CPython's open() does not share it, and an older writer whose remove fails leaves
its file for the 30 s break. One window is left: on a Windows that keeps a removed file's name until its last
handle closes, a create during that read (well under a millisecond) fails with PermissionError, which writers of
both versions treat as a held lock and retry 50 ms later. POSIX never blocks a remove on an open file.

This is a lock for cooperating writers on one machine, not a distributed lock. _local tells a local disk from a
network or shared-folder mount by its drive or file system type only; storage that several machines or clones
share at the block level but that shows up as a local disk (a shared virtual disk, a cluster volume) is not
detected and is not supported: writers there need not exclude each other at all.

Windows hardening (CVE-2025-68146 class: a symlink or junction planted at a lock path between a check and an open
redirects the write). Every open of a lock file on Windows is CreateFileW with FILE_FLAG_OPEN_REPARSE_POINT and a
handle check that refuses a reparse point, including the legacy file's exclusive create (_create_new), which
os.open would let follow a dangling symlink and create its target; POSIX uses O_NOFOLLOW (and O_EXCL). After the
create, the path must still name the new file (_same_file), so a folder swapped for a junction mid-create fails
closed as LockFailed. A stale or orphaned legacy file is removed only when it is still the very file that was
judged stale (_remove_if_same): on Windows it is opened by handle, checked by handle and deleted through that
handle, so a file swapped in after the check is never the one removed. A legacy create whose record then fails to
initialize removes only the file it made (_remove_created: that file's identity, by the same handle-bound delete),
and nothing when the identity is absent or ambiguous. On POSIX that writer keeps its descriptor open until the
cleanup is done: a closed file's inode can be reused at once (ext4 does) by a replacement created at the path, whose
identity would then match. Windows closes it first, as its handle shares no delete access.

A sharing violation opening the sidecar (32 or 33: a virus scanner, indexer or backup briefly holding the file, an
oplock break in flight) is retried within the wait with a doubling, jittered delay (RETRY_S up to
SHARING_BACKOFF_MAX_S) for at most SHARING_WAIT_S; when it does not clear by then it is the same retryable LockBusy
as before. Nothing else is retried: any other error still fails closed at once.

Each acquire opens its own handle (not inherited by child processes), so a second thread contends through the OS
like a second process. Taking a lock this thread already holds is a bug: it raises RuntimeError at once instead of
waiting on itself. Only contention is retried. Any other OS error opening or locking the sidecar raises at once, as
a LockBusy whose message names the sidecar, so every writer reports it the way it reports a busy lock, not with a
traceback: a missing folder or a Windows sharing violation (another program, a backup say, has the file open),
which can clear by itself, as a plain LockBusy; anything else (a file another user owns, say from a write run with
sudo; a disk that cannot lock files, ENOLCK or EOPNOTSUPP) as LockFailed, whose message says how to fix it. Nothing
is written without the lock.
Standard library only; it never reads the config or imports usage_ledger, so every entry point takes its path.
"""
import errno, hashlib, math, os, platform, random, re, secrets, stat, sys, threading, time
from datetime import datetime, timezone

IS_WIN = os.name == 'nt'
if IS_WIN:
    import msvcrt
else:
    import fcntl

LOCK_WAIT_S, LOCK_STALE_S = 5.0, 30.0  # the wait for a lock; the age at which an old readings.csv.lock is broken
RETRY_S = 0.05
# A sharing violation opening the sidecar is retried for at most SHARING_WAIT_S (within the wait), its delay doubling
# from RETRY_S up to SHARING_BACKOFF_MAX_S, each delay cut by up to SHARING_JITTER of itself.
SHARING_WAIT_S, SHARING_BACKOFF_MAX_S, SHARING_JITTER = 1.0, 0.4, 0.5
# CreateFileW access, share and disposition values this module uses
GENERIC_READ, GENERIC_WRITE, DELETE, FILE_READ_ATTRIBUTES = 0x80000000, 0x40000000, 0x00010000, 0x00000080
SHARE_RW, SHARE_ALL = 3, 7  # FILE_SHARE_READ | FILE_SHARE_WRITE (as os.open shares); and | FILE_SHARE_DELETE
CREATE_NEW, OPEN_EXISTING, OPEN_ALWAYS = 1, 3, 4
FILE_DISPOSITION_INFO = 4  # FILE_INFO_BY_HANDLE_CLASS FileDispositionInfo
# errno of a lock another handle holds: EACCES from LK_NBLCK (EDEADLOCK is LK_LOCK's), EWOULDBLOCK from flock
BUSY = {errno.EACCES, errno.EDEADLOCK} if IS_WIN else {errno.EAGAIN, errno.EWOULDBLOCK}

_monotonic, _sleep = time.monotonic, time.sleep  # the tests' seams for the retry clock
_jitter = random.random  # the tests' seam for the sharing-violation backoff's jitter

_HELD = set()  # (thread id, normalized lock path) of every lock this process holds
_HELD_GUARD = threading.Lock()


class LockBusy(Exception):
    """The lock was not taken: another writer held it for the whole wait. retry: running the command again soon can
    work."""
    retry = True


class LockFailed(LockBusy):
    """The lock was not taken because the OS refused it, not because another writer held it. Running the command
    again will not help until someone fixes the sidecar the message names."""
    retry = False


SHARING = {32, 33}  # Windows ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION: another program has the file open


def _failed(path, e):
    """The LockBusy for an OS error (not contention) opening or locking path. A missing folder (nothing to delete)
    and a Windows sharing violation (a backup or virus scanner reading the file, which lets go by itself) can clear
    on their own: a LockBusy that may be retried. Anything else (another user owns the file, the disk cannot lock
    files) needs a fix first: LockFailed."""
    why = e.strerror or e
    if e.errno == errno.ENOENT:
        return LockBusy(f'the folder of the lock file {path} is missing ({why}); make it or fix the path, then run '
                        'the command again')
    if getattr(e, 'winerror', None) in SHARING:
        return LockBusy(f'another program (a backup or virus scanner, say) has the lock file {path} open ({why}); '
                        'run the command again in a few seconds')
    return LockFailed(f'the lock file {path} could not be locked ({why}). If another user owns it (say a write run '
                      'with sudo made it), delete it or give it back to this user; if this disk cannot lock files, '
                      'keep the ledger on a local disk. Then run the command again')


def _finite(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        return math.isfinite(value)
    except OverflowError:
        return False


def _duration(path, value, label):
    if not _finite(value) or value < 0:
        raise LockFailed(f'{path}: {label} must be a finite, nonnegative number')


def _clock(path):
    now = _monotonic()
    if not _finite(now):
        raise LockFailed(f'{path}: lock clock unavailable')
    return now


def _deadline(path, wait):
    _duration(path, wait, 'wait')
    if wait > threading.TIMEOUT_MAX:
        raise LockFailed(f'{path}: wait exceeds the platform timeout limit')
    end = _clock(path) + wait
    if not _finite(end):
        raise LockFailed(f'{path}: lock deadline overflowed')
    return end


def _regular(info, path):
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
            or getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise OSError(errno.EINVAL, 'the lock file is not an unlinked regular file', os.fsdecode(path))
    return info


def _check_path(path):
    if IS_WIN and ':' in os.path.splitdrive(os.fsdecode(path))[1]:
        raise OSError(errno.EINVAL, 'the lock path names a stream', os.fsdecode(path))


def _leaf(path):
    _check_path(path)
    return _regular(os.lstat(path), path)


def _key(path):
    folder, name = os.path.split(os.path.abspath(os.fsdecode(path)))
    return threading.get_ident(), os.path.normcase(os.path.join(os.path.realpath(folder), name))


def _claim(path):
    """Register path as held by this thread; RuntimeError when it already is (a nested acquire)."""
    k = _key(path)
    with _HELD_GUARD:
        if k in _HELD:
            raise RuntimeError(f'{path} is already locked by this thread: a nested acquire would wait on itself')
        _HELD.add(k)
    return k


def _unclaim(k):
    with _HELD_GUARD:
        _HELD.discard(k)


def _open(path):
    try:
        _leaf(path)
    except FileNotFoundError:
        pass
    if IS_WIN:  # CreateFileW, not os.open, whose error loses the sharing violation (both are EACCES)
        # GENERIC_READ | GENERIC_WRITE; FILE_SHARE_READ | FILE_SHARE_WRITE, as os.open shares; OPEN_ALWAYS
        fd = _win_open(path, GENERIC_READ | GENERIC_WRITE, SHARE_RW, OPEN_ALWAYS, os.O_RDWR | os.O_BINARY)
    else:
        # O_NOFOLLOW: a sidecar planted as a symlink must not open (or create) its target
        fd = os.open(path, os.O_RDWR | os.O_CREAT | getattr(os, 'O_CLOEXEC', 0) | getattr(os, 'O_NOFOLLOW', 0), 0o600)
    try:
        _regular(os.fstat(fd), path)
        os.set_inheritable(fd, False)
    except BaseException:
        os.close(fd)
        raise
    return fd


def _win_open(path, access, share, disposition, flags):
    """Windows: a file descriptor (with `flags`, for msvcrt.open_osfhandle) of path opened by CreateFileW, its
    handle not inherited. Raises OSError carrying Windows' own error (winerror), so a sharing violation shows."""
    import ctypes
    from ctypes import wintypes
    k = ctypes.WinDLL('kernel32', use_last_error=True)
    k.CreateFileW.restype = wintypes.HANDLE
    k.CreateFileW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD,
                              wintypes.DWORD, wintypes.HANDLE)
    k.CloseHandle.argtypes = (wintypes.HANDLE,)
    # FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT (only the leaf).
    h = k.CreateFileW(os.fsdecode(path), access, share, None, disposition, 0x00200080, None)
    if h is None or h == wintypes.HANDLE(-1).value:  # INVALID_HANDLE_VALUE
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        get_attributes = k.GetFileInformationByHandleEx
        get_attributes.argtypes = (wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD)
        attributes = (wintypes.DWORD * 2)()  # FILE_ATTRIBUTE_TAG_INFO
        if not get_attributes(h, 9, ctypes.byref(attributes), ctypes.sizeof(attributes)):
            raise ctypes.WinError(ctypes.get_last_error())
        if attributes[0] & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise OSError(errno.EINVAL, 'the lock file is a reparse point', os.fsdecode(path))
        return msvcrt.open_osfhandle(h, flags)  # the descriptor owns the handle from here
    except BaseException:
        k.CloseHandle(h)
        raise


def _create_new(path):
    """A write-only descriptor of path, created by this call (an exclusive create), not inherited. Anything already
    at path, a symlink or junction included, raises FileExistsError (on Windows PermissionError for a folder or
    junction). On Windows CreateFileW with CREATE_NEW and FILE_FLAG_OPEN_REPARSE_POINT, so a dangling symlink at
    path is never followed to create its target."""
    if IS_WIN:
        fd = _win_open(path, GENERIC_WRITE, SHARE_RW, CREATE_NEW, os.O_WRONLY | os.O_BINARY)
    else:
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, 'O_CLOEXEC', 0)
                     | getattr(os, 'O_NOFOLLOW', 0), 0o600)
    try:
        _regular(os.fstat(fd), path)
        os.set_inheritable(fd, False)
    except BaseException:
        os.close(fd)
        raise
    return fd


def _remove_if_same(path, prior, identity_only=False):
    """Remove path only when it is still the file `prior` (an lstat) described: same file, size and times. True
    when removed, False when another file is there now. On Windows the file is opened by handle (sharing read, write
    and delete, not following a reparse point), checked through that handle and deleted through it, so nothing
    swapped in after the check is removed. Elsewhere it is checked, then removed (a remove never follows a symlink).
    identity_only compares the file's identity alone (for prior from fstat of a file this writer just made, whose
    size and times its own failed write may have changed). Raises OSError (a sharing violation, say), which callers
    treat as a lock still held."""
    def same_path():
        st = _leaf(path)
        return os.path.samestat(prior, st) if identity_only else _same_record(prior, st)
    if not IS_WIN:
        if not same_path():
            return False
        os.remove(path)
        return True
    _check_path(path)
    import ctypes
    from ctypes import wintypes
    fd = _win_open(path, DELETE | FILE_READ_ATTRIBUTES, SHARE_ALL, OPEN_EXISTING, os.O_RDONLY | os.O_BINARY)
    try:
        # The handle's file must be prior's (identity, size, write time; Windows fills st_ctime differently for a
        # handle and a path), and the path must still show prior's whole record, now that the handle pins the file.
        held = _regular(os.fstat(fd), path)
        same_held = os.path.samestat(prior, held) and (
            identity_only or (held.st_size, held.st_mtime_ns) == (prior.st_size, prior.st_mtime_ns))
        if not (same_held and same_path()):
            return False
        k = ctypes.WinDLL('kernel32', use_last_error=True)
        k.SetFileInformationByHandle.argtypes = (wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD)
        k.SetFileInformationByHandle.restype = wintypes.BOOL
        delete = ctypes.c_ubyte(1)  # FILE_DISPOSITION_INFO.DeleteFile = TRUE
        if not k.SetFileInformationByHandle(msvcrt.get_osfhandle(fd), FILE_DISPOSITION_INFO, ctypes.byref(delete),
                                            ctypes.sizeof(delete)):
            raise ctypes.WinError(ctypes.get_last_error())
        return True  # gone when the handle closes below
    finally:
        os.close(fd)


def _remove_created(path, created):
    """Undo this writer's exclusive create after its record failed to initialize: remove path only when it still
    names the very file this writer made (`created`, an fstat of its descriptor), through _remove_if_same's
    handle-bound delete. When the identity is absent (None) or ambiguous (a zero file id), nothing is removed: the
    file is left to the ordinary stale break rather than risk another writer's lock. True when removed. On POSIX the
    caller must still hold its descriptor of that file, so its inode cannot be reused by a file made at path since
    (an identity check after the close can match such a replacement); on Windows it must have closed it (its handle
    shares no delete access)."""
    if created is None or not created.st_ino:
        return False
    return _remove_if_same(path, created, identity_only=True)


def _backoff(tries):
    """The delay before sharing-violation retry `tries` (0 first): RETRY_S doubling up to SHARING_BACKOFF_MAX_S,
    less up to SHARING_JITTER of itself, so writers a scanner held at once do not all retry together."""
    base = min(SHARING_BACKOFF_MAX_S, RETRY_S * 2 ** min(tries, 16))
    return base * (1.0 - SHARING_JITTER * min(1.0, max(0.0, _jitter())))


def _lock(fd):
    """Lock fd's byte 0 without waiting. OSError with an errno in BUSY when another handle holds it."""
    if IS_WIN:
        os.lseek(fd, 0, os.SEEK_SET)  # msvcrt locks from the current offset
        msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
    else:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)


def _unlock(fd):
    if IS_WIN:
        os.lseek(fd, 0, os.SEEK_SET)
        msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
    else:
        fcntl.flock(fd, fcntl.LOCK_UN)


def _same_file(fd, path):
    """True when path still names the open file, including through a redirected ancestor."""
    try:
        st = _leaf(path)
    except FileNotFoundError:
        return False
    mine = os.fstat(fd)
    return (mine.st_dev, mine.st_ino) == (st.st_dev, st.st_ino)


def _close(fd, locked):
    try:
        if locked:
            _unlock(fd)
    except OSError:
        pass  # the close below drops it anyway
    finally:
        os.close(fd)


class os_lock:
    """An OS lock on path, the strict lock (see the module docstring). Raises LockBusy after `wait` s of
    contention, RuntimeError when this thread holds it already, and at once, when the sidecar can't be opened or
    the OS refuses the lock for another reason, LockBusy (a missing folder, a sharing violation) or LockFailed."""

    def __init__(self, path, wait=LOCK_WAIT_S):
        self.path, self.wait = path, wait
        self.fd = self._key = None

    def __enter__(self):
        end = _deadline(self.path, self.wait)
        self._key = _claim(self.path)
        try:
            self.fd = self._take(end)
        except BaseException:
            _unclaim(self._key)
            raise
        return self

    def _take(self, end):
        sharing_end, tries = None, 0
        while True:
            try:
                fd = _open(self.path)
            except OSError as e:
                if getattr(e, 'winerror', None) in SHARING:  # transient: retried briefly, then the same LockBusy
                    now = _clock(self.path)
                    if sharing_end is None:
                        sharing_end = min(end, now + SHARING_WAIT_S)
                    left = sharing_end - now
                    if left > 0:
                        _sleep(min(_backoff(tries), left))
                        tries += 1
                        continue
                raise _failed(self.path, e) from e
            try:
                while True:
                    try:
                        _lock(fd)
                        break
                    except OSError as e:
                        if e.errno not in BUSY:
                            raise _failed(self.path, e) from e
                        left = end - _clock(self.path)
                        if left <= 0:
                            raise LockBusy(f'{self.path} is held by another writer (waited {self.wait:g} s)') from e
                    _sleep(min(RETRY_S, left))
                same = _same_file(fd, self.path)  # close fd on a failed identity check
            except BaseException:
                os.close(fd)
                raise
            if same:
                return fd
            _close(fd, True)  # we locked a file that is no longer at path: open what is there now
            if _clock(self.path) >= end:
                raise LockBusy(f'{self.path} kept changing under this writer (waited {self.wait:g} s)')

    def __exit__(self, *exc):
        fd, self.fd = self.fd, None
        try:
            if fd is not None:
                _close(fd, True)
        finally:
            _unclaim(self._key)


def _host_tag(system, parts):
    """'<system>:<part>:<part>', or '?' (which never matches) when a part is missing, empty or has a character outside
    [A-Za-z0-9._-], or the tag is over 120 characters. Nothing is cut or cleaned, so two tags match only when
    every part does."""
    ok = set('abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-')
    if len(parts) != 2 or not all(isinstance(p, str) and p and set(p) <= ok for p in parts):
        return '?'
    tag = ':'.join([system] + list(parts))
    return tag if len(tag) <= 120 else '?'


def _guid_hash(guid):
    """The tag's stand-in for a MachineGuid: 32 hex characters of a SHA-256, equal only for one GUID."""
    if not isinstance(guid, str) or not guid.strip():
        return ''
    return hashlib.sha256(('usage-lock:' + guid.strip().lower()).encode('utf-8')).hexdigest()[:32]


SYSCTL = '/usr/sbin/sysctl'  # macOS: the fallback reader of kern.boottime, by absolute path (no PATH lookup)
SYSCTL_TIMEOUT_S = 2.0  # it runs once at import, so a hung sysctl must not hang every writer
SYSCTL_OUTPUT_MAX = 256  # bytes of its output parsed; a real line is under 80
USEC_PER_S = 1000000
BOOTTIME = re.compile(r'\{ sec = ([0-9]{1,12}), usec = ([0-9]{1,6}) \}')  # the head of `sysctl -n kern.boottime`


def _boot_parts(sec, usec):
    """('<sec>', '<usec>') for a boot time a kernel could report (after the epoch, usec under a second), else None."""
    if type(sec) is not int or type(usec) is not int or sec <= 0 or not 0 <= usec < USEC_PER_S:
        return None
    return str(sec), str(usec)


def _parse_boottime(text):
    """The boot time in `sysctl -n kern.boottime` output ('{ sec = 1700000000, usec = 123456 } Tue Nov 14 ...'), or
    None for anything else: the line must start with exactly that head, nothing is guessed or cleaned."""
    m = BOOTTIME.match(text) if isinstance(text, str) else None
    return _boot_parts(int(m.group(1)), int(m.group(2))) if m else None


def _sysctl_boottime():
    """kern.boottime from libc's sysctlbyname (a struct timeval), or None when the call fails or fills another size."""
    import ctypes, ctypes.util

    class Timeval(ctypes.Structure):
        _fields_ = [('tv_sec', ctypes.c_long), ('tv_usec', ctypes.c_int32)]
    libc = ctypes.CDLL(ctypes.util.find_library('c'))
    fn = libc.sysctlbyname
    fn.argtypes = [ctypes.c_char_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_size_t), ctypes.c_void_p, ctypes.c_size_t]
    fn.restype = ctypes.c_int
    tv, size = Timeval(), ctypes.c_size_t(ctypes.sizeof(Timeval))
    if fn(b'kern.boottime', ctypes.byref(tv), ctypes.byref(size), None, ctypes.c_size_t(0)) != 0 \
            or size.value != ctypes.sizeof(Timeval):
        return None
    return _boot_parts(int(tv.tv_sec), int(tv.tv_usec))


def _darwin_boottime():
    """macOS's boot time as ('<sec>', '<usec>'): from sysctlbyname (no child process at import), else from `sysctl -n
    kern.boottime` (within SYSCTL_TIMEOUT_S, its output checked by _parse_boottime). None when neither gives a valid
    one. It never raises: a writer that cannot read it has HOST '?', so its files wait for the 30 s break."""
    try:
        boot = _sysctl_boottime()
        if boot:
            return boot
    except Exception:
        pass
    try:
        import subprocess
        out = subprocess.run([SYSCTL, '-n', 'kern.boottime'], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, timeout=SYSCTL_TIMEOUT_S, check=False)
        if out.returncode != 0 or not isinstance(out.stdout, bytes):
            return None
        return _parse_boottime(out.stdout[:SYSCTL_OUTPUT_MAX].decode('ascii', errors='replace'))
    except Exception:
        return None


def _host():
    """The pid namespace a pid in a legacy file belongs to, as a tag; '?' (never equal, so the file waits for the
    30 s break) when it cannot be read. A host name is not used: two machines can share one. Linux: the boot id and
    the pid namespace's inode (WSL distros and containers share a boot id, not a pid namespace). Windows: the
    install's MachineGuid, as a hash so the file never holds the identifier itself, and the boot time to 10 s (a
    boot time read across a 10 s mark gives another tag, which only makes the file wait). macOS: kern.boottime to
    the microsecond (one kernel, one pid namespace; a reboot — or a wall-clock step, which fails safe to the 30 s
    break — gives another tag, see _darwin_boottime). Other systems: '?'. The
    tag alone does not prove one namespace: clones of one Windows install booted in the same 10 s or restored from
    one saved state, and Linux VMs restored from one memory snapshot (same boot id; the first pid namespace's inode
    is a kernel constant), share it. So _orphan also needs the file on a local disk (_local), which turns away
    clones that share it over a network or shared-folder mount; shared block storage is not supported (see the
    module docstring)."""
    try:
        if os.name == 'nt':
            import ctypes, winreg
            with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r'SOFTWARE\Microsoft\Cryptography', 0,
                                winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as key:
                guid = winreg.QueryValueEx(key, 'MachineGuid')[0]
            tick = ctypes.WinDLL('kernel32').GetTickCount64
            tick.restype = ctypes.c_uint64
            boot = int(time.time() - tick() / 1000.0) // 10
            return _host_tag('Windows', [_guid_hash(guid), str(boot)])
        if platform.system() == 'Darwin':
            boot = _darwin_boottime()
            return _host_tag('Darwin', list(boot)) if boot else '?'
        if platform.system() == 'Linux':
            with open('/proc/sys/kernel/random/boot_id', encoding='ascii') as f:
                boot = f.read(64).strip()
            ns = os.readlink('/proc/self/ns/pid')
            if not (ns.startswith('pid:[') and ns.endswith(']') and ns[5:-1].isascii() and ns[5:-1].isdigit()):
                return '?'
            return _host_tag('Linux', [boot, ns[5:-1]])
    except Exception:
        pass
    return '?'


HOST = _host()
LOCAL_FS = frozenset(('ext2', 'ext3', 'ext4', 'xfs', 'btrfs', 'tmpfs', 'f2fs', 'bcachefs', 'zfs'))
DARWIN_LOCAL_FS = frozenset(('apfs', 'hfs'))  # macOS f_fstypename of a disk of this kernel's own
DARWIN_MNT_LOCAL = 0x00001000  # macOS statfs f_flags bit: the file system is stored locally
# macOS's 64-bit-inode struct statfs (the only layout on arm64): its size and where f_flags and f_fstypename sit
DARWIN_STATFS_SIZE, DARWIN_FLAGS_OFFSET, DARWIN_FSTYPE_OFFSET, DARWIN_FSTYPE_LEN = 2168, 64, 72, 16


def _mount_type(dev, mountinfo):
    """The file system type of device dev ('<major>:<minor>') in /proc/self/mountinfo text, or None when no line
    names it or two lines give it different types."""
    kinds = set()
    for line in mountinfo.splitlines():
        head, sep, tail = line.partition(' - ')
        fields = head.split()
        if sep and len(fields) >= 3 and fields[2] == dev and tail.split():
            kinds.add(tail.split()[0])
    return kinds.pop() if len(kinds) == 1 else None


def _drive_type(folder):
    """Windows: GetDriveTypeW of folder's volume (3 is DRIVE_FIXED, 4 DRIVE_REMOTE), or None for a UNC path (a share
    is never local; this also keeps a lock from asking the network) or a volume that cannot be named."""
    import ctypes
    from ctypes import wintypes
    k = ctypes.WinDLL('kernel32', use_last_error=True)
    k.GetVolumePathNameW.argtypes = (wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD)
    k.GetDriveTypeW.argtypes = (wintypes.LPCWSTR,)
    buf = ctypes.create_unicode_buffer(32768)
    if folder.startswith('\\\\') or not k.GetVolumePathNameW(folder, buf, len(buf)):
        return None
    return k.GetDriveTypeW(buf.value)


def _darwin_statfs(folder):
    """macOS: (f_fstypename, f_flags) of folder's file system from libc's 64-bit-inode statfs (statfs$INODE64 on
    x86_64; plain statfs has that layout on arm64), or None when the call fails or the name is empty or not ASCII."""
    import ctypes, ctypes.util
    libc = ctypes.CDLL(ctypes.util.find_library('c'), use_errno=True)
    try:
        call = getattr(libc, 'statfs$INODE64')
    except AttributeError:
        if platform.machine() != 'arm64':  # elsewhere plain statfs may fill the older, shorter layout
            return None
        call = libc.statfs
    call.argtypes, call.restype = (ctypes.c_char_p, ctypes.c_void_p), ctypes.c_int
    buf = ctypes.create_string_buffer(DARWIN_STATFS_SIZE * 2)  # room to spare, so no layout can overflow it
    if call(os.fsencode(folder), buf) != 0:
        return None
    raw = buf.raw
    name = raw[DARWIN_FSTYPE_OFFSET:DARWIN_FSTYPE_OFFSET + DARWIN_FSTYPE_LEN].split(b'\0', 1)[0]
    if not name or not name.isascii():
        return None
    return name.decode('ascii'), int.from_bytes(raw[DARWIN_FLAGS_OFFSET:DARWIN_FLAGS_OFFSET + 4], sys.byteorder)


def _local(path):
    """True only when path's folder is on a disk of this kernel's own (Windows: a fixed drive; Linux: a file system
    in LOCAL_FS; macOS: a file system in DARWIN_LOCAL_FS that statfs marks MNT_LOCAL), where every writer that can
    open the file runs on this kernel. A network or shared-folder mount (SMB, NFS, AFP, 9p as in WSL's /mnt/c,
    virtiofs, VirtualBox or VMware shared folders, FUSE such as macFUSE) or anything unsure is False, so the file
    waits for the 30 s break."""
    try:
        folder = os.path.dirname(os.path.abspath(os.fsdecode(path)))
        if IS_WIN:
            return _drive_type(folder) == 3
        if sys.platform == 'darwin':
            fs = _darwin_statfs(folder)
            return fs is not None and fs[0] in DARWIN_LOCAL_FS and bool(fs[1] & DARWIN_MNT_LOCAL)
        st = os.stat(folder)
        with open('/proc/self/mountinfo', encoding='utf-8', errors='replace') as f:
            kind = _mount_type('%d:%d' % (os.major(st.st_dev), os.minor(st.st_dev)), f.read())
        return kind in LOCAL_FS
    except Exception:
        return False


def _open_shared(path):
    """path opened for reading as a binary file object. On Windows it is opened with CreateFileW sharing read, write
    and delete access, so a writer that removes path meanwhile is not refused (CPython's open() shares no delete
    access, and that remove would fail with a sharing violation). Raises OSError when path can't be opened."""
    _leaf(path)
    if IS_WIN:
        # GENERIC_READ; FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE; OPEN_EXISTING
        fd = _win_open(path, GENERIC_READ, SHARE_ALL, OPEN_EXISTING, os.O_RDONLY | os.O_BINARY)
    else:
        fd = os.open(path, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0) | os.O_NONBLOCK)
    try:
        _regular(os.fstat(fd), path)
        return os.fdopen(fd, 'rb')  # owns the descriptor from here
    except BaseException:
        os.close(fd)
        raise


def _legacy_record(path):
    """The record's fields in an old or current format, or None when it is malformed (a truncated prefix
    included). A read error (a sharing violation, a delete pending) raises OSError: it says nothing about the
    record, so a stale-lock break retries instead of failing."""
    with _open_shared(path) as f:
        raw = f.read(257)
    try:
        if len(raw) > 256:
            return None
        parts = raw.decode('utf-8-sig').split()
        if len(parts) not in (2, 3, 4) or not parts[0].isdigit():
            return None
        stamp = parts[1]
        datetime.fromisoformat(stamp[:-1] + '+00:00' if stamp.endswith('Z') else stamp)
        if len(parts) >= 3 and (len(parts[2]) != 32 or any(c not in '0123456789abcdef' for c in parts[2])):
            return None
        return parts
    except ValueError:
        return None


def _owner(path):
    """(pid, token, host) of a legacy lock file this version wrote ('<pid> <time> <token> <host>'; host is None
    when the file has no fourth field), else None (an older version's '<pid> <time>', an empty or unreadable
    file, or none). Read through _open_shared, so it never stops the file's holder from removing it.
    fw-core may write the host as '<host>@<start_time_s>' (its PID-reuse check); a digits-only suffix is dropped
    here, and any other suffix stays, so that host never matches HOST."""
    try:
        parts = _legacy_record(path)
    except OSError:
        return None
    if parts and len(parts) >= 3 and parts[0].isascii() and len(parts[0]) <= 10:
        pid = int(parts[0])
        if 0 < pid <= 0xFFFFFFFF:
            return pid, parts[2], _record_host(parts[3]) if len(parts) == 4 else None
    return None


def _record_host(field):
    host, sep, start = field.partition('@')
    return host if sep and start.isascii() and start.isdigit() and len(start) <= 20 else field


def _token(path):
    owner = _owner(path)
    return owner[1] if owner else None


def _alive(pid):
    """False only when process pid is known to have ended. Anything unsure (no permission, an odd pid, this
    process) counts as running, so its file waits for the 30 s break instead."""
    if pid == os.getpid() or not 0 < pid <= 0xFFFFFFFF:  # Windows would cut a larger pid to 32 bits
        return True
    try:
        if not IS_WIN:
            os.kill(pid, 0)
            return True
        import ctypes
        from ctypes import wintypes
        k = ctypes.WinDLL('kernel32', use_last_error=True)
        k.OpenProcess.restype = wintypes.HANDLE
        k.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        h = k.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not h:
            return ctypes.get_last_error() != 87  # ERROR_INVALID_PARAMETER: no such process
        try:
            code = wintypes.DWORD()
            return not k.GetExitCodeProcess(h, ctypes.byref(code)) or code.value == 259  # STILL_ACTIVE
        finally:
            k.CloseHandle(h)
    except ProcessLookupError:
        return False
    except Exception:
        return True


def _orphan(path):
    """True when path is a legacy file this version wrote in this pid namespace (HOST), on a local disk (_local),
    whose writer has ended. It is polled every 50 ms, so the checks run cheapest first. On Windows, where a read
    of the file is an open the holder's remove must share (_open_shared), the file is read only once HOST and
    _local pass. Elsewhere a read never blocks a remove, and _local reads mountinfo or statfs, so the file is read
    first and _local runs only for a file a dead writer of this namespace left. Either order breaks the same files."""
    if HOST == '?':
        return False
    if IS_WIN:
        if not _local(path):
            return False
        owner = _owner(path)
        return owner is not None and owner[2] == HOST and not _alive(owner[0])
    owner = _owner(path)
    return owner is not None and owner[2] == HOST and not _alive(owner[0]) and _local(path)


def _age(info):
    now, modified = time.time(), info.st_mtime
    if not _finite(now) or not _finite(modified):
        return None
    age = now - modified
    return age if _finite(age) and age >= 0 else None


def _same_record(before, after):
    return (os.path.samestat(before, after) and before.st_size == after.st_size
            and before.st_mtime_ns == after.st_mtime_ns and before.st_ctime_ns == after.st_ctime_ns)


class legacy_lock:
    """The older lock file at path, by exclusive create (see the module docstring). It holds '<pid> <UTC time>
    <token> <HOST>'; on exit it is removed only when it still holds this writer's token. Raises LockBusy after `wait`
    s. A recognized record or empty sidecar older than stale s is broken after an identity check.
    An unreadable non-empty stale record raises LockFailed. With orphans (the caller holds
    the OS lock that every writer of this version takes first and keeps until after its file is gone), a file with
    a token and this HOST on a local disk whose pid has ended is a dead writer's and is broken at once; one whose
    pid may still run, one from another pid namespace or on a shared mount, or one without a token (an older
    version's), waits for the `stale` break."""

    def __init__(self, path, wait=LOCK_WAIT_S, stale=LOCK_STALE_S, orphans=False):
        self.path, self.wait, self.stale, self.orphans = path, wait, stale, orphans
        self.token = None

    def __enter__(self):
        _duration(self.path, self.stale, 'stale age')
        end = _deadline(self.path, self.wait)
        try:
            _check_path(self.path)
        except OSError as e:
            raise _failed(self.path, e) from e
        while True:
            try:
                fd = _create_new(self.path)
            except (FileExistsError, PermissionError) as e:  # Windows: a writer may be deleting it
                last_error = e
                try:
                    prior = _leaf(self.path)
                    age = _age(prior)
                except FileNotFoundError as cleanup_error:
                    last_error = cleanup_error
                except OSError as cleanup_error:
                    failure = _failed(self.path, cleanup_error)
                    if not failure.retry:
                        raise failure from cleanup_error
                    last_error = cleanup_error
                else:
                    try:
                        if age is not None:
                            stale = age > self.stale
                            orphan = self.orphans and _orphan(self.path)
                            if stale or orphan:
                                # A writer can die after exclusive create, before writing its record. A read
                                # error raises OSError here and is retried below, never taken as malformed.
                                recoverable = orphan or prior.st_size == 0 or _legacy_record(self.path)
                                if _same_record(prior, _leaf(self.path)):
                                    if not recoverable:
                                        raise LockFailed(
                                            f'{self.path}: stale legacy lock record is unreadable. '
                                            'Check that no writer is active, then remove this lock file and retry.'
                                        ) from e
                                    if _remove_if_same(self.path, prior):
                                        continue
                    except OSError as cleanup_error:
                        last_error = cleanup_error
                left = end - _clock(self.path)
                if left <= 0:
                    raise LockBusy(f'{self.path} is held by another writer (waited {self.wait:g} s)') from last_error
                _sleep(min(RETRY_S, left))
                continue
            created = None
            try:
                try:
                    created = os.fstat(fd)  # the file this writer made: a failed initialization removes only it
                    token = secrets.token_hex(16)
                    with os.fdopen(fd, 'w', closefd=False) as f:
                        f.write(f'{os.getpid()} {datetime.now(timezone.utc):%Y-%m-%dT%H:%M:%SZ} {token} {HOST}\n')
                    try:
                        same = _same_file(fd, self.path)
                    except OSError:
                        same = False
                finally:
                    if IS_WIN:  # its handle shares no delete access: close it before the handle-bound cleanup
                        fd, closing = None, fd  # never closed twice, even when this close raises
                        os.close(closing)
                if fd is not None:  # POSIX success path: close inside try so a close error still triggers cleanup
                    fd, closing = None, fd
                    os.close(closing)
            except BaseException:
                try:  # just made, and not yet old enough for anyone else to break; never a replacement at the path.
                    # On POSIX fd is still open (unless the success-path close itself raised) and pins the inode.
                    _remove_created(self.path, created)
                except OSError:
                    pass
                raise
            finally:
                if fd is not None:  # POSIX failure path: closed only after cleanup, without masking the original error
                    try:
                        os.close(fd)
                    except OSError:
                        pass
            if not same:  # a folder on the path was swapped (for a junction, say) during the create: fail closed
                raise LockFailed(f'{self.path}: the lock file changed under this writer as it was made (was a folder '
                                 'on its path replaced?). Check the folder, then run the command again')
            self.token = token
            return self

    def mine(self):
        """True when the file at path still holds this writer's token."""
        return self.token is not None and _token(self.path) == self.token

    def __exit__(self, *exc):
        try:
            prior = _leaf(self.path)
            if self.mine():
                _remove_if_same(self.path, prior)
        except OSError:
            pass
        finally:
            self.token = None


class readings_lock:
    """The lock every writer of the readings file at `readings` takes: os_lock on <readings>.oslock, then
    legacy_lock on <readings>.lock, both within one `wait`. `stale` applies only to the legacy file."""

    def __init__(self, readings, wait=LOCK_WAIT_S, stale=LOCK_STALE_S):
        self.readings, self.wait, self.stale = os.fsdecode(readings), wait, stale
        self.strict = self.legacy = None

    def __enter__(self):
        _duration(self.readings, self.stale, 'stale age')
        end = _deadline(self.readings, self.wait)
        strict = os_lock(self.readings + '.oslock', self.wait)
        strict.__enter__()
        try:
            legacy = legacy_lock(self.readings + '.lock', max(0.0, end - _clock(self.readings)),
                                 self.stale, orphans=True)
            legacy.__enter__()
        except LockFailed:
            strict.__exit__(None, None, None)
            raise
        except LockBusy as e:
            strict.__exit__(None, None, None)
            raise LockBusy(f'{legacy.path} is held by another writer (waited {self.wait:g} s)') from e
        except BaseException:
            strict.__exit__(None, None, None)
            raise
        self.strict, self.legacy = strict, legacy
        return self

    def __exit__(self, *exc):
        strict, legacy, self.strict, self.legacy = self.strict, self.legacy, None, None
        try:
            if legacy is not None:
                legacy.__exit__(*exc)
        finally:
            if strict is not None:
                strict.__exit__(*exc)
