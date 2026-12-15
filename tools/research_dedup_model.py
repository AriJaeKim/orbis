"""Text normalization, records and parsers for the research dedup pre-filter."""

from __future__ import annotations

import json
import re
import unicodedata
from dataclasses import dataclass
from pathlib import Path

from .research_dedup_watch import WatchDecision

DEFAULT_LOG_PATH = Path.home() / ".fleet-watch" / "online-research-log.md"
DEFAULT_TOP_K = 3
DEFAULT_DUPLICATE_THRESHOLD = 0.70
DEFAULT_AMBIGUOUS_THRESHOLD = 0.18
DEFAULT_MIN_OVERLAP_TOKENS = 5
SEQUENCE_DUPLICATE_RATIO = 0.86
SEQUENCE_DUPLICATE_MIN_JACCARD = 0.60
# Plain action overlap from which the character-level comparison is worth running.
SEQUENCE_RATIO_MIN_ACTION_JACCARD = 0.35
# A shared heading alone asks for review only when it clears the ambiguous threshold
# by this margin, and never below this floor.
HEADING_AMBIGUOUS_MARGIN = 0.13
HEADING_AMBIGUOUS_FLOOR = 0.35
STATUS_RECHECK = "recheck"
CANDIDATE_RELEASE_KEYS = ("release", "tag", "version")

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
    """
    a about after all also an and any are as at be been before both but by can do does each
    for from had has have if in into is it its no not of on one only or other out over per
    same should so than that the their them then this to under up use using via was were
    when where which while will with without
    """.split()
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
    release: str = ""  # Release or tag seen upstream now, when the caller knows it.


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
    status: str  # "duplicate" | "distinct" | "ambiguous" | "recheck"
    reason: str
    needs_semantic_check: bool
    matched_entry: PriorMatch | None
    closest_priors: tuple[PriorMatch, ...]
    watch: WatchDecision | None = None  # Set only when a watched repository is named.

    def to_dict(self) -> dict[str, object]:
        payload: dict[str, object] = {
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
        if self.watch is not None:
            payload["watch"] = self.watch.to_dict()
        return payload


@dataclass(frozen=True)
class DedupReport:
    prior_entries_count: int
    total_candidates: int
    local_duplicates: int
    local_distinct: int
    needs_semantic_check: int
    reduction_pct: float
    decisions: tuple[CandidateDecision, ...]
    watch_entries_count: int | None = None  # None when no watched repository is loaded.
    watch_rechecks: int = 0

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
        payload: dict[str, object] = {
            "prior_entries_count": self.prior_entries_count,
            "total_candidates": self.total_candidates,
            "local_duplicates": self.local_duplicates,
            "local_distinct": self.local_distinct,
            "needs_semantic_check": self.needs_semantic_check,
            "reduction_pct": round(self.reduction_pct, 2),
            "decisions": [d.to_dict() for d in self.decisions],
            "semantic_candidates": self.semantic_candidates(),
        }
        if self.watch_entries_count is not None:
            payload["watch_entries_count"] = self.watch_entries_count
            payload["watch_rechecks"] = self.watch_rechecks
        return payload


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
            if "candidates" not in payload:
                # Another shape would otherwise pass as an empty batch.
                raise ValueError("JSON candidates object must have a 'candidates' key")
            payload = payload["candidates"]
        if not isinstance(payload, list):
            raise ValueError("JSON candidates input must be a list or {'candidates': [...]}")
        candidates: list[Candidate] = []
        for idx, item in enumerate(payload):
            if isinstance(item, str):
                candidates.append(_candidate_from_line(idx, item))
            elif isinstance(item, dict):
                heading = str(item.get("heading") or item.get("title") or "").strip()
                action = str(item.get("action") or "").strip()
                release = next((str(item[k]).strip() for k in CANDIDATE_RELEASE_KEYS if item.get(k)), "")
                candidates.append(Candidate(index=idx, heading=heading, action=action, release=release))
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
