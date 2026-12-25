"""Plan Orbis storage retention. Run python -m tools.storage_retention --apply only while writers are stopped."""
import argparse
from contextlib import contextmanager
import json
import os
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


try:
    DIRECTORY_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
except AttributeError:
    DIRECTORY_FLAGS = None

USE_DIR_FD = (os.name == "posix" and DIRECTORY_FLAGS is not None
              and {os.open, os.stat, os.unlink, os.rmdir} <= os.supports_dir_fd
              and os.listdir in os.supports_fd and os.stat in os.supports_follow_symlinks)


@contextmanager
def _directory_fd(path):
    """Open each component without following links, retaining only the last handle."""
    if not USE_DIR_FD:
        yield None
        return
    fd = os.open(path.anchor, DIRECTORY_FLAGS)
    try:
        for part in path.parts[1:]:
            previous, fd = fd, os.open(part, DIRECTORY_FLAGS, dir_fd=fd)
            os.close(previous)
        yield fd
    finally:
        os.close(fd)


def _children(path, info):
    with _directory_fd(path) as fd:
        if fd is None:
            return list(path.iterdir())
        if not os.path.samestat(info, os.fstat(fd)):
            raise ValueError("directory replaced")
        return [path / name for name in os.listdir(fd)]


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
        name = item.name.lower()
        if path.parent == home / SCRATCH and (name == "sha256sums" or name.endswith((".sha256", "-receipt.json"))):
            raise ValueError("rollout evidence")
        if _temporary(item.name) or (cutoff is not None and info.st_mtime_ns >= cutoff):
            raise ValueError("protected")
        directory = stat.S_ISDIR(info.st_mode)
        if backup and (directory != (item == path) or not directory and not info.st_size):
            raise ValueError("incomplete backup")
        if directory and not visited:
            children = _children(item, info)
            if backup and not ROLLBACK_FILES <= {p.name for p in children} <= BACKUP_FILES:
                raise ValueError("unrecognized backup")
            pending.append((item, True))
            pending.extend((p, False) for p in children)
            continue
        files[item] = (info.st_dev, info.st_ino, info.st_mode, info.st_mtime_ns, info.st_size)
    return files


def _remove(home, files):
    for path, (device, inode, mode, modified, size) in files.items():
        with _directory_fd(path.parent) as fd:
            if fd is None:
                info = _inspect(home, path)
            else:
                info = os.stat(path.name, dir_fd=fd, follow_symlinks=False)
            if (device, inode, mode) != (info.st_dev, info.st_ino, info.st_mode):
                raise ValueError("entry replaced")
            if stat.S_ISDIR(mode):
                remove = os.rmdir  # Never recursively delete newly arrived children.
            elif info.st_nlink == 1 and (modified, size) == (info.st_mtime_ns, info.st_size):
                remove = os.unlink
            else:
                raise ValueError("file changed")
            if fd is None:
                remove(path)
            else:
                remove(path.name, dir_fd=fd)


def _absolute(path):
    path = Path(path)
    if ".." in path.parts:
        raise ValueError("parent traversal is not allowed")
    return path.absolute()


def _receipt_groups(entries):
    """Group `<stem>.json` and `<stem>.json.gate.json` into one retention unit."""
    groups = {}
    for path in entries:
        name = path.name
        key = name[:-len(".gate.json")] if name.endswith(".json.gate.json") else name
        groups.setdefault(key, []).append(path)
    return list(groups.values())


def _snapshot_receipt_unit(base, group, cutoff):
    """Validate a receipt and any `.gate.json` sidecar together against `max(st_mtime_ns)`."""
    files = {}
    newest_mtime_ns = None
    # Unlink `.gate.json` before its companion `.json` so an interrupted apply cannot orphan a sidecar.
    ordered = sorted(group, key=lambda p: (not p.name.endswith(".json.gate.json"), p.name))
    for path in ordered:
        if path.suffix != ".json" or not stat.S_ISREG(_inspect(base, path).st_mode):
            raise ValueError("not a receipt")
        part = _snapshot(base, path, cutoff=None, backup=False)
        for item, meta in part.items():
            newest_mtime_ns = meta[3] if newest_mtime_ns is None else max(newest_mtime_ns, meta[3])
            files[item] = meta
    if cutoff is not None and newest_mtime_ns is not None and newest_mtime_ns >= cutoff:
        raise ValueError("protected")
    return files


def _companion_missing(group):
    if len(group) != 1:
        return True
    only = group[0]
    companion_name = (only.name[:-len(".gate.json")] if only.name.endswith(".json.gate.json")
                      else only.name + ".gate.json")
    try:
        os.lstat(only.parent / companion_name)
    except FileNotFoundError:
        return True
    return False


def prune(home, *, state_dir=None, apply=False, now_ns=None):
    home = _absolute(home)
    receipts = home / RECEIPTS if state_dir is None else _absolute(state_dir) / "gates/receipts"
    now = time.time_ns() if now_ns is None else now_ns
    report = dict(apply=apply, planned=[], removed=[], skipped=0, errors=[], planned_bytes=0)

    def label(path):
        return (path.relative_to(home) if path.is_relative_to(home) else path).as_posix()

    def process(base, path, files, cutoff, backup):
        relative = label(path)
        report["planned"].append(relative)
        report["planned_bytes"] += sum(v[4] for v in files.values() if stat.S_ISREG(v[2]))
        if apply:
            try:
                if files != _snapshot(base, path, cutoff, backup=backup):
                    raise ValueError("entry changed")
                _remove(base, files)
                report["removed"].append(relative)
            except (ValueError, OSError) as error:
                report["errors"].append([relative, type(error).__name__])

    def process_receipt_unit(base, group, files, cutoff):
        labels = [label(path) for path in sorted(group)]
        report["planned"].extend(labels)
        report["planned_bytes"] += sum(v[4] for v in files.values() if stat.S_ISREG(v[2]))
        if apply:
            try:
                if not _companion_missing(group) or files != _snapshot_receipt_unit(base, group, cutoff):
                    raise ValueError("entry changed")
                _remove(base, files)
                report["removed"].extend(labels)
            except (ValueError, OSError) as error:
                report["errors"].append([labels[0], type(error).__name__])

    for folder, days in ((SCRATCH, SCRATCH_RETENTION_DAYS), (RECEIPTS, GATE_RECEIPT_RETENTION_DAYS),
                         (BACKUPS, None)):
        root = receipts if folder == RECEIPTS else home / folder
        base = receipts.parent.parent if folder == RECEIPTS else home
        cutoff = now - days * NS_PER_DAY if days else None
        try:
            info = _inspect(base, root)
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError("invalid root")
            entries = sorted(_children(root, info))
        except FileNotFoundError:
            continue
        except (ValueError, OSError) as error:
            report["errors"].append([label(root), type(error).__name__])
            continue
        if folder == RECEIPTS:
            for group in _receipt_groups(entries):
                try:
                    files = _snapshot_receipt_unit(base, group, cutoff)
                except ValueError:
                    report["skipped"] += 1
                    continue
                except OSError as error:
                    report["errors"].append([label(group[0]), type(error).__name__])
                    continue
                process_receipt_unit(base, group, files, cutoff)
            continue
        tags = []
        for path in entries:
            try:
                files = _snapshot(base, path, cutoff, backup=folder == BACKUPS)
            except ValueError:
                report["skipped"] += 1
                continue
            except OSError as error:
                report["errors"].append([label(path), type(error).__name__])
                continue
            if folder == BACKUPS:
                tags.append((files[path][3], path.name, path, files))
            else:
                process(base, path, files, cutoff, False)
        for _, _, path, files in sorted(tags, reverse=True)[BACKUP_TAG_RETENTION_COUNT:]:
            process(base, path, files, None, True)
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--apply", action="store_true")
    mode.add_argument("--dry-run", action="store_true", help="default")
    parser.add_argument("--state-dir", type=Path, help="real daemon state directory containing gates/receipts")
    args = parser.parse_args(argv)
    try:
        report = prune(Path.home(), state_dir=args.state_dir, apply=args.apply)
    except ValueError as error:
        parser.error(str(error))
    print(json.dumps(report, sort_keys=True))
    return int(bool(report["errors"]))


if __name__ == "__main__":
    raise SystemExit(main())
