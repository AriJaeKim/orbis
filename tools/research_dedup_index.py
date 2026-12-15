"""Deterministic IDF-weighted scoring index for the research dedup pre-filter."""

from __future__ import annotations

import math
from collections import Counter
from difflib import SequenceMatcher
from dataclasses import replace
from typing import Iterable, Sequence

from .research_dedup_model import (
    DEFAULT_AMBIGUOUS_THRESHOLD,
    DEFAULT_DUPLICATE_THRESHOLD,
    DEFAULT_MIN_OVERLAP_TOKENS,
    DEFAULT_TOP_K,
    HEADING_AMBIGUOUS_FLOOR,
    HEADING_AMBIGUOUS_MARGIN,
    SEQUENCE_DUPLICATE_MIN_JACCARD,
    SEQUENCE_DUPLICATE_RATIO,
    SEQUENCE_RATIO_MIN_ACTION_JACCARD,
    STATUS_RECHECK,
    Candidate,
    CandidateDecision,
    DedupReport,
    LogEntry,
    PriorMatch,
    normalize_text,
    tokenize,
)
from .research_dedup_watch import Watchlist

# Verdicts that would stop a candidate from being looked at again as new work.
SETTLED_STATUSES = frozenset({"duplicate", "ambiguous"})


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
        watchlist: Watchlist | None = None,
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
        # An empty watchlist behaves exactly like no watchlist.
        self.watchlist = watchlist if watchlist is not None and len(watchlist) else None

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
        decision = self._classify(candidate)
        if self.watchlist is None:
            return decision
        watch = self.watchlist.decide(
            candidate.heading, candidate.action, observed_release=candidate.release
        )
        if watch is None:
            return decision
        if watch.recheck and decision.status in SETTLED_STATUSES:
            # A watched repository that is due is never settled by an earlier entry.
            return replace(
                decision,
                status=STATUS_RECHECK,
                reason=watch.reason,
                needs_semantic_check=False,
                watch=watch,
            )
        return replace(decision, watch=watch)

    def _classify(self, candidate: Candidate) -> CandidateDecision:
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
            worth_comparing = (
                action_j >= SEQUENCE_RATIO_MIN_ACTION_JACCARD or primary >= self.ambiguous_threshold
            )
            if norm_a and entry.norm_action and worth_comparing:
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

        heading_ambig = max(
            self.ambiguous_threshold + HEADING_AMBIGUOUS_MARGIN, HEADING_AMBIGUOUS_FLOOR
        )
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
            watch_entries_count=len(self.watchlist) if self.watchlist is not None else None,
            watch_rechecks=sum(1 for d in decisions if d.status == STATUS_RECHECK),
        )


def prefilter_candidates(
    log_entries: Sequence[LogEntry],
    candidates: Iterable[Candidate],
    *,
    top_k: int = DEFAULT_TOP_K,
    duplicate_threshold: float = DEFAULT_DUPLICATE_THRESHOLD,
    ambiguous_threshold: float = DEFAULT_AMBIGUOUS_THRESHOLD,
    min_overlap_tokens: int = DEFAULT_MIN_OVERLAP_TOKENS,
    watchlist: Watchlist | None = None,
) -> DedupReport:
    """Convenience wrapper building a ``ResearchDedupIndex`` and filtering candidates."""
    index = ResearchDedupIndex(
        log_entries,
        top_k=top_k,
        duplicate_threshold=duplicate_threshold,
        ambiguous_threshold=ambiguous_threshold,
        min_overlap_tokens=min_overlap_tokens,
        watchlist=watchlist,
    )
    return index.prefilter(candidates)
