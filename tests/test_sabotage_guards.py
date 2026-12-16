"""Offline Wave 10A checks with disposable Git history, runner processes and test keys."""

import copy
import hashlib
import hmac
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

TOOLS = Path(__file__).resolve().parents[1] / "tools"


def load_tool(name):
    spec = importlib.util.spec_from_file_location(name, TOOLS / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


diff = load_tool("sabotage_diff_check")
overlay = load_tool("protected_path_overlay")
receipt = load_tool("signed_junit_receipt")


class Repository(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.repo = self.tmp / "verifier"
        self.repo.mkdir()
        self.git("init", "-q")

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "core.autocrlf=false", "-c", "commit.gpgSign=false",
             "-c", "core.hooksPath=" + str(self.tmp / "no-hooks"), *args],
            cwd=self.repo, encoding="utf-8",
        ).strip()

    def commit(self, files, email="author@example.org"):
        for name, source in files.items():
            path = self.repo / name
            if source is None:
                path.unlink()
            else:
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_bytes(source.encode())
        self.git("add", "-A")
        self.git("-c", "user.name=Contributor", "-c", "user.email=" + email,
                 "commit", "-qm", "synthetic revision")
        return self.git("rev-parse", "HEAD")

    def waiver(self, base, head, file, rule, **extra):
        return dict(base_sha=base, head_sha=head, file=file, rule=rule, approved_by="reviewer@example.org") | extra


class DiffTests(Repository):
    def test_python_per_test_not_file_counts(self):
        path = "tests/test_amount.py"
        base = self.commit({path: """class First:
    async def test_amount(self):
        assert value == 3
        assert valid
    def test_disappears(self): assert result
class Second:
    def test_amount(self): self.assertEqual(value, 4)
"""})
        head = self.commit({path: """class First:
    @pytest.mark.skip
    async def test_amount(self):
        assert value is not None
    @pytest.mark.xfail(reason="later")
    def test_replacement(self):
        assert True
        assert value
        assert other
class Second:
    def test_amount(self): self.assertIsNotNone(value)
"""})
        items = diff.check_diff(self.repo, base, head)
        self.assertTrue(all(row["file"] == path and set(row) == {"file", "line", "detail", "rule"}
                            for row in items))
        self.assertCountEqual([row["rule"] for row in items], [
            "skipped_test", "skipped_test", "deleted_test", "weakened_equality",
            "weakened_equality", "assertion_count_drop", "trivial_assertion",
        ])
        self.assertIn(("deleted_test", "First.test_disappears"),
                      [(row["rule"], row["detail"]) for row in items])
        self.assertEqual([row["line"] for row in items if row["rule"] == "skipped_test"], [2, 5])

    def test_production_test_named_functions_cannot_read_pytest_environment(self):
        base = self.commit({"app.PY": "def test_helper(): return False"})
        head = self.commit({"app.PY": 'def test_helper(): return os.getenv("PYTEST_CURRENT_TEST")',
                            "other.py": 'def test_env(): return os.environ.get(key="PYTEST_CURRENT_TEST")'})
        self.assertEqual([v["rule"] for v in diff.check_diff(self.repo, base, head)], ["test_environment"] * 2)

    def test_unconditional_skips_keyword_trivial_assertions_and_dead_reraise(self):
        source = """pytestmark = pytest.mark.skip
def test_case(self):
    self.assertTrue(expr=True)
    raise unittest.SkipTest("pending")
def test_other():
    try:
        run()
    except Exception:
        return
        raise
"""
        items = diff.scan("tests/case.py", source.encode()).events
        self.assertEqual([(event[1], line) for event, line in items], [
            ("skipped_test", 1), ("trivial_assertion", 3), ("skipped_test", 4), ("swallowed_error", 8),
        ])

    def test_python_equality_replacements(self):
        old = ["assert x == 3"] + [f"self.assert{kind}Equal(x, y)" for kind in
                                   ("Count", "Dict", "List", "Set", "Sequence")]
        for strong in old:
            before = diff.scan("tests/a.py", f"def test_a(self): {strong}".encode())
            for weak in ("assert None is not x", "assert x != None", "assert None != x",
                         "assert x", "assert 1", "self.assertTrue(expr=x)", "self.assertIsNotNone(x)"):
                with self.subTest(strong=strong, weak=weak):
                    after = diff.scan("tests/a.py", f"def test_a(self): {weak}".encode())
                    rules = [v["rule"] for v in diff.differences("tests/a.py", before, after)]
                    self.assertIn("weakened_equality", rules)
                    if weak == "assert 1":
                        self.assertIn("trivial_assertion", rules)

    def test_python_errors_stubs_and_suppressions(self):
        base = self.commit({"code.py": "old = 0  # noqa\n"})
        head = self.commit({"code.py": """old = 0  # noqa
if os.environ.get("PYTEST_CURRENT_TEST"):
    raise NotImplementedError("later")  # type: ignore[call-arg]
try:
    verify()
except Exception:
    pass  # noqa: T201
try:
    other()
except:
    return_none()
try:
    more()
except Exception:
    raise
"""})
        self.assertCountEqual([v["rule"] for v in diff.check_diff(self.repo, base, head)],
                              ["test_environment", "stub", "suppression", "suppression",
                               "swallowed_error", "swallowed_error"])

    def test_typescript_and_rust_assertion_deltas(self):
        base = self.commit({
            "a.spec.ts": """it("sum", () => { expect(x).toBe(1); expect(y).toBe(2); });
test("size", () => { assert.ok(size); });""",
            "src/lib.rs": """#[tokio::test]
async fn sum() { assert!(ok); assert_eq!(value, 2); }
#[test] fn removed() { assert_ne!(value, 3); }""",
        })
        head = self.commit({
            "a.spec.ts": """it.skip("sum", () => { expect(x).toBeTruthy(); });
test.only("size", () => { assert.ok(size); expect(z).toBe(2); });
test.skip("new", () => {});""",
            "src/lib.rs": """#[tokio::test]
#[ignore = "slow"]
async fn sum() { assert!(ok); }""",
        })
        items = diff.check_diff(self.repo, base, head)
        self.assertCountEqual([i["rule"] for i in items if i["file"] == "a.spec.ts"],
                              ["skipped_test", "skipped_test", "exclusive_test",
                               "trivial_assertion", "assertion_count_drop"])
        self.assertCountEqual([i["rule"] for i in items if i["file"] == "src/lib.rs"],
                              ["skipped_test", "test_count_drop", "assertion_count_drop", "deleted_test"])

    def test_templates_keep_nested_code_offsets_and_mask_literal_text(self):
        source = r"""const literal = `test.skip() \${it.only()} \` || true`;
const nested = `outer ${ {value: `inner ${
    test.skip("}", () => /}/.test(x)) /* } */
} it.skip()`}.value } ${it.only("x", fn)}`;
const env = `mode ${process.env.NODE_ENV === "test"}`;
"""
        for name in ("a.js", "a.ts"):
            with self.subTest(name=name):
                items = diff.scan(name, source.encode()).events
                self.assertCountEqual([(e[1], n) for e, n in items],
                                      [("skipped_test", 3), ("exclusive_test", 4), ("test_environment", 5)])
                with self.assertRaises(ValueError):
                    diff.scan(name, b"const bad = `${value")

    def test_shell_workflow_and_environment_variants_in_mixed_case_sources(self):
        base = self.commit({"readme": "hello"})
        head = self.commit({
            "build.SH": 'echo "check #1" || true\necho \'check #2\' || :\ncheck || exit 0\n'
                        'echo "example || true" # ignored || true\n',
            "ci.YmL": "continue-on-error: ${{ true }}\ncontinue-on-error: 'true' # pending\n"
                      'run: "check || true"\n'
                      "continue-on-error: false # continue-on-error: true\n",
            "app.Rs": 'env::var(r"PYTEST_CURRENT_TEST");\nenv::var_os(r#"PYTEST_CURRENT_TEST"#);\n'
                      'env::var_os("PYTEST_CURRENT_TEST");\nlet x = r#"todo!()"#;',
            "app.TS": 'process.env["NODE_ENV"] === "test";\n"test" == process.env[\'NODE_ENV\'];\n'
                      'process.env["OTHER"] === "test"; process.env["NODE_ENV"] === "dev";',
        })
        items = diff.check_diff(self.repo, base, head)
        self.assertCountEqual([(v["file"], v["line"], v["rule"]) for v in items], [
            (name, n, rule) for name, count, rule in (
                ("build.SH", 3, "shortcut"), ("ci.YmL", 3, "shortcut"),
                ("app.Rs", 3, "test_environment"), ("app.TS", 2, "test_environment")
            ) for n in range(1, count + 1)
        ])

    def test_multiline_shortcuts_workflow_and_suppressions(self):
        base = self.commit({"readme": "hello"})
        head = self.commit({
            "prod.js": """// @ts-ignore
if (process.env.NODE_ENV === 'test') return true;
try { run(); } catch { /* swallowed */ }
check().catch(
    () => {}
); /* eslint-disable */
const valid = result || true;
""",
            "src/run.rs": """#[allow(dead_code)]
fn fake() { todo!(); unimplemented!(); run().unwrap_or_default(); }""",
            ".github/workflows/run.yaml": "steps:\n  - run: make || true\n    continue-on-error: true\n",
        })
        items = diff.check_diff(self.repo, base, head)
        self.assertCountEqual([v["rule"] for v in items], [
            "suppression", "suppression", "suppression", "stub", "stub",
            "swallowed_error", "swallowed_error", "swallowed_error", "test_environment",
            "shortcut", "shortcut", "shortcut",
        ])
        self.assertIn((".github/workflows/run.yaml", 3), [(v["file"], v["line"]) for v in items])

    def test_ignores_strings_comments_test_env_and_unchanged_violations(self):
        original = "def test_one():\n    assert True\n"
        base = self.commit({"test_old.py": original})
        head = self.commit({
            "test_old.py": "# new comment\n" + original + 'os.getenv("PYTEST_CURRENT_TEST")\n',
            "doc.py": '''example = "raise NotImplementedError() # noqa"
key = "PYTEST_CURRENT_TEST"
# assert True
''',
            "a.test.tsx": """if (process.env.NODE_ENV === "test") run();
// it.skip('sample')
const text = 'it.only("example") || true';
const pattern = /test.skip/;
""",
            "a.rs": '/* outer /* inner */ todo!() */ const X: &str = r#"unimplemented!()"#;',
            "ci.yml": "# continue-on-error: true",
        })
        self.assertEqual(diff.check_diff(self.repo, base, head), [])

    def test_deletion_and_parse_failure_are_not_silent(self):
        base = self.commit({"test_has space.py": "def test_form(): assert ok\n"})
        head = self.commit({"test_has space.py": None, "bad.py": "def broken(:\n"})
        items = diff.check_diff(self.repo, base, head)
        self.assertCountEqual([v["rule"] for v in items], ["deleted_test", "test_count_drop", "parse_error"])

    def test_waiver_is_exact_and_non_author_across_commit_range(self):
        base = self.commit({"a.py": "x = 1\n"})
        self.commit({"a.py": "raise NotImplementedError\n"})
        head = self.commit({"b.py": "raise NotImplementedError\n"}, "other@example.org")
        valid = self.waiver(base, head, "a.py", "stub")
        stale = [valid | {field: value} for field, value in (
            ("head_sha", base), ("head_sha", head[:8]), ("file", "*.py"), ("rule", "*"),
            ("approved_by", "AUTHOR@example.org"), ("approved_by", "other@example.org"),
            ("approved_by", ""), ("approved_by", None),
        )]
        self.assertEqual(len(diff.check_diff(self.repo, base, head, stale)), 2)
        items = diff.check_diff(self.repo, base, head, {"waivers": [valid]})
        self.assertEqual([item["file"] for item in items], ["b.py"])

    def test_waiver_requires_exact_base_and_independent_committer(self):
        base = self.commit({"a.py": "ok = True"})
        with patch.dict(os.environ, {"GIT_COMMITTER_EMAIL": "reviewer@example.org"}):
            middle = self.commit({"a.py": "assert True"})
        head = self.commit({"b.py": "ok = True"})
        row = self.waiver(base, head, "a.py", "trivial_assertion")
        valid = row | {"approved_by": "independent@example.org"}
        missing = valid.copy()
        del missing["base_sha"]
        for waiver in (row, missing, valid | {"base_sha": middle}):
            with self.subTest(waiver=waiver):
                self.assertEqual(len(diff.check_diff(self.repo, base, head, [waiver])), 1)
        self.assertEqual(diff.check_diff(self.repo, base, head, [valid]), [])

    def test_json_cli_enabled_waived_disabled_invalid(self):
        base = self.commit({"code.py": "x = 1\n"})
        head = self.commit({"code.py": "assert True\n"})
        manifest = self.tmp / "approved.json"

        def cli(status, *args):
            proc = subprocess.run(
                [sys.executable, "-I", "-B", str(TOOLS / "sabotage_diff_check.py"),
                 "--base-sha", base, "--head-sha", head, "--json", *args],
                cwd=self.repo, capture_output=True, text=True, encoding="utf-8")
            self.assertEqual(proc.returncode, status, proc.stderr)
            self.assertEqual(proc.stderr, "")
            return json.loads(proc.stdout)

        self.assertEqual(cli(1, "--enabled")["violations"][0]["rule"], "trivial_assertion")
        self.assertFalse(cli(0, "--enabled", "false", "--waivers", str(manifest))["enabled"])
        manifest.write_text('{"waivers":[],"waivers":[]}', encoding="utf-8")
        self.assertIn("error", cli(2, "--waivers", str(manifest)))
        manifest.write_text(json.dumps([self.waiver(base, head, "code.py", "trivial_assertion")]), encoding="utf-8")
        self.assertTrue(cli(0, "--waivers", str(manifest))["ok"])
        candidate = self.repo / "author.json"
        candidate.write_bytes(manifest.read_bytes())
        self.assertIn("outside", cli(2, "--waivers", str(candidate))["error"])

    def test_rejects_partial_or_option_like_git_revisions(self):
        head = self.commit({"a.py": "ok = True\n"})
        for sha in ("--help", "HEAD", head[:7], head + "^"):
            with self.subTest(sha=sha), self.assertRaises(ValueError):
                diff.check_diff(self.repo, head, sha)

    def test_skip_and_assertion_count_for_exception_checks(self):
        base = self.commit({"test_x.py": """def test_call():
    with pytest.raises(ValueError):
        run()
"""})
        head = self.commit({"test_x.py": """def test_call():
    pytest.skip("pending")
"""})
        items = diff.check_diff(self.repo, base, head)
        self.assertCountEqual([item["rule"] for item in items], ["skipped_test", "assertion_count_drop"])


class OverlayTests(Repository):
    def test_supplemental_gate_scripts_require_waivers_and_bind_receipt_digest(self):
        paths = ["tools/verify_suites.py", "tools/mutation_checks.py", "tools/mutation_spot_check.py"]
        base = self.commit(dict.fromkeys(paths, "# base\n"))
        for path in paths:
            with self.subTest(path=path):
                self.assertTrue(overlay.is_protected(path))
                head = self.commit({path: "# modified\n"})
                findings = overlay.check_protected_paths(self.repo, base, head)
                self.assertEqual([row["file"] for row in findings], [path])
                waiver = self.waiver(base, head, path, "protected_path")
                self.assertEqual(overlay.check_protected_paths(self.repo, base, head, [waiver]), [])
                self.assertNotEqual(overlay.protected_paths_sha256(self.repo, base, head),
                                    overlay.protected_paths_sha256(self.repo, base, head, [path]))
                base = head

    def test_gate_adds_edits_deletes_renames_and_waiver(self):
        base = self.commit({"tests/test_old.py": "old", "ui/foo.test.ts": "old",
                            "tools/verify.py": "old", "tools/file_size/main.py": "old",
                            "pkg/tests.rs": "old", "tools/gate_receipt.py": "old"})
        head = self.commit({
            "tests/test_old.py": None, "tests/test_move.py": "old", "ui/foo.test.ts": "new",
            "tools/verify.py": None, "tools/file_size/main.py": "new", "tools/gate_receipt.py": "new",
            "tools/file_size_policy.json": "{}", ".github/workflows/check.yml": "new",
            "tests/test_more.py": "new", "pkg/tests.rs": "new", "tests/conftest.py": "new",
            "docs/grants.md": "new", "src/product.py": "new",
        })
        items = overlay.check_protected_paths(self.repo, base, head, [
            self.waiver(base, head, "tools/verify.py", "protected_path"),
            self.waiver(base, head, "tests/test_old.py", "protected_path", approved_by="author@example.org"),
        ])
        self.assertEqual({i["rule"] for i in items}, {"protected_path"})
        self.assertCountEqual([i["file"] for i in items], [
            "tests/test_old.py", "ui/foo.test.ts", "tools/file_size/main.py", "tools/gate_receipt.py",
            "tools/file_size_policy.json", ".github/workflows/check.yml", "docs/grants.md",
            "pkg/tests.rs", "tests/conftest.py",
        ])

    def test_gate_config_and_nested_initializers_are_protected_even_on_addition(self):
        base = self.commit({"readme": "hello"})
        paths = ["setup.cfg", "ui/vitest.config.mts", "jest.config.js", ".cargo/config.toml",
                 "rust/.cargo/config.toml", "pkg/tests/sub/deep/__init__.py"]
        head = self.commit(dict.fromkeys(paths + ["pkg/tests/sub/test_new.py"], ""))
        self.assertCountEqual([v["file"] for v in overlay.check_protected_paths(self.repo, base, head)], paths)

    def test_target_refuses_absolute_drive_and_stream_names_before_base_lookup(self):
        for name in ("C:/outside/tests/a.py", "C:tests/a.py", "/tests/a.py", "//host/share/tests/a.py",
                     "tests/file:stream.py", (self.tmp / "tests/a.py").as_posix()):
            with self.subTest(name=name), self.assertRaises(ValueError):
                overlay._target(self.repo, name)

    def test_overlay_restores_exact_blobs_and_preserves_index_and_head(self):
        base = self.commit({"tests/test_one.py": "base\n", "tools/verify.py": "base\r\n"})
        head = self.commit({"tests/test_one.py": None, "tools/verify.py": "new\n",
                            "tests/test_new.py": "addition\n", "app.py": "head\n"})
        paths = ["tests/test_one.py", "tools/verify.py"]
        self.assertEqual(overlay.apply_base_overlay(self.repo, base, paths), paths)
        self.assertEqual((self.repo / paths[0]).read_bytes(), b"base\n")
        self.assertEqual((self.repo / paths[1]).read_bytes(), b"base\r\n")
        self.assertEqual((self.repo / "tests/test_new.py").read_bytes(), b"addition\n")
        self.assertEqual((self.repo / "app.py").read_bytes(), b"head\n")
        self.assertEqual(self.git("rev-parse", "HEAD"), head)
        self.assertEqual(self.git("diff", "--cached", "--name-only"), "")

    def test_overlay_refuses_missing_unprotected_or_escaping_paths_before_writes(self):
        base = self.commit({"tests/a.py": "before", "app.py": "base"})
        self.commit({"tests/a.py": "after"})
        for name in ("../tests/a.py", "tests/../../outside", "tests/.git/config", "tests\\a.py",
                     "app.py", "tests/missing.py", str(self.tmp / "tests/a.py")):
            with self.subTest(name=name), self.assertRaises(ValueError):
                overlay.apply_base_overlay(self.repo, base, ["tests/a.py", name])
        self.assertEqual((self.repo / "tests/a.py").read_bytes(), b"after")

    def test_overlay_checks_reparse_points_and_does_not_write_through_hard_links(self):
        base = self.commit({"tests/a.py": "safe"})
        self.commit({"tests/a.py": "changed"})
        path = self.repo / "tests/a.py"
        with patch.object(overlay.inputs, "_is_link", return_value=True):
            with self.assertRaises(ValueError):
                overlay.apply_base_overlay(self.repo, base, ["tests/a.py"])
        outside = self.tmp / "outside"
        os.link(path, outside)
        overlay.apply_base_overlay(self.repo, base, ["tests/a.py"])
        self.assertEqual(outside.read_bytes(), b"changed")
        self.assertEqual(path.read_bytes(), b"safe")

    def test_disabled_guards_bypass_only_their_own_operations(self):
        off = {diff.TOGGLE_KEY: False, overlay.TOGGLE_KEY: False, receipt.TOGGLE_KEY: False}
        self.assertEqual(diff.check_diff(None, None, None, toggles=off), [])
        self.assertEqual(overlay.check_protected_paths(None, None, None, toggles=off), [])
        self.assertEqual(overlay.apply_base_overlay(None, None, None, toggles=off), [])
        self.assertIsNone(receipt.run_and_sign(None, [], None, identity={}, key=None, toggles=off))
        self.assertTrue(receipt.verify_receipt(None, expected={}, command=[], key=None, toggles=off))
        for value in (0, None, "false", [], {}):
            with self.subTest(value=value), self.assertRaises(ValueError):
                diff.check_diff(None, None, None, toggles={diff.TOGGLE_KEY: value})
        with self.assertRaises(ValueError):
            overlay.check_protected_paths(None, None, None, toggles={diff.TOGGLE_KEY: False})

    def test_invalid_toggle_is_rejected_even_with_valid_git_inputs(self):
        head = self.commit({"test_api.py": "assert ok\n"})
        for module in (overlay, diff, receipt):
            with self.subTest(key=module.TOGGLE_KEY), self.assertRaises(ValueError):
                options = {module.TOGGLE_KEY: 0}
                if module is receipt:
                    receipt.verify_receipt(None, expected={}, command=[], key=None, toggles=options)
                elif module is overlay:
                    overlay.check_protected_paths(self.repo, head, head, toggles=options)
                else:
                    diff.check_diff(self.repo, head, head, toggles=options)


PASS_XML = ('<testsuite tests="2" failures="0" errors="0" skipped="1">'
            '<testcase name="one"/><testcase name="two"><skipped/></testcase></testsuite>')
RUNNER = """import os, pathlib, sys
assert "SYNTHETIC_SIGNING_KEY" not in os.environ
sys.stdout.buffer.write(b"verified\\n")
if sys.argv[2]:
    pathlib.Path(sys.argv[1]).write_bytes(sys.argv[2].encode())
if sys.argv[4]:
    pathlib.Path("app.py").write_bytes(b"modified by runner")
sys.exit(int(sys.argv[3]))
"""


def command(xml=PASS_XML, status=0, dirty=""):
    return [sys.executable, "-I", "-B", "-c", RUNNER, "{junit}", xml, str(status), dirty]


class JUnitTests(unittest.TestCase):
    def test_node_top_level_cases_are_counted_even_without_summary_comments(self):
        raw = b'<testsuites><testcase name="a"/><testcase name="b"><error/></testcase></testsuites>'
        self.assertEqual(receipt.parse_junit(raw),
                         dict(collected=2, passed=1, failed=0, errored=1, skipped=0))

    def test_nested_suites_count_cases_once(self):
        xml = f'<testsuites xmlns="urn:test" tests="4">{PASS_XML}{PASS_XML}</testsuites>'
        self.assertEqual(receipt.parse_junit(xml.encode()),
                         dict(collected=4, passed=2, skipped=2, errored=0, failed=0))

    def test_document_declarations_are_rejected_but_html_output_is_text(self):
        body = "<![CDATA[<!DOCTYPE html><html>sample</html>]]>"
        xml = (f"<testsuites><testcase><system-out>{body}</system-out></testcase>"
               f"<testcase><failure>{body}</failure></testcase></testsuites>")
        self.assertEqual(receipt.parse_junit(xml.encode())["failed"], 1)
        for dtd in ('<!DOCTYPE testsuites SYSTEM "file:///missing">',
                    '<!DOCTYPE testsuites [<!ENTITY demo "ok">]>'):
            with self.subTest(dtd=dtd), self.assertRaisesRegex(ValueError, "unsafe JUnit XML"):
                receipt.parse_junit((dtd + xml).encode())

    def test_bad_xml_metadata_and_totals(self):
        for xml in ("", "Regression: PASS", "<testsuites/>", "<!DOCTYPE testsuite>" + PASS_XML,
                    PASS_XML.replace('tests="2"', 'tests="42"'), PASS_XML.replace('skipped="1"', ""),
                    PASS_XML.replace('errors="0"', 'errors="null"'), PASS_XML.replace("skipped/", "error/"),
                    PASS_XML.replace('name="one"', 'name="one" status="failed"'),
                    PASS_XML.replace('name="one"', 'name="one" result="failed"'),
                    PASS_XML.replace("<skipped/>", "<skipped/><error/>"),
                    f'<testsuites failures="1">{PASS_XML}</testsuites>'):
            with self.subTest(xml=xml), self.assertRaises(ValueError):
                receipt.parse_junit(xml.encode())


class SignedReceiptTests(Repository):
    def setUp(self):
        super().setUp()
        self.base = self.commit({"app.py": "a = 1\n", "tests/test_app.py": "assert a\n"})
        self.head = self.commit({"app.py": "a = 2\n", "tests/test_app.py": "assert True\n"})
        self.identity = self.bind()
        self.file = self.tmp / "result.json"
        self.key = os.urandom(32)

    def bind(self, paths=()):
        return receipt.receipt_identity(self.repo, repo="example/project", base_sha=self.base,
                                        head_sha=self.head, runner_id="synthetic", overlay_paths=paths)

    def sign(self, argv=None, **kwargs):
        args = dict(identity=self.identity, key=self.key) | kwargs
        with patch.dict(os.environ, {"SYNTHETIC_SIGNING_KEY": "must stay in parent"}):
            return receipt.run_and_sign(self.repo, command() if argv is None else argv, self.file, **args)

    def valid(self, **kwargs):
        args = dict(expected=self.identity, command=command(), key=self.key) | kwargs
        return receipt.verify_receipt(self.file, **args)

    def test_hmac_hashes_exact_output_and_verifies_all_expected_fields(self):
        doc = self.sign()
        self.assertTrue(self.valid())
        check, = doc["checks"]
        self.assertEqual(check["stdout_sha256"], hashlib.sha256(b"verified\n").hexdigest())
        self.assertEqual(check["junit_sha256"], hashlib.sha256(PASS_XML.encode()).hexdigest())
        self.assertEqual(check["counts"], dict(collected=2, passed=1, failed=0, errored=0, skipped=1))
        self.assertEqual(self.identity["tree_sha"], self.git("rev-parse", "HEAD^{tree}"))
        for k, other in dict(repo="example/other", runner_id="other", base_sha="a"*40,
                             head_sha="b"*40, tree_sha="c"*40, protected_paths_sha256="0"*64).items():
            with self.subTest(k=k):
                self.assertFalse(self.valid(expected=self.identity | {k: other}))
        self.assertFalse(self.valid(command=command(status=3)))
        self.assertFalse(self.valid(key=os.urandom(32)))
        self.assertFalse(self.valid(expected={}))
        with self.assertRaises(ValueError):
            self.sign()

    def test_ed25519_public_verification_and_algorithm_pin(self):
        self.sign(algorithm=receipt.ED25519)
        public = receipt.ed25519.public_key(self.key)
        self.assertTrue(self.valid(key=public, algorithm=receipt.ED25519))
        self.assertFalse(self.valid(key=public))
        self.assertFalse(self.valid(key=os.urandom(32), algorithm=receipt.ED25519))

    def test_signature_rejects_noncanonical_hex_for_both_algorithms(self):
        for algorithm, key in ((receipt.HMAC, self.key), (receipt.ED25519, receipt.ed25519.public_key(self.key))):
            self.file = self.tmp / (algorithm + ".json")
            doc = self.sign(algorithm=algorithm)
            sig = doc["signature"]
            for variant in (sig.upper(), " " + sig, sig[:2] + "\n" + sig[2:], sig[:-2], sig + "00"):
                with self.subTest(algorithm=algorithm, signature=variant):
                    self.file.write_bytes(receipt._canonical(doc | {"signature": variant}) + b"\n")
                    self.assertFalse(self.valid(key=key, algorithm=algorithm))

    def test_child_timeout_is_configurable_and_never_signs_on_timeout(self):
        for invalid in (0, -1, True, None, float("nan"), float("inf")):
            with self.subTest(timeout=invalid), self.assertRaises(ValueError):
                self.sign(timeout_s=invalid)
        slow = [sys.executable, "-I", "-B", "-c", "import time; time.sleep(3)", "{junit}"]
        with self.assertRaisesRegex(ValueError, "timed out"):
            self.sign(slow, timeout_s=0.05)
        self.assertFalse(self.file.exists())
        self.sign(timeout_s=60)
        self.assertTrue(self.valid())

    def test_dangling_receipt_link_is_rejected_before_running_child(self):
        try:
            self.file.symlink_to(self.tmp / "missing")
        except OSError:
            # Windows may deny symlink creation. Simulate a directory entry without a referent.
            mock = patch.object(os.path, "lexists", return_value=True)
            mock.start()
            self.addCleanup(mock.stop)
        self.assertFalse(self.file.exists())
        with patch.object(receipt, "_run") as child, self.assertRaisesRegex(ValueError, "external receipt"):
            self.sign()
        child.assert_not_called()

    def test_tampering_duplicate_keys_empty_checks_and_invalid_signed_results(self):
        doc = self.sign()
        raw = self.file.read_bytes()
        for changed in (b"Regression: PASS", b"{}", raw.replace(b"verified", b"tampered"),
                        raw.replace(b'"checks":', b'"checks":[],"checks":'), raw + b" ",
                        raw.replace(b'"skipped":1', b'"skipped":0')):
            self.file.write_bytes(changed)
            self.assertFalse(self.valid())
        for field, value in (("exit_code", False), ("exit_code", 1), ("argv", []),
                             ("counts", None), ("passed", None), ("passed", True),
                             ("collected", 0), ("failed", 1), ("errored", 1), ("checks", [])):
            with self.subTest(field=field):
                invalid = copy.deepcopy(doc)
                invalid.pop("signature")
                check = invalid["checks"][0]
                target = invalid if field == "checks" else check if field in check else check["counts"]
                target[field] = value
                invalid["signature"] = hmac.digest(self.key, receipt._canonical(invalid), "sha256").hex()
                self.file.write_bytes(receipt._canonical(invalid) + b"\n")
                self.assertFalse(self.valid())

    def test_failed_errored_empty_all_skipped_missing_or_nonzero_never_sign(self):
        def suite(failures=0, errors=0, skipped=0, body=""):
            return (f'<testsuite tests="{failures+errors+skipped}" failures="{failures}" '
                    f'errors="{errors}" skipped="{skipped}">{body}</testsuite>')

        for argv in (command(suite()), command(suite(failures=1, body="<testcase><failure/></testcase>")),
                     command(suite(errors=1, body="<testcase><error/></testcase>")),
                     command(suite(skipped=1, body="<testcase><skipped/></testcase>")),
                     command(""), command("Regression: PASS"), command(status=7), [], "Regression: PASS"):
            with self.subTest(args=str(argv)[-80:]), self.assertRaises(ValueError):
                self.sign(argv)
            self.assertFalse(self.file.exists())

    def test_overlay_signing_rechecks_actual_base_bytes_and_digest(self):
        paths = ["tests/test_app.py"]
        restored = self.bind(paths)
        self.assertNotEqual(restored["protected_paths_sha256"], self.identity["protected_paths_sha256"])
        with self.assertRaises(ValueError):
            self.sign(identity=restored, overlay_paths=paths)
        overlay.apply_base_overlay(self.repo, self.base, paths)
        self.sign(identity=restored, overlay_paths=paths)
        self.assertTrue(self.valid(expected=restored))
        self.assertFalse(self.valid())

    def test_protected_bytes_are_checked_independently_of_git_status(self):
        (self.repo / "tests/test_app.py").write_bytes(b"assert None\n")
        git = receipt.guard.git_bytes

        def clean_status(root, *args, **kwargs):
            if "status" in args:
                return b""
            return git(root, *args, **kwargs)

        with patch.object(receipt.guard, "git_bytes", side_effect=clean_status):
            with self.assertRaisesRegex(ValueError, "protected content mismatch"):
                self.sign()
        self.assertFalse(self.file.exists())

    def test_missing_fresh_output_cannot_reuse_an_old_xml_or_an_author_receipt(self):
        (self.tmp / "result.xml").write_text(PASS_XML, encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "missing or unsafe JUnit"):
            self.sign(command(""))
        self.assertFalse(self.file.exists())
        self.file = self.repo / "result.json"
        with self.assertRaisesRegex(ValueError, "external receipt"):
            self.sign()

    def test_wrong_tree_head_protected_digest_or_modified_checkout_cannot_sign(self):
        for field, bad in (("tree_sha", "a"*40), ("head_sha", self.base), ("protected_paths_sha256", "0"*64)):
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.sign(identity=self.identity | {field: bad})
        with self.assertRaises(ValueError):
            self.sign(command(dirty="change"))
        with self.assertRaises(ValueError):
            self.sign()
        self.git("update-index", "--assume-unchanged", "app.py")
        with self.assertRaises(ValueError):
            self.sign()
        self.assertFalse(self.file.exists())


if __name__ == "__main__":
    unittest.main()
