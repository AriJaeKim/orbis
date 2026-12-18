"""Plan Orbis storage retention. Run python -m tools.storage_retention --apply only while writers are stopped."""
import argparse
import json
from pathlib import Path
import stat
import time

from .mutation_checks import verify_no_link_chain

SCRATCH_RETENTION_DAYS = 7
BACKUP_TAG_RETENTION_COUNT = 3
GATE_RECEIPT_RETENTION_DAYS = 30
NS_PER_DAY = 86_400_000_000_000
SCRATCH = Path(".fleet-watch/scratch")
BACKUPS = Path(".fleet-watch/backups")
RECEIPTS = Path(".claude/skills/usage-ledger/daemon/gates/receipts")
ROLLBACK_FILES = {"rollback-sha.txt", "fw-daemon-dev.exe", "fw-daemon-prod.exe"}
BACKUP_FILES = ROLLBACK_FILES | {"index-dev.html", "index-prod.html"}
TRANSIENT = {"tmp", "temp", "lock", "partial", "part", "pending", "inprogress", "running", "active", "new"}


def _inspect(home, path):
    _, info = verify_no_link_chain(home, path.relative_to(home), expect_file=False)
    if stat.S_ISDIR(info.st_mode):
        if path.is_mount():
            raise ValueError("mount")
    elif not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError("special or shared file")
    return info


def _temporary(name):
    name = name.lower()
    return (name.startswith((".", "~", "tmp", "temp-")) or name.endswith("~")
            or bool(TRANSIENT.intersection(name.replace("-", ".").replace("_", ".").split("."))))


def _snapshot(home, path, cutoff=None, *, backup=False):
    """Collect a whole eligible entry in postorder. One unsafe child vetoes it."""
    files = {}
    pending = [(path, False)]
    while pending:
        item, visited = pending.pop()
        info = _inspect(home, item)
        if _temporary(item.name) or (cutoff is not None and info.st_mtime_ns >= cutoff):
            raise ValueError("protected")
        directory = stat.S_ISDIR(info.st_mode)
        if backup and (directory != (item == path) or not directory and not info.st_size):
            raise ValueError("incomplete backup")
        if directory and not visited:
            children = list(item.iterdir())
            if backup and not ROLLBACK_FILES <= {p.name for p in children} <= BACKUP_FILES:
                raise ValueError("unrecognized backup")
            pending.append((item, True))
            pending.extend((p, False) for p in children)
            continue
        files[item] = (info.st_dev, info.st_ino, info.st_mode, info.st_mtime_ns, info.st_size)
    return files


def _remove(home, files):
    for path, (device, inode, mode, modified, size) in files.items():
        info = _inspect(home, path)
        if (device, inode, mode) != (info.st_dev, info.st_ino, info.st_mode):
            raise ValueError("entry replaced")
        if stat.S_ISDIR(mode):
            path.rmdir()  # Never recursively delete newly arrived children.
        elif (modified, size) == (info.st_mtime_ns, info.st_size):
            path.unlink()
        else:
            raise ValueError("file changed")


def prune(home, *, apply=False, now_ns=None):
    home = Path(home).absolute()
    now = time.time_ns() if now_ns is None else now_ns
    report = dict(apply=apply, planned=[], removed=[], skipped=0, errors=[], planned_bytes=0)

    def process(path, files, cutoff):
        relative = path.relative_to(home).as_posix()
        report["planned"].append(relative)
        report["planned_bytes"] += sum(v[4] for v in files.values() if stat.S_ISREG(v[2]))
        if apply:
            try:
                if files != _snapshot(home, path, cutoff, backup=path.parent == home / BACKUPS):
                    raise ValueError("entry changed")
                _remove(home, files)
                report["removed"].append(relative)
            except (ValueError, OSError) as error:
                report["errors"].append([relative, type(error).__name__])

    for folder, days in ((SCRATCH, SCRATCH_RETENTION_DAYS), (RECEIPTS, GATE_RECEIPT_RETENTION_DAYS),
                         (BACKUPS, None)):
        root = home / folder
        cutoff = now - days * NS_PER_DAY if days else None
        try:
            if not stat.S_ISDIR(_inspect(home, root).st_mode):
                raise ValueError("invalid root")
            entries = sorted(root.iterdir())
        except FileNotFoundError:
            continue
        except (ValueError, OSError) as error:
            report["errors"].append([folder.as_posix(), type(error).__name__])
            continue
        tags = []
        for path in entries:
            try:
                if folder == RECEIPTS and (path.suffix != ".json" or
                                           not stat.S_ISREG(_inspect(home, path).st_mode)):
                    raise ValueError("not a receipt")
                files = _snapshot(home, path, cutoff, backup=folder == BACKUPS)
            except ValueError:
                report["skipped"] += 1
                continue
            except OSError as error:
                report["errors"].append([path.relative_to(home).as_posix(), type(error).__name__])
                continue
            if folder == BACKUPS:
                tags.append((files[path][3], path.name, path, files))
            else:
                process(path, files, cutoff)
        for _, _, path, files in sorted(tags, reverse=True)[BACKUP_TAG_RETENTION_COUNT:]:
            process(path, files, None)
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--apply", action="store_true")
    mode.add_argument("--dry-run", action="store_true", help="default")
    report = prune(Path.home(), apply=parser.parse_args(argv).apply)
    print(json.dumps(report, sort_keys=True))
    return int(bool(report["errors"]))


if __name__ == "__main__":
    raise SystemExit(main())
