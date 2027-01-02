"""Pre-packed blind-review diff + caller brief generator with delta-only R2 mode.

Emits a deterministic, bounded Markdown or JSON packet for blind reviewers:
- Exact head SHA, base SHA, changed file stat, and bounded unified diff
- External callers/importers of changed symbols and files discovered via git grep
- Delta-only R2 mode (--prev-head <sha>) that diffs <prev-head>..HEAD and
  recommends `low` effort when only targeted fix commits sit atop a previously
  reviewed head.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
from itertools import groupby
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
from typing import Iterable, Optional

SCHEMA_VERSION = 1
DEFAULT_EFFORT = "high"
DELTA_RECHECK_EFFORT = "low"
DELTA_RECHECK_MAX_COMMITS = 5
DELTA_RECHECK_MAX_FILES = 10
DELTA_RECHECK_MAX_CHANGED_LINES = 400
DEFAULT_MAX_DIFF_BYTES = 48_000
DEFAULT_MAX_CALLER_LINES = 80
DEFAULT_MAX_SYMBOLS = 24
GIT_TIMEOUT_SECONDS = 30

_SAFE_REF_RE = re.compile(r"^[A-Za-z0-9._/@^~:+\\-]+$")
_GENERIC_STEMS = frozenset({
    "__init__", "__main__", "index", "lib", "main", "mod", "test", "tests", "types", "utils",
})
_GENERIC_SYMBOLS = frozenset({
    "build", "call", "check", "close", "create", "default", "delete", "drop", "error", "from",
    "handle", "init", "into", "load", "main", "new", "open", "parse", "read", "reset", "run",
    "save", "send", "setup", "start", "stop", "test", "update", "validate", "write",
})
_SYMBOL_PATTERNS = (
    re.compile(r"^\s*(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]{3,})\s*\("),
    re.compile(r"^\s*class\s+([A-Za-z_][A-Za-z0-9_]{3,})\b"),
    re.compile(
        r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?"
        r"(?:fn|struct|enum|trait|type|const|static)\s+([A-Za-z_][A-Za-z0-9_]{3,})\b"
    ),
    re.compile(
        r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?"
        r"(?:function|class|interface|type|const)\s+([A-Za-z_][A-Za-z0-9_]{3,})\b"
    ),
)


class BriefError(RuntimeError):
    """Raised on invalid CLI input or git/gh resolution errors."""


@dataclass(frozen=True)
class EffortRecommendation:
    effort: str
    delta_recheck: bool
    reason: str


def _validate_ref(value: str, label: str) -> str:
    ref = value.strip()
    if not ref or ref.startswith("-") or not _SAFE_REF_RE.fullmatch(ref):
        raise BriefError(f"invalid {label} ref: {value!r}")
    return ref


def _check_proc(tool: str, args: tuple[str, ...], proc: subprocess.CompletedProcess[str]) -> str:
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip() or f"exit {proc.returncode}"
        raise BriefError(f"{tool} {' '.join(args[:3])} failed: {detail}")
    return proc.stdout


def _exec_git(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            ["git", "-c", "core.quotePath=false", *args], cwd=repo, capture_output=True,
            text=True, encoding="utf-8", errors="replace", timeout=GIT_TIMEOUT_SECONDS, check=False,
        )
    except OSError as exc:
        raise BriefError(f"failed to run git: {exc}") from exc
    except subprocess.TimeoutExpired as exc:
        raise BriefError(f"command timed out: git {' '.join(args[:3])}") from exc


def _run_git(repo: Path, *args: str) -> str:
    return _check_proc("git", args, _exec_git(repo, *args))


def _run_gh(repo: Path, *args: str) -> str:
    try:
        proc = subprocess.run(
            ["gh", *args], cwd=repo, capture_output=True, text=True,
            encoding="utf-8", errors="replace", timeout=GIT_TIMEOUT_SECONDS, check=False,
        )
    except OSError as exc:
        raise BriefError(f"failed to run gh: {exc}") from exc
    except subprocess.TimeoutExpired as exc:
        raise BriefError(f"command timed out: gh {' '.join(args[:3])}") from exc
    return _check_proc("gh", args, proc)


def _resolve_commit(repo: Path, ref: str, label: str) -> str:
    clean = _validate_ref(ref, label)
    out = _run_git(repo, "rev-parse", "--verify", f"{clean}^{{commit}}").strip()
    if not re.fullmatch(r"[0-9a-f]{40}", out):
        raise BriefError(f"could not resolve {label} commit SHA for {ref!r}")
    return out


def _resolve_merge_base(repo: Path, base_sha: str, head_sha: str) -> str:
    out = _run_git(repo, "merge-base", base_sha, head_sha).strip()
    if not re.fullmatch(r"[0-9a-f]{40}", out):
        raise BriefError(f"could not resolve merge-base for {base_sha} and {head_sha}")
    return out


def _is_ancestor(repo: Path, ancestor_sha: str, descendant_sha: str) -> bool:
    proc = _exec_git(repo, "merge-base", "--is-ancestor", ancestor_sha, descendant_sha)
    if proc.returncode in (0, 1):
        return proc.returncode == 0
    detail = (proc.stderr or proc.stdout).strip() or f"exit {proc.returncode}"
    raise BriefError(f"git merge-base --is-ancestor failed: {detail}")


def _resolve_pr_metadata(repo: Path, pr_number: int) -> dict[str, object]:
    if pr_number <= 0:
        raise BriefError(f"--pr must be a positive integer, got {pr_number}")
    raw = _run_gh(
        repo, "pr", "view", str(pr_number), "--json",
        "number,title,url,baseRefName,headRefName,baseRefOid,headRefOid",
    )
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise BriefError(f"invalid JSON from gh pr view: {exc}") from exc
    if not isinstance(data, dict) or not data.get("baseRefOid") or not data.get("headRefOid"):
        raise BriefError("gh pr view response missing baseRefOid/headRefOid")
    return {
        "number": int(data.get("number", pr_number)), "title": str(data.get("title", "")),
        "url": str(data.get("url", "")), "base_ref": str(data.get("baseRefName", "")),
        "head_ref": str(data.get("headRefName", "")),
        "base_oid": str(data["baseRefOid"]), "head_oid": str(data["headRefOid"]),
    }


def _count_changed_lines(repo: Path, diff_base: str, head_sha: str) -> int:
    raw = _run_git(repo, "diff", "--numstat", diff_base, head_sha)
    total = 0
    for line in raw.splitlines():
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        added, deleted = parts[0], parts[1]
        if added.isdigit():
            total += int(added)
        if deleted.isdigit():
            total += int(deleted)
    return total


def recommend_effort(
    *, prev_head_sha: Optional[str], head_sha: str, prev_head_is_ancestor: Optional[bool],
    commit_count: int, changed_files: int, changed_lines: int,
    max_commits: int = DELTA_RECHECK_MAX_COMMITS, max_files: int = DELTA_RECHECK_MAX_FILES,
    max_changed_lines: int = DELTA_RECHECK_MAX_CHANGED_LINES,
) -> EffortRecommendation:
    """Choose recommended review effort; mirrors fw-daemon review_process.rs."""
    prev_head_sha = (prev_head_sha or "").strip()
    if not prev_head_sha:
        return EffortRecommendation(DEFAULT_EFFORT, False, "initial_review")
    if prev_head_sha == head_sha.strip():
        return EffortRecommendation(DELTA_RECHECK_EFFORT, True, "unchanged_head")
    if not prev_head_is_ancestor:
        return EffortRecommendation(DEFAULT_EFFORT, False, "non_linear_history")
    if commit_count <= 0:
        return EffortRecommendation(DEFAULT_EFFORT, False, "missing_delta_commits")
    if commit_count <= max_commits and changed_files <= max_files and changed_lines <= max_changed_lines:
        return EffortRecommendation(DELTA_RECHECK_EFFORT, True, "targeted_delta_recheck")
    return EffortRecommendation(DEFAULT_EFFORT, False, "delta_exceeds_recheck_bounds")


def _extract_symbols(changed_files: Iterable[str], unified_diff: str, max_symbols: int) -> list[str]:
    symbols: set[str] = set()
    for rel_path in changed_files:
        stem = Path(rel_path).stem
        if len(stem) >= 4 and stem.lower() not in _GENERIC_STEMS and not stem.startswith("test_"):
            symbols.add(stem)
    for line in unified_diff.splitlines():
        if line.startswith(("+++", "---")):
            continue
        candidate = line[1:] if line.startswith(("+", "-")) else ""
        if line.startswith("@@"):
            parts = line.split("@@", 2)
            candidate = parts[2].strip() if len(parts) == 3 else ""
        if not candidate:
            continue
        for pattern in _SYMBOL_PATTERNS:
            match = pattern.search(candidate)
            if not match:
                continue
            name = match.group(1)
            if name.lower() not in _GENERIC_SYMBOLS and not name.startswith("test_"):
                symbols.add(name)
            break
    return sorted(symbols)[:max_symbols]


def _discover_callers(
    repo: Path, head_sha: str, changed_files: list[str], symbols: list[str], max_caller_lines: int,
) -> tuple[list[dict[str, object]], int, bool]:
    changed_set = set(changed_files)
    seen_keys: set[tuple[str, int, str]] = set()
    hits: list[dict[str, object]] = []
    prefix = f"{head_sha}:"

    for symbol in symbols:
        proc = _exec_git(repo, "grep", "-n", "-I", "-F", "-w", "--", symbol, head_sha)
        if proc.returncode not in (0, 1):
            detail = (proc.stderr or proc.stdout).strip() or f"exit {proc.returncode}"
            raise BriefError(f"git grep failed for {symbol!r}: {detail}")
        if proc.returncode == 1:
            continue
        for raw_line in proc.stdout.splitlines():
            body = raw_line[len(prefix):] if raw_line.startswith(prefix) else raw_line
            parts = body.split(":", 2)
            if len(parts) != 3:
                continue
            path_str, line_str, snippet = parts
            if path_str in changed_set or not line_str.isdigit():
                continue
            line_no = int(line_str)
            key = (path_str, line_no, symbol)
            if key in seen_keys:
                continue
            seen_keys.add(key)
            hits.append({"symbol": symbol, "path": path_str, "line": line_no, "text": snippet.strip()[:200]})

    hits.sort(key=lambda item: (str(item["path"]), int(item["line"]), str(item["symbol"])))
    total_found = len(hits)
    truncated = total_found > max_caller_lines
    return hits[:max_caller_lines], total_found, truncated


def _bound_diff(unified_diff: str, max_diff_bytes: int, diff_base: str, head_sha: str) -> tuple[str, int, int, bool]:
    raw_bytes = unified_diff.encode("utf-8")
    total_bytes = len(raw_bytes)
    if total_bytes <= max_diff_bytes:
        return unified_diff, total_bytes, total_bytes, False

    sliced = raw_bytes[:max_diff_bytes]
    # Decode safely on a UTF-8 boundary, then back up to the last newline if present.
    text = sliced.decode("utf-8", errors="ignore")
    last_nl = text.rfind("\n")
    if last_nl > 0:
        text = text[: last_nl + 1]
    included_bytes = len(text.encode("utf-8"))
    notice = (
        f"\n[TRUNCATED: unified diff exceeded {max_diff_bytes} bytes "
        f"({total_bytes} bytes total; showing first {included_bytes} bytes). "
        f"Inspect full diff via `git diff {diff_base}..{head_sha}`.]\n"
    )
    return text + notice, total_bytes, included_bytes, True


def build_review_brief(
    *, repo: Path, base: Optional[str] = None, head: Optional[str] = None,
    pr: Optional[int] = None, prev_head: Optional[str] = None,
    max_diff_bytes: int = DEFAULT_MAX_DIFF_BYTES, max_caller_lines: int = DEFAULT_MAX_CALLER_LINES,
    max_symbols: int = DEFAULT_MAX_SYMBOLS,
) -> dict[str, object]:
    if max_diff_bytes <= 0:
        raise BriefError("--max-diff-bytes must be positive")
    if max_caller_lines <= 0:
        raise BriefError("--max-caller-lines must be positive")
    if max_symbols <= 0:
        raise BriefError("--max-symbols must be positive")
    if base is None and pr is None:
        raise BriefError("must specify either --base <ref> or --pr <num>")

    pr_info: Optional[dict[str, object]] = None
    if pr is not None:
        pr_meta = _resolve_pr_metadata(repo, pr)
        base_ref = base or str(pr_meta["base_oid"])
        head_ref = head or str(pr_meta["head_oid"])
        pr_info = {k: pr_meta[k] for k in ("number", "title", "url", "base_ref", "head_ref")}
    else:
        base_ref = str(base)
        head_ref = head or "HEAD"

    base_sha = _resolve_commit(repo, base_ref, "base")
    head_sha = _resolve_commit(repo, head_ref, "head")
    merge_base_sha = _resolve_merge_base(repo, base_sha, head_sha)

    prev_head_sha: Optional[str] = None
    prev_head_is_ancestor: Optional[bool] = None
    mode = "full"
    diff_base_sha = merge_base_sha
    if prev_head is not None:
        prev_head_sha = _resolve_commit(repo, prev_head, "prev-head")
        prev_head_is_ancestor = _is_ancestor(repo, prev_head_sha, head_sha)
        mode = "delta_r2"
        diff_base_sha = prev_head_sha if prev_head_is_ancestor else merge_base_sha

    commit_count_raw = _run_git(repo, "rev-list", "--count", f"{diff_base_sha}..{head_sha}").strip()
    commits_in_range = int(commit_count_raw) if commit_count_raw.isdigit() else 0

    changed_files = sorted(
        entry.replace("\\", "/")
        for entry in _run_git(repo, "diff", "-z", "--name-only", diff_base_sha, head_sha).split("\0")
        if entry
    )
    diff_stat = _run_git(repo, "diff", "--no-color", "--stat", diff_base_sha, head_sha).rstrip("\n")
    changed_lines = _count_changed_lines(repo, diff_base_sha, head_sha)
    raw_diff = _run_git(repo, "diff", "--no-color", "--unified=3", diff_base_sha, head_sha)

    effort = recommend_effort(
        prev_head_sha=prev_head_sha, head_sha=head_sha,
        prev_head_is_ancestor=prev_head_is_ancestor, commit_count=commits_in_range,
        changed_files=len(changed_files), changed_lines=changed_lines,
    )

    symbols = _extract_symbols(changed_files, raw_diff, max_symbols=max_symbols)
    callers, callers_total, callers_truncated = _discover_callers(
        repo=repo, head_sha=head_sha, changed_files=changed_files,
        symbols=symbols, max_caller_lines=max_caller_lines,
    )
    bounded_diff, diff_total, diff_included, diff_truncated = _bound_diff(
        raw_diff, max_diff_bytes=max_diff_bytes, diff_base=diff_base_sha, head_sha=head_sha,
    )

    return {
        "schema_version": SCHEMA_VERSION, "mode": mode,
        "recommended_effort": effort.effort, "delta_recheck": effort.delta_recheck,
        "effort_reason": effort.reason, "base_sha": base_sha, "head_sha": head_sha,
        "diff_base_sha": diff_base_sha, "prev_head_sha": prev_head_sha,
        "prev_head_is_ancestor": prev_head_is_ancestor, "pr": pr_info,
        "commits_in_range": commits_in_range, "changed_lines": changed_lines,
        "changed_files": changed_files, "diff_stat": diff_stat,
        "diff_bytes_total": diff_total, "diff_bytes_included": diff_included,
        "diff_truncated": diff_truncated, "unified_diff": bounded_diff,
        "symbols_searched": symbols, "callers_total_found": callers_total,
        "callers_truncated": callers_truncated, "callers": callers,
    }


def render_markdown(packet: dict[str, object]) -> str:
    is_delta = packet["mode"] == "delta_r2"
    title = "# Blind Review Brief (Delta R2 Re-check)" if is_delta else "# Blind Review Brief"
    lines = [
        title,
        "",
        f"- **Mode**: `{packet['mode']}`",
        f"- **Recommended Effort**: `{packet['recommended_effort']}` (`{packet['effort_reason']}`)",
        f"- **Base SHA**: `{packet['base_sha']}`",
        f"- **Head SHA**: `{packet['head_sha']}`",
        f"- **Diff Range**: `{packet['diff_base_sha']}..{packet['head_sha']}`",
    ]
    if packet.get("prev_head_sha"):
        lines.append(
            f"- **Previous Reviewed Head**: `{packet['prev_head_sha']}` "
            f"(ancestor: `{packet['prev_head_is_ancestor']}`)"
        )
    pr = packet.get("pr")
    if isinstance(pr, dict):
        lines.append(f"- **PR**: #{pr['number']} {pr['title']} ({pr['url']})")
    changed_files = packet["changed_files"]
    lines.append(
        f"- **Scope**: {packet['commits_in_range']} commit(s), "
        f"{len(changed_files)} file(s), {packet['changed_lines']} changed line(s)"
    )

    lines.extend(["", "## Changed Files & Stat", ""])
    diff_stat = str(packet["diff_stat"])
    if diff_stat:
        lines.extend(["```text", diff_stat, "```"])
    else:
        lines.append("_No file changes in diff range._")

    lines.extend(["", "## Discovered Callers & Importers", ""])
    symbols = packet["symbols_searched"]
    callers = packet["callers"]
    if symbols:
        lines.append(f"Symbols searched ({len(symbols)}): " + ", ".join(f"`{s}`" for s in symbols))
        lines.append("")
    if callers:
        for path, hits in groupby(callers, key=lambda hit: hit["path"]):
            lines.append(f"- `{path}`")
            for hit in hits:
                lines.append(f"  - `{hit['line']}` (`{hit['symbol']}`): `{hit['text']}`")
        if packet["callers_truncated"]:
            lines.append(
                f"\n_[TRUNCATED: showing {len(callers)} of {packet['callers_total_found']} "
                "caller matches.]_"
            )
    else:
        lines.append("_No external callers or importers discovered via git grep._")

    lines.extend(["", "## Unified Diff", ""])
    unified_diff = str(packet["unified_diff"])
    if unified_diff:
        lines.extend(["```diff", unified_diff.rstrip("\n"), "```"])
    else:
        lines.append("_Empty diff._")
    return "\n".join(lines) + "\n"


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", help="Base commit SHA or ref to diff against.")
    parser.add_argument("--head", help="Head commit SHA or ref (default: HEAD or PR head).")
    parser.add_argument("--pr", type=int, help="PR number to resolve base/head SHAs via gh.")
    parser.add_argument("--prev-head", help="Previously reviewed head SHA/ref for delta-only R2 re-check mode.")
    parser.add_argument("--format", choices=("markdown", "json"), default="markdown", help="Output format (default: markdown).")
    parser.add_argument("--repo", default=".", help="Git repository path (default: .).")
    parser.add_argument("--max-diff-bytes", type=int, default=DEFAULT_MAX_DIFF_BYTES, help=f"Maximum UTF-8 bytes of unified diff (default: {DEFAULT_MAX_DIFF_BYTES}).")
    parser.add_argument("--max-caller-lines", type=int, default=DEFAULT_MAX_CALLER_LINES, help=f"Maximum external caller lines to include (default: {DEFAULT_MAX_CALLER_LINES}).")
    parser.add_argument("--max-symbols", type=int, default=DEFAULT_MAX_SYMBOLS, help=f"Maximum symbols to grep for callers (default: {DEFAULT_MAX_SYMBOLS}).")
    parser.add_argument("--output", help="Optional file path to write UTF-8 output.")
    return parser


def _write_output(output_arg: Optional[str], rendered: str) -> None:
    if not output_arg:
        try:
            sys.stdout.write(rendered)
        except UnicodeEncodeError:
            enc = sys.stdout.encoding or "utf-8"
            sys.stdout.write(rendered.encode(enc, errors="replace").decode(enc, errors="replace"))
        return
    dest = Path(output_arg)
    reparse = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    if dest.is_symlink() or getattr(dest, "is_junction", lambda: False)() or (
        os.path.lexists(dest) and bool(getattr(dest.lstat(), "st_file_attributes", 0) & reparse)
    ):
        raise BriefError(f"refusing to write through link or junction: {dest}")
    tmp: Optional[Path] = None
    try:
        dest.parent.mkdir(parents=True, exist_ok=True)
        fd, raw = tempfile.mkstemp(prefix=".brief-", suffix=".tmp", dir=str(dest.parent))
        tmp = Path(raw)
        with os.fdopen(fd, "wb") as fh:
            fh.write(rendered.encode("utf-8"))
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, dest)
        tmp = None
    except OSError as exc:
        raise BriefError(f"cannot write output {dest}: {exc}") from exc
    finally:
        if tmp is not None:
            tmp.unlink(missing_ok=True)


def main(argv: Optional[list[str]] = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        packet = build_review_brief(
            repo=Path(args.repo), base=args.base, head=args.head, pr=args.pr,
            prev_head=args.prev_head, max_diff_bytes=args.max_diff_bytes,
            max_caller_lines=args.max_caller_lines, max_symbols=args.max_symbols,
        )
        rendered = (
            json.dumps(packet, separators=(",", ":"), sort_keys=True) + "\n"
            if args.format == "json" else render_markdown(packet)
        )
        _write_output(args.output, rendered)
    except BriefError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
