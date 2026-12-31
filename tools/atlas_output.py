"""Serialize atlas publication and roll back a failed batch of atomic replacements."""
from contextlib import contextmanager, ExitStack
import os
from pathlib import Path
import stat
import tempfile


@contextmanager
def output_lock():
    # Different map destinations may share a fragment directory and vice versa.
    # Keep one stable inode outside the checkout. Closing releases the OS lock on exit.
    user = os.getuid() if os.name != "nt" else "user"
    path = Path(tempfile.gettempdir()) / f"orbis-atlas-{user}.lock"
    with path.open("a+b") as lock:
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_LOCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def _stage(cleanup, path, data, mode):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        staged = Path(stream.name)
        cleanup.callback(staged.unlink, missing_ok=True)
        stream.write(data)
    staged.chmod(mode)
    return staged


def publish(outputs):
    """Called under output_lock. Stage every change and backup before replacing the map last."""
    with ExitStack() as cleanup:
        changes = []
        for path, data in outputs.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            mode = 0o644
            backup = None
            if path.exists():
                old = path.read_bytes()
                if old == data:
                    continue
                mode = stat.S_IMODE(path.stat().st_mode)
                backup = _stage(cleanup, path, old, mode)
            changes.append((path, _stage(cleanup, path, data, mode), backup))

        try:
            for path, staged, backup in changes:
                os.replace(staged, path)
        except BaseException:
            # A signal can arrive immediately after replace, before Python resumes.
            for path, staged, backup in reversed(changes):
                if staged.exists():
                    continue
                if backup is None:
                    path.unlink(missing_ok=True)
                else:
                    os.replace(backup, path)
            raise
