"""Focused Windows UTF-8, junction/reparse, atomic-write, and subprocess-timeout tests for tools/."""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools import (
    bench_xmemory_decisions,
    check_docs_links,
    eval_gliclass,
    review_brief,
    tuf_sign,
    verify_rust,
)
from tools.ai_lint import cli as ai_lint_cli
from tools.ai_lint import common as ai_lint_common

_RELEASE_SPEC = importlib.util.spec_from_file_location("orbis_release_test", ROOT / "tools" / "release.py")
_RELEASE_MOD = importlib.util.module_from_spec(_RELEASE_SPEC)
_RELEASE_SPEC.loader.exec_module(_RELEASE_MOD)
release_gates = sys.modules[_RELEASE_MOD.check_release.__module__]
release_license = sys.modules[_RELEASE_MOD.read_seed.__module__]

REPARSE_BIT = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)


def _create_dir_junction_or_link(testcase: unittest.TestCase, link_path: Path, target_dir: Path) -> None:
    """Create a real NTFS directory junction on Windows (via mklink /J) or directory symlink on POSIX."""
    if os.name == "nt":
        subprocess.run(
            ["cmd", "/c", "mklink", "/J", str(link_path), str(target_dir)],
            check=True,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=15,
        )
        testcase.addCleanup(lambda: os.rmdir(link_path) if os.path.lexists(link_path) else None)
    else:
        os.symlink(target_dir, link_path, target_is_directory=True)
        testcase.addCleanup(lambda: link_path.unlink(missing_ok=True))


def _fake_reparse_stat(real_stat):
    """Build a stat_result-like proxy exposing Windows FILE_ATTRIBUTE_REPARSE_POINT."""

    class _ReparseInfo:
        st_mode = real_stat.st_mode
        st_file_attributes = REPARSE_BIT
        st_reparse_tag = 0  # read by ntpath.isjunction on Python 3.12

    return _ReparseInfo()


def _init_git_repo(repo: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        GIT_CONFIG_NOSYSTEM="1",
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_AUTHOR_NAME="Test Runner",
        GIT_COMMITTER_NAME="Test Runner",
        GIT_AUTHOR_EMAIL="runner@example.invalid",
        GIT_COMMITTER_EMAIL="runner@example.invalid",
    )
    subprocess.run(["git", "init", "-q"], cwd=repo, env=env, check=True, timeout=15)
    subprocess.run(["git", "config", "core.quotePath", "true"], cwd=repo, env=env, check=True, timeout=15)
    subprocess.run(["git", "config", "core.autocrlf", "false"], cwd=repo, env=env, check=True, timeout=15)
    return env


def _git(repo: Path, env: dict[str, str], *args: str) -> str:
    return subprocess.check_output(
        ["git", *args], cwd=repo, env=env, encoding="utf-8", errors="replace", timeout=15
    ).strip()


class StrictAsciiStream(io.StringIO):
    """Simulate a legacy Windows ANSI console raising UnicodeEncodeError on non-ASCII characters."""

    encoding = "ascii"

    def write(self, s: str) -> int:
        s.encode("ascii")
        return super().write(s)


class PythonToolsWindowsHardeningTests(unittest.TestCase):
    def make_temp_dir(self) -> Path:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        return Path(tmp.name)

    # 1. check_docs_links: real NTFS junction discovery pruning & link rejection
    def test_docs_links_rejects_windows_junction_directory_in_discovery_and_links(self) -> None:
        base = self.make_temp_dir()
        outside = base / "outside"
        outside.mkdir()
        (outside / "secret.md").write_text("# Secret\n", encoding="utf-8")

        repo = base / "repo"
        (repo / "docs").mkdir(parents=True)
        (repo / "README.md").write_text(
            "# Root\n[ok](docs/guide.md) [escape](docs/junc/secret.md)\n",
            encoding="utf-8",
        )
        (repo / "docs" / "guide.md").write_text("# Guide\n", encoding="utf-8")
        _create_dir_junction_or_link(self, repo / "docs" / "junc", outside)

        discovered = check_docs_links.doc_files(repo)
        self.assertEqual([p.name for p in discovered], ["README.md", "guide.md"])

        report = check_docs_links.check(repo)
        self.assertEqual(len(report["broken"]), 1)
        self.assertEqual(report["broken"][0]["target"], "docs/junc/secret.md")
        self.assertEqual(report["broken"][0]["error"], "symlink target not allowed")

    # 2. check_docs_links: Windows FILE_ATTRIBUTE_REPARSE_POINT fallback vs missing file
    def test_docs_links_reparse_attribute_rejected_while_missing_file_stays_not_found(self) -> None:
        repo = self.make_temp_dir()
        (repo / "docs").mkdir()
        reparse_doc = repo / "docs" / "reparse.md"
        reparse_doc.write_text("# Reparse\n", encoding="utf-8")
        (repo / "README.md").write_text(
            "[rp](docs/reparse.md) [gone](docs/missing.md)\n",
            encoding="utf-8",
        )
        real_stat = reparse_doc.lstat()
        orig_lstat = Path.lstat

        def patched_lstat(path_obj: Path):
            if path_obj == reparse_doc:
                return _fake_reparse_stat(real_stat)
            return orig_lstat(path_obj)

        with (
            mock.patch.object(Path, "is_symlink", return_value=False),
            mock.patch.object(Path, "is_junction", return_value=False, create=True),
            mock.patch.object(Path, "lstat", autospec=True, side_effect=patched_lstat),
        ):
            report = check_docs_links.check(repo)

        by_target = {item["target"]: item["error"] for item in report["broken"]}
        self.assertEqual(by_target, {
            "docs/reparse.md": "symlink target not allowed",
            "docs/missing.md": "file not found",
        })

    # 3. ai_lint: iter_files skips Windows junctions pointing outside repo root
    def test_ai_lint_iter_files_skips_windows_junctions_and_external_links(self) -> None:
        base = self.make_temp_dir()
        external = base / "external"
        external.mkdir()
        (external / "leaked.py").write_text("import os\n", encoding="utf-8")

        repo = base / "repo"
        (repo / "tools").mkdir(parents=True)
        clean_py = repo / "tools" / "clean.py"
        clean_py.write_text("VALUE = 1\n", encoding="utf-8")
        _create_dir_junction_or_link(self, repo / "tools" / "linked_ext", external)

        found = ai_lint_common.iter_files(repo, ("tools",), (".py",))
        self.assertEqual(found, [clean_py])

        out = io.StringIO()
        with redirect_stdout(out), redirect_stderr(io.StringIO()):
            code = ai_lint_cli.main(["--all", "--repo-root", str(repo), "--rule", "FWL006"])
        self.assertEqual(code, 0)

    # 4. ai_lint: rel_posix converts external escape into LintError
    def test_ai_lint_rel_posix_outside_root_raises_lint_error(self) -> None:
        base = self.make_temp_dir()
        repo = base / "repo"
        outside = base / "outside.py"
        repo.mkdir()
        outside.write_text("x = 1\n", encoding="utf-8")
        with self.assertRaisesRegex(ai_lint_common.LintError, "escapes repository root"):
            ai_lint_common.rel_posix(outside, repo)

    # 5. ai_lint: git_changed_files handles non-ASCII UTF-8 filenames under core.quotePath=true
    def test_ai_lint_git_changed_files_handles_non_ascii_utf8_with_quotepath_true(self) -> None:
        repo = self.make_temp_dir()
        env = _init_git_repo(repo)
        rel_utf8 = "tools/café_модуль.py"
        target = repo / rel_utf8
        target.parent.mkdir(parents=True)
        target.write_text("VALUE = 1\n", encoding="utf-8")
        _git(repo, env, "add", ".")
        _git(repo, env, "commit", "-q", "-m", "base")
        base_sha = _git(repo, env, "rev-parse", "HEAD")

        # Introduce an unused import violation in the non-ASCII file.
        target.write_text("import os\nVALUE = 2\n", encoding="utf-8")
        changed = ai_lint_common.git_changed_files(repo, base_sha)
        self.assertEqual(changed, [rel_utf8])

        jsonl_out = io.StringIO()
        with redirect_stdout(jsonl_out), redirect_stderr(io.StringIO()):
            rc = ai_lint_cli.main([
                "--base-sha", base_sha,
                "--repo-root", str(repo),
                "--rule", "FWL006",
                "--jsonl",
            ])
        self.assertEqual(rc, 1)
        rows = [json.loads(line) for line in jsonl_out.getvalue().splitlines() if line.strip()]
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["path"], rel_utf8)
        self.assertEqual(rows[0]["rule"], "FWL006")

    # 6. ai_lint: atomic_write_text creates parents & preserves destination on os.replace failure
    def test_ai_lint_atomic_write_text_creates_parents_and_preserves_original_on_replace_error(self) -> None:
        base = self.make_temp_dir()
        target = base / "nested" / "dir" / "baseline.json"
        ai_lint_common.save_baseline({"schema_version": 1}, target)
        original = target.read_bytes()
        self.assertNotIn(b"\r\n", original)

        with mock.patch("tools.ai_lint.common.os.replace", side_effect=PermissionError("locked on Windows")):
            with self.assertRaisesRegex(ai_lint_common.LintError, "cannot write"):
                ai_lint_common.atomic_write_text(target, '{"schema_version": 2}\r\n')

        self.assertEqual(target.read_bytes(), original)
        leftovers = [p.name for p in target.parent.iterdir() if p != target]
        self.assertEqual(leftovers, [])

    # 7. ai_lint: CLI --jsonl OUT refuses writing through symlink/junction with exit code 2
    def test_ai_lint_cli_jsonl_refuses_link_or_junction_target_with_exit_2(self) -> None:
        base = self.make_temp_dir()
        repo = base / "repo"
        (repo / "tools").mkdir(parents=True)
        (repo / "tools" / "ok.py").write_text("X = 1\n", encoding="utf-8")
        protected = base / "protected.jsonl"
        protected.write_text("keep\n", encoding="utf-8")

        with mock.patch("tools.ai_lint.common.is_link_or_junction", side_effect=lambda p: Path(p) == protected):
            err = io.StringIO()
            with redirect_stderr(err):
                rc = ai_lint_cli.main([
                    "--all", "--repo-root", str(repo), "--rule", "Q201", "--jsonl", str(protected)
                ])
        self.assertEqual(rc, 2)
        self.assertIn("link or junction", err.getvalue())
        self.assertEqual(protected.read_text(encoding="utf-8"), "keep\n")

    # 8. eval_gliclass: explicit UTF-8 subprocess decoding & precision check
    def test_eval_gliclass_passes_utf8_encoding_and_handles_non_ascii_output(self) -> None:
        fake = subprocess.CompletedProcess(
            args=["cargo"], returncode=0, stdout="calibration → ONNX precision=0.962 ✓\n"
        )
        buf = io.StringIO()
        with mock.patch.object(subprocess, "run", return_value=fake) as run_mock, redirect_stdout(buf):
            rc = eval_gliclass.main(["--self-test"])
        self.assertEqual(rc, 0)
        kwargs = run_mock.call_args.kwargs
        self.assertEqual(kwargs.get("encoding"), "utf-8")
        self.assertEqual(kwargs.get("errors"), "replace")
        self.assertEqual(kwargs.get("timeout"), 300)
        self.assertIn("ONNX precision=0.962 ✓", buf.getvalue())

    # 9. eval_gliclass: survives Windows ANSI/cp1252 console UnicodeEncodeError
    def test_eval_gliclass_survives_cp1252_console_unicode_encode_error(self) -> None:
        fake = subprocess.CompletedProcess(
            args=["cargo"], returncode=0, stdout="status: ✓ ONNX precision=0.940 — pass\n"
        )
        ascii_console = StrictAsciiStream()
        with (
            mock.patch.object(subprocess, "run", return_value=fake),
            mock.patch.object(sys, "stdout", ascii_console),
        ):
            rc = eval_gliclass.main(["--self-test"])
        self.assertEqual(rc, 0)
        self.assertIn("ONNX precision=0.940", ascii_console.getvalue())

    # 10. eval_gliclass: handles TimeoutExpired (124) and OSError (2) without uncaught traceback
    def test_eval_gliclass_handles_timeout_and_missing_cargo_cleanly(self) -> None:
        timeout_exc = subprocess.TimeoutExpired(cmd=["cargo"], timeout=300, output=b"partial \xe2\x9c\x93\n")
        out_t, err_t = io.StringIO(), io.StringIO()
        with (
            mock.patch.object(subprocess, "run", side_effect=timeout_exc),
            redirect_stdout(out_t),
            redirect_stderr(err_t),
        ):
            self.assertEqual(eval_gliclass.main(["--self-test"]), 124)
        self.assertIn("partial ✓", out_t.getvalue())
        self.assertIn("timed out", err_t.getvalue())

        err_os = io.StringIO()
        with (
            mock.patch.object(subprocess, "run", side_effect=FileNotFoundError("cargo not found")),
            redirect_stderr(err_os),
        ):
            self.assertEqual(eval_gliclass.main(["--self-test"]), 2)
        self.assertIn("failed to launch cargo", err_os.getvalue())

    # 11. review_brief: _is_ancestor timeout and OSError exit 2 cleanly
    def test_review_brief_is_ancestor_timeout_and_oserror_exit_2(self) -> None:
        repo = self.make_temp_dir()
        for exc, needle in (
            (subprocess.TimeoutExpired(cmd=["git"], timeout=30), "timed out"),
            (FileNotFoundError("git.exe missing"), "failed to run git"),
        ):
            with self.subTest(exc=type(exc).__name__):
                with mock.patch.object(subprocess, "run", side_effect=exc):
                    with self.assertRaisesRegex(review_brief.BriefError, needle):
                        review_brief._is_ancestor(repo, "a" * 40, "b" * 40)

    # 12. review_brief: _discover_callers timeout and OSError exit 2 cleanly
    def test_review_brief_discover_callers_timeout_and_oserror_exit_2(self) -> None:
        repo = self.make_temp_dir()
        for exc, needle in (
            (subprocess.TimeoutExpired(cmd=["git", "grep"], timeout=30), "timed out"),
            (OSError("pipe broken"), "failed to run git"),
        ):
            with self.subTest(exc=type(exc).__name__):
                err = io.StringIO()
                with (
                    mock.patch.object(review_brief, "_resolve_commit", side_effect=["a" * 40, "b" * 40]),
                    mock.patch.object(review_brief, "_resolve_merge_base", return_value="a" * 40),
                    mock.patch.object(review_brief, "_run_git", side_effect=[
                        "1", "src/engine.py\0", "1 file changed", "1\t0\tsrc/engine.py",
                        "+def compute_ custom_metric():\n",
                    ]),
                    mock.patch.object(subprocess, "run", side_effect=exc),
                    redirect_stderr(err),
                ):
                    rc = review_brief.main(["--repo", str(repo), "--base", "a" * 40, "--head", "b" * 40])
                self.assertEqual(rc, 2)
                self.assertIn(needle, err.getvalue())

    # 13. review_brief: non-ASCII UTF-8 changed files and callers under Windows core.quotePath=true
    def test_review_brief_non_ascii_paths_under_windows_quotepath_true(self) -> None:
        repo = self.make_temp_dir()
        env = _init_git_repo(repo)
        src_rel = "src/計算_engine.py"
        caller_rel = "src/レポート_caller.py"
        (repo / "src").mkdir()
        (repo / src_rel).write_text("def compute_ tariff_total(x):\n    return x\n".replace(" ", ""), encoding="utf-8")
        (repo / caller_rel).write_text(
            "def run_report(v):\n    return compute_tariff_total(v)\n",
            encoding="utf-8",
        )
        _git(repo, env, "add", ".")
        _git(repo, env, "commit", "-q", "-m", "initial")
        base_sha = _git(repo, env, "rev-parse", "HEAD")

        (repo / src_rel).write_text(
            "def compute_tariff_total(x):\n    return x * 2  # 更新\n",
            encoding="utf-8",
        )
        _git(repo, env, "add", ".")
        _git(repo, env, "commit", "-q", "-m", "update")
        head_sha = _git(repo, env, "rev-parse", "HEAD")

        packet = review_brief.build_review_brief(repo=repo, base=base_sha, head=head_sha)
        self.assertEqual(packet["changed_files"], [src_rel])
        caller_paths = [hit["path"] for hit in packet["callers"]]
        self.assertIn(caller_rel, caller_paths)
        self.assertNotIn(src_rel, caller_paths)

    # 14. review_brief: atomic --output write, link refusal, and non-ASCII stdout fallback
    def test_review_brief_atomic_output_and_cp1252_stdout_fallback(self) -> None:
        base = self.make_temp_dir()
        nested_out = base / "sub" / "brief.md"
        review_brief._write_output(str(nested_out), "# Brief → ✓\n")
        self.assertEqual(nested_out.read_text(encoding="utf-8"), "# Brief → ✓\n")

        # Failure in os.replace preserves existing file and leaves no temp file behind.
        with mock.patch("tools.review_brief.os.replace", side_effect=PermissionError("in use")):
            with self.assertRaisesRegex(review_brief.BriefError, "cannot write output"):
                review_brief._write_output(str(nested_out), "corrupted")
        self.assertEqual(nested_out.read_text(encoding="utf-8"), "# Brief → ✓\n")
        self.assertEqual(list(nested_out.parent.iterdir()), [nested_out])

        # Reparse/symlink destination is rejected before overwrite.
        real_stat = nested_out.lstat()
        with mock.patch.object(Path, "lstat", return_value=_fake_reparse_stat(real_stat)):
            with self.assertRaisesRegex(review_brief.BriefError, "link or junction"):
                review_brief._write_output(str(nested_out), "overwrite")

        # Legacy ASCII/cp1252 console fallback does not raise UnicodeEncodeError.
        stream = StrictAsciiStream()
        with mock.patch.object(sys, "stdout", stream):
            review_brief._write_output(None, " arrow → check ✓\n")
        self.assertIn("arrow", stream.getvalue())

    # 15. release_gates: _try_git and _git enforce timeout and tolerate invalid UTF-8
    def test_release_gates_git_helpers_enforce_timeout_and_replace_invalid_utf8(self) -> None:
        repo = self.make_temp_dir()
        with mock.patch.object(
            subprocess, "run", side_effect=subprocess.TimeoutExpired(cmd=["git"], timeout=30)
        ) as run_mock:
            self.assertIsNone(release_gates._try_git(str(repo), "status"))
            self.assertEqual(run_mock.call_args.kwargs.get("timeout"), release_gates.GIT_TIMEOUT_S)
            self.assertEqual(run_mock.call_args.kwargs.get("errors"), "replace")
            with self.assertRaisesRegex(_RELEASE_MOD.Stop, "git rev-parse timed out; hint"):
                release_gates._git(str(repo), "rev-parse", hint="; hint")

    # 16. verify_rust: changed_paths tolerates non-UTF-8 path bytes and main handles timeouts/OSError
    def test_verify_rust_changed_paths_tolerates_non_utf8_bytes_and_main_handles_timeout(self) -> None:
        outputs = [
            b"a" * 40 + b"\n",
            b"tools/valid.py\0tools/bad_\xff_name.py\0",
            b"",
            b"",
            b"",
        ]
        with mock.patch.object(subprocess, "check_output", side_effect=outputs):
            paths = verify_rust.changed_paths(ROOT, "HEAD")
        self.assertIn("tools/valid.py", paths)
        self.assertTrue(any("bad_\ufffd_name.py" in p for p in paths))

        err_t = io.StringIO()
        with (
            mock.patch.object(
                subprocess, "run", side_effect=subprocess.TimeoutExpired(cmd=["cargo"], timeout=120)
            ),
            redirect_stderr(err_t),
        ):
            self.assertEqual(verify_rust.main(["-p", "fw-core"]), 124)
        self.assertIn("timed out", err_t.getvalue())

        err_o = io.StringIO()
        with (
            mock.patch.object(subprocess, "run", side_effect=FileNotFoundError("cargo missing")),
            redirect_stderr(err_o),
        ):
            self.assertEqual(verify_rust.main(["-p", "fw-core"]), 1)
        self.assertIn("failed to launch", err_o.getvalue())

    # 17. bench_xmemory_decisions: atomic JSON report write creates parent & rejects links
    def test_bench_xmemory_atomic_json_write_creates_parent_and_rejects_links(self) -> None:
        base = self.make_temp_dir()
        report_path = base / "deep" / "out" / "xmem.json"
        with redirect_stdout(io.StringIO()):
            self.assertEqual(
                bench_xmemory_decisions.main(["--topics", "2", "--json", str(report_path)]),
                0,
            )
        original = report_path.read_bytes()
        self.assertEqual(json.loads(original.decode("utf-8"))["corpora"][0]["topics"], 2)

        with mock.patch("tools.bench_xmemory_decisions.os.replace", side_effect=PermissionError("busy")):
            with self.assertRaises(PermissionError):
                bench_xmemory_decisions._write_report_json(report_path, {"seed": 1})
        self.assertEqual(report_path.read_bytes(), original)
        self.assertEqual(list(report_path.parent.iterdir()), [report_path])

        real_stat = report_path.lstat()
        with mock.patch.object(Path, "lstat", return_value=_fake_reparse_stat(real_stat)):
            with self.assertRaisesRegex(ValueError, "link or junction"):
                bench_xmemory_decisions._write_report_json(report_path, {"seed": 1})

    # 18. release_license: refuses reparse target and leaves zero partial file on failed write
    def test_release_license_write_refuses_reparse_point_and_leaves_no_partial_file(self) -> None:
        base = self.make_temp_dir()
        lic_out = base / "licenses" / "customer.json"
        # Simulated mid-write fsync failure when force=False must not leave a partial file blocking retries.
        with mock.patch("os.fsync", side_effect=OSError("disk I/O error")):
            with self.assertRaises(OSError):
                release_license._write_license_file(str(lic_out), b'{"schema":1}\n', force=False)
        self.assertFalse(lic_out.exists())
        self.assertEqual(list(lic_out.parent.iterdir()), [])

        # Immediate retry with force=False succeeds cleanly.
        release_license._write_license_file(str(lic_out), b'{"schema":1}\n', force=False)
        self.assertEqual(lic_out.read_bytes(), b'{"schema":1}\n')

        # Reparse point target is refused even with force=True.
        real_stat = os.lstat(lic_out)
        with mock.patch("os.lstat", return_value=_fake_reparse_stat(real_stat)):
            with self.assertRaisesRegex(_RELEASE_MOD.Stop, "symlink"):
                release_license._write_license_file(str(lic_out), b'{"schema":2}\n', force=True)
        self.assertEqual(lic_out.read_bytes(), b'{"schema":1}\n')

    # 19. tuf_sign: write_atomic creates missing parents, refuses reparse targets, and cleans temp
    def test_tuf_sign_write_atomic_creates_nested_dirs_refuses_reparse_and_cleans_temp(self) -> None:
        base = self.make_temp_dir()
        nested = base / "repo" / "metadata" / "root.json"
        tuf_sign.write_atomic(str(nested), b'{"signatures":[],"signed":{}}\n')
        self.assertEqual(nested.read_bytes(), b'{"signatures":[],"signed":{}}\n')

        with mock.patch("tools.tuf_sign.os.replace", side_effect=PermissionError("win32 sharing violation")):
            with self.assertRaises(PermissionError):
                tuf_sign.write_atomic(str(nested), b"partial")
        self.assertEqual(nested.read_bytes(), b'{"signatures":[],"signed":{}}\n')
        self.assertEqual(list(nested.parent.iterdir()), [nested])

        real_stat = os.lstat(nested)
        with mock.patch("tools.tuf_sign.os.lstat", return_value=_fake_reparse_stat(real_stat)):
            with self.assertRaisesRegex(tuf_sign.TufError, "symlink or junction"):
                tuf_sign.write_atomic(str(nested), b"blocked")

    # 20. tuf_sign: CLI builds into nested missing directory and fails cleanly on invalid UTF-8 input
    def test_tuf_sign_cli_malformed_utf8_and_nested_out_roundtrip(self) -> None:
        base = self.make_temp_dir()
        pub = "11" * 32
        root_out = base / "new_tuf_dir" / "root.json"
        out_buf = io.StringIO()
        with redirect_stdout(out_buf):
            rc = tuf_sign.main([
                "root", "--version", "1", "--expires", "2028-01-01T00:00:00Z",
                "--role", f"root=1:{pub}", "--role", f"timestamp=1:{pub}",
                "--role", f"snapshot=1:{pub}", "--role", f"targets=1:{pub}",
                "--out", str(root_out),
            ])
        self.assertEqual(rc, 0)
        self.assertTrue(root_out.is_file())

        bad_meta = base / "corrupt.json"
        bad_meta.write_bytes(b"\xff\xfe\x00not-utf8")
        seed_file = base / "key.seed"
        seed_file.write_text("22" * 32 + "\n", encoding="utf-8")
        err_buf = io.StringIO()
        with redirect_stderr(err_buf):
            rc_bad = tuf_sign.main(["sign", str(bad_meta), "--key", str(seed_file)])
        self.assertEqual(rc_bad, 1)
        self.assertIn("error:", err_buf.getvalue())


if __name__ == "__main__":
    unittest.main()
