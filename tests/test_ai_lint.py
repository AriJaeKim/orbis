"""Unit tests for tools.ai_lint (Q101-Q402 / FWL001-FWL008, exit codes, CRLF parity, false-positive guards)."""

from __future__ import annotations

import io
from contextlib import redirect_stderr, redirect_stdout
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.ai_lint import cli
from tools.ai_lint.common import LintError, RULE_ALIASES
from tools.ai_lint.contract_rules import (
    _strip_rust_test_text,
    check_catalog_monotonicity,
    check_q301,
    check_route_and_head_parity,
)
from tools.ai_lint.duplication_rules import _js_normalized_stmts, check_fwl008, check_q402
from tools.ai_lint.python_rules import check_python_file
from tools.ai_lint.rust_rules import check_fwl002, check_fwl003, check_fwl007, check_q101, scan_allow_attrs
from tools.ai_lint.web_eslint_rules import check_q102


def _write(base: Path, rel: str, text: str, *, crlf: bool = False) -> Path:
    p = base / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    raw = text.replace("\n", "\r\n") if crlf else text
    p.write_bytes(raw.encode("utf-8"))
    return p


def _git(repo: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", *args],
        cwd=repo,
        encoding="utf-8",
        timeout=30,
    ).strip()


def _make_git_repo(root: Path, files: dict[str, str]) -> str:
    _git(root, "init", "-q")
    for rel, content in files.items():
        _write(root, rel, content)
    _git(root, "add", ".")
    _git(root, "commit", "-q", "-m", "base")
    return _git(root, "rev-parse", "HEAD")


class AiLintRulesTest(unittest.TestCase):
    def test_q101_blocks_new_unreasoned_and_relocated_allows(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            old_rs = _write(root, "rust/crates/demo/src/a.rs", '#[allow(dead_code, reason = "legacy")]\nfn old_fn() {}\n')
            new_rs = _write(root, "rust/crates/demo/src/b.rs", '#[allow(dead_code)]\nfn new_fn() {}\n')
            base_texts = {
                "rust/crates/demo/src/a.rs": '#[allow(dead_code, reason = "legacy")]\nfn old_fn() {}\n',
                "rust/crates/demo/src/b.rs": "fn new_fn() {}\n",
            }
            # Equal-count relocation: removed from a.rs, added to b.rs.
            diags = check_q101([new_rs], root, base_texts=base_texts)
            self.assertEqual([d.severity for d in diags], ["error"])
            self.assertEqual(diags[0].rule, "Q101")
            self.assertIn("relocation", diags[0].fix)

            # Clean existing reasoned waiver stays clean.
            clean = check_q101([old_rs], root, base_texts=base_texts)
            self.assertEqual(clean, [])

    def test_q101_rejects_malformed_rust_exit_2(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/crates/demo/src/bad.rs", "fn broken( { \n")
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                code = cli.main(["--all", "--repo-root", str(root), "--rule", "Q101"])
            self.assertEqual(code, 2)
            self.assertIn("unclosed", stderr.getvalue())

    def test_q102_blocks_equal_count_legacy_effect_and_inner_html_swaps(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            base_eslint = 'const legacyEffectFiles = [\n  "src/Old.tsx",\n];\n'
            _write(root, "desktop/eslint.config.js", 'const legacyEffectFiles = [\n  "src/New.tsx",\n];\n')
            _write(root, "web/assets/b.js", "el.innerHTML = 'x';\n")
            diags = check_q102(root, base_eslint_text=base_eslint, base_inner_html={"web/assets/a.js": 1})
            self.assertEqual(len(diags), 2)
            self.assertTrue(all(d.rule == "Q102" and d.severity == "error" for d in diags))

            # Clean shrink passes.
            _write(root, "desktop/eslint.config.js", "const legacyEffectFiles = [];\n")
            _write(root, "web/assets/b.js", "el.textContent = 'x';\n")
            self.assertEqual(check_q102(root, base_eslint_text=base_eslint, base_inner_html={"web/assets/a.js": 1}), [])

    def test_python_rules_q201_fwl004_fwl005_fwl006_and_false_positives(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            bad = _write(root, "tools/bad.py", (
                "import os\n"
                "import subprocess\n"
                "D = {'a': 1, 'a': 2}\n"
                "def f(x=[]):\n"
                "    try:\n"
                "        subprocess.run(['echo'])\n"
                "    except Exception:\n"
                "        pass\n"
                "def f():\n"
                "    return 1\n"
            ))
            diags = check_python_file(bad, root)
            rules = {d.rule for d in diags}
            self.assertTrue({"Q201", "FWL004", "FWL005", "FWL006"} <= rules)

            # Clean fixture with @overload, @prop.setter, timeout=, narrowed except.
            good = _write(root, "tools/good.py", (
                "from typing import overload\n"
                "import subprocess\n"
                "class Box:\n"
                "    @property\n"
                "    def val(self):\n"
                "        return 1\n"
                "    @val.setter\n"
                "    def val(self, v):\n"
                "        self._v = v\n"
                "@overload\n"
                "def g(x: int) -> int: ...\n"
                "@overload\n"
                "def g(x: str) -> str: ...\n"
                "def g(x):\n"
                "    return subprocess.run(['true'], timeout=5)\n"
            ))
            self.assertEqual(check_python_file(good, root), [])

    def test_python_syntax_error_exits_2(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "tools/broken.py", "def oops(:\n  pass\n")
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                code = cli.main(["--all", "--repo-root", str(root), "--rule", "Q201"])
            self.assertEqual(code, 2)
            self.assertIn("syntax error", stderr.getvalue())

    def test_q301_route_substitution_head_drop_and_catalog_downgrade(self):
        base_ops = {("GET", "/v1/a"), ("POST", "/v1/b")}
        cur_ops = {("GET", "/v1/c"), ("POST", "/v1/b")}  # equal count, 1-for-1 substitution!
        base_policy = {"Alpha": ["GET", "HEAD"]}
        cur_policy = {"Alpha": ["GET"], "Beta": ["HEAD"]}
        diags = check_route_and_head_parity(base_ops, cur_ops, base_policy, cur_policy)
        symbols = {d.symbol for d in diags}
        self.assertEqual(symbols, {"GET /v1/a", "GET /v1/c", "HEAD Alpha", "HEAD Beta"})

        base_cat = (
            "| Domain | Status | Entries |\n"
            "| API | Live & Wired | `/v1/live` |\n"
            "| Desktop | Built / Unwired | `PanelA` |\n"
        )
        cur_cat = (
            "| Domain | Status | Entries |\n"
            "| API | Built / Unwired | `/v1/live` |\n"
            "| Desktop | Live & Wired | `PanelA` |\n"
        )
        cat_diags = check_catalog_monotonicity(base_cat, cur_cat)
        self.assertEqual(len(cat_diags), 1)
        self.assertEqual(cat_diags[0].symbol, "API:/v1/live")

    def test_q301_catches_renamed_route_constant_end_to_end(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            http_rs = (
                "use crate::ad_hoc::ADHOC_THREADS_PATH;\n"
                "enum Resource { AdHocThreads }\n"
                "fn resource(path: &str) -> Option<Resource> {\n"
                "    match path {\n"
                "        ADHOC_THREADS_PATH => Some(Resource::AdHocThreads),\n"
                "        _ => None,\n"
                "    }\n"
                "}\n"
                'fn method_allowed(res: Resource, method: &str) -> bool {\n'
                "    match res {\n"
                '        Resource::AdHocThreads => method == "GET",\n'
                "    }\n"
                "}\n"
            )
            base_sha = _make_git_repo(root, {
                "rust/crates/fw-daemon/src/ad_hoc.rs": 'pub const ADHOC_THREADS_PATH: &str = "/v1/adhoc";\n',
                "rust/crates/fw-daemon/src/http.rs": http_rs,
            })
            # Commit a constant path rename on a branch/commit, then restore working tree to base_sha.
            _write(root, "rust/crates/fw-daemon/src/ad_hoc.rs", 'pub const ADHOC_THREADS_PATH: &str = "/v1/adhoc-renamed";\n')
            _git(root, "add", ".")
            _git(root, "commit", "-q", "-m", "rename route constant")
            head_sha = _git(root, "rev-parse", "HEAD")
            _git(root, "checkout", "-q", base_sha)

            diags = check_q301(root, base_sha=base_sha, head_sha=head_sha)
            symbols = {d.symbol for d in diags}
            self.assertEqual(symbols, {"GET /v1/adhoc", "GET /v1/adhoc-renamed"})
            self.assertTrue(all(d.rule == "Q301" and d.severity == "error" for d in diags))

    def test_strip_rust_test_text_no_exponential_backtracking(self):
        evil = "#[cfg(test)]\n" + "#[a]\n" * 30 + "fn not_a_match"
        start = time.perf_counter()
        _strip_rust_test_text(evil)
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        self.assertLess(elapsed_ms, 50.0)

    def test_fwl003_and_fwl007_preserve_line_numbers_after_cfg_test(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = (
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn helper() {}\n"
                "    #[test]\n"
                "    fn t() { helper(); }\n"
                "}\n"
                "\n"
                "pub const MAX_UNREAD_AFTER_TESTS: usize = 7;\n"
                "\n"
                "pub fn test_only_after_cfg() -> usize {\n"
                "    42\n"
                "}\n"
            )
            prod = _write(root, "rust/crates/a/src/sample.rs", src)
            tst = _write(root, "rust/crates/a/src/sample_tests.rs", "fn u() { let _ = test_only_after_cfg(); }\n")
            d3 = check_fwl003([prod, tst], root)
            self.assertEqual([(d.symbol, d.line, d.column) for d in d3], [("MAX_UNREAD_AFTER_TESTS", 8, 1)])
            d7 = check_fwl007([prod, tst], root)
            self.assertEqual([(d.symbol, d.line, d.column) for d in d7], [("test_only_after_cfg", 10, 1)])

    def test_fwl003_serde_alias_and_reexport_are_not_false_positives(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            f1 = _write(root, "rust/crates/a/src/lib.rs", (
                "pub const MAX_UNUSED_ITEMS: usize = 5;\n"
                "pub const MAX_REEXPORTED_ITEMS: usize = 10;\n"
                '#[serde(default = "MAX_SERDE_DEFAULT")]\n'
                "pub const MAX_SERDE_DEFAULT: usize = 20;\n"
                "pub use crate::MAX_REEXPORTED_ITEMS;\n"
            ))
            diags = check_fwl003([f1], root)
            self.assertEqual([d.symbol for d in diags], ["MAX_UNUSED_ITEMS"])

    def test_fwl002_long_rust_function_growth_and_new(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            body = "\n".join(f"    let x{i} = {i};" for i in range(215))
            rs = _write(root, "rust/crates/a/src/big.rs", f"fn huge() {{\n{body}\n}}\n")
            self.assertEqual(check_fwl002([rs], root, {"rust/crates/a/src/big.rs::huge": 212})[0].severity, "report")
            self.assertEqual(check_fwl002([rs], root, {"rust/crates/a/src/big.rs::huge": 200})[0].severity, "error")
            self.assertEqual(check_fwl002([rs], root, {})[0].severity, "error")

    def test_fwl007_flags_test_only_pub(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            prod = _write(root, "rust/crates/a/src/helper.rs", "pub fn only_for_tests() -> usize { 1 }\n")
            tst = _write(root, "rust/crates/a/src/helper_tests.rs", "fn t() { assert_eq!(only_for_tests(), 1); }\n")
            diags = check_fwl007([prod, tst], root)
            self.assertEqual([d.symbol for d in diags], ["only_for_tests"])

    def test_fwl008_and_q402_are_independent_and_ignore_kb_vs_kib_formatters(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # Identical 8-line Python body across two files -> FWL008 hits, Q402 (<12 stmts) does NOT.
            same_8 = "\n".join([f"    v{i} = {i}" for i in range(8)])
            p1 = _write(root, "tools/f1.py", f"def helper_a():\n{same_8}\n")
            p2 = _write(root, "tools/f2.py", f"def helper_b():\n{same_8}\n")
            self.assertEqual(len(check_fwl008([p1, p2], root)), 1)
            self.assertEqual(check_q402([p1, p2], root), [])

            # Distinct 12-statement JS formatters with KB vs KiB literals -> Q402 must NOT trigger.
            kb_fn = _write(root, "desktop/src/a.ts", "\n".join([
                "export function formatByteSize(n: number) {",
                "  if (!Number.isFinite(n)) return '0 B';",
                "  const v = Math.max(0, n);",
                "  const k = 1024;",
                "  const m = k * 1024;",
                "  if (v < k) return `${v} B`;",
                "  if (v < m) return `${(v / k).toFixed(1)} KB`;",
                "  const mb = (v / m).toFixed(1);",
                "  const out = `${mb} MB`;",
                "  if (out.length === 0) return '0 B';",
                "  const res = out.trim();",
                "  if (!res) return '0 B';",
                "  return res;",
                "}",
            ]))
            kib_fn = _write(root, "mobile/src/b.ts", kb_fn.read_text(encoding="utf-8").replace("KB", "KiB").replace("MB", "MiB"))
            self.assertEqual(check_q402([kb_fn, kib_fn], root), [])

            # Structurally identical >=12-statement Python helpers with same literals -> Q402 triggers.
            stmts = "\n".join([f"    a{i} = {i}" for i in range(12)])
            q1 = _write(root, "tools/q1.py", f"def calc_one():\n{stmts}\n")
            q2 = _write(root, "tools/q2.py", f"def calc_two():\n{stmts.replace('a', 'b')}\n")
            self.assertEqual(len(check_q402([q1, q2], root)), 1)

    def test_missing_base_sha_exits_2(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _make_git_repo(root, {"tools/ok.py": "x = 1\n"})
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                code = cli.main(["--base-sha", "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef", "--repo-root", str(root)])
            self.assertEqual(code, 2)

    def test_crlf_and_lf_produce_byte_identical_jsonl_and_deterministic_runs(self):
        sample = "import os\nD = {'k': 1, 'k': 2}\ndef f():\n    return 1\n"
        with tempfile.TemporaryDirectory() as td1, tempfile.TemporaryDirectory() as td2:
            r1, r2 = Path(td1), Path(td2)
            _write(r1, "tools/s.py", sample, crlf=False)
            _write(r2, "tools/s.py", sample, crlf=True)
            out1, out2 = io.StringIO(), io.StringIO()
            with redirect_stdout(out1), redirect_stderr(io.StringIO()):
                c1 = cli.main(["--all", "--jsonl", "--repo-root", str(r1), "--rule", "Q201", "--rule", "FWL006"])
            with redirect_stdout(out2), redirect_stderr(io.StringIO()):
                c2 = cli.main(["--all", "--jsonl", "--repo-root", str(r2), "--rule", "Q201", "--rule", "FWL006"])
            self.assertEqual((c1, c2), (1, 1))
            self.assertEqual(out1.getvalue(), out2.getvalue())
            self.assertEqual(len([line for line in out1.getvalue().splitlines() if json.loads(line)]), 2)

    def test_q101_balanced_parens_with_parens_in_reason_string(self):
        src = '/* lead comment */\n#[allow(dead_code, reason = "see foo()")]\nfn tricky() {}\n'
        items = scan_allow_attrs(src, "rust/crates/demo/src/tricky.rs")
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0]["lint"], "dead_code")
        self.assertEqual(items[0]["symbol"], "tricky")
        self.assertEqual(items[0]["line"], 2)
        self.assertTrue(items[0]["has_reason"])

    def test_js_literal_regex_no_exponential_backtracking(self):
        evil = '"' + r"\a" * 30
        start = time.perf_counter()
        _js_normalized_stmts(evil)
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        self.assertLess(elapsed_ms, 50.0)

    def test_rule_aliases_do_not_conflate_distinct_rules(self):
        self.assertNotEqual(RULE_ALIASES.get("Q201"), "FWL004")
        self.assertNotEqual(RULE_ALIASES.get("Q301"), "FWL003")
        self.assertEqual(RULE_ALIASES["Q101"], "FWL001")
        self.assertEqual(RULE_ALIASES["Q401"], "FWL002")

    def test_unknown_rule_and_duplication_syntax_error_exit_2(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "tools/bad.py", "def broken(:\n  pass\n")
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                self.assertEqual(cli.main(["--all", "--repo-root", str(root), "--rule", "BOGUS"]), 2)
            with self.assertRaises(LintError):
                check_fwl008([root / "tools/bad.py"], root)
            with self.assertRaises(LintError):
                check_q402([root / "tools/bad.py"], root)

    def test_base_sha_baseline_and_head_commit_isolation(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            base_sha = _make_git_repo(root, {
                "tools/a.py": "x = 1\n",
                "tools/ai_lint/baseline.json": json.dumps({"schema_version": 1, "web_inner_html": {}}),
            })
            # Working tree edits baseline.json, but --base-sha must read base_sha's baseline.
            _write(root, "tools/ai_lint/baseline.json", json.dumps({"schema_version": 1, "web_inner_html": {"web/x.js": 5}}))
            _write(root, "web/x.js", "el.innerHTML = 'bad';\n")
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                rc = cli.main(["--base-sha", base_sha, "--repo-root", str(root), "--rule", "Q102"])
            self.assertEqual(rc, 1)

            # --head <commit> reads committed clean blob, ignoring dirty working tree file.
            _write(root, "tools/a.py", "import os\n")
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                rc_head = cli.main(["--base-sha", base_sha, "--head", base_sha, "--repo-root", str(root), "--rule", "FWL006"])
            self.assertEqual(rc_head, 0)

    def test_head_catches_committed_changes_not_on_disk(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            base_sha = _make_git_repo(root, {
                "tools/a.py": "x = 1\n",
                "desktop/eslint.config.js": 'const legacyEffectFiles = [];\n',
                "tools/ai_lint/baseline.json": json.dumps({"schema_version": 1, "web_inner_html": {}}),
            })
            # Commit new files on a separate commit (not checked out on disk).
            _write(root, "tools/only_in_head.py", "import os\n")
            _write(root, "web/only_in_head.js", "el.innerHTML = 'x';\n")
            _write(root, "desktop/eslint.config.js", 'const legacyEffectFiles = ["src/Added.tsx"];\n')
            _git(root, "add", ".")
            _git(root, "commit", "-q", "-m", "head violations")
            head_sha = _git(root, "rev-parse", "HEAD")
            _git(root, "checkout", "-q", base_sha)
            # Confirm files do not exist on disk in the working tree.
            self.assertFalse((root / "tools/only_in_head.py").exists())
            self.assertFalse((root / "web/only_in_head.js").exists())

            out = io.StringIO()
            with redirect_stdout(out), redirect_stderr(io.StringIO()):
                rc = cli.main([
                    "--base-sha", base_sha, "--head", head_sha,
                    "--jsonl", "--repo-root", str(root),
                    "--rule", "FWL006", "--rule", "Q102",
                ])
            self.assertEqual(rc, 1)
            records = [json.loads(line) for line in out.getvalue().splitlines() if line.strip()]
            found = {(r["rule"], r["path"], r["symbol"]) for r in records}
            self.assertIn(("FWL006", "tools/only_in_head.py", "os"), found)
            self.assertIn(("Q102", "desktop/eslint.config.js", "src/Added.tsx"), found)
            self.assertIn(("Q102", "web/only_in_head.js", ".innerHTML"), found)

    def test_linter_crash_exits_2_with_traceback(self):
        err = io.StringIO()
        with patch.object(cli, "_collect_diagnostics", side_effect=RuntimeError("boom")), redirect_stderr(err):
            rc = cli.main(["--all"])
        self.assertEqual(rc, 2)
        self.assertIn("Traceback", err.getvalue())
        self.assertIn("RuntimeError: boom", err.getvalue())


if __name__ == "__main__":
    unittest.main()
