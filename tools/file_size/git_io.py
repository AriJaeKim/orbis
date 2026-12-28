"""Read immutable trees, including merge-tree results with no commit or checkout."""
import io
import json
import subprocess
from functools import cached_property

from .constants import REGULAR, require


def git(*args, data=None):
    result = subprocess.run(["git", *args], input=data, capture_output=True)
    if result.returncode:
        raise ValueError(f"git {args[0]} failed: {result.stderr.decode('utf-8', 'replace').strip()}")
    return result.stdout


def decode(blob):
    text = blob.decode("utf-8-sig").replace("\r\n", "\n")
    require("\r" not in text, "bare carriage return")
    return text


def count(text):
    return text.count("\n") + int(bool(text) and not text.endswith("\n"))


def canonical(value):
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()


class Tree:
    def __init__(self, ref, *, oid=None, entries=None):
        self.oid = oid or git("rev-parse", "--verify", "--end-of-options", ref + "^{tree}").decode().strip()
        self._blob_cache = {}
        if entries is not None:
            self.entries = entries
        else:
            self.entries = {}
            for row in git("ls-tree", "-rz", self.oid).split(b"\0")[:-1]:
                meta, name = row.split(b"\t", 1)
                mode, _, blob_oid = meta.decode().split()
                self.entries[name.decode()] = (mode, blob_oid)

    @cached_property
    def blobs(self):
        ids = dict.fromkeys(oid for mode, oid in self.entries.values() if mode in REGULAR)
        stream = io.BytesIO(git("cat-file", "--batch", data="".join(x + "\n" for x in ids).encode()))
        for expected in ids:
            oid, kind, size = stream.readline().decode().split()
            require(kind == "blob" and oid == expected, "bad Git object")
            ids[oid] = stream.read(int(size))
            require(stream.read(1) == b"\n", "short Git object")
        result = {p: ids[oid] for p, (mode, oid) in self.entries.items() if mode in REGULAR}
        self._blob_cache.update(result)
        return result

    def read_blobs(self, names):
        """Fetch a subset of blobs in a single git cat-file --batch call."""
        if "blobs" in self.__dict__:
            return {p: self.blobs[p] for p in names if p in self.blobs}
        missing = []
        oids = {}
        for name in names:
            if name in self._blob_cache:
                continue
            entry = self.entries.get(name)
            if entry and entry[0] in REGULAR:
                missing.append((name, entry[1]))
                oids.setdefault(entry[1], None)
        if oids:
            stream = io.BytesIO(git("cat-file", "--batch",
                                    data="".join(x + "\n" for x in oids).encode()))
            for expected in oids:
                oid, kind, size = stream.readline().decode().split()
                require(kind == "blob" and oid == expected, "bad Git object")
                oids[oid] = stream.read(int(size))
                require(stream.read(1) == b"\n", "short Git object")
            for name, oid in missing:
                self._blob_cache[name] = oids[oid]
        return {p: self._blob_cache[p] for p in names if p in self._blob_cache}

    def blob(self, name):
        if name in self._blob_cache:
            return self._blob_cache[name]
        if "blobs" in self.__dict__:
            return self.blobs[name]
        loaded = self.read_blobs([name])
        if name not in loaded:
            raise KeyError(name)
        return loaded[name]

    def json(self, name, *, sorted_state=False):
        blob = self.blob(name)
        value = json.loads(decode(blob))
        require(not sorted_state or canonical(value) == blob, f"{name}: expected canonical JSON")
        return value

    def renames_from(self, base):
        rows = iter(git("diff", "-M", "--name-status", "--diff-filter=R", "-z",
                        "--no-ext-diff", "--no-textconv", base.oid, self.oid).decode().split("\0"))
        result = {}
        for status in rows:
            if status:
                old, new = next(rows), next(rows)
                result[new] = old
        return result


def resolve_tree_oids(*refs):
    """Resolve one or more refs to their tree OIDs in a single git call."""
    out = git("rev-parse", "--end-of-options", *(r + "^{tree}" for r in refs)).decode().splitlines()
    if out and out[0] == "--end-of-options":
        out = out[1:]
    require(len(out) == len(refs), "git rev-parse returned unexpected tree count")
    return tuple(line.strip() for line in out)


def diff_raw(base_oid, cand_oid):
    """Return list of (status, old_mode, new_mode, old_oid, new_oid, old_path, new_path)."""
    if base_oid == cand_oid:
        return []
    raw = git("diff", "-M", "--raw", "--no-abbrev", "-z",
              "--no-ext-diff", "--no-textconv", base_oid, cand_oid)
    parts = iter(raw.decode().split("\0"))
    changes = []
    for header in parts:
        if not header:
            continue
        meta = header.lstrip(":").split()
        old_mode, new_mode, old_oid, new_oid, status = meta[:5]
        code = status[0]
        if code in {"R", "C"}:
            old_path, new_path = next(parts), next(parts)
        else:
            old_path = new_path = next(parts)
        changes.append((code, old_mode, new_mode, old_oid, new_oid, old_path, new_path))
    return changes


def worktree_status():
    """Return (changed_paths, deleted_paths, renames) for local working-tree edits."""
    raw = git("status", "--porcelain=v1", "-z")
    parts = iter(raw.decode().split("\0"))
    changed, deleted, renames = set(), set(), {}
    for entry in parts:
        if not entry:
            continue
        xy, path = entry[:2], entry[3:]
        x, y = xy[0], xy[1]
        if x in {"R", "C"} or y in {"R", "C"}:
            orig = next(parts)
            if x == "R" or y == "R":
                renames[path] = orig
                deleted.add(orig)
            changed.add(path)
        elif xy == "??" and path.endswith("/"):
            sub = git("ls-files", "--others", "--exclude-standard", "-z", "--", path).decode()
            for item in sub.split("\0"):
                if item:
                    changed.add(item)
        elif y == "D" or (x == "D" and y == " "):
            deleted.add(path)
        else:
            changed.add(path)
    return changed, deleted, renames
