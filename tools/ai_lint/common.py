"""Shared diagnostic types, CRLF normalization, and git helpers for tools.ai_lint."""

from __future__ import annotations

from dataclasses import dataclass
import io
import json
import os
from pathlib import Path, PurePosixPath
import stat
import subprocess
import tarfile
import tempfile

REPO_ROOT = Path(__file__).resolve().parents[2]
BASELINE_PATH = Path(__file__).resolve().with_name("baseline.json")
GIT_TIMEOUT_S = 30
_SKIP_DIRS = frozenset({".git", "node_modules", "target", "dist", "build", "__pycache__", ".venv"})
_REPARSE_ATTR = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)

RULE_ALIASES = {
    "Q101": "FWL001",
    "FWL001": "Q101",
    "Q401": "FWL002",
    "FWL002": "Q401",
}

SUPPORTED_RULES = frozenset({
    "Q101", "FWL001", "Q102", "Q201", "Q301", "Q401", "FWL002",
    "FWL003", "FWL004", "FWL005", "FWL006", "FWL007", "FWL008", "Q402",
})


class LintError(RuntimeError):
    """Raised on malformed input, missing git base, or inventory failure (exit 2)."""


@dataclass(frozen=True)
class Diagnostic:
    """Single deterministic lint finding."""

    rule: str
    severity: str  # "error" | "advisory" | "report"
    path: str
    line: int
    column: int
    symbol: str
    fix: str
    alias: str = ""
    base: object = None
    actual: object = None
    baselined: bool = False

    def to_dict(self) -> dict[str, object]:
        return {
            "rule": self.rule,
            "alias": self.alias or RULE_ALIASES.get(self.rule, ""),
            "severity": self.severity,
            "path": self.path.replace("\\", "/"),
            "line": int(self.line),
            "column": int(self.column),
            "symbol": self.symbol,
            "base": self.base,
            "actual": self.actual,
            "baselined": bool(self.baselined),
            "fix": self.fix,
        }

    def sort_key(self) -> tuple[str, str, int, int, str, str]:
        return (
            self.rule,
            self.path.replace("\\", "/"),
            int(self.line),
            int(self.column),
            self.symbol,
            self.severity,
        )

    def format_text(self) -> str:
        rel = self.path.replace("\\", "/")
        tag = f"{self.rule}/{self.alias}" if (self.alias or RULE_ALIASES.get(self.rule)) else self.rule
        sym = f" [{self.symbol}]" if self.symbol else ""
        return f"{tag} {self.severity} {rel}:{self.line}:{self.column}{sym}: {self.fix}"


def normalize_newlines(text: str) -> str:
    """Normalize CRLF/CR to LF so diagnostics are byte-identical across line endings."""
    return text.replace("\r\n", "\n").replace("\r", "\n")


def read_text_lf(path: Path) -> str:
    """Read UTF-8 text with LF normalization; raise LintError on decode/IO failure."""
    try:
        raw = path.read_bytes()
    except OSError as exc:
        raise LintError(f"cannot read {path}: {exc}") from exc
    try:
        return normalize_newlines(raw.decode("utf-8"))
    except UnicodeDecodeError as exc:
        raise LintError(f"invalid UTF-8 in {path}: {exc}") from exc


def format_jsonl(diagnostics: list[Diagnostic]) -> str:
    """Render diagnostics as deterministic sorted JSONL."""
    ordered = sorted(diagnostics, key=lambda d: d.sort_key())
    lines = [json.dumps(d.to_dict(), sort_keys=True, ensure_ascii=True, separators=(",", ":")) for d in ordered]
    return ("\n".join(lines) + "\n") if lines else ""


def is_link_or_junction(path: Path) -> bool:
    """Return True if path is a symlink or a Windows junction/reparse point."""
    try:
        if path.is_symlink() or getattr(path, "is_junction", lambda: False)():
            return True
        info = path.lstat()
    except FileNotFoundError:
        return False
    except OSError:
        return True
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & _REPARSE_ATTR)


def atomic_write_text(path: Path, text: str) -> None:
    """Atomically write LF-normalized UTF-8 text, refusing symlink or junction targets."""
    if is_link_or_junction(path):
        raise LintError(f"refusing to write through link or junction: {path}")
    payload = normalize_newlines(text).encode("utf-8")
    staged: Path | None = None
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        fd, raw_tmp = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
        staged = Path(raw_tmp)
        with os.fdopen(fd, "wb") as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(staged, path)
        staged = None
    except OSError as exc:
        raise LintError(f"cannot write {path}: {exc}") from exc
    finally:
        if staged is not None:
            staged.unlink(missing_ok=True)


def rel_posix(path: Path, root: Path) -> str:
    try:
        return path.resolve().relative_to(root.resolve()).as_posix()
    except ValueError as exc:
        raise LintError(f"path {path} escapes repository root {root}") from exc


def git_run(root: Path, *args: str, check: bool = True) -> str:
    """Run git in root with a bounded timeout and normalized LF output."""
    try:
        proc = subprocess.run(
            ["git", *args],
            cwd=root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=GIT_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise LintError(f"git {' '.join(args)} failed: {exc}") from exc
    if check and proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        raise LintError(f"git {' '.join(args)} exited {proc.returncode}: {detail}")
    return normalize_newlines(proc.stdout)


def resolve_commit(root: Path, rev: str) -> str:
    """Resolve and validate a git revision to a full commit SHA, or raise LintError."""
    if not rev or not rev.strip():
        raise LintError("empty git revision")
    sha = git_run(root, "rev-parse", "--verify", f"{rev}^{{commit}}").strip()
    if len(sha) != 40:
        raise LintError(f"invalid commit SHA for {rev!r}: {sha!r}")
    return sha


def git_show_text(root: Path, rev: str, rel_path: str) -> str | None:
    """Read a file from a git revision as LF text, returning None if absent.

    Raises LintError on IO errors or timeouts so failures cannot masquerade as missing files.
    """
    try:
        proc = subprocess.run(
            ["git", "show", f"{rev}:{rel_path}"],
            cwd=root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=GIT_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise LintError(f"git show {rev}:{rel_path} failed: {exc}") from exc
    if proc.returncode != 0:
        return None
    return normalize_newlines(proc.stdout)


def git_list_files(root: Path, rev: str, subdirs: tuple[str, ...], suffixes: tuple[str, ...]) -> list[str]:
    """List sorted tracked POSIX paths at rev matching subdirs and suffixes."""
    if not subdirs:
        return []
    raw = git_run(root, "ls-tree", "-r", "--name-only", "-z", rev, "--", *subdirs)
    found: list[str] = []
    for entry in raw.split("\0"):
        rel = entry.replace("\\", "/")
        if not rel:
            continue
        parts = PurePosixPath(rel).parts
        if any(part in _SKIP_DIRS for part in parts):
            continue
        if PurePosixPath(rel).suffix in suffixes:
            found.append(rel)
    return sorted(set(found))


def git_show_many(root: Path, rev: str, rel_paths: list[str], *, strict: bool = False) -> dict[str, str]:
    """Read multiple blobs from rev via a single `git cat-file --batch` call."""
    if not rel_paths:
        return {}
    specs = [f"{rev}:{rel}" for rel in rel_paths]
    payload = ("\n".join(specs) + "\n").encode("utf-8")
    try:
        proc = subprocess.run(
            ["git", "cat-file", "--batch"],
            cwd=root,
            input=payload,
            capture_output=True,
            timeout=GIT_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise LintError(f"git cat-file --batch failed for {rev}: {exc}") from exc
    if proc.returncode != 0:
        detail = proc.stderr.decode("utf-8", errors="replace").strip()
        raise LintError(f"git cat-file --batch exited {proc.returncode}: {detail}")
    buf = proc.stdout
    pos = 0
    total = len(buf)
    result: dict[str, str] = {}
    for rel in rel_paths:
        nl = buf.find(b"\n", pos)
        if nl < 0:
            raise LintError(f"truncated git cat-file header for {rev}:{rel}")
        header = buf[pos:nl].decode("utf-8", errors="replace")
        pos = nl + 1
        if header.endswith(" missing"):
            if strict:
                raise LintError(f"missing git object at {rev}:{rel}")
            continue
        parts = header.split()
        if len(parts) != 3:
            raise LintError(f"malformed git cat-file header for {rev}:{rel}: {header!r}")
        _, obj_type, size_s = parts
        try:
            size = int(size_s)
        except ValueError as exc:
            raise LintError(f"invalid blob size for {rev}:{rel}: {size_s!r}") from exc
        if obj_type != "blob":
            if strict:
                raise LintError(f"expected blob at {rev}:{rel}, got {obj_type!r}")
            pos += size + 1
            continue
        data = buf[pos:pos + size]
        pos += size
        if pos < total and buf[pos:pos + 1] == b"\n":
            pos += 1
        result[rel] = normalize_newlines(data.decode("utf-8", errors="replace"))
    return result


def git_materialize_dirs(root: Path, rev: str, rel_dirs: tuple[str, ...], dest: Path) -> list[str]:
    """Extract tracked regular files under rel_dirs at rev into dest, rejecting traversal/symlinks."""
    if not rel_dirs:
        return []
    listed = [e for e in git_run(root, "ls-tree", "-r", "--name-only", "-z", rev, "--", *rel_dirs).split("\0") if e]
    if not listed:
        return []
    present_dirs = [
        d for d in rel_dirs
        if any(e == d or e.startswith(d.rstrip("/") + "/") for e in listed)
    ]
    if not present_dirs:
        return []
    try:
        proc = subprocess.run(
            ["git", "archive", "--format=tar", rev, "--", *present_dirs],
            cwd=root,
            capture_output=True,
            timeout=GIT_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise LintError(f"git archive {rev} failed: {exc}") from exc
    if proc.returncode != 0:
        detail = proc.stderr.decode("utf-8", errors="replace").strip()
        raise LintError(f"git archive {rev} exited {proc.returncode}: {detail}")
    dest_real = dest.resolve()
    extracted: list[str] = []
    try:
        with tarfile.open(fileobj=io.BytesIO(proc.stdout), mode="r:") as archive:
            for member in archive.getmembers():
                if not member.isfile():
                    continue
                name = member.name.replace("\\", "/")
                posix = PurePosixPath(name)
                if posix.is_absolute() or ".." in posix.parts:
                    raise LintError(f"unsafe path {member.name!r} in git archive for {rev}")
                target = (dest_real / Path(*posix.parts)).resolve()
                try:
                    target.relative_to(dest_real)
                except ValueError as exc:
                    raise LintError(f"archive path {member.name!r} escapes destination for {rev}") from exc
                stream = archive.extractfile(member)
                if stream is None:
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(stream.read())
                extracted.append(name)
    except (tarfile.TarError, OSError) as exc:
        raise LintError(f"failed extracting git archive for {rev}: {exc}") from exc
    return sorted(extracted)


def git_changed_files(root: Path, base_sha: str, head_sha: str | None = None) -> list[str]:
    """Return sorted POSIX paths changed between base_sha and head_sha (or working tree)."""
    args = ["diff", "-z", "--name-only", "--no-renames", base_sha]
    if head_sha:
        args.append(head_sha)
    raw = git_run(root, *args)
    return sorted({entry.replace("\\", "/") for entry in raw.split("\0") if entry})


def load_baseline_text(raw: str, source_label: str) -> dict[str, object]:
    """Parse baseline JSON text, raising LintError on malformed content."""
    try:
        data = json.loads(raw)
    except ValueError as exc:
        raise LintError(f"malformed baseline JSON at {source_label}: {exc}") from exc
    if not isinstance(data, dict):
        raise LintError(f"baseline JSON at {source_label} must be an object")
    return data


def load_baseline(path: Path = BASELINE_PATH, *, required: bool = False) -> dict[str, object]:
    if not path.is_file():
        if required:
            raise LintError(f"missing baseline JSON at {path}")
        return {}
    return load_baseline_text(read_text_lf(path), str(path))


def save_baseline(data: dict[str, object], path: Path = BASELINE_PATH) -> None:
    text = json.dumps(data, indent=2, sort_keys=True, ensure_ascii=True) + "\n"
    atomic_write_text(path, text)


def line_col_at(text: str, offset: int) -> tuple[int, int]:
    """Return 1-based (line, column) for a character offset in LF-normalized text."""
    line = text.count("\n", 0, offset) + 1
    nl = text.rfind("\n", 0, offset)
    col = offset + 1 if nl < 0 else offset - nl
    return line, col


def iter_files(root: Path, subdirs: tuple[str, ...], suffixes: tuple[str, ...]) -> list[Path]:
    """List sorted non-generated source files under the given repo-relative directories."""
    found: list[Path] = []
    for sub in subdirs:
        base = root / sub
        if is_link_or_junction(base) or not base.exists():
            continue
        if base.is_file():
            if base.suffix in suffixes:
                found.append(base)
            continue
        for folder, dirs, names in os.walk(base, followlinks=False):
            folder_path = Path(folder)
            dirs[:] = sorted(d for d in dirs if d not in _SKIP_DIRS and not is_link_or_junction(folder_path / d))
            for name in names:
                path = folder_path / name
                if path.suffix not in suffixes or is_link_or_junction(path) or not path.is_file():
                    continue
                if any(part in _SKIP_DIRS for part in path.relative_to(root).parts):
                    continue
                found.append(path)
    return sorted(found)
