import hashlib
import subprocess
import unittest

from file_size_support import ROOT, POLICY_DATA, graph, blobs
from file_size import yaml_subset
from file_size.constants import BOOTSTRAP_PRE_GATE_SHA, EXPECTED_SEED
from file_size.git_io import Tree, count, decode, canonical
from file_size.globs import matches
from file_size.reachability import Graph
from file_size.state import Snapshot


class Inputs(unittest.TestCase):
    def test_repository_snapshot_walk(self):
        snapshot = Snapshot.read(Tree("HEAD"), POLICY_DATA)
        self.assertEqual(snapshot.caps["web/index.html"], 500)
        self.assertEqual(snapshot.lines.keys(), snapshot.caps.keys())

    def test_real_seed_and_yaml(self):
        # General CI checks out one commit. The gate always fetches the full history.
        if subprocess.check_output(["git", "rev-parse", "--is-shallow-repository"]).strip() == b"true":
            self.skipTest("bootstrap history requires the full-depth gate checkout")
        tree = Tree(BOOTSTRAP_PRE_GATE_SHA)
        seed = Snapshot.read(tree, POLICY_DATA, seed=True)
        self.assertEqual(len(seed.files), EXPECTED_SEED)
        expected = "39bf8e4359c4381fe1760aa2b81e8bccdaeea8dd7f5a819343fd79236bf859aa"
        seeded = canonical(dict(files=seed.files, retired_lineages={}))
        self.assertEqual(hashlib.sha256(seeded).hexdigest(), expected)
        self.assertEqual(seed.caps["rust/crates/fw-meters/src/compact_tests.rs"], 1000)
        self.assertEqual(seed.caps["rust/crates/fw-daemon/src/regression.rs"], 800)
        for p in POLICY_DATA["production_overrides"]:
            self.assertEqual(seed.caps[p], 500)
        for name in ["release", "preview-builds"]:
            doc = yaml_subset.loads(decode(tree.blobs[f".github/workflows/{name}.yml"]))
            steps = [s.get("run", "") for j in doc["jobs"].values() for s in j["steps"]]
            self.assertTrue(any("python3 -I -B -X utf8 -c '\n" in s for s in steps))
        self.assertEqual(seed.caps["web/index.html"], 500)

    def test_workflow_priority_and_syntax(self):
        gate = ROOT / ".github/workflows/file-size-gate.yml"
        data = yaml_subset.loads(gate.read_text(encoding="utf-8"))
        self.assertEqual(data["on"]["pull_request"]["branches"], ["dev", "main"])
        self.assertEqual(data["permissions"], {"contents": "read"})
        steps = data["jobs"]["file-size-gate"]["steps"]
        options = steps[0]["with"]
        self.assertEqual(options["fetch-depth"], "0")
        self.assertEqual(options["persist-credentials"], "false")
        body = steps[-1]["run"]
        positions = [body.index(marker) for marker in [
            "Base branch advanced", "git rev-parse HEAD^2", "--release-mode", "--self-check", "--base-sha"]]
        self.assertEqual(positions, sorted(positions))
        self.assertIn(BOOTSTRAP_PRE_GATE_SHA, body)
        self.assertIn("git merge-base --is-ancestor", body)
        self.assertIn("--main-ref origin/main", body)
        audit = yaml_subset.loads(gate.with_name("file-size-audit.yml").read_text(encoding="utf-8"))
        self.assertEqual(audit["on"]["push"]["branches"], ["dev"])
        self.assertEqual(list(audit["jobs"]), ["file-size-audit"])

    def test_modes(self):
        for mode in ("120000", "160000"):
            tree = blobs({})
            tree.entries["link"] = mode, "bad"
            with self.assertRaisesRegex(ValueError, mode):
                Graph(tree, POLICY_DATA)
            self.assertFalse(Graph(tree, dict(POLICY_DATA, symlink_allowlist=["link"])).walk().caps)

    def test_encoding(self):
        for sample, expected in [(b"", 0), (b"\n\n", 2), (b"x", 1), (b"x\r\n", 1),
                                 (b"\xef\xbb\xbf", 0), (b"a\nb", 2)]:
            self.assertEqual(count(decode(sample)), expected)
        for bad in (b"\xff", b"hi\rthere"):
            with self.assertRaises(ValueError):
                graph({"tests/a.py": bad})

    def test_globs(self):
        for name, pattern in [
            ("desktop/package.json", "*.json"), ("desktop/src/App.test.tsx", "*.test.*"),
            ("nested/.gitignore", ".gitignore"), ("android/src/cuw/X.java", "android/**/src/**/*.java"),
            ("android/a/b/src/X.java", "android/**/src/**/*.java"),
        ]:
            self.assertTrue(matches(name, pattern))
        self.assertFalse(matches("a/docs/guide.html", "docs/*.html"))
        self.assertFalse(matches("docs/a/guide.html", "docs/*.html"))

    def test_yaml_subset(self):
        result = yaml_subset.loads(
            "items:\n  - key: 'v # val' # comment\n    tags: [a, b]\n"
            "    opts: {a: b}\n    ref: $" + "{{ github.workspace }}\n"
            "    lines: |-\n      **bold**\n      # raw\n"
        )["items"][0]
        self.assertEqual(result, dict(key="v # val", tags=["a", "b"], opts={"a": "b"},
                                      ref="$" + "{{ github.workspace }}", lines="**bold**\n# raw"))
        self.assertEqual(yaml_subset.loads("a: |+\n  b\n\n")["a"], "b\n\n")
        for text in ["a: &x val", "b: *x", "<<: value", "c: >-", "d: >", "a: [{x: y}]",
                     "a: [a, [b]]", "a: yes\na: no", "a: {<<: x}"]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                yaml_subset.loads(text)

    def test_android_and_unknown(self):
        for p in ["android/res/raw-night/page_bubbles.txt", "android/res/raw/page_bubbles.java",
                  "android/res/raw/foo.json", "tests/fixtures/unknown.abc", "tests/foo.blah"]:
            with self.assertRaises(ValueError):
                graph({p: ""})
        raw = "android/tests/res/raw-v21/test.js"
        src = "android/src/tests/App.java"
        self.assertEqual(graph({src: "", raw: ""}).caps, {src: 800, raw: 500})

    def test_ios_dynamic_sources(self):
        project = POLICY_DATA["ios_project"]
        root = "ios/FleetWatchApp/"
        files = {project: "targets:\n  app:\n    type: application\n    sources: [Other, Assets.xcassets]\n"
                          "  checks:\n    type: bundle.unit-test\n    sources: [tests]\n"}
        files.update({root + p: "" for p in ["Assets.xcassets/X/Contents.json",
                      "Assets.xcassets/AppIcon-1024.png", "Other/tests/A.swift", "tests/T.swift"]})
        self.assertEqual(graph(files).caps, {project: 600, root + "Other/tests/A.swift": 800,
                                            root + "tests/T.swift": 1000})

    def test_test_and_fixture_tiers(self):
        g = graph({"tests/fixtures/a.py": "", "docs/file.html": "", "lib/x.spec.ts": "",
                   "x.d.ts": "", "src/test/a.rs": "", "a/__tests__/b.js": ""})
        self.assertEqual(set(g.caps.values()), {1000})
        self.assertEqual(len(g.caps), 4)
