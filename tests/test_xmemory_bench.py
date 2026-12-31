"""Determinism, metric and fidelity checks for the decision retrieval benchmark."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import re
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools import bench_xmemory_decisions as bench
finally:
    sys.path.pop(0)

DAEMON = ROOT / "rust/crates/fw-daemon/src"
TOPICS = 12


def quality(report):
    return [
        {name: (arm["decisions"], arm["by_kind"]) for name, arm in corpus["arms"].items()}
        for corpus in report["corpora"]
    ]


class XmemoryBench(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = bench.run([TOPICS])
        cls.arms = cls.report["corpora"][0]["arms"]

    def test_quality_and_size_repeat_for_a_seed(self):
        again = bench.run([TOPICS])
        self.assertEqual(quality(self.report), quality(again))
        self.assertEqual(
            {name: arm["index_bytes"] for name, arm in self.arms.items()},
            {name: arm["index_bytes"] for name, arm in again["corpora"][0]["arms"].items()},
        )
        self.assertNotEqual(bench.build_corpus(TOPICS), bench.build_corpus(TOPICS, seed=bench.SEED + 1))

    def test_corpus_labels_point_at_the_answer(self):
        corpus = bench.build_corpus(TOPICS)
        self.assertEqual({query.kind for query in corpus.queries}, set(bench.KINDS))
        by_chunk = {decision.chunk: decision for decision in corpus.decisions}
        newest = {decision.key: decision.chunk for decision in corpus.decisions}
        for query in corpus.queries:
            text = corpus.chunks[query.relevant].text
            if query.kind == "detail":
                self.assertIn(query.text.split()[0], text)
                continue
            self.assertRegex(text, r"^(Decision:|Agreed, go with)")
            self.assertEqual(newest[by_chunk[query.relevant].key], query.relevant)
            if query.kind == "rejected":
                self.assertNotIn(query.text.split()[2], text)

    def test_metrics(self):
        queries = [bench.Query("explicit", "q", relevant) for relevant in (1, 2, 3)]
        result = bench.score(list(zip(queries, ([1, 9], [9, 2], [9, 8]))))
        self.assertEqual(result, {"queries": 3, "recall_at_5": 0.6667, "mrr_at_5": 0.5})
        self.assertEqual(bench.percentile([4, 1, 3, 2], 0.50), 2)
        self.assertEqual(bench.percentile([4, 1, 3, 2], 0.95), 4)

    def test_report_covers_every_arm(self):
        self.assertEqual(set(self.arms), set(bench.ARMS))
        for arm in self.arms.values():
            self.assertGreater(arm["index_bytes"], 0)
            self.assertLessEqual(arm["latency_ms"]["p50"], arm["latency_ms"]["p95"])
            self.assertLessEqual(arm["decisions"]["mrr_at_5"], arm["decisions"]["recall_at_5"])

    def test_findings_the_verdict_rests_on(self):
        recall = {name: arm["decisions"]["recall_at_5"] for name, arm in self.arms.items()}
        self.assertGreater(recall["flat_records"], recall["flat_chunks"])
        self.assertGreater(recall["hierarchy"], recall["flat_chunks"])
        detail = {name: arm["by_kind"]["detail"]["recall_at_5"] for name, arm in self.arms.items()}
        self.assertEqual(detail["flat_chunks"], 1.0)
        # Decision-only indexes cannot answer questions about ordinary messages.
        self.assertEqual((detail["flat_records"], detail["hierarchy"]), (0.0, 0.0))

    def test_missed_extraction_lowers_decision_recall(self):
        partial = bench.run([TOPICS], extraction_recall=0.5)["corpora"][0]["arms"]
        for name in ("flat_records", "hierarchy"):
            self.assertLess(partial[name]["decisions"]["recall_at_5"],
                            self.arms[name]["decisions"]["recall_at_5"])
        self.assertEqual(partial["flat_chunks"]["decisions"], self.arms["flat_chunks"]["decisions"])

    def test_ranker_matches_the_daemon(self):
        """After tuning the daemon ranker, update RANK and rerun docs/XMEMORY_BENCHMARK.md."""
        source = (DAEMON / "thread_rank.rs").read_text(encoding="utf-8")
        for name, value in bench.RANK.items():
            found = re.search(rf"const {name}: \w+ = ([\d.]+);", source)
            self.assertIsNotNone(found, name)
            self.assertEqual(float(found[1]), value, name)
        fusion = (DAEMON / "dynamic_rag/retrieval.rs").read_text(encoding="utf-8")
        self.assertIn(f"const RRF_K: f64 = {bench.RRF_K};", fusion)
        thread_rag = (DAEMON / "thread_rag.rs").read_text(encoding="utf-8")
        words = set(re.findall(r'^    "([a-z]+)",$', thread_rag, re.M))
        self.assertFalse({w for w in bench.STOPWORDS if len(w) >= 3} - words)

    def test_cli(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "report.json"
            with redirect_stdout(io.StringIO()) as output:
                self.assertEqual(bench.main(["--topics", "3", "--json", str(path)]), 0)
            self.assertIn("| hierarchy |", output.getvalue())
            self.assertEqual(json.loads(path.read_text(encoding="utf-8"))["corpora"][0]["topics"], 3)
        for bad in (["--topics", "0"], ["--repeats", "0"], ["--extraction-recall", "1.5"]):
            with self.subTest(bad=bad), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                bench.main(bad)


if __name__ == "__main__":
    unittest.main()
