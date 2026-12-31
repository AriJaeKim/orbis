"""Differential checks for per-blob reuse in the full file-size gate."""
import contextlib
from argparse import Namespace
from io import StringIO
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from file_size_support import CAP, CEILING, POLICY_DATA, ROOT, snapshot
from file_size.constants import BASELINE, POLICY, WAIVERS
from file_size import cli, reachability_py
from file_size.state import Snapshot
from file_size.git_io import canonical, git


def _commit_all(message):
    git("-c", "core.autocrlf=false", "add", "-A")
    git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-q", "-m", message)
    return git("rev-parse", "HEAD").decode().strip()


class FastPathTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.enterContext(contextlib.chdir(temp.name))
        git("init", "--quiet")
        Path("tools").mkdir()
        Path(POLICY).write_bytes(canonical(POLICY_DATA))
        Path(BASELINE).write_bytes(canonical(dict(files={}, retired_lineages={})))
        Path(WAIVERS).write_bytes(canonical(dict(active={}, history={})))

    def write(self, rel, text):
        target = Path(rel)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8", newline="\n")

    def check(self, base, candidate):
        args = Namespace(base_sha=base, full=False, candidate_tree=candidate, audit=False,
                         self_check=False, release_mode=False, main_ref=None)
        out = StringIO()
        with contextlib.redirect_stdout(out):
            cli.run(args)
        return int(out.getvalue().split("PASS: checked ")[1].split()[0])

    def run_cli(self, *args):
        cmd = [
            sys.executable, "-I", "-B", "-X", "utf8", "-c",
            "import sys,runpy; sys.path.insert(0,sys.argv.pop(1)); "
            "runpy.run_module('file_size',run_name='__main__')",
            str(ROOT / "tools"), *args,
        ]
        return subprocess.run(cmd, capture_output=True, text=True)

    def test_added_files_pass_and_enforce_caps(self):
        self.write("a.py", "x = 1\n")
        base = _commit_all("base")

        self.write("b.py", "y = 2\n" * 10)
        _commit_all("add small")
        checked = self.check(base, "HEAD")
        self.assertEqual(checked, 2)

        self.write("too_big.py", "z = 3\n" * (CAP + 1))
        _commit_all("add oversized")
        with self.assertRaisesRegex(ValueError, "exceeds"):
            self.check(base, "HEAD")

    def test_added_file_long_line_and_unknown_extension(self):
        self.write("a.py", "x = 1\n")
        base = _commit_all("base")

        self.write("bad_line.py", "a = '" + "x" * 210 + "'\n")
        _commit_all("add long line")
        with self.assertRaisesRegex(ValueError, "chars"):
            self.check(base, "HEAD")

        Path("bad_line.py").unlink()
        self.write("mystery.unknownext", "hello\n")
        _commit_all("add unknown ext")
        with self.assertRaisesRegex(ValueError, "unknown extension"):
            self.check(base, "HEAD")

    def test_modified_file_and_baseline_retirement(self):
        self.write("legacy.py", "x = 1\n" * CEILING)
        baseline = dict(files=snapshot(lines=CEILING, name="legacy.py", identity="legacy.py").files,
                        retired_lineages={})
        Path(BASELINE).write_bytes(canonical(baseline))
        base = _commit_all("base with legacy")

        # Strict legacy file cannot grow past ceiling.
        self.write("legacy.py", "x = 1\n" * (CEILING + 1))
        _commit_all("grow legacy")
        with self.assertRaisesRegex(ValueError, "exceeds strict limit"):
            self.check(base, "HEAD")

        # Shrinking under cap requires retiring baseline + tombstone.
        self.write("legacy.py", "x = 1\n" * 10)
        _commit_all("shrink without retire")
        with self.assertRaisesRegex(ValueError, "retire stale baseline"):
            self.check(base, "HEAD")

        Path(BASELINE).write_bytes(canonical(dict(files={}, retired_lineages={"legacy.py": "legacy.py"})))
        _commit_all("retire legacy")
        self.assertEqual(self.check(base, "HEAD"), 1)

    def test_deleted_regular_and_baseline_files(self):
        self.write("keep.py", "x = 1\n")
        self.write("drop.py", "y = 2\n")
        self.write("legacy.py", "z = 3\n" * CEILING)
        baseline = dict(files=snapshot(lines=CEILING, name="legacy.py", identity="legacy.py").files,
                        retired_lineages={})
        Path(BASELINE).write_bytes(canonical(baseline))
        base = _commit_all("base")

        # Deleting a normal non-baseline file passes.
        Path("drop.py").unlink()
        _commit_all("delete normal")
        self.assertEqual(self.check(base, "HEAD"), 2)

        # Deleting a baseline file without retirement fails.
        Path("legacy.py").unlink()
        _commit_all("delete legacy without retire")
        with self.assertRaisesRegex(ValueError, "retire stale baseline"):
            self.check(base, "HEAD")

        Path(BASELINE).write_bytes(canonical(dict(files={}, retired_lineages={"legacy.py": "legacy.py"})))
        _commit_all("retire deleted legacy")
        self.assertEqual(self.check(base, "HEAD"), 1)

    def test_renamed_files(self):
        self.write("src.py", "x = 1\n" * 20)
        base = _commit_all("base")

        Path("src.py").rename("dst.py")
        _commit_all("rename py")
        self.assertEqual(self.check(base, "HEAD"), 1)

        # Moving a capped file to an excluded extension is rejected.
        Path("dst.py").rename("dst.txt")
        _commit_all("move to excluded")
        with self.assertRaisesRegex(ValueError, "moved capped source to excluded"):
            self.check(base, "HEAD")

    def test_local_untracked_and_dirty_worktree_files(self):
        self.write(".gitignore", "ignored_dir/\n")
        self.write("a.py", "x = 1\n")
        base = _commit_all("base")

        # Ignored untracked files are skipped even if oversized.
        self.write("ignored_dir/huge.py", "x = 1\n" * (CAP + 50))
        self.assertEqual(self.check(base, None), 1)

        # Valid untracked file in a new directory passes.
        self.write("newpkg/ok.py", "x = 1\n" * 5)
        self.assertEqual(self.check(base, None), 2)

        # Oversized untracked file fails locally, but is ignored when --candidate-tree is explicit.
        self.write("newpkg/too_big.py", "x = 1\n" * (CAP + 1))
        with self.assertRaisesRegex(ValueError, "exceeds"):
            self.check(base, None)
        self.assertEqual(self.check(base, "HEAD"), 1)
        Path("newpkg/too_big.py").unlink()

        # Dirty working-tree modification with anti-cramming violation fails locally.
        self.write("a.py", "x = '" + "a" * 205 + "'\n")
        with self.assertRaisesRegex(ValueError, "chars"):
            self.check(base, None)

    def test_parse_once_per_path_and_oid_across_three_trees(self):
        self.write("untouched.py", "u = 1\n")
        self.write("edited.py", "e = 1\n")
        base = _commit_all("base")
        self.write("edited.py", "e = 2\n")
        _commit_all("edit one")
        for full, calls in [(False, 3), (True, 6)]:
            args = Namespace(base_sha=base, full=full, candidate_tree="HEAD", audit=False,
                             self_check=False, release_mode=False, main_ref=base)
            with patch.object(reachability_py, "scan", wraps=reachability_py.scan) as scan:
                with contextlib.redirect_stdout(StringIO()):
                    cli.run(args)
            self.assertEqual(scan.call_count, calls)
        self.parity(base, 2)

    def parity(self, base, count, error="", *, local=False):
        args = ["--base-sha", base, "--main-ref", base]
        if not local:
            args.extend(["--candidate-tree", "HEAD"])
        fast = self.run_cli(*args)
        full = self.run_cli(*args, "--full")
        self.assertEqual((fast.returncode, fast.stdout, fast.stderr),
                         (full.returncode, full.stdout, full.stderr))
        self.assertEqual(fast.returncode, int(bool(error)), fast.stderr)
        if error:
            self.assertIn(error, fast.stderr)
        else:
            self.assertEqual(fast.stdout, f"PASS: checked {count} capped files\n")
        # A failing CLI prints only the violation. Compare actual cap maps as
        # well, including paths promoted without any change to their bytes.
        if count is not None:
            maps = []
            read = Snapshot.read

            def capture(*a, **kw):
                result = read(*a, **kw)
                maps.append(result.caps)
                return result

            for full_scan in (False, True):
                options = Namespace(base_sha=base, full=full_scan, candidate_tree=None if local else "HEAD",
                                    audit=False, self_check=False, release_mode=False, main_ref=None)
                with patch.object(Snapshot, "read", capture), contextlib.redirect_stdout(StringIO()):
                    with self.assertRaisesRegex(ValueError, error) if error else contextlib.nullcontext():
                        cli.run(options)
            self.assertEqual(maps[:2], maps[2:])
            self.assertEqual(len(maps[1]), count)
            return maps[1]

    def test_unchanged_python_importer_promotes_changed_helper(self):
        self.write("app.py", "import tests.helper\n")
        self.write("tests/helper.py", "pass\n")
        base = _commit_all("base")
        self.write("tests/helper.py", "pass\n" * 501)
        _commit_all("grow helper")
        self.parity(base, 2, "tests/helper.py: 501 exceeds 500")

    def test_unchanged_importer_promotes_excluded_declaration(self):
        self.write("app.ts", 'import "./web/x.d.ts";\n')
        self.write("web/x.d.ts", "export {};\n")
        base = _commit_all("base")
        self.write("web/x.d.ts", "// " + "x" * 201 + "\n")
        _commit_all("cram declaration")
        self.parity(base, 2, "web/x.d.ts: 204 chars")

    def rust_base(self, declaration, target="big.rs"):
        self.write("Cargo.toml", '[package]\nname="demo"\nversion="0.1.0"\n')
        self.write("src/lib.rs", declaration)
        self.write("src/" + target, "// module\n" * 801)
        return _commit_all("base")

    def test_promoted_and_orphaned_rust_module(self):
        base = self.rust_base("#[cfg(test)]\nmod big;\n")
        for declaration in ["mod big;\n", "// removed\n"]:
            self.write("src/lib.rs", declaration)
            _commit_all("change module")
            self.parity(base, 2, "src/big.rs: 801 exceeds 800")

    def test_missing_target_of_unchanged_import(self):
        self.write("app.js", 'import "./lib.js";\n')
        self.write("lib.js", "export {};\n")
        base = _commit_all("base")
        Path("lib.js").unlink()
        _commit_all("remove dependency")
        self.parity(base, None, "app.js: unresolved")

    def test_production_declaration_overrides_cfg_test(self):
        base = self.rust_base("#[cfg(test)]\nmod big;\nmod big;\n")
        self.write("src/big.rs", "// changed\n" * 802)
        _commit_all("edit dual use module")
        self.parity(base, 2, "src/big.rs: 802 exceeds 800")

    def test_explicit_rust_test_path(self):
        base = self.rust_base('#[cfg(test)]\n#[path = "odd.rs"]\nmod big;\n', "odd.rs")
        self.write("src/odd.rs", "// changed\n" * 802)
        _commit_all("edit test module")
        self.assertEqual(self.parity(base, 2)["src/odd.rs"], 1000)

    def test_dirty_manifest_and_cramming_use_the_same_snapshot(self):
        self.write("app.py", "pass\n")
        base = _commit_all("base")
        self.write("Cargo.toml", "[workspace]\n")
        self.write("app.py", "x = 1\n")
        git("add", "app.py", "Cargo.toml")
        index = git("write-tree")
        self.write("app.py", "x = 2\n")
        self.parity(base, 1, local=True)
        self.write("app.py", "# " + "x" * 204 + "\n")
        self.parity(base, 1, "app.py: 206 chars", local=True)
        self.parity(base, 1)
        self.assertEqual(git("write-tree"), index)

    def test_cargo_root_change_reinterprets_unchanged_module(self):
        self.write("Cargo.toml", '[package]\nname="demo"\nversion="0.1.0"\n')
        self.write("custom/runner.rs", "#[cfg(test)]\nmod big;\n")
        self.write("custom/big.rs", "// module\n" * 801)
        base = _commit_all("base")
        for kind in ("bin", "example", "bench"):
            self.write("Cargo.toml", f'[package]\nname="demo"\n[[{kind}]]\npath="custom/runner.rs"\n')
            _commit_all("change Cargo target")
            self.assertEqual(self.parity(base, 2)["custom/big.rs"], 1000)

    def test_changed_importmap_retargets_unchanged_script(self):
        self.write("index.html", '<script type="module" src="app.js"></script>\n')
        self.write("app.js", 'import "helper";\n')
        self.write("tests/helper.js", "// helper\n" * 501)
        base = _commit_all("base")
        self.write("index.html", '<script type="importmap">{"imports":{"helper":"./tests/helper.js"}}</script>\n')
        _commit_all("new mapping")
        self.parity(base, 3, "tests/helper.js: 501 exceeds 500")

    def test_new_inherited_python_search_root(self):
        self.write("app.py", "import middle\n")
        self.write("middle.py", "import helper\n")
        self.write("tests/helper.py", "pass\n" * 501)
        base = _commit_all("base")
        self.write("app.py", 'import sys\nsys.path.append("tests")\nimport middle\n')
        _commit_all("extend search path")
        self.parity(base, 3, "tests/helper.py: 501 exceeds 500")

    def test_changed_document_base_retargets_unchanged_worker(self):
        self.write("web/index.html", '<script src="assets/app.js"></script>\n')
        self.write("web/assets/app.js", 'new Worker("tests/helper.js");\n')
        self.write("web/tests/helper.js", "// short\n")
        self.write("web/public/tests/helper.js", "// long\n" * 501)
        base = _commit_all("base")
        self.write("web/index.html", '<base href="public/"><script src="../assets/app.js"></script>\n')
        _commit_all("move document base")
        self.parity(base, 4, "web/public/tests/helper.js: 501 exceeds 500")

    def test_node_child_process_rechecks_changed_shell_dependency(self):
        self.write("app.js", 'import { spawnSync } from "node:child_process";\n'
                   'spawnSync("bash", ["tests/run.sh"]);\n')
        self.write("tests/run.sh", "python tests/helper.py\n")
        self.write("tests/helper.py", "pass\n")
        base = _commit_all("base")
        self.write("tests/helper.py", "pass\n" * 501)
        _commit_all("grow indirect dependency")
        self.parity(base, 3, "tests/helper.py: 501 exceeds 500")

    def test_changed_package_alias_retargets_unchanged_import(self):
        self.write("app.js", 'import "#dep";\n')
        self.write("a.js", "// short\n")
        self.write("tests/b.js", "// long\n" * 501)
        self.write("package.json", '{"imports":{"#dep":"./a.js"}}\n')
        base = _commit_all("base")
        self.write("package.json", '{"imports":{"#dep":"./tests/b.js"}}\n')
        _commit_all("retarget import")
        self.parity(base, 3, "tests/b.js: 501 exceeds 500")

    def test_reachability_catches_promoted_test(self):
        self.write("tests/helper.js", "const x = 1;\n" * (CAP + 1))
        base = _commit_all("base")

        self.write("app.js", 'import "./tests/helper.js";\n')
        _commit_all("promote test")
        with self.assertRaisesRegex(ValueError, "exceeds"):
            self.check(base, "HEAD")


if __name__ == "__main__":
    unittest.main()
