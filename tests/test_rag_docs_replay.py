"""Offline fixtures for the docs-only catalog replay."""

import hashlib
import sqlite3
import tempfile
import unittest
from pathlib import Path

from tools.rag_docs_replay import LABELS, replay


class DocsReplayTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.repo = Path(scratch.name)
        (self.repo / "docs").mkdir()
        self.index = self.repo / "docs.sqlite3"
        self.db = sqlite3.connect(self.index)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE roots(name TEXT PRIMARY KEY, root TEXT);
            CREATE TABLE files(root TEXT, file TEXT);
            CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT);
            CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path);
        """)
        self.db.execute("INSERT INTO roots VALUES ('renamed', ?)", (str(self.repo / "docs"),))

    def populate(self):
        for i, (query, target) in enumerate(LABELS, 1):
            self.db.execute("INSERT INTO files VALUES ('renamed', ?)", (target,))
            self.db.execute("INSERT INTO chunks VALUES (?, 'renamed', ?)", (i, target))
            self.db.execute("INSERT INTO chunks_fts(rowid, heading, body, path) VALUES (?, '', ?, ?)",
                            (i, query, target))

    def check_insufficient(self, matched):
        self.db.commit()
        result = replay(self.index, self.repo)
        self.assertEqual(result["status"], "insufficient coverage")
        self.assertEqual((result["matched"], result["expected"]), (matched, 18))
        self.assertTrue(result.keys().isdisjoint({"ranks", "mrr", "hits"}))

    def test_full_root_resolved_by_path_even_with_renamed_key(self):
        self.populate()
        self.db.commit()
        before = hashlib.sha256(self.index.read_bytes()).digest()
        for mode in ("baseline", "candidate"):
            result = replay(self.index, self.repo, mode)
            self.assertEqual(result["root"], "renamed")
            self.assertEqual(result["matched"], 18)
            self.assertEqual(result["hits"], 18)
            self.assertEqual(result["mode"], mode)
        self.assertEqual(hashlib.sha256(self.index.read_bytes()).digest(), before)

    def test_empty_root(self):
        self.check_insufficient(0)

    def test_wrong_repo_with_all_files(self):
        self.populate()
        self.db.execute("UPDATE roots SET root=?", (str(self.repo / "other" / "docs"),))
        self.check_insufficient(0)

    def test_partial_fts_despite_complete_file_list(self):
        self.populate()
        self.db.execute("DELETE FROM chunks_fts WHERE rowid=1")
        self.check_insufficient(17)

    def test_ambiguous_root(self):
        self.populate()
        self.db.execute("INSERT INTO roots SELECT 'docs', root FROM roots")
        self.check_insufficient(0)
