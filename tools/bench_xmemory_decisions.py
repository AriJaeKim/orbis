"""Compare flat chunk retrieval with topic/episode/decision retrieval on synthetic threads.

Run python -m tools.bench_xmemory_decisions [--json PATH]. Standard library only: no
network, no daemon, no user data. Corpora and quality metrics depend only on the seed.
Latency depends on the machine. See docs/XMEMORY_BENCHMARK.md for the findings.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import re
import stat
import sys
import tempfile
import time
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from pathlib import Path

TOP_K = 5
SEED = 34
# Recall@5 and MRR@5 cover the decision kinds. "detail" asks for an ordinary message.
KINDS = ("explicit", "terse", "revised", "rejected", "detail")

# Mirrors rust/crates/fw-daemon/src/thread_rank.rs. The unit test checks for drift.
RANK = {
    "BM25_K1": 1.2,
    "BM25_B": 0.75,
    "TITLE_MATCH_BOOST": 1.35,
    "EXACT_PHRASE_BONUS": 2.0,
    "MIN_TRIGRAM_OVERLAP_RATIO": 0.35,
    "TRIGRAM_BONUS_WEIGHT": 1.25,
    "MIN_MULTI_TERM_MATCHES": 2,
    "MIN_MULTI_TERM_COVERAGE_RATIO": 0.50,
    "MIN_LONG_QUERY_STRONG_MATCHES": 3,
    "MIN_BM25_RELEVANCE_SCORE": 0.25,
    "MIN_STRONG_BM25_SCORE": 1.50,
    "MIN_CORPUS_FOR_DF_FILTER": 5,
    "MAX_SINGLE_TERM_DOC_FREQ_RATIO": 0.60,
}
RRF_K = 60.0  # dynamic_rag/retrieval.rs
MAX_TRIGRAM_CHARS = 4096  # thread_rag.rs
# Hierarchy fan-out and the weight of parent scores. Fixed before measuring, not tuned.
TOP_TOPICS = 3
TOP_EPISODES = 6
PARENT_WEIGHT = 0.5

# The subset of thread_rag.rs RAG_QUERY_STOPWORDS that the synthetic text can contain.
STOPWORDS = frozenset(
    "about after again and are because before but did does for from had has have how into its "
    "let now our out over same should some still that the then there this was were what "
    "when where which while why will with would you".split()
)
TOKEN = re.compile(r"[\w-]+")

SUBSYSTEMS = (
    "token cache", "retry queue", "session store", "metrics exporter", "upload gateway",
    "search indexer", "billing ledger", "notification relay", "schema registry", "image resizer",
    "audit trail", "feature flags", "login service", "report builder", "webhook dispatcher",
    "config loader", "job scheduler", "mobile sync", "invoice parser", "chat bridge",
)
# aspect -> (opening question vocabulary, options)
ASPECTS = {
    "storage format": ("persist records on disk", ("sqlite", "parquet", "protobuf", "jsonlines")),
    "timeout policy": ("requests hang under load", ("fixed-deadline", "adaptive-budget", "hedging")),
    "rollout plan": ("ship this to customers safely", ("canary", "blue-green", "ring-deploy")),
    "locking strategy": ("two writers race each other", ("advisory-lock", "lease-token", "single-writer")),
    "eviction rule": ("memory keeps growing", ("least-recent", "ttl-expiry", "size-capped")),
    "error reporting": ("failures stay invisible", ("structured-logs", "sentry-events", "status-page")),
    "access control": ("restrict who can call it", ("role-scopes", "signed-urls", "mutual-tls")),
    "backup cadence": ("recover lost data", ("hourly-snapshot", "nightly-dump", "continuous-archive")),
}
REASONS = ("fewer moving parts", "easier rollback", "lower operating cost", "better test coverage")
CHATTER = (
    "I compared {a} and {b} for the {subsystem} and both look workable.",
    "The {aspect} question also touches the {other} so check that owner first.",
    "Benchmarks for {a} are noisy, rerunning them on the {subsystem} box.",
    "Pushed a draft branch, reviewers can comment on the {aspect} section.",
    "{b} worries me a little, the {subsystem} already has a similar dependency.",
    "Tests are green again, continuing with the remaining cleanup.",
)


@dataclass(frozen=True)
class Chunk:
    id: int
    title: str
    text: str
    topic: str
    episode: int


@dataclass(frozen=True)
class Decision:
    chunk: int
    key: tuple[str, str]  # (topic, aspect); a later decision with the same key supersedes


@dataclass(frozen=True)
class Query:
    kind: str
    text: str
    relevant: int


@dataclass
class Corpus:
    chunks: list[Chunk] = field(default_factory=list)
    decisions: list[Decision] = field(default_factory=list)
    queries: list[Query] = field(default_factory=list)


def tokenize(text: str) -> list[str]:
    """thread_rag.rs tokenization: compounds plus their parts of two or more bytes."""
    out = []
    for raw in TOKEN.findall(text.lower()):
        token = raw.strip("_-")
        if not token:
            continue
        out.append(token)
        if "_" in token or "-" in token:
            out.extend(part for part in re.split("[_-]", token) if len(part) >= 2)
    return out


def query_terms(text: str) -> list[str]:
    return list(dict.fromkeys(t for t in tokenize(text) if len(t) >= 3 and t not in STOPWORDS))


def trigrams(text: str) -> set[str]:
    grams = (text[i:i + 3] for i in range(min(len(text), MAX_TRIGRAM_CHARS) - 2))
    return {gram for gram in grams if not any(c.isspace() for c in gram)}


def build_corpus(topics: int, seed: int = SEED, episodes: int = 5, chatter: int = 6) -> Corpus:
    """One thread per topic. Topics reuse a small vocabulary, so distractors overlap."""
    rng = random.Random(f"{seed}/{topics}")
    corpus = Corpus()
    episode_id = 0

    def say(title: str, topic: str, text: str) -> int:
        corpus.chunks.append(Chunk(len(corpus.chunks), title, text, topic, episode_id))
        return len(corpus.chunks) - 1

    for number in range(topics):
        subsystem = SUBSYSTEMS[number % len(SUBSYSTEMS)]
        # Repeated subsystems belong to a different region, as in long-lived projects.
        region = f"region{number // len(SUBSYSTEMS) + 1}"
        topic = f"{subsystem} {region}"
        title = f"{topic} planning"
        chosen = rng.sample(sorted(ASPECTS), episodes - 1)
        revisited = chosen[0]
        for position, aspect in enumerate([*chosen, revisited]):
            episode_id += 1
            symptom, options = ASPECTS[aspect]
            reopened = position == episodes - 1
            opener = f"What should the {aspect} be for the {subsystem}? We need to {symptom}."
            if reopened:
                opener = f"Reopening the {aspect} for the {subsystem}, still {symptom}."
            say(title, topic, opener)
            first, second = rng.sample(options, 2)
            code = f"E{rng.randrange(10_000, 99_999)}"
            detail_at = rng.randrange(chatter)
            discussed: list[str] = []
            for turn in range(chatter):
                if turn == detail_at:
                    chunk = say(title, topic, f"Saw {code} from the {subsystem} at {rng.randrange(20, 900)} ms.")
                    if position == 1:
                        corpus.queries.append(Query("detail", f"{code} from the {subsystem}", chunk))
                    continue
                line = rng.choice(CHATTER).format(
                    a=first, b=second, subsystem=subsystem, aspect=aspect, other=rng.choice(SUBSYSTEMS))
                discussed.append(line)
                say(title, topic, line)
            terse = rng.random() < 0.5
            choice = rng.choice((first, second))
            text = (f"Agreed, go with {choice}." if terse else
                    f"Decision: {choice} as the {aspect} for the {subsystem}, {rng.choice(REASONS)}.")
            chunk = say(title, topic, text)
            corpus.decisions.append(Decision(chunk, (topic, aspect)))
            say(title, topic, "Thanks, updating the ticket and moving on.")
            if reopened:
                corpus.queries.append(Query("revised", f"current {aspect} for {topic}", chunk))
            elif aspect != revisited:
                kind = "terse" if terse else "explicit"
                corpus.queries.append(Query(kind, f"what did we decide about {aspect} for {topic}", chunk))
                # Only the discussion names the losing option, never the opener or the decision.
                rejected = second if choice == first else first
                if any(rejected in line for line in discussed):
                    corpus.queries.append(Query("rejected", f"why not {rejected} for {topic}", chunk))
    return corpus


class Bm25:
    """The thread_rank.rs score over prebuilt postings. Newer documents win ties."""

    def __init__(self, docs: list[tuple[int, str, str]]):
        self.ids = [doc for doc, _, _ in docs]
        self.lower = [text.lower() for _, _, text in docs]
        self.postings: dict[str, list[tuple[int, int, bool]]] = defaultdict(list)
        self.lengths = []
        for row, (_, title, text) in enumerate(docs):
            titled = Counter(tokenize(title))
            counts = titled + Counter(tokenize(text))
            self.lengths.append(max(1, sum(counts.values())))
            for term, tf in counts.items():
                self.postings[term].append((row, tf, term in titled))
        self.postings = dict(self.postings)
        self.average = sum(self.lengths) / max(1, len(self.lengths))

    def search(self, query: str, limit: int | None = None) -> list[tuple[int, float]]:
        terms = query_terms(query)
        total = len(self.ids)
        bm25: dict[int, float] = defaultdict(float)
        matched: Counter[int] = Counter()
        k1, b = RANK["BM25_K1"], RANK["BM25_B"]
        for term in terms:
            rows = self.postings.get(term, ())
            if (len(terms) == 1 and total >= RANK["MIN_CORPUS_FOR_DF_FILTER"]
                    and len(rows) / total > RANK["MAX_SINGLE_TERM_DOC_FREQ_RATIO"]):
                return []
            idf = math.log((total - len(rows) + 0.5) / (len(rows) + 0.5) + 1.0)
            for row, tf, in_title in rows:
                norm = tf + k1 * (1.0 - b + b * self.lengths[row] / self.average)
                bm25[row] += idf * tf * (k1 + 1.0) / norm * (RANK["TITLE_MATCH_BOOST"] if in_title else 1.0)
                matched[row] += 1
        grams = trigrams(" ".join(terms))
        phrase = query.strip().lower()
        hits = []
        for row, score in bm25.items():
            if len(terms) > 1:
                strong = (matched[row] >= RANK["MIN_LONG_QUERY_STRONG_MATCHES"]
                          and score >= RANK["MIN_STRONG_BM25_SCORE"])
                covered = matched[row] / len(terms) >= RANK["MIN_MULTI_TERM_COVERAGE_RATIO"]
                if matched[row] < RANK["MIN_MULTI_TERM_MATCHES"] or not (covered or strong):
                    continue
                if phrase in self.lower[row]:
                    score += RANK["EXACT_PHRASE_BONUS"]
            text = self.lower[row][:MAX_TRIGRAM_CHARS]
            ratio = sum(gram in text for gram in grams) / max(1, len(grams))
            if ratio >= RANK["MIN_TRIGRAM_OVERLAP_RATIO"]:
                score += ratio * RANK["TRIGRAM_BONUS_WEIGHT"]
            if score >= RANK["MIN_BM25_RELEVANCE_SCORE"]:
                hits.append((round(score, 3), row))
        hits.sort(key=lambda hit: (-hit[0], -hit[1]))
        return [(self.ids[row], score) for score, row in hits[:limit]]


def current_decisions(corpus: Corpus, extraction_recall: float, seed: int) -> list[Decision]:
    """Keep the newest decision per key among those a simulated extractor found."""
    rng = random.Random(f"extract/{seed}")
    found = [d for d in corpus.decisions if rng.random() < extraction_recall]
    return list({decision.key: decision for decision in found}.values())


class FlatChunks:
    """Today's shape: every message is one document titled by its thread."""

    def __init__(self, corpus: Corpus, _decisions: list[Decision]):
        self.index = Bm25([(c.id, c.title, c.text) for c in corpus.chunks])

    def search(self, query: str) -> list[int]:
        return [doc for doc, _ in self.index.search(query, TOP_K)]


class FlatRecords:
    """Control: one document per decision holding its episode text, and no hierarchy."""

    def __init__(self, corpus: Corpus, decisions: list[Decision]):
        texts: dict[int, list[str]] = defaultdict(list)
        for chunk in corpus.chunks:
            texts[chunk.episode].append(chunk.text)
        self.index = Bm25([
            (d.chunk, corpus.chunks[d.chunk].title, " ".join(texts[corpus.chunks[d.chunk].episode]))
            for d in decisions
        ])

    def search(self, query: str) -> list[int]:
        return [doc for doc, _ in self.index.search(query, TOP_K)]


def normalized(hits: list[tuple[int, float]]) -> dict[int, float]:
    best = hits[0][1] if hits else 1.0
    return {doc: score / best for doc, score in hits}


class Hierarchy:
    """xMemory-style top-down search: topics, then their episodes, then decisions."""

    def __init__(self, corpus: Corpus, decisions: list[Decision]):
        by_topic: dict[str, list[str]] = defaultdict(list)
        by_episode: dict[int, list[Chunk]] = defaultdict(list)
        for chunk in corpus.chunks:
            by_topic[chunk.topic].append(chunk.text)
            by_episode[chunk.episode].append(chunk)
        names = {name: number for number, name in enumerate(by_topic)}
        self.topics = Bm25([(names[name], name, " ".join(texts)) for name, texts in by_topic.items()])
        self.episodes = Bm25([
            (episode, chunks[0].title, " ".join(c.text for c in chunks))
            for episode, chunks in by_episode.items()
        ])
        self.episode_topic = {e: names[chunks[0].topic] for e, chunks in by_episode.items()}
        self.decisions = Bm25([
            (d.chunk, corpus.chunks[d.chunk].title, corpus.chunks[d.chunk].text) for d in decisions
        ])
        self.members: dict[int, list[int]] = defaultdict(list)
        for decision in decisions:
            self.members[corpus.chunks[decision.chunk].episode].append(decision.chunk)
        self.members = dict(self.members)

    def search(self, query: str) -> list[int]:
        topics = normalized(self.topics.search(query, TOP_TOPICS))
        ranked = [hit for hit in self.episodes.search(query) if self.episode_topic[hit[0]] in topics]
        episodes = normalized(ranked[:TOP_EPISODES])
        leaves = normalized(self.decisions.search(query))
        scored = []
        for episode, episode_score in episodes.items():
            parent = episode_score + PARENT_WEIGHT * topics[self.episode_topic[episode]]
            for chunk in self.members.get(episode, ()):
                scored.append((leaves.get(chunk, 0.0) + PARENT_WEIGHT * parent, chunk))
        scored.sort(key=lambda hit: (-hit[0], -hit[1]))
        return [chunk for _, chunk in scored[:TOP_K]]


class Fused:
    """Reciprocal-rank fusion of flat chunks and one decision arm."""

    def __init__(self, corpus: Corpus, decisions: list[Decision], arm):
        self.arms = (FlatChunks(corpus, decisions), arm(corpus, decisions))

    def search(self, query: str) -> list[int]:
        scores: dict[int, float] = defaultdict(float)
        for arm in self.arms:
            for rank, chunk in enumerate(arm.search(query), 1):
                scores[chunk] += 1.0 / (RRF_K + rank)
        return sorted(scores, key=lambda chunk: (-scores[chunk], -chunk))[:TOP_K]


ARMS = {
    "flat_chunks": FlatChunks,
    "flat_records": FlatRecords,
    "hierarchy": Hierarchy,
    "chunks+records": lambda corpus, decisions: Fused(corpus, decisions, FlatRecords),
    "chunks+hierarchy": lambda corpus, decisions: Fused(corpus, decisions, Hierarchy),
}


def deep_size(root: object) -> int:
    """Bytes reachable from an index, counting each object once."""
    seen: set[int] = set()
    stack, total = [root], 0
    while stack:
        item = stack.pop()
        if id(item) in seen:
            continue
        seen.add(id(item))
        total += sys.getsizeof(item)
        if isinstance(item, dict):
            stack.extend(item.keys())
            stack.extend(item.values())
        elif isinstance(item, (list, tuple, set, frozenset)):
            stack.extend(item)
        elif hasattr(item, "__dict__"):
            stack.extend(vars(item).values())
    return total


def percentile(values: list[float], quantile: float) -> float:
    """Nearest-rank percentile."""
    ordered = sorted(values)
    return ordered[max(0, math.ceil(quantile * len(ordered)) - 1)]


def score(results: list[tuple[Query, list[int]]]) -> dict[str, float]:
    ranks = [hits.index(q.relevant) + 1 if q.relevant in hits else 0 for q, hits in results]
    count = max(1, len(ranks))
    return {
        "queries": len(ranks),
        "recall_at_5": round(sum(rank > 0 for rank in ranks) / count, 4),
        "mrr_at_5": round(sum(1.0 / rank for rank in ranks if rank) / count, 4),
    }


def run_arm(name: str, corpus: Corpus, decisions: list[Decision], repeats: int) -> dict:
    engine = ARMS[name](corpus, decisions)
    results = [(query, engine.search(query.text)) for query in corpus.queries]  # also warms up
    timings = []
    for _ in range(repeats):
        for query in corpus.queries:
            started = time.perf_counter_ns()
            engine.search(query.text)
            timings.append((time.perf_counter_ns() - started) / 1e6)
    return {
        "decisions": score([row for row in results if row[0].kind != "detail"]),
        "by_kind": {kind: score([row for row in results if row[0].kind == kind]) for kind in KINDS},
        "latency_ms": {
            "p50": round(percentile(timings, 0.50), 4),
            "p95": round(percentile(timings, 0.95), 4),
        } if timings else None,
        "index_bytes": deep_size(engine),
    }


def run(sizes=(20, 60, 160), seed: int = SEED, repeats: int = 1, extraction_recall: float = 1.0) -> dict:
    report = {"seed": seed, "top_k": TOP_K, "extraction_recall": extraction_recall, "corpora": []}
    for topics in sizes:
        corpus = build_corpus(topics, seed)
        decisions = current_decisions(corpus, extraction_recall, seed)
        report["corpora"].append({
            "topics": topics,
            "chunks": len(corpus.chunks),
            "decision_records": len(decisions),
            "arms": {name: run_arm(name, corpus, decisions, repeats) for name in ARMS},
        })
    return report


def render(report: dict) -> str:
    lines = [f"seed={report['seed']} extraction_recall={report['extraction_recall']}"]
    for corpus in report["corpora"]:
        lines += ["", f"{corpus['topics']} topics, {corpus['chunks']} chunks, "
                      f"{corpus['decision_records']} decision records",
                  "| Arm | Recall@5 | MRR@5 | " + " | ".join(k.title() for k in KINDS)
                  + " | p50 ms | p95 ms | Index KiB |", "|---" * (len(KINDS) + 6) + "|"]
        for name, arm in corpus["arms"].items():
            kinds = [f"{arm['by_kind'][k]['recall_at_5']:.3f}" for k in KINDS]
            latency = arm["latency_ms"] or {"p50": math.nan, "p95": math.nan}
            cells = [name, f"{arm['decisions']['recall_at_5']:.3f}", f"{arm['decisions']['mrr_at_5']:.3f}",
                     *kinds, f"{latency['p50']:.3f}", f"{latency['p95']:.3f}", f"{arm['index_bytes'] / 1024:.0f}"]
            lines.append("| " + " | ".join(cells) + " |")
    return "\n".join(lines)


def _write_report_json(dest: Path, report: dict) -> None:
    reparse_bit = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    if dest.is_symlink() or getattr(dest, "is_junction", lambda: False)() or (
        os.path.lexists(dest) and bool(getattr(dest.lstat(), "st_file_attributes", 0) & reparse_bit)
    ):
        raise ValueError(f"refusing to write JSON report through link or junction: {dest}")
    raw_json = (json.dumps(report, indent=2, sort_keys=True) + "\n").encode("utf-8")
    dest.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".bench-xmem-", suffix=".json.tmp", dir=str(dest.parent))
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(raw_json)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_name, dest)
    except BaseException:
        Path(tmp_name).unlink(missing_ok=True)
        raise


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--topics", type=int, nargs="+", default=[20, 60, 160])
    parser.add_argument("--seed", type=int, default=SEED)
    parser.add_argument("--repeats", type=int, default=1, help="timed passes over the query set")
    parser.add_argument("--extraction-recall", type=float, default=1.0,
                        help="share of decisions the simulated extractor finds")
    parser.add_argument("--json", type=Path, help="also write the full report here")
    args = parser.parse_args(argv)
    if min(args.topics) < 1 or args.repeats < 1 or not 0.0 <= args.extraction_recall <= 1.0:
        parser.error("topics and repeats must be positive and extraction recall within 0..1")
    report = run(args.topics, args.seed, args.repeats, args.extraction_recall)
    print(render(report))
    if args.json:
        _write_report_json(args.json, report)
    return 0


if __name__ == "__main__":
    sys.exit(main())
