"""Shared Git input, waiver checks and base-file overlay for an isolated verifier.

Run from trusted tools outside the proposed checkout. Waivers come from the
review service, never the author tree. The caller authenticates the manifest.
Format: {"waivers": [{"base_sha": "...", "head_sha": "...", "file": "tests/test_a.py",
"rule": "protected_path", "approved_by": "reviewer@example.org"}]}.
The approver must differ from all authors and committers in the proposed range.
"""

from contextlib import contextmanager
from contextvars import ContextVar
import hashlib
import io
import json
import os
from pathlib import Path, PureWindowsPath
import re
from runpy import run_path
import stat
import tempfile

_siblings = run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _siblings(globals(), "receipt_input", "file_size"):
    from . import receipt_input as inputs
    from .file_size.constants import REGULAR, require
    from .file_size.git_io import git
    from .file_size.globs import any_match

TOGGLE_KEY = "safety.anti_sabotage.protected_path_overlay"
TEST_GLOBS = (
    "**/tests/**", "**/test/**", "**/__tests__/**", "*.test.*", "*.spec.*",
    "test_*.py", "*_test.py", "tests.py", "*_test.rs", "*_tests.rs", "tests.rs",
)
GATE_GLOBS = (
    ".github/workflows/**", ".github/actions/**", "tools/verify.py", "tools/file_size/**",
    "tools/file_size_*.json", "tools/gate_*.py", "tools/receipt_*.py", "tools/ed25519.py",
    "tools/verify_suites.py", "tools/mutation_checks.py", "tools/mutation_spot_check.py",
    "tools/checkout_imports.py", "tools/rust_live_cutover_smoke.py",
    "tools/sabotage_diff_check.py", "tools/signed_junit_receipt.py",
    "tools/protected_path_overlay.py", "conftest.py", "pytest.ini", "tox.ini", "pyproject.toml",
    "setup.cfg", "vitest.config.*", "jest.config.*", "**/.cargo/config.toml",
    "**/tests/**/__init__.py", "agents.md", "codeowners", "grants.*", "grant.*", "*_grants.*",
    "grants_*.*", "**/grants/**", "*-policy.*", "*_policy.*", "policy_*.*",
    "policy.*", "policies.*", "**/policies/**", "**/policy/**",
)
PROTECTED_GLOBS = GATE_GLOBS + TEST_GLOBS


def enabled(toggles, key):
    """Only a literal false bypasses a guard. Unset keys default to enforcement."""
    if toggles is None:
        return True
    require(isinstance(toggles, dict), "expected a toggle dictionary")
    value = toggles.get(key, True)
    require(type(value) is bool, f"invalid boolean for {key}")
    return value


def is_test(path):
    return any_match(path.casefold(), TEST_GLOBS)


def is_protected(path):
    return any_match(path.casefold(), PROTECTED_GLOBS)


# The verifier supplies the same process-tree watchdog to Git, tools and JUnit.
runner = ContextVar("guardrail_runner", default=None)


def git_bytes(repo, *args, data=None):
    require(not any(k in os.environ for k in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE")),
            "use an independent checkout without Git overrides")
    command = ["--no-replace-objects", "--literal-pathspecs", "-C", str(repo), *args]
    if (active := runner.get()) is None:
        return git(*command, data=data)
    result = active.run(["git", *command], data=data)
    require(result.returncode == 0, f"git {args[0]} failed")
    return result.stdout


def check_sha(sha):
    require(isinstance(sha, str) and inputs.FULL_SHA.fullmatch(sha), "expected a full commit SHA")


def changes(repo, base_sha, head_sha):
    """Compare immutable endpoints. A rename must expose the deleted source."""
    check_sha(base_sha)
    check_sha(head_sha)
    raw = git_bytes(repo, "diff", "--raw", "-z", "--no-abbrev", "--no-renames",
                    "--ignore-submodules=none", "--no-ext-diff", "--no-textconv",
                    f"{base_sha}..{head_sha}", "--")
    parts = iter(raw.decode().split("\0")[:-1])
    for header in parts:
        old_mode, mode, old, new, status = header[1:].split()
        yield next(parts), status, (old_mode, old), (mode, new)


def read_blobs(repo, ids):
    """Read only requested blobs, with one Git process even for a large diff."""
    ids = dict.fromkeys(ids)
    if not ids:
        return {}
    data = "".join(oid + "\n" for oid in ids).encode()
    stream = io.BytesIO(git_bytes(repo, "cat-file", "--batch", data=data))
    for oid in ids:
        actual, kind, size = stream.readline().decode().split()
        require(kind == "blob" and actual == oid, "expected Git blob")
        ids[oid] = stream.read(int(size))
        require(stream.read(1) == b"\n", "short Git blob")
    return ids


def violation(path, line, rule, detail):
    return dict(file=path, line=line, rule=rule, detail=detail)


def unwaived(repo, base_sha, head_sha, findings, waivers):
    if waivers is None:
        return findings
    if isinstance(waivers, dict):
        waivers = waivers.get("waivers")
    require(isinstance(waivers, list), "invalid waiver manifest")
    if not waivers:
        return findings
    people = git_bytes(repo, "log", "--format=%an%x00%ae%x00%cn%x00%ce", f"{base_sha}..{head_sha}", "--")
    identities = {word.strip().casefold() for line in people.decode().splitlines()
                  for word in line.split("\0")}
    allowed = set()
    for row in waivers:
        if not isinstance(row, dict) or row.get("base_sha") != base_sha or row.get("head_sha") != head_sha:
            continue
        reviewer = row.get("approved_by")
        if (not identities or "" in identities or not isinstance(reviewer, str)
                or not re.fullmatch(r"[^@\s<>]+@[^@\s<>]+", reviewer)
                or reviewer.casefold() in identities):
            continue
        if all(isinstance(row.get(k), str) and row[k].strip() for k in ("file", "rule")):
            allowed.add((row["file"], row["rule"]))
    return [item for item in findings if (item["file"], item["rule"]) not in allowed]


def check_protected_paths(repo, base_sha, head_sha, waivers=None, *, toggles=None):
    if not enabled(toggles, TOGGLE_KEY):
        return []
    results = []
    for path, status, _, (mode, _) in changes(repo, base_sha, head_sha):
        gate = any_match(path.casefold(), GATE_GLOBS)
        if gate or (is_test(path) and (status != "A" or mode not in REGULAR)):
            results.append(violation(path, 1, "protected_path", f"{status} protected file"))
    return unwaived(repo, base_sha, head_sha, results, waivers)


def protected_entries(worktree, sha):
    check_sha(sha)
    result = {}
    for row in git_bytes(worktree, "ls-tree", "-rz", "--full-tree", sha).split(b"\0")[:-1]:
        meta, name = row.decode().split("\t", 1)
        if is_protected(name):
            mode, _, oid = meta.split()
            result[name] = (mode, oid)
    return result


def _target(root, name):
    require(isinstance(name, str) and inputs.safe_path(name) and "\\" not in name
            and not Path(name).is_absolute() and not PureWindowsPath(name).drive and ":" not in name
            and not any(p.casefold() in {"", ".", "..", ".git"} for p in name.split("/"))
            and is_protected(name), "unsafe or unprotected path")
    dest = root / name
    require(dest.is_relative_to(root), "overlay target outside checkout")
    for part in [*reversed(dest.parents), dest]:
        try:
            info = part.lstat()
        except FileNotFoundError:
            break
        require(not inputs._is_link(info) and (
            inputs._plain_file(info) if part == dest else stat.S_ISDIR(info.st_mode)),
            f"unsafe overlay target {name}")
    return dest


def checkout_root(worktree):
    root = Path(worktree).absolute()
    try:
        inputs._directory_chain(root / ".git")
    except inputs.InputError as exc:
        raise ValueError("linked worktree") from exc
    git_root = git_bytes(root, "rev-parse", "--show-toplevel").decode().rstrip("\r\n")
    require(root.samefile(git_root), "expected the worktree root")
    return root


def apply_base_overlay(worktree, base_sha, paths, *, toggles=None):
    """Replace only named regular protected files. Leave the index and HEAD unchanged.

    Use an exclusive, disposable checkout. A missing base file is an error:
    new tests should be left out of paths. No author-supplied filters run.
    """
    if not enabled(toggles, TOGGLE_KEY):
        return []
    root = checkout_root(worktree)
    base = protected_entries(root, base_sha)
    targets = {}
    for name in paths:
        dest = _target(root, name)
        require(name in base and base[name][0] in REGULAR, f"no regular base file {name}")
        targets[name] = dest
    blobs = read_blobs(root, (base[name][1] for name in targets))
    for name, dest in targets.items():
        mode, oid = base[name]
        dest.parent.mkdir(parents=True, exist_ok=True)
        _target(root, name)
        f = tempfile.NamedTemporaryFile(dir=dest.parent, delete=False)
        temp = Path(f.name)
        try:
            with f:
                f.write(blobs[oid])
            temp.chmod(int(mode, 8) & 0o777)
            os.replace(temp, dest)
        finally:
            temp.unlink(missing_ok=True)
    return list(targets)


@contextmanager
def signing_checkout(worktree, base_sha, head_sha):
    """Overlay modified and deleted protected files only in a disposable checkout."""
    paths = [name for name, status, _, _ in changes(worktree, base_sha, head_sha)
             if status != "A" and is_protected(name)]
    if not paths:
        yield worktree, []
        return
    root = checkout_root(worktree)
    require(git_bytes(root, "rev-parse", "HEAD").decode().strip() == head_sha, "checkout head mismatch")
    require(not git_bytes(root, "status", "--porcelain", "-z"), "dirty verifier checkout")
    with tempfile.TemporaryDirectory(prefix="orbis-overlay-") as folder:
        clone = Path(folder) / "verifier"
        git_bytes(root, "clone", "--no-hardlinks", "--no-checkout", "--quiet", "--", ".", str(clone))
        git_bytes(clone, "-c", "core.autocrlf=false", "-c", "core.hooksPath=" + str(Path(folder) / "no-hooks"),
                  "checkout", "--quiet", "--detach", head_sha)
        yield clone, apply_base_overlay(clone, base_sha, paths)


def expected_entries(worktree, base_sha, head_sha, overlay_paths=()):
    entries = protected_entries(worktree, head_sha)
    if overlay_paths:
        base = protected_entries(worktree, base_sha)
        for name in overlay_paths:
            require(name in base and base[name][0] in REGULAR, "invalid overlay path")
            entries[name] = base[name]
    return entries


def protected_paths_sha256(worktree, base_sha, head_sha, overlay_paths=()):
    """Digest the expected protected paths, Git modes and blob IDs, including restores."""
    entries = expected_entries(worktree, base_sha, head_sha, overlay_paths)
    return hashlib.sha256(json.dumps(entries, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
