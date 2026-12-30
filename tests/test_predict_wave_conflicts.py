"""Exercise the wave preflight CLI against real commits and uncommitted plans."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "tools/predict_wave_conflicts.py"
MAP = "docs/ARCHITECTURE_MAP.md"
CLIENT = "desktop/src/generated/v1-client.ts"
SOURCE = "src/shared module.rs"
HUB = "rust/crates/fw-daemon/src/http/resource_lookup.rs"


class WavePreflightTests(unittest.TestCase):
    @classmethod
    def git(cls, *args):
        return subprocess.check_output(["git", *args], cwd=cls.repo, env=cls.env, timeout=15).decode().strip()

    @classmethod
    def commit(cls, name, files):
        if name != "base":
            cls.git("switch", "--quiet", "-c", name, "base")
        for path, content in files.items():
            target = cls.repo / path
            target.parent.mkdir(exist_ok=True, parents=True)
            target.write_text(content, encoding="utf-8")
        cls.git("add", ".")
        cls.git("commit", "--quiet", "-m", name)

    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.repo = Path(temp.name)
        cls.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        cls.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                       GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                       GIT_AUTHOR_EMAIL="fixture@example.com", GIT_COMMITTER_EMAIL="fixture@example.com")
        cls.git("init", "--quiet", "--initial-branch=base", "--template=")
        cls.commit("base", {SOURCE: "start\nmiddle\nend\n", MAP: "old", CLIENT: "old",
                            "before/existing.rs": "existing"})
        cls.commit("first", {SOURCE: "left\nmiddle\nend\n", MAP: "first"})
        cls.commit("last", {SOURCE: "start\nmiddle\nright\n"})
        cls.commit("second", {SOURCE: "right\nmiddle\nend\n", MAP: "second"})
        cls.commit("docs-a", {MAP: "A", CLIENT: "A"})
        cls.commit("docs-b", {MAP: "B", CLIENT: "B"})
        cls.commit("other", {"src/other.rs": "other"})
        cls.commit("addition", {"before/new.rs": "new"})
        cls.git("switch", "--quiet", "-c", "rename", "base")
        cls.git("mv", "before", "after")
        cls.git("commit", "--quiet", "-m", "move directory")

    def run_plan(self, *args, code=0, scopes=None):
        with tempfile.TemporaryDirectory() as folder:
            if scopes is not None:
                path = Path(folder) / "plan.json"
                path.write_text(json.dumps(scopes), encoding="utf-8-sig")
                args = (*args, "--scopes", str(path))
            proc = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", SCRIPT, "--base", "base", *args],
                                  capture_output=True, encoding="utf-8", cwd=self.repo, env=self.env, timeout=30)
        self.assertEqual(proc.returncode, code, (proc.stdout, proc.stderr))
        report = json.loads(proc.stdout)
        self.assertEqual(report["ready"], code == 0)
        if code == 2:
            self.assertTrue(report["error"])
        return report

    def test_disjoint_pair_preserves_checkout_index_and_objects(self):
        def snapshot():
            return (self.git("rev-parse", "HEAD"), self.git("status", "--porcelain"),
                    self.git("ls-files", "--stage"), self.git("count-objects", "-v"))

        before = snapshot()
        report = self.run_plan("first", "other")
        self.assertEqual(snapshot(), before)
        self.assertEqual(report["heads"]["first"], self.git("rev-parse", "first"))
        self.assertEqual(report["pairs"][0]["status"], "clean")
        self.assertEqual(report["pairs"][0]["merge_conflicts"], [])

    def test_compact_preserves_non_clean_records_and_counts_only_git_probes(self):
        for refs, code in [(("first", "second", "other"), 1), (("docs-a", "docs-b", "other"), 0)]:
            scopes = {"planned": ["new.rs"]}
            full = self.run_plan(*refs, scopes=scopes, code=code)
            compact = self.run_plan("--compact", *refs, scopes=scopes, code=code)
            self.assertEqual(compact, {
                "base": full["base"], "heads": full["heads"],
                "candidates": sorted([*refs, "planned"]), "total_pairs": 6,
                "probed_pairs": 3, "clean_count": 5, "ready": full["ready"],
                "pairs": [p for p in full["pairs"] if p["status"] != "clean"],
            })

    def test_compact_clean_plan_and_invalid_input(self):
        report = self.run_plan("--compact", scopes={"a": ["a"], "b": ["b"]})
        self.assertEqual(report["pairs"], [])
        self.assertEqual(report["clean_count"], 1)
        self.assertEqual(report["probed_pairs"], 0)
        self.assertIsNone(report["base"])
        self.assertEqual(report["heads"], {})
        self.assertEqual(self.run_plan("--compact", "first", code=2), self.run_plan("first", code=2))

    def test_all_pairs_and_all_conflicts_in_stable_order(self):
        refs = ["second", "other", "first"]
        report = self.run_plan(*refs, code=1)
        self.assertEqual(report, self.run_plan(*reversed(refs), code=1))
        pairs = report["pairs"]
        self.assertEqual([p["status"] for p in pairs], ["clean", "source_conflict", "clean"])
        self.assertEqual(pairs[1]["merge_conflicts"], [MAP, SOURCE])
        self.assertEqual(pairs[1]["generated_artifacts"], [MAP])
        self.assertEqual(pairs[1]["hard_source"], [SOURCE])

    def test_generated_conflicts_exempt_but_visible(self):
        pair = self.run_plan("docs-a", "docs-b")["pairs"][0]
        self.assertEqual(pair["status"], "generated_only")
        self.assertEqual(pair["merge_conflicts"], sorted([MAP, CLIENT]))
        self.assertEqual(pair["generated_artifacts"], sorted([MAP, CLIENT]))

    def test_only_exact_architecture_outputs_are_regenerable(self):
        root = "docs/fragments/architecture_map/"
        generated = [root + name for name in (
            "02-workspace.md", "03-http-api.md", "04-cli-mcp.md", "05-web-ui.md",
            "06-desktop-mobile.md", "07-rag-storage.md",
        )]
        authored = [root + name for name in (
            "01-topology.md", "08-test-suites.md", "09-continuous-updates.md",
            "README.md", "static/03-typed-v1-payloads.md", "static/07-rag-notes.md",
            "02-workspace.md.bak", "03-other.md",
        )]
        pair = self.run_plan(scopes={"a": generated, "b": generated})["pairs"][0]
        self.assertEqual(pair["status"], "generated_only")
        self.assertEqual(pair["generated_artifacts"], generated)
        pair = self.run_plan(scopes={"a": authored, "b": authored}, code=1)["pairs"][0]
        self.assertEqual(pair["hard_source"], sorted(authored))
        policy = json.loads(SCRIPT.with_name("conflict_policy.json").read_text(encoding="utf-8"))
        commands = policy["regenerators"]
        self.assertEqual([p for p in commands if p.startswith(root)], generated)
        self.assertEqual({commands[p] for p in [MAP, *generated]},
                         {"python -I -B -X utf8 tools/generate_architecture_map.py"})

    def test_clean_merge_still_blocks_overlapping_source_ownership(self):
        pair = self.run_plan("first", "last", code=1)["pairs"][0]
        self.assertEqual(pair["merge_conflicts"], [])
        self.assertEqual(pair["overlaps"], [SOURCE])
        self.assertEqual(pair["status"], "source_conflict")

    def test_directory_rename_conflict_without_shared_filenames(self):
        pair = self.run_plan("addition", "rename", code=1)["pairs"][0]
        self.assertEqual(pair["overlaps"], [])
        self.assertEqual(pair["merge_conflicts"], ["after/new.rs"])
        self.assertEqual(pair["hard_source"], ["after/new.rs"])

    def test_planned_paths_normalize_prefixes_and_hubs(self):
        plan = {"a": ["./rust/crates/fw-daemon/src/http/**", "SRC\\Shared", "web/assets/generated/**"],
                "b": [HUB, "src/shared/module.rs", "web/assets/generated/v1-routes.js"]}
        pair = self.run_plan(scopes=plan, code=1)["pairs"][0]
        self.assertIsNone(pair["merge_conflicts"])
        self.assertEqual(pair["implicit_hub_locks"], [HUB])
        self.assertEqual(pair["hard_source"], ["src/shared/module.rs"])
        self.assertEqual(pair["generated_artifacts"], ["web/assets/generated/v1-routes.js"])

    def test_similar_prefixes_do_not_extend_exemptions(self):
        path = "desktop/src/generated-manual/source.ts"
        plan = {"a": ["src/a", path], "b": ["src/ab", path]}
        self.assertEqual(self.run_plan(scopes=plan, code=1)["pairs"][0]["hard_source"], [path])

    def test_planned_scope_augments_branch_and_cannot_hide_touched_files(self):
        report = self.run_plan("first", "other", scopes={"first": [HUB], "pending": [HUB, SOURCE]}, code=1)
        pair = report["pairs"][1]
        self.assertEqual(pair["left"], "first")
        self.assertEqual(pair["right"], "pending")
        self.assertEqual(pair["overlaps"], sorted([HUB, SOURCE]))
        self.assertIsNone(pair["merge_conflicts"])

    def test_invalid_plan_or_probe_is_never_clean(self):
        for args in [("first",), ("first", "first"), ("first", "absent"), ("--base", "last", "first", "other")]:
            with self.subTest(args=args):
                self.run_plan(*args, code=2)
        for paths in [[], ["../docs"], ["/root"], ["C:\\src"], [None], "folder"]:
            with self.subTest(paths=paths):
                self.run_plan(scopes={"a": ["docs"], "b": paths}, code=2)


if __name__ == "__main__":
    unittest.main()
