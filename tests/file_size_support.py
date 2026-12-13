"""Offline fixtures for policy and tree checks."""
import copy
from datetime import datetime, timezone
import json
from pathlib import Path
import sys
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))

from file_size.constants import POLICY
from file_size.reachability import Graph
from file_size.state import Snapshot

POLICY_DATA = json.loads((ROOT / POLICY).read_text(encoding="utf-8"))
NOW = datetime(2027, 1, 10, tzinfo=timezone.utc)
CAP = 500
INITIAL = 700
CEILING = 600


def blobs(files):
    data = {p: s.encode() if isinstance(s, str) else s for p, s in files.items()}
    return SimpleNamespace(blobs=data, entries={p: ("100644", s) for p, s in data.items()})


def graph(files, **policy):
    return Graph(blobs(files), {**POLICY_DATA, **policy}).walk()


def snapshot(lines=CEILING, name="a.py", mode="strict", identity="a.py"):
    tree = blobs({name: "pass\n"})
    tree.renames_from = lambda base: {}
    files = {name: dict(lineage_id=identity, mode=mode, initial_lines=INITIAL,
                        advisory_until="2027-03-31")} if mode else {}
    return Snapshot(tree, POLICY_DATA, files, {}, {}, {}, {name: CAP}, {name: lines})


def changed(base, lines):
    result = copy.deepcopy(base)
    result.lines["a.py"] = lines
    mode = "100755" if base.tree.entries["a.py"][0] == "100644" else "100644"
    result.tree.entries["a.py"] = (mode, b"pass\n")
    return result


def grant(ceiling=CEILING, kind="issue", allowance=50):
    return dict(kind=kind, allowance=allowance, pre_waiver_ceiling=ceiling,
                original_issued_at=NOW.isoformat(), issued_at=NOW.isoformat(),
                expires_at="2027-01-24T00:00:00+00:00")


def ratchet(ceiling):
    return dict(kind="ratchet", pre_waiver_ceiling=ceiling)


def issue(snap, event, name="a.py"):
    snap.history.setdefault(name, []).append(event)
    snap.active[name] = event
    return snap
