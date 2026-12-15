"""Deterministic normalized-action deduplication pre-filter for online research.

Parses saved headings and Action lines from ``online-research-log.md``,
normalizes candidate proposals, resolves exact and high-overlap normalized
duplicates (and clearly unrelated distinct candidates) locally with zero LLM
calls, and emits only ambiguous candidates together with their top-K closest
prior actions for any downstream semantic reader.

Example:
    python tools/research_dedup.py --log ~/.fleet-watch/online-research-log.md \
        --candidates draft.md --top-k 3
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from runpy import run_path as _run_path
from typing import Sequence

# Load the guard by filename so it cannot come from another checkout.
_sibling_imports = _run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(), "research_dedup_model", "research_dedup_index"):
    from .research_dedup_model import (
        DEFAULT_AMBIGUOUS_THRESHOLD,
        DEFAULT_DUPLICATE_THRESHOLD,
        DEFAULT_LOG_PATH,
        DEFAULT_MIN_OVERLAP_TOKENS,
        DEFAULT_TOP_K,
        SEQUENCE_DUPLICATE_MIN_JACCARD,
        SEQUENCE_DUPLICATE_RATIO,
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


def _format_text_report(report: DedupReport) -> str:
    lines = [
        (
            f"Prior entries: {report.prior_entries_count} | "
            f"Candidates: {report.total_candidates} | "
            f"Local duplicates: {report.local_duplicates} | "
            f"Local distinct: {report.local_distinct} | "
            f"Needs semantic check: {report.needs_semantic_check} "
            f"({report.reduction_pct:.1f}% local reduction)"
        )
    ]
    for dec in report.decisions:
        label = dec.heading or dec.action[:72]
        lines.append(f"  [{dec.index}] {dec.status.upper()} ({dec.reason}): {label}")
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
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if not args.candidates and not args.candidate:
        parser.error("Provide --candidates <path|-> and/or at least one --candidate.")

    if not args.log.exists():
        print(f"error: research log not found: {args.log}", file=sys.stderr)
        return 2

    entries = load_research_log(args.log)
    candidates: list[Candidate] = []

    if args.candidates:
        if args.candidates == "-":
            raw = sys.stdin.read()
        else:
            cand_path = Path(args.candidates)
            if not cand_path.exists():
                print(f"error: candidates file not found: {cand_path}", file=sys.stderr)
                return 2
            raw = cand_path.read_text(encoding="utf-8")
        try:
            candidates.extend(parse_candidates(raw, fmt=args.format))
        except (ValueError, json.JSONDecodeError) as exc:
            print(f"error: failed to parse candidates: {exc}", file=sys.stderr)
            return 2

    for inline in args.candidate:
        candidates.append(_candidate_from_line(len(candidates), inline))

    try:
        report = prefilter_candidates(
            entries,
            candidates,
            top_k=args.top_k,
            duplicate_threshold=args.duplicate_threshold,
            ambiguous_threshold=args.ambiguous_threshold,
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
