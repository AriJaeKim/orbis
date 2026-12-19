"""Read-only docs FTS replay. Run python -m tools.rag_docs_replay INDEX --repo REPO."""

import argparse
import json
import sqlite3
from contextlib import closing
from pathlib import Path

# Frozen catalog queries from the 2026-12-12 docs replay.
LABELS = (
    ("which provider handles a request", "DISPATCH_ROUTER.md"),
    ("audit prior dispatch decisions", "DISPATCH_LEDGER.md"),
    ("pause work when over budget", "PACING_POLICY.md"),
    ("automatically clear context after compaction", "HOOKS_AUTOCLEAR.md"),
    ("register collaboration server", "COLLAB_MCP_REGISTER.md"),
    ("recover uncertain message delivery", "COLLAB_UNCERTAIN_DELIVERY.md"),
    ("check installed provider source", "PROVIDER_SOURCE_CHECK.md"),
    ("train coach with verified lessons", "COACH_LESSONS.md"),
    ("measure savings for cached input", "MCP_SAVED_INPUT_EVIDENCE.md"),
    ("queue delivery receipt", "QUEUE_DELIVERY_EVIDENCE.md"),
    ("forecast cost before waking", "PREWAKE_COST.md"),
    ("run work on colab", "COLAB_OFFLOAD.md"),
    ("select a local model", "LOCAL_SELECTION.md"),
    ("clean up git worktrees", "WORKTREE_HYGIENE.md"),
    ("search code symbols", "SYMBOL_INDEX.md"),
    ("phone meter transport", "PHONE_METER_TRANSPORT.md"),
    ("collect a review packet", "REVIEW_PACKET.md"),
    ("first install choices", "FIRST_INSTALL_CHOICE.md"),
)
STOP = frozenset("a an the on for up with to when which after before".split())


def replay(index: Path, repo: Path, mode: str = "baseline") -> dict:
    """Check coverage and score on one snapshot, independent of native hybrid eval."""
    docs = (repo / "docs").resolve()
    targets = {target for _, target in LABELS}
    with closing(sqlite3.connect(index.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        roots = [
            name for name, path in db.execute("SELECT name, root FROM roots")
            if Path(path).is_absolute() and Path(path).resolve() == docs
        ]
        root = roots[0] if len(roots) == 1 else None
        # File metadata can survive a partial rebuild. Require searchable rows too.
        covered = {
            target for target in targets
            if root is not None and db.execute(
                """SELECT 1 FROM files f
                   JOIN chunks c ON c.root=f.root AND c.file=f.file
                   JOIN chunks_fts ON chunks_fts.rowid=c.id
                   WHERE f.root=? AND f.file=? LIMIT 1""",
                (root, target),
            ).fetchone()
        }
        report = dict(docs=str(docs), root=root, matching_roots=len(roots),
                      matched=len(covered), expected=len(targets), missing=sorted(targets - covered))
        if not targets or covered != targets:
            return dict(report, status="insufficient coverage")

        # Candidate weights mirror rag_chunks_rank.rs.
        weight = " AND chunks_fts.rank MATCH 'bm25(4.0, 1.0, 3.0)'" if mode == "candidate" else ""
        sql = f"""SELECT c.file FROM chunks_fts JOIN chunks c ON c.id=chunks_fts.rowid
                  WHERE chunks_fts MATCH ? AND c.root=?{weight}
                  ORDER BY chunks_fts.rank LIMIT 5"""
        ranks = []
        for query, target in LABELS:
            expr = " OR ".join(f'"{term}"' for term in query.split() if term not in STOP)
            hits = [row[0] for row in db.execute(sql, (expr, root))]
            ranks.append(hits.index(target) + 1 if target in hits else 0)
        return dict(report, status="ok", mode=mode, ranks=ranks,
                    hits=sum(bool(rank) for rank in ranks),
                    mrr=round(sum(1 / rank for rank in ranks if rank) / len(ranks), 4))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("index", type=Path)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--mode", choices=("baseline", "candidate"), default="baseline")
    args = parser.parse_args()
    report = replay(args.index, args.repo, args.mode)
    print(json.dumps(report))
    return 0 if report["status"] == "ok" else 1


if __name__ == "__main__":
    raise SystemExit(main())
