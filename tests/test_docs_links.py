"""Tests for tools/check_docs_links.py, plus a gate on the real repository docs."""

import json
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import check_docs_links as cdl  # noqa: E402


def make_repo(files):
    tmp = tempfile.TemporaryDirectory()
    root = Path(tmp.name)
    for name, body in files.items():
        p = root / name
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(body, encoding="utf-8")
    return tmp, root


class SlugTests(unittest.TestCase):
    def test_github_slugs(self):
        self.assertEqual(cdl.slugify("Hello, World!"), "hello-world")
        self.assertEqual(cdl.slugify("`code` and [link](x.md)"), "code-and-link")
        self.assertEqual(cdl.slugify("A & B -- C"), "a--b----c")
        self.assertEqual(cdl.slugify("snake_case **bold**"), "snake_case-bold")
        self.assertEqual(cdl.slugify("See [guide](docs/example(v2).md) here"), "see-guide-here")


class CheckerTests(unittest.TestCase):
    def run_check(self, files):
        tmp, root = make_repo(files)
        self.addCleanup(tmp.cleanup)
        return cdl.check(root)

    def test_valid_links_pass(self):
        r = self.run_check({
            "README.md": "# Top\n[a](docs/A.md) [b](docs/A.md#sec-one) [c](#top) [d](docs/A.md#sec-one-1)\n",
            "docs/A.md": "# A\n## Sec One\n## Sec One\n[back](../README.md#top)\n",
        })
        self.assertEqual(r["broken"], [])
        self.assertEqual(r["links"], 5)

    def test_broken_file_and_anchor(self):
        r = self.run_check({
            "README.md": "[x](missing.md) [y](docs/A.md#nope) [z](#nowhere)\n",
            "docs/A.md": "# A\n",
        })
        self.assertEqual([b["target"] for b in r["broken"]], ["missing.md", "docs/A.md#nope", "#nowhere"])

    def test_external_and_code_skipped(self):
        r = self.run_check({
            "README.md": "[a](https://x.invalid/y) [b](mailto:a@b.c) `[c](nope.md)`\n```\n[d](nope.md)\n```\n",
        })
        self.assertEqual(r["broken"], [])
        self.assertEqual(r["links"], 2)

    def test_reference_definition_and_root_relative(self):
        r = self.run_check({
            "README.md": "[a][ref]\n\n[ref]: docs/A.md\n[b](/docs/A.md)\n[c](/gone.md)\n",
            "docs/A.md": "# A\n",
        })
        self.assertEqual([b["target"] for b in r["broken"]], ["/gone.md"])

    def test_html_anchor_and_non_markdown_target(self):
        r = self.run_check({
            "README.md": '[a](docs/A.md#custom) [b](tools/x.py#frag)\n',
            "docs/A.md": '# A\n<a id="custom"></a>\n',
            "tools/x.py": "pass\n",
        })
        self.assertEqual(r["broken"], [])

    def test_inline_code_cannot_define_an_html_anchor(self):
        r = self.run_check({
            "README.md": "[example](docs/A.md#example) [real](docs/A.md#real)\n",
            "docs/A.md": 'Use `<a id="example"></a>`. <a name="real"></a>\n',
        })
        self.assertEqual([b["target"] for b in r["broken"]], ["docs/A.md#example"])

    def test_balanced_parentheses_in_link_destinations(self):
        r = self.run_check({
            "README.md": '[a](docs/example(v2).md) [b](docs/example(v2).md#ok "Title") '
                         '[c](docs/missing(a(b)).md) [d](<docs/file (v2).md>)\n',
            "docs/example(v2).md": "# Ok\n",
            "docs/file (v2).md": "# Also ok\n",
            "docs/missing(a(b": "A truncated destination must not count.\n",
        })
        self.assertEqual(r["links"], 4)
        self.assertEqual([b["target"] for b in r["broken"]], ["docs/missing(a(b)).md"])

    def test_escaped_parentheses_are_part_of_the_destination(self):
        r = self.run_check({
            "README.md": r"[a](docs/missing\(.md) [b](docs/end\).md) [c](docs/v(2\)).md)"
                         "\n" r"[ref]: docs/ref\(v2\).md" "\n",
            "docs/end).md": "# End\n",
            "docs/v(2)).md": "# Nested\n",
            "docs/ref(v2).md": "# Reference\n",
        })
        self.assertEqual(r["links"], 4)
        self.assertEqual([b["target"] for b in r["broken"]], ["docs/missing(.md"])

    def test_multiline_code_spans_hide_examples_but_preserve_real_anchors(self):
        r = self.run_check({
            "README.md": '[fake](#example) [real](#real)\n'
                         'Show ``code with ` inside\n'
                         '<a id="example"></a> [ignored](missing.md)\n'
                         'end`` <a id="real"></a> [missing](other.md)\n',
        })
        self.assertEqual(r["links"], 3)
        self.assertEqual([(b["line"], b["target"]) for b in r["broken"]], [(1, "#example"), (4, "other.md")])

    def test_unmatched_ticks_do_not_mask_links_in_other_paragraphs(self):
        r = self.run_check({"README.md": "unclosed `span\n\n[real](missing.md) `end\n"})
        self.assertEqual([b["target"] for b in r["broken"]], ["missing.md"])

    def test_escaped_backticks_do_not_open_code_spans(self):
        r = self.run_check({
            "README.md": r"Escaped \` [real](missing.md) \`" "\n"
                         r"Two slashes \\`[example](ignored.md)`" "\n",
        })
        self.assertEqual([b["target"] for b in r["broken"]], ["missing.md"])
        self.assertEqual(r["links"], 1)

    def test_code_spans_do_not_cross_markdown_blocks(self):
        for start, boundary in (("- ", "- "), ("1. ", "2. "), ("  + ", "  * "),
                                ("", "> "), ("", "---\n"), ("> - ", "> - ")):
            with self.subTest(start=start, boundary=boundary):
                r = self.run_check({"README.md": f"{start}open `span\n{boundary}[real](missing.md) `end\n"})
                self.assertEqual([b["target"] for b in r["broken"]], ["missing.md"])

    def test_code_spans_cannot_hide_a_link_in_another_table_row(self):
        for edge in ("|", ""):
            with self.subTest(edge=edge):
                rows = ["Name | Link", ":--- | ---:", "one | `open",
                        "two | [real](missing.md) `end", "three | `[example](ignored.md)`"]
                r = self.run_check({"README.md": "\n".join(f"{edge}{row}{edge}" for row in rows)})
                self.assertEqual(r["links"], 1)
                self.assertEqual([(b["line"], b["target"]) for b in r["broken"]], [(4, "missing.md")])

    def test_json_cli_and_exit_code(self):
        tmp, root = make_repo({"README.md": "[x](gone.md)\n"})
        self.addCleanup(tmp.cleanup)
        import contextlib
        import io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = cdl.main(["--json", "--root", str(root)])
        self.assertEqual(rc, 1)
        self.assertEqual(json.loads(buf.getvalue())["broken"][0]["target"], "gone.md")

    def test_traversal_and_unc_paths_rejected(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        outer = Path(tmp.name)
        (outer / "outside.md").write_text("# Secret\n", encoding="utf-8")
        repo = outer / "repo"
        repo.mkdir()
        unc = "".join(["\\\\", "server", "\\share\\file.md"])
        drive = "".join(["C", ":/outside.md"])
        (repo / "README.md").write_text(
            f"[a](../outside.md#secret) [b]({unc}) [c](/../outside.md) [d]({drive})\n",
            encoding="utf-8",
        )
        r = cdl.check(repo)
        self.assertEqual(len(r["broken"]), 4)
        self.assertTrue(all(b["error"] == "path escapes repository root" for b in r["broken"]))

    def test_symlinks_rejected_for_discovery_and_destinations(self):
        from unittest.mock import patch

        tmp, root = make_repo({
            "README.md": "[link](docs/sym.md) [nested](docs/linked_dir/real.md) [q](docs/real.md?q=a\\b)\n",
            "docs/sym.md": "# Sym\n",
            "docs/linked_dir/real.md": "# Nested\n",
            "docs/real.md": "# Real\n",
        })
        self.addCleanup(tmp.cleanup)
        sym_path = (root / "docs" / "sym.md").resolve()
        sym_dir = (root / "docs" / "linked_dir").resolve()
        real_is_symlink = Path.is_symlink

        def fake_is_symlink(self_path):
            try:
                resolved = self_path.resolve()
                if resolved in (sym_path, sym_dir):
                    return True
            except OSError:
                pass
            return real_is_symlink(self_path)

        with patch.object(Path, "is_symlink", fake_is_symlink):
            discovered = cdl.doc_files(root)
            self.assertNotIn(sym_path, discovered)
            r = cdl.check(root)
        self.assertEqual(len(r["broken"]), 2)
        self.assertEqual([b["target"] for b in r["broken"]], ["docs/sym.md", "docs/linked_dir/real.md"])
        self.assertTrue(all(b["error"] == "symlink target not allowed" for b in r["broken"]))

    def test_invalid_utf8_source_and_target_do_not_crash(self):
        tmp, root = make_repo({"README.md": "[bad](docs/bad.md#sec)\n"})
        self.addCleanup(tmp.cleanup)
        (root / "docs").mkdir(exist_ok=True)
        (root / "docs" / "bad.md").write_bytes(b"\xff\xfe\x00# Sec\n")
        r = cdl.check(root)
        errors = {(b["file"], b["error"]) for b in r["broken"]}
        self.assertIn(("README.md", "unreadable target file"), errors)
        self.assertIn(("docs/bad.md", "unreadable file"), errors)

    def test_fence_with_trailing_text_does_not_close_block(self):
        r = self.run_check({
            "README.md": "```md\n```still-inside\n[ignored](missing.md)\n```\n",
        })
        self.assertEqual(r["broken"], [])
        self.assertEqual(r["links"], 0)


class RepoDocsTests(unittest.TestCase):
    def test_repo_docs_have_no_broken_links(self):
        result = cdl.check(ROOT)
        self.assertGreater(result["files"], 0)
        self.assertEqual(result["broken"], [], json.dumps(result["broken"], indent=2))


if __name__ == "__main__":
    unittest.main()
