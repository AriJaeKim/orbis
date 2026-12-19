"""Deterministic normalized-action deduplication pre-filter for online research.

Parses saved headings and Action lines from ``online-research-log.md``,
normalizes candidate proposals, resolves exact and high-overlap normalized
duplicates (and clearly unrelated distinct candidates) locally with zero LLM
calls, and emits only ambiguous candidates together with their top-K closest
prior actions for any downstream semantic reader.

Repositories marked ``[WATCH]`` are never settled for good. Their lines are read
from the research log and from ``link-triage-log.md`` beside it (or the file
given with ``--watchlist``). A candidate naming one of them that would be
dropped as a duplicate is returned with status ``recheck`` when a different
release is observed, when ``WATCH_RECHECK_INTERVAL_DAYS`` have passed since
``last_checked``, or when ``last_checked`` is missing or unusable. A candidate's
own ``release`` is used only when it names one watched repository. Give the
release for each of several with ``--observed-release``.

Example:
    python tools/research_dedup.py --log ~/.fleet-watch/online-research-log.md \
        --candidates draft.md --top-k 3 --observed-release owner/repo=v1.3.0
"""

from __future__ import annotations

import argparse
import json
import sys
from datetime import date
from pathlib import Path
from runpy import run_path as _run_path
from typing import Sequence

# Load the guard by filename so it cannot come from another checkout.
_sibling_imports = _run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(), "research_dedup_watch", "research_dedup_model", "research_dedup_index"):
    from .research_dedup_watch import (
        WATCH_MARKER,
        WATCH_RECHECK_INTERVAL_DAYS,
        WatchDecision,
        WatchEntry,
        Watchlist,
        evaluate_watch,
        normalize_release,
        parse_watch_line,
        parse_watchlist,
        same_release,
    )
    from .research_dedup_model import (
        DEFAULT_AMBIGUOUS_THRESHOLD,
        DEFAULT_DUPLICATE_THRESHOLD,
        DEFAULT_LOG_PATH,
        DEFAULT_MIN_OVERLAP_TOKENS,
        DEFAULT_TOP_K,
        SEQUENCE_DUPLICATE_MIN_JACCARD,
        SEQUENCE_DUPLICATE_RATIO,
        STATUS_RECHECK,
        STOPWORDS,
        Candidate,
        CandidateDecision,
        DedupReport,
        LogEntry,
        PriorMatch,
        _candidate_from_line,
        load_research_log,
        normalize_text,
        parse_candidates,
        parse_research_log,
        tokenize,
    )
    from .research_dedup_index import ResearchDedupIndex, prefilter_candidates

DEFAULT_WATCHLIST_NAME = "link-triage-log.md"


def _parse_observed_releases(pairs: Sequence[str]) -> dict[str, str]:
    observed: dict[str, str] = {}
    for pair in pairs:
        repo, sep, release = pair.partition("=")
        if not sep or not repo.strip() or not release.strip():
            raise ValueError(f"--observed-release expects REPO=TAG, got {pair!r}")
        observed[repo.strip()] = release.strip()
    return observed


def _read_input(path: Path, label: str) -> str:
    """Read a UTF-8 input file, raising ValueError for anything that is not one."""
    if not path.exists():
        raise ValueError(f"{label} not found: {path}")
    if not path.is_file():
        raise ValueError(f"{label} is not a file: {path}")
    try:
        return path.read_text(encoding="utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(f"{label} is not valid UTF-8: {path}") from exc
    except OSError as exc:
        raise ValueError(f"cannot read {label} {path}: {exc.strerror or exc}") from exc


def _load_watchlist(
    args: argparse.Namespace, log_text: str, observed: dict[str, str]
) -> Watchlist | None:
    """Collect ``[WATCH]`` lines from the research log and the watchlist file."""
    if args.no_watchlist:
        return None
    texts = [log_text]
    if args.watchlist is not None:
        texts.append(_read_input(args.watchlist, "watchlist"))
    else:
        sibling = args.log.parent / DEFAULT_WATCHLIST_NAME
        if sibling.is_file():
            texts.append(_read_input(sibling, "watchlist"))
    entries: list[WatchEntry] = []
    for text in texts:
        entries.extend(parse_watchlist(text))
    return Watchlist(entries, today=args.today, observed_releases=observed)


def _load_candidates(args: argparse.Namespace) -> list[Candidate]:
    candidates: list[Candidate] = []
    if args.candidates:
        if args.candidates == "-":
            try:
                raw = (
                    sys.stdin.buffer.read().decode("utf-8")
                    if hasattr(sys.stdin, "buffer")
                    else sys.stdin.read()
                )
                raw.encode("utf-8")
            except (UnicodeDecodeError, UnicodeEncodeError) as exc:
                raise ValueError("candidates on stdin are not valid UTF-8") from exc
        else:
            raw = _read_input(Path(args.candidates), "candidates file")
        try:
            candidates.extend(parse_candidates(raw, fmt=args.format))
        except ValueError as exc:  # Covers json.JSONDecodeError.
            raise ValueError(f"failed to parse candidates: {exc}") from exc
    for inline in args.candidate:
        candidates.append(_candidate_from_line(len(candidates), inline))
    return candidates


def _format_watch_line(watch: WatchDecision) -> str:
    if watch.days_since_checked is None:
        checked = "last checked unknown"
    else:
        checked = f"last checked {watch.last_checked} ({watch.days_since_checked}d ago)"
    release = f", release {watch.last_release}" if watch.last_release else ""
    if watch.observed_release:
        release += f", observed {watch.observed_release}"
    return f"      -> watch {watch.repo}: {watch.reason}, {checked}{release}"


def _format_text_report(report: DedupReport) -> str:
    summary = (
        f"Prior entries: {report.prior_entries_count} | "
        f"Candidates: {report.total_candidates} | "
        f"Local duplicates: {report.local_duplicates} | "
        f"Local distinct: {report.local_distinct} | "
        f"Needs semantic check: {report.needs_semantic_check} "
        f"({report.reduction_pct:.1f}% local reduction)"
    )
    if report.watch_entries_count is not None:
        summary += f" | Watch re-checks: {report.watch_rechecks}"
    lines = [summary]
    for dec in report.decisions:
        label = dec.heading or dec.action[:72]
        lines.append(f"  [{dec.index}] {dec.status.upper()} ({dec.reason}): {label}")
        if dec.watch is not None:
            lines.append(_format_watch_line(dec.watch))
        if dec.matched_entry is not None:
            m = dec.matched_entry
            lines.append(
                f"      -> matched line {m.line} ({m.score:.2f}): {m.heading}"
            )
        elif dec.needs_semantic_check and dec.closest_priors:
            for prior in dec.closest_priors:
                lines.append(
                    f"      -> prior line {prior.line} ({prior.score:.2f}): {prior.heading}"
                )
    return "\n".join(lines)


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Deterministic normalized-action deduplication pre-filter for "
            "Fleet Watch online-research-log.md."
        )
    )
    parser.add_argument(
        "--log",
        type=Path,
        default=DEFAULT_LOG_PATH,
        help="Path to online-research-log.md (default: ~/.fleet-watch/online-research-log.md)",
    )
    parser.add_argument(
        "--candidates",
        help="Path to candidate file (JSON, Markdown, or lines), or '-' for stdin.",
    )
    parser.add_argument(
        "--candidate",
        action="append",
        default=[],
        help="Inline candidate text (repeatable; use 'Heading :: Action' to include heading).",
    )
    parser.add_argument(
        "--format",
        choices=("auto", "json", "markdown", "lines"),
        default="auto",
        help="Candidate file input format (default: auto).",
    )
    parser.add_argument(
        "--top-k",
        type=int,
        default=DEFAULT_TOP_K,
        help=f"Number of closest prior actions to return per ambiguous candidate (default: {DEFAULT_TOP_K}).",
    )
    parser.add_argument(
        "--duplicate-threshold",
        type=float,
        default=DEFAULT_DUPLICATE_THRESHOLD,
        help=f"Weighted overlap threshold for local duplicate resolution (default: {DEFAULT_DUPLICATE_THRESHOLD}).",
    )
    parser.add_argument(
        "--ambiguous-threshold",
        type=float,
        default=DEFAULT_AMBIGUOUS_THRESHOLD,
        help=f"Weighted overlap floor above which semantic review is requested (default: {DEFAULT_AMBIGUOUS_THRESHOLD}).",
    )
    parser.add_argument(
        "--semantic-only",
        action="store_true",
        help="Output only the compact semantic_candidates list (JSON mode).",
    )
    parser.add_argument(
        "--text",
        action="store_true",
        help="Print a compact human-readable summary instead of JSON.",
    )
    parser.add_argument(
        "--watchlist",
        type=Path,
        help=f"File with [WATCH] repository lines (default: {DEFAULT_WATCHLIST_NAME} beside --log, when present).",
    )
    parser.add_argument(
        "--no-watchlist",
        action="store_true",
        help="Ignore [WATCH] lines, so watched repositories are deduplicated like any other entry.",
    )
    parser.add_argument(
        "--observed-release", "--observed-tag",
        action="append",
        default=[],
        metavar="REPO=TAG",
        help="Latest release or tag seen for a watched repository (repeatable).",
    )
    parser.add_argument(
        "--today",
        type=date.fromisoformat,
        metavar="YYYY-MM-DD",
        help=f"Date to measure the {WATCH_RECHECK_INTERVAL_DAYS}-day re-check interval from (default: today).",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if not args.candidates and not args.candidate:
        parser.error("Provide --candidates <path|-> and/or at least one --candidate.")

    # Every bad argument or unreadable input ends here as "error: ..." with exit code 2.
    try:
        # Checked before any file is read, and also when --no-watchlist is given.
        observed = _parse_observed_releases(args.observed_release)
        log_text = _read_input(args.log, "research log")
        watchlist = _load_watchlist(args, log_text, observed)
        report = prefilter_candidates(
            parse_research_log(log_text),
            _load_candidates(args),
            top_k=args.top_k,
            duplicate_threshold=args.duplicate_threshold,
            ambiguous_threshold=args.ambiguous_threshold,
            watchlist=watchlist,
        )
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    if args.text:
        print(_format_text_report(report))
    elif args.semantic_only:
        print(json.dumps(report.semantic_candidates(), indent=2, ensure_ascii=False))
    else:
        print(json.dumps(report.to_dict(), indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
