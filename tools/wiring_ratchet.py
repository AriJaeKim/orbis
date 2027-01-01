"""Fail-closed wiring debt ratchet helpers for feature_reality."""

import hashlib
import json
import os
from pathlib import Path
import subprocess

from tools.ratchet_history import matches_pin

ROOT = Path(__file__).resolve().parents[1]
DEBT_BASELINE = ROOT / "docs/feature_wiring_debt.json"
LIVE = "Live & Wired"
DEBT_STATUSES = ("Built / Unwired", "Partially Wired / Drifted", "Dead / Legacy")
INITIAL_DEBT_SHA256 = "9f23d6ef39dbc75db6b77f1b23cddb2db9c85019d82d375eb3d0a181390cd658"


def wiring_debt(matrix):
    """Each sorted list is the exact allowance. Its length is the count ceiling."""
    debt = {}
    for surface, items in matrix.items():
        groups = {status: [] for status in DEBT_STATUSES}
        for name, status in sorted(items.items()):
            if status == LIVE:
                continue
            if status not in groups:
                raise ValueError(f"Unknown wiring status for {surface} / {name}: {status}")
            groups[status].append(name)
        debt[surface] = groups
    return debt


def base_inventory(file, baseline, initial_sha256, *, require_base=False):
    """Use the PR base commit in CI and the local fork point otherwise."""
    base = os.environ.get("WIRING_BASE_SHA")
    branch = os.environ.get("GITHUB_BASE_REF") or "dev"

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT, encoding="utf-8", timeout=30).strip()

    path = file.relative_to(ROOT).as_posix()

    def pinned_initial():
        try:
            commits = git("log", "--format=%H", "--", path).splitlines()
        except (OSError, subprocess.SubprocessError):
            commits = []
        for commit in commits:
            commit = commit.strip()
            if not commit:
                continue
            try:
                candidate = json.loads(git("show", f"{commit}:{path}"))
            except (OSError, subprocess.SubprocessError, ValueError):
                continue
            cand_digest = hashlib.sha256(json.dumps(candidate, sort_keys=True).encode()).hexdigest()
            if matches_pin(commit, path, cand_digest, initial_sha256):
                return candidate
        return None

    if not base:
        ref = f"refs/remotes/origin/{branch}"
        has_ref = (
            (ROOT / ".git").exists()
            and subprocess.run(
                ["git", "show-ref", "--verify", "--quiet", ref], cwd=ROOT, timeout=30
            ).returncode == 0
        )
        if not has_ref:
            if not os.environ.get("GITHUB_BASE_REF") and not require_base:
                return
            digest = hashlib.sha256(json.dumps(baseline, sort_keys=True).encode()).hexdigest()
            if digest != initial_sha256:
                raise ValueError(
                    "Shallow CI checkout without WIRING_BASE_SHA or fetched base ref "
                    f"({ref}) and unexpected wiring debt baseline"
                )
            return
        try:
            base = git("merge-base", "HEAD", ref)
        except subprocess.CalledProcessError as exc:
            raise ValueError(
                f"Unable to compute merge-base against {ref}; set WIRING_BASE_SHA or fetch base ref"
            ) from exc

    if not git("ls-tree", base, "--", path):
        digest = hashlib.sha256(json.dumps(baseline, sort_keys=True).encode()).hexdigest()
        if digest == initial_sha256:
            return
        pinned = pinned_initial()
        if pinned is not None:
            return pinned
        raise ValueError("Missing base wiring debt file and unexpected initial inventory")
    return json.loads(git("show", f"{base}:{path}"))


def check_base_debt(baseline):
    previous = base_inventory(DEBT_BASELINE, baseline, INITIAL_DEBT_SHA256)
    if previous is not None:
        check_shrink_only(baseline, previous)


def check_shrink_only(baseline, previous, *, label="docs/feature_wiring_debt.json"):
    for surface, groups in baseline.items():
        for status, names in groups.items():
            added = set(names) - set(previous.get(surface, {}).get(status, []))
            if added:
                raise ValueError(
                    f"Remove additions to {label}: "
                    f"{surface} / {status} / {sorted(added)}"
                )


def check_wiring(matrix, baseline, *, label="docs/feature_wiring_debt.json"):
    """Require the exact current inventory, including removals."""
    errors = []
    current = wiring_debt(matrix)
    for surface, groups in current.items():
        for status, names in groups.items():
            allowed = baseline.get(surface, {}).get(status, [])
            if not isinstance(allowed, list) or not all(isinstance(n, str) for n in allowed):
                raise ValueError(f"Invalid wiring baseline for {surface} / {status}")
            for name in sorted(set(names) - set(allowed)):
                errors.append(f"{surface} / {name} ({status})")
    if errors:
        raise ValueError(
            "New wiring debt. Wire these entries end to end or remove them:\n"
            + "\n".join(errors)
        )
    if current != baseline:
        cleared = [
            f"{surface} / {name} ({status})"
            for surface, groups in baseline.items()
            for status, names in groups.items()
            for name in sorted(set(names) - set(current.get(surface, {}).get(status, [])))
        ]
        raise ValueError(
            f"Remove cleared entries from {label} "
            "and keep lists sorted and unique:\n" + "\n".join(cleared)
        )
