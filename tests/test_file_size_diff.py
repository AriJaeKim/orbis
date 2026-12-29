import contextlib
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from file_size_support import CEILING, POLICY_DATA, NOW, ROOT, grant, snapshot
from file_size import diff_check
from file_size.constants import BASELINE, WAIVERS, POLICY
from file_size.git_io import git, Tree, canonical
from file_size.state import Snapshot, verify
from file_size.release_check import release


class AntiCramming(unittest.TestCase):
    def test_validated_literals(self):
        for data in ["data:image/png;base64," + "YWJj" * 100,
                     '<path d="M' + "1 2 L" * 100 + '"/>', "https://example.org/" + "x" * 300]:
            self.assertLess(len(diff_check.measured(data)), 30)
        for code in ["data:image/png;base64," + "x" * 301, '<path d="' + "q" * 300 + '"/>',
                     'a = "' + "x" * 300 + '"']:
            self.assertGreater(len(diff_check.measured(code)), 200)

    def test_nonblank_average_and_characters(self):
        diff_check.enforce("x", ["é" * 200] * 9)
        diff_check.enforce("x", ["é" * 90] * 10)
        with self.assertRaisesRegex(ValueError, "average"):
            diff_check.enforce("x", ["x" * 91] * 10 + ["  "] * 500)
        with self.assertRaisesRegex(ValueError, "chars"):
            diff_check.enforce("x", ["x" * 201])

    def test_pairing(self):
        old = "a" * 250
        self.assertEqual(list(diff_check.unpaired([old], [old[:-1] + "b"])), [])
        self.assertEqual(list(diff_check.unpaired([old], [old, old])), [old])
        for new in ["b" * 250, old + "x"]:
            self.assertEqual(list(diff_check.unpaired([old], [new])), [new])
        for before, after in [([old] * 201, [old]), (["x" * 3000], ["x" * 2999])]:
            self.assertEqual(list(diff_check.unpaired(before, after)), [])


class ObjectChecks(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.enterContext(contextlib.chdir(temp.name))
        git("init", "--quiet")
        Path("tools").mkdir()
        Path(POLICY).write_bytes(canonical(POLICY_DATA))
        Path(BASELINE).write_bytes(canonical(dict(files={}, retired_lineages={})))
        Path(WAIVERS).write_bytes(canonical(dict(active={}, history={})))

    def tree_oid(self, files):
        for name, data in files.items():
            target = Path(name)
            target.parent.mkdir(exist_ok=True, parents=True)
            target.write_text(data, encoding="utf8", newline="\n")
        git("-c", "core.autocrlf=false", "add", "-A")
        return git("write-tree").decode().strip()

    def tree(self, files):
        return Snapshot.read(Tree(self.tree_oid(files)), POLICY_DATA)

    def test_crlf_edit(self):
        old = self.tree({"a.js": "old\r\n"})
        verify(old, self.tree({"a.js": "new\r\n"}), NOW)
        with self.assertRaisesRegex(ValueError, "chars"):
            verify(old, self.tree({"a.js": "x" * (diff_check.MAX_LINE + 1) + "\r\n"}), NOW)
        with self.assertRaisesRegex(ValueError, "bare carriage return"):
            self.tree({"a.js": "bad\rline\r\n"})

    def test_uncommitted_tree_and_legacy_edit(self):
        old = self.tree({"a.js": "x" * 230})
        new = self.tree({"a.js": "x" * 229})
        verify(old, new, NOW)
        with self.assertRaisesRegex(ValueError, "chars"):
            verify(new, self.tree({"a.js": "x" * 230}), NOW)

    def test_excluded_to_capped_renamed(self):
        old = self.tree({"docs/a.html": "x" * 220})
        Path("docs/a.html").rename("a.html")
        new = self.tree({})
        self.assertEqual(new.tree.renames_from(old.tree), {"a.html": "docs/a.html"})
        with self.assertRaisesRegex(ValueError, "chars"):
            verify(old, new, NOW)
        with self.assertRaisesRegex(ValueError, "excluded"):
            verify(new, old, NOW)

    def test_excluded_to_capped_untouched_and_modified(self):
        old = self.tree({"docs/a.html": "x" * 220 + "\n"})
        for suffix in ["", "short\n"]:
            new = self.tree({"a.rs": 'include_str!("docs/a.html");',
                             "docs/a.html": "x" * 220 + "\n" + suffix})
            with self.assertRaisesRegex(ValueError, "chars"):
                verify(old, new, NOW)

    def test_rename_cannot_replace_retired_waiver_history(self):
        def metadata(path):
            baseline = dict(files=snapshot(name=path).files, retired_lineages={"b.py": "b.py"})
            journal = dict(active={}, history={path: [grant()]})
            if path != "b.py":
                journal["history"]["b.py"] = [grant(allowance=10)]
            return {BASELINE: canonical(baseline).decode(), WAIVERS: canonical(journal).decode()}

        base = self.tree({"a.py": "pass\n" * CEILING, **metadata("a.py")})
        Path("a.py").rename("b.py")
        candidate = self.tree(metadata("b.py"))
        self.assertEqual(candidate.tree.renames_from(base.tree), {"b.py": "a.py"})
        with self.assertRaisesRegex(ValueError, "destination.*history"):
            verify(base, candidate, NOW)

    def test_retired_owner_is_required_only_for_colliding_tombstones(self):
        baseline = dict(files={}, retired_lineages={"B": "a.py", "A": "a.py"})
        for owner in (None, {"a.py": "unrelated"}, {"a.py": "B", "x.py": "A"}):
            if owner:
                baseline["retired_owners"] = owner
            with self.subTest(owner=owner), self.assertRaisesRegex(ValueError, "retired owner"):
                self.tree({BASELINE: canonical(baseline).decode()})
        baseline["retired_owners"] = {"a.py": "B"}
        main = self.tree({BASELINE: canonical(baseline).decode(),
                          WAIVERS: canonical(dict(active={}, history={"a.py": [grant()]})).decode()})
        self.assertEqual(main.retired_paths(), {"B": "a.py"})

    def test_import_journal_renamed_after_retirement_on_main(self):
        baseline = dict(files={}, retired_lineages={"original.py": "a.py"})
        base = self.tree({"a.py": "pass\n", BASELINE: canonical(baseline).decode()})

        def journal(name):
            return {WAIVERS: canonical(dict(active={}, history={name: [grant()]})).decode()}

        dev = self.tree(journal("a.py"))
        Path("a.py").rename("b.py")
        main = self.tree(journal("b.py"))
        self.assertEqual(base.tree.renames_from(main.tree), {"a.py": "b.py"})
        verify(base, dev, NOW, main=main)
        release(dev, main, dev, NOW)
        unrelated = self.tree({"b.py": "print('other')\n"})
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=unrelated)
        main.retired = {"other.py": "a.py"}
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=main)

    def test_rename_cannot_import_another_retired_lineages_journal(self):
        def metadata(retired, history):
            return {BASELINE: canonical(dict(files={}, retired_lineages=retired)).decode(),
                    WAIVERS: canonical(dict(active={}, history=history)).decode()}

        main = self.tree({"a.py": "pass\n", **metadata({"A": "a.py", "B": "gone.py"},
                                                      {"a.py": [grant()]})})
        Path("a.py").rename("b.py")
        retired = {"A": "other.py", "B": "b.py"}
        base = self.tree(metadata(retired, {}))
        dev = self.tree(metadata(retired, {"b.py": [grant()]}))
        self.assertEqual(base.tree.renames_from(main.tree), {"b.py": "a.py"})
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=main)

    def test_import_journal_after_both_branches_rename_retired_file(self):
        baseline = dict(files={}, retired_lineages={"a.py": "a.py"})

        def journal(name, events):
            return {WAIVERS: canonical(dict(active={}, history={name: events})).decode()}

        events = [grant(), grant(kind="renew")]
        base = self.tree({"dev.py": "pass\n", BASELINE: canonical(baseline).decode(),
                          **journal("dev.py", events[:1])})
        dev = self.tree(journal("dev.py", events))
        Path("dev.py").rename("main.py")
        main = self.tree(journal("main.py", events))
        self.assertEqual(base.tree.renames_from(main.tree), {"dev.py": "main.py"})
        verify(base, dev, NOW, main=main)
        release(dev, main, dev, NOW)
        unrelated = self.tree({"main.py": "print('other')\n"})
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=unrelated)
        main.retired = {"other.py": "a.py"}
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=main)
        base.retired["shared.py"] = dev.retired["shared.py"] = "gone.py"
        main.retired["shared.py"] = "gone.py"
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=main)

    def test_dual_rename_reuses_retired_path_and_checks_identity(self):
        def metadata(identity, name, events):
            retired = {identity: "old.py", "shared.py": "shared.py"}
            history = {name: events, "shared.py": [grant(allowance=10)]}
            return {BASELINE: canonical(dict(files={}, retired_lineages=retired)).decode(),
                    WAIVERS: canonical(dict(active={}, history=history)).decode()}

        events = [grant(), grant(kind="renew")]
        main = self.tree({"main.py": "pass\n", "shared.py": "x = 1\n",
                          **metadata("original.py", "main.py", events)})
        mismatch = self.tree(metadata("different.py", "main.py", events))
        Path("main.py").rename("dev.py")
        base = self.tree({"old.py": "print('new')\n", **metadata("original.py", "dev.py", events[:1])})
        dev = self.tree(metadata("original.py", "dev.py", events))
        self.assertEqual(base.tree.renames_from(main.tree), {"dev.py": "main.py"})
        verify(base, dev, NOW, main=main)
        release(dev, main, dev, NOW)
        with self.assertRaisesRegex(ValueError, "invalid retired history"):
            verify(base, dev, NOW, main=mismatch)

    def test_dual_parent_renamed_main_cramming(self):
        lines = "short\n" * 100
        main = self.tree({"docs/a.html": lines + "x" * 220})
        Path("docs/a.html").rename("a.html")
        dev = self.tree({"a.html": lines})
        merge = self.tree({"a.html": lines + "x" * 220})
        with self.assertRaisesRegex(ValueError, "chars"):
            release(dev, main, merge, NOW)

    def test_promotion_of_untouched_test(self):
        old = self.tree({"tests/x.js": "x\n" * 501})
        new = self.tree({"a.js": 'import "./tests/x.js"'})
        with self.assertRaisesRegex(ValueError, "exceeds"):
            verify(old, new, NOW)

    def test_classic_worker_imports_use_the_production_cap(self):
        helper = "web/tests/lib/live.js"
        old = self.tree({helper: "x\n" * 500, "web/tests/first.js": ""})
        new = self.tree({"web/index.js": 'new Worker("tests/worker.js")',
                         "web/tests/worker.js": 'importScripts("first.js", "lib/live.js?v=1")'})
        self.assertEqual(new.caps["web/tests/first.js"], 500)
        verify(old, new, NOW)
        with self.assertRaisesRegex(ValueError, "live.js: 501 exceeds 500"):
            verify(new, self.tree({helper: "x\n" * 501}), NOW)

    def test_worker_in_imported_script_uses_the_parent_worker_url(self):
        old = self.tree({"tests/live.js": "x\n" * 501})
        new = self.tree({"app.js": 'new Worker("tests/parent.js")',
                         "tests/parent.js": 'importScripts("../shared/loader.js")',
                         "shared/loader.js": 'new Worker("child.js")',
                         "shared/child.js": "",
                         "tests/child.js": 'importScripts("live.js")'})
        with self.assertRaisesRegex(ValueError, "live.js: 501 exceeds 500"):
            verify(old, new, NOW)

    def test_module_worker_imports_keep_nested_worker_base_despite_sibling(self):
        old = self.tree({"tests/child.js": "x\n" * 501})
        for load in ('import "../shared/loader.js"', 'import("../shared/loader.js")'):
            with self.subTest(load=load):
                new = self.tree({"app.js": 'new Worker("tests/parent.js", {type: "module"})',
                                 "tests/parent.js": load,
                                 "shared/loader.js": 'new Worker("child.js")',
                                 "shared/child.js": ""})
                with self.assertRaisesRegex(ValueError, "child.js: 501 exceeds 500"):
                    verify(old, new, NOW)

    def run_gate(self, candidate, *mode):
        command = [
            sys.executable, "-I", "-B", "-X", "utf8", "-c",
            "import sys,runpy; sys.path.insert(0,sys.argv.pop(1)); "
            "runpy.run_module('file_size',run_name='__main__')",
            str(ROOT / "tools"), "--candidate-tree", candidate, *mode,
        ]
        return subprocess.run(command, capture_output=True, text=True)

    def test_pinned_rust_environment_allows_unrelated_edits_only(self):
        name = "rust/crates/fw-daemon/src/web_host_routes.rs"
        source = 'cmd.env(CHILD, "1");\n'
        base = self.tree_oid({name: source})
        benign = source + "// unrelated\nfn helper() {}\n"
        result = self.run_gate(self.tree_oid({name: benign}), "--base-sha", base)
        self.assertEqual(result.returncode, 0, result.stderr)
        for change in (source + "cmd.env(k, v);", source + source, source.replace("CHILD", "OTHER"),
                       source.replace('"1"', '"2"')):
            with self.subTest(change=change):
                result = self.run_gate(self.tree_oid({name: change}), "--base-sha", base)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("unmapped dynamic environment preload", result.stderr)

    def test_cli_without_head_or_worktree(self):
        original = self.tree({"one.js": "x\n"})
        candidate = self.tree({"two.js": "y\n"})
        Path("two.js").write_bytes(b"\xff")
        for mode in [
            ["--base-sha", original.tree.oid, "--main-ref", original.tree.oid],
            ["--release-mode", "--dev-sha", original.tree.oid, "--main-sha", original.tree.oid],
        ]:
            result = self.run_gate(candidate.tree.oid, *mode)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("2 capped files", result.stdout)

    def test_invalid_tree_reports_git_failure(self):
        with self.assertRaisesRegex(ValueError, "git rev-parse failed"):
            Tree("missing-ref")

    def test_malformed_state(self):
        with self.assertRaisesRegex(ValueError, "canonical"):
            self.tree({WAIVERS: '{"active":{},"history":{}}'})
