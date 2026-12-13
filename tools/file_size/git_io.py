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
    def __init__(self, ref):
        self.oid = git("rev-parse", "--verify", "--end-of-options", ref + "^{tree}").decode().strip()
        self.entries = {}
        for row in git("ls-tree", "-rz", self.oid).split(b"\0")[:-1]:
            meta, name = row.split(b"\t", 1)
            mode, _, oid = meta.decode().split()
            self.entries[name.decode()] = (mode, oid)

    @cached_property
    def blobs(self):
        ids = dict.fromkeys(oid for mode, oid in self.entries.values() if mode in REGULAR)
        stream = io.BytesIO(git("cat-file", "--batch", data="".join(x + "\n" for x in ids).encode()))
        for expected in ids:
            oid, kind, size = stream.readline().decode().split()
            require(kind == "blob" and oid == expected, "bad Git object")
            ids[oid] = stream.read(int(size))
            require(stream.read(1) == b"\n", "short Git object")
        return {p: ids[oid] for p, (mode, oid) in self.entries.items() if mode in REGULAR}

    def json(self, name, *, sorted_state=False):
        blob = self.blobs[name]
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
