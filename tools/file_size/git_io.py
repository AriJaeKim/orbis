"""Read immutable trees, including merge-tree results with no commit or checkout."""
import io
import json
import os
import subprocess
from contextlib import contextmanager
from functools import cached_property
from pathlib import Path
from tempfile import TemporaryDirectory

from .constants import REGULAR, require


def git(*args, data=None, env=None):
    result = subprocess.run(["git", *args], input=data, capture_output=True, env=env)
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
    def __init__(self, ref, *, cache=None, env=None):
        self.env = env
        self.cache = cache
        self.oid = git("rev-parse", "--verify", "--end-of-options", ref + "^{tree}", env=env).decode().strip()
        self.entries = {}
        for row in git("ls-tree", "-rz", self.oid, env=env).split(b"\0")[:-1]:
            meta, name = row.split(b"\t", 1)
            mode, _, oid = meta.decode().split()
            self.entries[name.decode()] = (mode, oid)

    @cached_property
    def blobs(self):
        blobs = {} if self.cache is None else self.cache.blobs
        ids = dict.fromkeys(oid for mode, oid in self.entries.values() if mode in REGULAR and oid not in blobs)
        if ids:
            request = "".join(x + "\n" for x in ids).encode()
            stream = io.BytesIO(git("cat-file", "--batch", data=request, env=self.env))
            for expected in ids:
                oid, kind, size = stream.readline().decode().split()
                require(kind == "blob" and oid == expected, "bad Git object")
                blob = stream.read(int(size))
                require(len(blob) == int(size) and stream.read(1) == b"\n", "short Git object")
                blobs[oid] = blob
        return {p: blobs[oid] for p, (mode, oid) in self.entries.items() if mode in REGULAR}

    def json(self, name, *, sorted_state=False):
        blob = self.blobs[name]
        value = json.loads(decode(blob))
        require(not sorted_state or canonical(value) == blob, f"{name}: expected canonical JSON")
        return value

    def renames_from(self, base):
        rows = iter(git("diff", "-M", "--name-status", "--diff-filter=R", "-z",
                        "--no-ext-diff", "--no-textconv", base.oid, self.oid, env=self.env).decode().split("\0"))
        result = {}
        for status in rows:
            if status:
                old, new = next(rows), next(rows)
                result[new] = old
        return result


@contextmanager
def worktree(cache):
    """Snapshot Git's add -A view without changing the index or storing local files in the repo."""
    with TemporaryDirectory() as folder:
        objects = Path(folder, "objects")
        objects.mkdir()
        original = git("rev-parse", "--path-format=absolute", "--git-path", "objects").decode().strip()
        alternates = [original, os.environ.get("GIT_ALTERNATE_OBJECT_DIRECTORIES")]
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(folder, "index")),
                   GIT_OBJECT_DIRECTORY=str(objects),
                   GIT_ALTERNATE_OBJECT_DIRECTORIES=os.pathsep.join(filter(None, alternates)))
        # Include tracked ignored files, staged additions and executable modes.
        entries = git("ls-files", "--stage", "--full-name", "-z", "--", ":/")
        git("update-index", "-z", "--index-info", data=entries, env=env)
        git("add", "-A", env=env)
        oid = git("write-tree", env=env).decode().strip()
        yield Tree(oid, cache=cache, env=env)
