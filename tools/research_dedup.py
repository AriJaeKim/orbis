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
import math
import re
import sys
import unicodedata
from collections import Counter
from dataclasses import dataclass
from difflib import SequenceMatcher
from pathlib import Path
from typing import Iterable, Sequence


DEFAULT_LOG_PATH = Path.home() / ".fleet-watch" / "online-research-log.md"
DEFAULT_TOP_K = 3
DEFAULT_DUPLICATE_THRESHOLD = 0.70
DEFAULT_AMBIGUOUS_THRESHOLD = 0.18
DEFAULT_MIN_OVERLAP_TOKENS = 5
SEQUENCE_DUPLICATE_RATIO = 0.86
SEQUENCE_DUPLICATE_MIN_JACCARD = 0.60

RUN_HEADING_RE = re.compile(r"^##\s+(.+?)\s*$")
ENTRY_ID_RE = re.compile(r"<!--\s*(?:entry-id:\s*)?([a-zA-Z0-9._-]+)\s*-->")
ITEM_HEADING_RE = re.compile(r"^###\s+(\d+)\.\s+(.+?)\s*$")
ANY_H3_RE = re.compile(r"^###\s+")
ACTION_LINE_RE = re.compile(
    r"^-\s+\*\*(?:Action|Actionable next step):?\*\*:?\s*(.+?)\s*$",
    re.IGNORECASE,
)
MD_LINK_RE = re.compile(r"\[([^\]]+)\]\([^)]+\)")
NON_ALNUM_RE = re.compile(r"[^a-z0-9]+")

STOPWORDS: frozenset[str] = frozenset(
    {
        "a",
        "about",
        "after",
        "all",
        "also",
        "an",
        "and",
        "any",
        "are",
        "as",
        "at",
        "be",
        "been",
        "before",
        "both",
        "but",
        "by",
        "can",
        "do",
        "does",
        "each",
        "for",
        "from",
        "had",
        "has",
        "have",
        "if",
        "in",
        "into",
        "is",
        "it",
        "its",
        "no",
        "not",
        "of",
        "on",
        "one",
        "only",
        "or",
        "other",
        "out",
        "over",
        "per",
        "same",
        "should",
        "so",
        "than",
        "that",
        "the",
        "their",
        "them",
        "then",
        "this",
        "to",
        "under",
        "up",
        "use",
        "using",
        "via",
        "was",
        "were",
        "when",
        "where",
        "which",
        "while",
        "will",
        "with",
        "without",
    }
)


def normalize_text(text: str) -> str:
    """Normalize a heading or action line into canonical lowercase ASCII tokens."""
    if not text:
        return ""
    cleaned = unicodedata.normalize("NFKC", text)
    cleaned = MD_LINK_RE.sub(r"\1", cleaned)
    cleaned = cleaned.replace("`", "").replace("**", "").replace("__", "")
    cleaned = cleaned.lower()
    return NON_ALNUM_RE.sub(" ", cleaned).strip()


def tokenize(text: str) -> frozenset[str]:
    """Return content tokens from normalized text, excluding short/stop words."""
    norm = normalize_text(text)
    if not norm:
        return frozenset()
    return frozenset(
        tok for tok in norm.split() if len(tok) >= 2 and tok not in STOPWORDS
    )


@dataclass(frozen=True)
class LogEntry:
    index: int
    run: str
    entry_id: str
    line: int
    heading: str
    action: str
    norm_heading: str
    norm_action: str
    heading_tokens: frozenset[str]
    action_tokens: frozenset[str]
    combined_tokens: frozenset[str]


@dataclass(frozen=True)
class Candidate:
    index: int
    heading: str
    action: str


@dataclass(frozen=True)
class PriorMatch:
    entry_index: int
    run: str
    line: int
    heading: str
    action: str
    score: float
    action_jaccard: float
    heading_jaccard: float
    action_sequence_ratio: float
    shared_tokens: tuple[str, ...]

    def to_dict(self) -> dict[str, object]:
        return {
            "entry_index": self.entry_index,
            "run": self.run,
            "line": self.line,
            "heading": self.heading,
            "action": self.action,
            "score": round(self.score, 4),
            "action_jaccard": round(self.action_jaccard, 4),
            "heading_jaccard": round(self.heading_jaccard, 4),
            "action_sequence_ratio": round(self.action_sequence_ratio, 4),
            "shared_tokens": list(self.shared_tokens),
        }


@dataclass(frozen=True)
class CandidateDecision:
    index: int
    heading: str
    action: str
    status: str  # "duplicate" | "distinct" | "ambiguous"
    reason: str
    needs_semantic_check: bool
    matched_entry: PriorMatch | None
    closest_priors: tuple[PriorMatch, ...]

    def to_dict(self) -> dict[str, object]:
        return {
            "index": self.index,
            "heading": self.heading,
            "action": self.action,
            "status": self.status,
            "reason": self.reason,
            "needs_semantic_check": self.needs_semantic_check,
            "matched_entry": self.matched_entry.to_dict()
            if self.matched_entry is not None
            else None,
            "closest_priors": [m.to_dict() for m in self.closest_priors],
        }


@dataclass(frozen=True)
class DedupReport:
    prior_entries_count: int
    total_candidates: int
    local_duplicates: int
    local_distinct: int
    needs_semantic_check: int
    reduction_pct: float
    decisions: tuple[CandidateDecision, ...]

    def semantic_candidates(self) -> list[dict[str, object]]:
        """Return compact payload containing only ambiguous candidates + top-K priors."""
        out: list[dict[str, object]] = []
        for dec in self.decisions:
            if not dec.needs_semantic_check:
                continue
            out.append(
                {
                    "index": dec.index,
                    "heading": dec.heading,
                    "action": dec.action,
                    "reason": dec.reason,
                    "closest_priors": [
                        {
                            "run": m.run,
                            "line": m.line,
                            "heading": m.heading,
                            "action": m.action,
                            "score": round(m.score, 4),
                        }
                        for m in dec.closest_priors
                    ],
                }
            )
        return out

    def to_dict(self) -> dict[str, object]:
        return {
            "prior_entries_count": self.prior_entries_count,
            "total_candidates": self.total_candidates,
            "local_duplicates": self.local_duplicates,
            "local_distinct": self.local_distinct,
            "needs_semantic_check": self.needs_semantic_check,
            "reduction_pct": round(self.reduction_pct, 2),
            "decisions": [d.to_dict() for d in self.decisions],
            "semantic_candidates": self.semantic_candidates(),
        }


def parse_research_log(text: str) -> list[LogEntry]:
    """Parse numbered ``### <N>.`` headings and Action lines from a research log."""
    entries: list[LogEntry] = []
    current_run = ""
    current_entry_id = ""
    pending: dict[str, object] | None = None

    def flush_pending() -> None:
        nonlocal pending
        if pending is None:
            return
        heading = str(pending["heading"])
        action = str(pending["action"])
        norm_h = normalize_text(heading)
        norm_a = normalize_text(action)
        h_toks = tokenize(heading)
        a_toks = tokenize(action)
        entries.append(
            LogEntry(
                index=len(entries),
                run=str(pending["run"]),
                entry_id=str(pending["entry_id"]),
                line=int(pending["line"]),
                heading=heading,
                action=action,
                norm_heading=norm_h,
                norm_action=norm_a,
                heading_tokens=h_toks,
                action_tokens=a_toks,
                combined_tokens=h_toks | a_toks,
            )
        )
        pending = None

    for line_no, raw_line in enumerate(text.splitlines(), 1):
        line = raw_line.strip()
        if not line:
            continue

        run_m = RUN_HEADING_RE.match(line)
        if run_m:
            flush_pending()
            current_run = run_m.group(1).strip()
            current_entry_id = ""
            continue

        id_m = ENTRY_ID_RE.search(line)
        if id_m and pending is None:
            current_entry_id = id_m.group(1).strip()
            continue

        item_m = ITEM_HEADING_RE.match(line)
        if item_m:
            flush_pending()
            pending = {
                "run": current_run,
                "entry_id": current_entry_id,
                "line": line_no,
                "heading": item_m.group(2).strip(),
                "action": "",
            }
            continue

        if ANY_H3_RE.match(line):
            # Non-numbered subheading (e.g. "### Orchestrator Handoff"): stop current item.
            flush_pending()
            continue

        if pending is not None and not pending["action"]:
            act_m = ACTION_LINE_RE.match(line)
            if act_m:
                pending["action"] = act_m.group(1).strip()

    flush_pending()
    return entries


def load_research_log(path: Path | str) -> list[LogEntry]:
    """Load and parse a research log file using UTF-8."""
    log_path = Path(path)
    return parse_research_log(log_path.read_text(encoding="utf-8"))


def parse_candidates(text: str, fmt: str = "auto") -> list[Candidate]:
    """Parse candidate entries from JSON, Markdown, or plain line-delimited text."""
    stripped = text.strip()
    if not stripped:
        return []

    resolved_fmt = fmt.lower()
    if resolved_fmt == "auto":
        if stripped[0] in "[{":
            resolved_fmt = "json"
        elif any(ITEM_HEADING_RE.match(ln.strip()) for ln in stripped.splitlines()):
            resolved_fmt = "markdown"
        else:
            resolved_fmt = "lines"

    if resolved_fmt == "json":
        payload = json.loads(stripped)
        if isinstance(payload, dict):
            payload = payload.get("candidates", [])
        if not isinstance(payload, list):
            raise ValueError("JSON candidates input must be a list or {'candidates': [...]}")
        candidates: list[Candidate] = []
        for idx, item in enumerate(payload):
            if isinstance(item, str):
                candidates.append(_candidate_from_line(idx, item))
            elif isinstance(item, dict):
                heading = str(item.get("heading") or item.get("title") or "").strip()
                action = str(item.get("action") or "").strip()
                candidates.append(Candidate(index=idx, heading=heading, action=action))
            else:
                raise ValueError(f"Unsupported candidate item at index {idx}: {type(item).__name__}")
        return candidates

    if resolved_fmt == "markdown":
        parsed = parse_research_log(stripped)
        return [
            Candidate(index=i, heading=entry.heading, action=entry.action)
            for i, entry in enumerate(parsed)
        ]

    if resolved_fmt == "lines":
        candidates = []
        for raw_line in stripped.splitlines():
            line = raw_line.strip()
            if not line:
                continue
            candidates.append(_candidate_from_line(len(candidates), line))
        return candidates

    raise ValueError(f"Unsupported candidates format: {fmt!r}")


def _candidate_from_line(index: int, line: str) -> Candidate:
    if "::" in line:
        heading, action = line.split("::", 1)
        return Candidate(index=index, heading=heading.strip(), action=action.strip())
    return Candidate(index=index, heading="", action=line.strip())


def _jaccard(a: frozenset[str], b: frozenset[str]) -> float:
    if not a or not b:
        return 0.0
    return len(a & b) / len(a | b)


class ResearchDedupIndex:
    """Deterministic IDF-weighted index over prior research log entries."""

    def __init__(
        self,
        entries: Sequence[LogEntry],
        *,
        top_k: int = DEFAULT_TOP_K,
        duplicate_threshold: float = DEFAULT_DUPLICATE_THRESHOLD,
        ambiguous_threshold: float = DEFAULT_AMBIGUOUS_THRESHOLD,
        min_overlap_tokens: int = DEFAULT_MIN_OVERLAP_TOKENS,
    ) -> None:
        if top_k < 1:
            raise ValueError("top_k must be >= 1")
        if not (0.0 < ambiguous_threshold <= duplicate_threshold <= 1.0):
            raise ValueError(
                "Thresholds must satisfy 0 < ambiguous_threshold <= duplicate_threshold <= 1"
            )
        if min_overlap_tokens < 1:
            raise ValueError("min_overlap_tokens must be >= 1")

        self.entries: tuple[LogEntry, ...] = tuple(entries)
        self.top_k = top_k
        self.duplicate_threshold = duplicate_threshold
        self.ambiguous_threshold = ambiguous_threshold
        self.min_overlap_tokens = min_overlap_tokens

        self._by_norm_action: dict[str, LogEntry] = {}
        self._by_norm_heading: dict[str, LogEntry] = {}
        doc_freq: Counter[str] = Counter()

        for entry in self.entries:
            if entry.norm_action and entry.norm_action not in self._by_norm_action:
                self._by_norm_action[entry.norm_action] = entry
            if entry.norm_heading and entry.norm_heading not in self._by_norm_heading:
                self._by_norm_heading[entry.norm_heading] = entry
            for tok in entry.combined_tokens:
                doc_freq[tok] += 1

        n_docs = len(self.entries)
        self._default_idf = math.log(n_docs + 1.0) + 1.0
        self._idf: dict[str, float] = {
            tok: math.log((n_docs + 1.0) / (count + 1.0)) + 1.0
            for tok, count in doc_freq.items()
        }

    def _weighted_jaccard(self, a: frozenset[str], b: frozenset[str]) -> float:
        if not a or not b:
            return 0.0
        shared = a & b
        if not shared:
            return 0.0
        idf = self._idf
        default_idf = self._default_idf
        inter_w = sum(idf.get(t, default_idf) for t in shared)
        union_w = sum(idf.get(t, default_idf) for t in (a | b))
        return inter_w / union_w if union_w > 0.0 else 0.0

    def _make_exact_match(self, entry: LogEntry, cand_tokens: frozenset[str]) -> PriorMatch:
        shared = tuple(sorted(cand_tokens & entry.combined_tokens))
        return PriorMatch(
            entry_index=entry.index,
            run=entry.run,
            line=entry.line,
            heading=entry.heading,
            action=entry.action,
            score=1.0,
            action_jaccard=1.0 if entry.norm_action else 0.0,
            heading_jaccard=1.0 if entry.norm_heading else 0.0,
            action_sequence_ratio=1.0 if entry.norm_action else 0.0,
            shared_tokens=shared,
        )

    def evaluate(self, candidate: Candidate) -> CandidateDecision:
        """Classify a single candidate deterministically without LLM calls."""
        norm_h = normalize_text(candidate.heading)
        norm_a = normalize_text(candidate.action)
        h_toks = tokenize(candidate.heading)
        a_toks = tokenize(candidate.action)
        c_toks = h_toks | a_toks

        if not norm_h and not norm_a:
            return CandidateDecision(
                index=candidate.index,
                heading=candidate.heading,
                action=candidate.action,
                status="ambiguous",
                reason="empty_candidate",
                needs_semantic_check=True,
                matched_entry=None,
                closest_priors=(),
            )

        if not self.entries:
            return CandidateDecision(
                index=candidate.index,
                heading=candidate.heading,
                action=candidate.action,
                status="distinct",
                reason="empty_log",
                needs_semantic_check=False,
                matched_entry=None,
                closest_priors=(),
            )

        # 1. Exact normalized action match.
        if norm_a and norm_a in self._by_norm_action:
            matched = self._make_exact_match(self._by_norm_action[norm_a], c_toks)
            return CandidateDecision(
                index=candidate.index,
                heading=candidate.heading,
                action=candidate.action,
                status="duplicate",
                reason="exact_action",
                needs_semantic_check=False,
                matched_entry=matched,
                closest_priors=(matched,),
            )

        # 2. Exact normalized heading match.
        if norm_h and norm_h in self._by_norm_heading:
            matched = self._make_exact_match(self._by_norm_heading[norm_h], c_toks)
            return CandidateDecision(
                index=candidate.index,
                heading=candidate.heading,
                action=candidate.action,
                status="duplicate",
                reason="exact_heading",
                needs_semantic_check=False,
                matched_entry=matched,
                closest_priors=(matched,),
            )

        # 3. Deterministic IDF-weighted similarity scan over prior entries.
        scored: list[PriorMatch] = []
        for entry in self.entries:
            action_wj = self._weighted_jaccard(a_toks, entry.action_tokens) if a_toks and entry.action_tokens else 0.0
            combined_wj = self._weighted_jaccard(c_toks, entry.combined_tokens)
            heading_wj = self._weighted_jaccard(h_toks, entry.heading_tokens) if h_toks and entry.heading_tokens else 0.0

            action_j = _jaccard(a_toks, entry.action_tokens) if a_toks and entry.action_tokens else 0.0
            heading_j = _jaccard(h_toks, entry.heading_tokens) if h_toks and entry.heading_tokens else 0.0

            if a_toks:
                primary = max(action_wj, combined_wj)
            else:
                primary = max(heading_wj, combined_wj)

            seq_ratio = 0.0
            if norm_a and entry.norm_action and (action_j >= 0.35 or primary >= self.ambiguous_threshold):
                seq_ratio = SequenceMatcher(None, norm_a, entry.norm_action).ratio()

            shared = tuple(sorted(c_toks & entry.combined_tokens))
            if primary > 0.0 or action_j > 0.0 or heading_j > 0.0:
                scored.append(
                    PriorMatch(
                        entry_index=entry.index,
                        run=entry.run,
                        line=entry.line,
                        heading=entry.heading,
                        action=entry.action,
                        score=primary,
                        action_jaccard=action_j,
                        heading_jaccard=heading_j,
                        action_sequence_ratio=seq_ratio,
                        shared_tokens=shared,
                    )
                )

        scored.sort(
            key=lambda m: (
                -m.score,
                -m.action_jaccard,
                -m.action_sequence_ratio,
                -m.heading_jaccard,
                m.entry_index,
            )
        )
        top_matches = tuple(scored[: self.top_k])
        if not top_matches:
            return CandidateDecision(
                index=candidate.index,
                heading=candidate.heading,
                action=candidate.action,
                status="distinct",
                reason="no_close_prior",
                needs_semantic_check=False,
                matched_entry=None,
                closest_priors=(),
            )

        best = top_matches[0]
        overlap_count = len(best.shared_tokens)
        is_high_overlap_dup = (
            best.score >= self.duplicate_threshold
            and overlap_count >= self.min_overlap_tokens
        ) or (
            best.action_sequence_ratio >= SEQUENCE_DUPLICATE_RATIO
            and best.action_jaccard >= SEQUENCE_DUPLICATE_MIN_JACCARD
            and overlap_count >= self.min_overlap_tokens
        )
        if is_high_overlap_dup:
            return CandidateDecision(
                index=candidate.index,
                heading=candidate.heading,
                action=candidate.action,
                status="duplicate",
                reason="high_overlap",
                needs_semantic_check=False,
                matched_entry=best,
                closest_priors=top_matches,
            )

        heading_ambig = max(self.ambiguous_threshold + 0.13, 0.35)
        is_ambiguous = (
            best.score >= self.ambiguous_threshold
            or best.action_jaccard >= self.ambiguous_threshold
            or best.heading_jaccard >= heading_ambig
        )
        if is_ambiguous:
            return CandidateDecision(
                index=candidate.index,
                heading=candidate.heading,
                action=candidate.action,
                status="ambiguous",
                reason="semantic_review_needed",
                needs_semantic_check=True,
                matched_entry=None,
                closest_priors=top_matches,
            )

        return CandidateDecision(
            index=candidate.index,
            heading=candidate.heading,
            action=candidate.action,
            status="distinct",
            reason="no_close_prior",
            needs_semantic_check=False,
            matched_entry=None,
            closest_priors=top_matches,
        )

    def prefilter(self, candidates: Iterable[Candidate]) -> DedupReport:
        """Evaluate a batch of candidates and return aggregate reduction metrics."""
        decisions = tuple(self.evaluate(cand) for cand in candidates)
        total = len(decisions)
        dups = sum(1 for d in decisions if d.status == "duplicate")
        distinct = sum(1 for d in decisions if d.status == "distinct")
        semantic = sum(1 for d in decisions if d.needs_semantic_check)
        reduction = ((total - semantic) / total * 100.0) if total else 0.0
        return DedupReport(
            prior_entries_count=len(self.entries),
            total_candidates=total,
            local_duplicates=dups,
            local_distinct=distinct,
            needs_semantic_check=semantic,
            reduction_pct=reduction,
            decisions=decisions,
        )


def prefilter_candidates(
    log_entries: Sequence[LogEntry],
    candidates: Iterable[Candidate],
    *,
    top_k: int = DEFAULT_TOP_K,
    duplicate_threshold: float = DEFAULT_DUPLICATE_THRESHOLD,
    ambiguous_threshold: float = DEFAULT_AMBIGUOUS_THRESHOLD,
    min_overlap_tokens: int = DEFAULT_MIN_OVERLAP_TOKENS,
) -> DedupReport:
    """Convenience wrapper building a ``ResearchDedupIndex`` and filtering candidates."""
    index = ResearchDedupIndex(
        log_entries,
        top_k=top_k,
        duplicate_threshold=duplicate_threshold,
        ambiguous_threshold=ambiguous_threshold,
        min_overlap_tokens=min_overlap_tokens,
    )
    return index.prefilter(candidates)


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
