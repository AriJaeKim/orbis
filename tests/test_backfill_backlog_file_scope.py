"""Unit tests for tools/backfill_backlog_file_scope.py."""
import io
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools/backfill_backlog_file_scope.py"
POLICY = ROOT / "tools/conflict_policy.json"

sys.path.insert(0, str(ROOT))
try:
    from tools import backfill_backlog_file_scope as backfill
finally:
    sys.path.pop(0)


def write_tree(root, files):
    for rel, content in files.items():
        target = root / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")


class BackfillAndConflictTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.repo = Path(temp.name) / "repo"
        cls.repo.mkdir()
        write_tree(cls.repo, {
            "rust/Cargo.toml": "[workspace]\n",
            "rust/Cargo.lock": "# lock\n",
            "rust/crates/fw-core/Cargo.toml": "[package]\nname = 'fw-core'\n",
            "rust/crates/fw-core/src/lib.rs": "pub fn core() {}\n",
            "rust/crates/fw-daemon/Cargo.toml": "[package]\nname = 'fw-daemon'\n",
            "rust/crates/fw-daemon/src/lib.rs": "pub mod backlog;\n",
            "rust/crates/fw-daemon/src/backlog/queue.rs": "pub fn enqueue() {}\n",
            "rust/crates/fw-daemon/src/http/resource_lookup.rs": "pub fn lookup() {}\n",
            "rust/crates/fw-daemon/src/store_registry.rs": "pub const STORES: usize = 1;\n",
            "tools/conflict_policy.json": POLICY.read_text(encoding="utf-8"),
            "tools/verify.py": "print('verify')\n",
            "tools/alpha.py": "ALPHA = 1\n",
            "tests/test_alpha.py": "TEST = 1\n",
            "src/alpha.rs": "pub fn a() {}\n",
            "src/beta.rs": "pub fn b() {}\n",
            "src/app/mod.rs": "pub fn app() {}\n",
            "src/apple/mod.rs": "pub fn apple() {}\n",
            "src/handlers/auth.rs": "pub fn auth() {}\n",
            "src/handlers/session.rs": "pub fn session() {}\n",
            "docs/ARCHITECTURE_MAP.md": "# Map\n",
            "docs/FEATURE_CATALOG.md": "# Catalog\n",
            "docs/catalog/domains/alpha.json": "{}\n",
            "docs/catalog/domains/beta.json": "{}\n",
            "docs/catalog/overrides/manual.json": "{}\n",
            "desktop/src/generated/v1-client.ts": "export const v1 = 1;\n",
        })

    def run_inproc(self, payload, *flags, expected_code=0, repo=None):
        target_repo = self.repo if repo is None else repo
        with tempfile.TemporaryDirectory() as tmp:
            bpath = Path(tmp) / "backlog.json"
            if isinstance(payload, bytes):
                bpath.write_bytes(payload)
            elif isinstance(payload, str):
                bpath.write_text(payload, encoding="utf-8")
            else:
                bpath.write_text(json.dumps(payload, indent=2), encoding="utf-8")
            buf = io.StringIO()
            argv = ["--repo", str(target_repo), "--policy", str(POLICY), *flags, str(bpath)]
            with mock.patch("sys.stdout", buf):
                code = backfill.main(argv)
            self.assertEqual(code, expected_code, buf.getvalue())
            report = json.loads(buf.getvalue())
            disk = bpath.read_bytes()
        return report, disk

    def test_01_infer_explicit_repo_paths_globs_and_dotted_modules(self):
        items = [{
            "id": "BL-101",
            "title": "Update src/alpha.rs and `src/handlers/*.rs` for auth flow",
            "notes": "Run `python -m unittest tests.test_alpha` with tools.alpha; "
                     "see https://example.com/org/repo/pull/9 and branch feat/auth-v2 or /v1/auth.",
        }]
        report, _ = self.run_inproc(items, "--dry-run")
        self.assertEqual(
            report["backfilled"]["BL-101"],
            ["src/alpha.rs", "src/handlers/*.rs", "tests/test_alpha.py", "tools/alpha.py"],
        )

    def test_02_infer_crate_names_and_narrow_path_precedence(self):
        items = [
            {"id": "BL-102", "title": "Refactor retry backoff in `fw-core`"},
            {
                "id": "BL-103",
                "title": "Fix queue cursor in fw-daemon (rust/crates/fw-daemon/src/backlog/queue.rs)",
            },
        ]
        report, _ = self.run_inproc(items, "--dry-run")
        self.assertEqual(report["backfilled"]["BL-102"], ["rust/crates/fw-core/**"])
        self.assertEqual(
            report["backfilled"]["BL-103"],
            ["rust/crates/fw-daemon/src/backlog/queue.rs"],
        )

    def test_03_infer_unique_basenames_and_hub_suffixes_rejects_ambiguous(self):
        items = [
            {"id": "BL-104", "title": "Register store in `store_registry.rs` and http/resource_lookup.rs"},
            {"id": "BL-105", "title": "Clean up imports in lib.rs"},
        ]
        report, _ = self.run_inproc(items, "--dry-run", expected_code=1)
        self.assertEqual(
            report["backfilled"]["BL-104"],
            [
                "rust/crates/fw-daemon/src/http/resource_lookup.rs",
                "rust/crates/fw-daemon/src/store_registry.rs",
            ],
        )
        item_104 = next(entry for entry in report["items"] if entry["id"] == "BL-104")
        self.assertEqual(
            item_104["hub_locks"],
            [
                "rust/crates/fw-daemon/src/http/resource_lookup.rs",
                "rust/crates/fw-daemon/src/store_registry.rs",
            ],
        )
        self.assertEqual(report["unresolved"], ["BL-105"])

    def test_04_infer_new_file_parent_glob_vs_allow_new_files(self):
        items = [{"id": "BL-106", "title": "Add tools/new_checker.py and tests/test_new_checker.py"}]
        default_rep, _ = self.run_inproc(items, "--dry-run")
        self.assertEqual(default_rep["backfilled"]["BL-106"], ["tests/**", "tools/**"])

        new_rep, _ = self.run_inproc(items, "--dry-run", "--allow-new-files")
        self.assertEqual(
            new_rep["backfilled"]["BL-106"],
            ["tests/test_new_checker.py", "tools/new_checker.py"],
        )

    def test_05_validate_rejects_nonexistent_paths_and_unmatched_globs(self):
        cases = [
            ["src/does_not_exist.rs"],
            ["missing_dir/file.rs"],
            ["src/*.cobol"],
        ]
        for bad_scope in cases:
            with self.subTest(scope=bad_scope):
                items = [{"id": "BL-107", "title": "Bad scope", "file_scope": bad_scope}]
                report, _ = self.run_inproc(items, "--check", expected_code=1)
                self.assertIn("BL-107", report["invalid_scopes"])

    def test_06_fail_closed_on_path_escapes_and_whole_repo_wildcards(self):
        escapes = [
            ["../secret.txt"],
            ["src/../../etc/passwd"],
            ["/etc/passwd"],
            ["C:\\Windows\\System32\\cmd.exe"],
            ["."],
            ["**"],
            [""],
            ["src/bad\x00file.rs"],
            ["src/[unclosed.rs"],
            ["src/{unclosed.rs"],
            [f"src/f{i}.rs" for i in range(65)],
        ]
        for bad_scope in escapes:
            with self.subTest(scope=bad_scope[:2]):
                items = [{"id": "BL-108", "title": "Escape", "file_scope": bad_scope}]
                report, _ = self.run_inproc(items, "--check", expected_code=2)
                self.assertFalse(report["ok"])
                self.assertTrue(report["error"])

    def test_07_fail_closed_on_invalid_json_duplicate_keys_and_bad_schema(self):
        bad_payloads = [
            "{not valid json",
            b'[{"id": "BL-1", "title": "\xff\xfe"}]',
            '[{"id": "BL-1", "score": NaN, "file_scope": ["src/alpha.rs"]}]',
            '[{"id": "BL-1", "id": "BL-2", "file_scope": ["src/alpha.rs"]}]',
            [{"id": "BL-DUP", "file_scope": ["src/alpha.rs"]}, {"id": "BL-DUP", "file_scope": ["src/beta.rs"]}],
            [{"title": "missing id", "file_scope": ["src/alpha.rs"]}],
            [{"id": "BL-1", "file_scope": "src/alpha.rs"}],
            {"unexpected_root": []},
        ]
        for payload in bad_payloads:
            with self.subTest(payload=repr(payload)[:40]):
                report, _ = self.run_inproc(payload, "--check", expected_code=2)
                self.assertFalse(report["ready"])
                self.assertIn("error", report)

    def test_08_check_mode_detects_missing_and_unnormalized_scopes_without_writing(self):
        missing = [{"id": "BL-109", "title": "Update src/alpha.rs"}]
        rep_missing, raw_before = self.run_inproc(missing, "--check", expected_code=1)
        self.assertEqual(rep_missing["missing_scopes"], ["BL-109"])
        self.assertEqual(json.loads(raw_before.decode("utf-8")), missing)

        unnorm = [{"id": "BL-110", "title": "Normalize", "file_scope": ["./src\\alpha.rs", "SRC/alpha.rs"]}]
        rep_unnorm, _ = self.run_inproc(unnorm, "--check", expected_code=1)
        self.assertEqual(rep_unnorm["normalized_updates"], {"BL-110": ["src/alpha.rs"]})

        clean = [{"id": "BL-110", "title": "Clean", "file_scope": ["src/alpha.rs"]}]
        rep_clean, _ = self.run_inproc(clean, "--check", expected_code=0)
        self.assertTrue(rep_clean["ok"])

    def test_09_dry_run_previews_backfill_without_modifying_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            bpath = Path(tmp) / "wave.json"
            original = '[{"id": "BL-111", "title": "Touch tools/verify.py"}]\n'
            bpath.write_text(original, encoding="utf-8")
            proc = subprocess.run(
                [
                    sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT),
                    "--dry-run", "--repo", str(self.repo), "--policy", str(POLICY), str(bpath),
                ],
                capture_output=True, encoding="utf-8", timeout=20,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            report = json.loads(proc.stdout)
            self.assertFalse(report["applied"])
            self.assertEqual(report["backfilled"], {"BL-111": ["tools/verify.py"]})
            self.assertEqual(bpath.read_text(encoding="utf-8"), original)

    def test_10_apply_atomic_utf8_write_preserves_envelope_and_is_idempotent(self):
        with tempfile.TemporaryDirectory() as tmp:
            bpath = Path(tmp) / "snapshot.json"
            envelope = {
                "counts": {"total": 2},
                "next_cursor": "0.P0.2",
                "items": [
                    {"id": "BL-112", "title": "Café metrics in src/alpha.rs"},
                    {"id": "BL-113", "title": "Normalize — path", "file_scope": ["./src\\beta.rs"]},
                ],
            }
            bpath.write_text(json.dumps(envelope), encoding="utf-8")

            proc1 = subprocess.run(
                [
                    sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT),
                    "--apply", "--repo", str(self.repo), "--policy", str(POLICY), "--backlog", str(bpath),
                ],
                capture_output=True, encoding="utf-8", timeout=20,
            )
            self.assertEqual(proc1.returncode, 0, proc1.stderr)
            rep1 = json.loads(proc1.stdout)
            self.assertTrue(rep1["applied"])
            self.assertEqual([p.name for p in Path(tmp).iterdir()], ["snapshot.json"])

            written_bytes = bpath.read_bytes()
            saved = json.loads(written_bytes.decode("utf-8"))
            self.assertEqual(saved["counts"], {"total": 2})
            self.assertEqual(saved["next_cursor"], "0.P0.2")
            self.assertIn("Café", saved["items"][0]["title"])
            self.assertEqual(saved["items"][0]["file_scope"], ["src/alpha.rs"])
            self.assertEqual(saved["items"][1]["file_scope"], ["src/beta.rs"])

            buf = io.StringIO()
            with mock.patch("sys.stdout", buf):
                code_check = backfill.main(["--check", "--repo", str(self.repo), "--policy", str(POLICY), str(bpath)])
            self.assertEqual(code_check, 0, buf.getvalue())

            buf2 = io.StringIO()
            with mock.patch("sys.stdout", buf2):
                code_apply2 = backfill.main(["--apply", "--repo", str(self.repo), "--policy", str(POLICY), str(bpath)])
            self.assertEqual(code_apply2, 0)
            self.assertFalse(json.loads(buf2.getvalue())["applied"])
            self.assertEqual(bpath.read_bytes(), written_bytes)

    def test_11_apply_transactional_on_unresolved_or_conflict_and_allow_partial(self):
        with tempfile.TemporaryDirectory() as tmp:
            bpath = Path(tmp) / "partial.json"
            items = [
                {"id": "BL-114", "title": "Update src/alpha.rs"},
                {"id": "BL-115", "title": "Vague investigation with no paths"},
            ]
            initial = json.dumps(items).encode("utf-8")
            bpath.write_bytes(initial)

            buf = io.StringIO()
            with mock.patch("sys.stdout", buf):
                code = backfill.main(["--apply", "--repo", str(self.repo), "--policy", str(POLICY), str(bpath)])
            self.assertEqual(code, 1)
            self.assertFalse(json.loads(buf.getvalue())["applied"])
            self.assertEqual(bpath.read_bytes(), initial)

            buf_part = io.StringIO()
            with mock.patch("sys.stdout", buf_part):
                code_part = backfill.main([
                    "--apply", "--allow-partial", "--repo", str(self.repo), "--policy", str(POLICY), str(bpath),
                ])
            self.assertEqual(code_part, 1)
            self.assertTrue(json.loads(buf_part.getvalue())["applied"])
            updated = json.loads(bpath.read_text(encoding="utf-8"))
            self.assertEqual(updated[0]["file_scope"], ["src/alpha.rs"])
            self.assertNotIn("file_scope", updated[1])

    def test_12_rejects_symlink_or_reparse_target_and_repo_symlink_escape(self):
        with tempfile.TemporaryDirectory() as tmp:
            bpath = Path(tmp) / "backlog.json"
            bpath.write_text(json.dumps([{"id": "BL-116", "file_scope": ["src/alpha.rs"]}]), encoding="utf-8")
            orig = backfill.common.is_reparse_or_symlink
            with mock.patch.object(
                backfill.common, "is_reparse_or_symlink",
                side_effect=lambda p: Path(p).name == "backlog.json" or orig(p),
            ):
                buf = io.StringIO()
                with mock.patch("sys.stdout", buf):
                    code = backfill.main(["--apply", "--repo", str(self.repo), "--policy", str(POLICY), str(bpath)])
                self.assertEqual(code, 2)
                self.assertIn("symlink", json.loads(buf.getvalue())["error"])

            fake_repo = Path(tmp) / "fake_repo"
            write_tree(fake_repo, {"src/ok.rs": "ok\n", "escape/link.rs": "secret\n"})
            with mock.patch.object(
                backfill.common, "is_reparse_or_symlink",
                side_effect=lambda p: Path(p).name == "escape" or orig(p),
            ):
                rep, _ = self.run_inproc(
                    [{"id": "BL-117", "file_scope": ["escape/link.rs"]}],
                    "--check", expected_code=2, repo=fake_repo,
                )
                self.assertIn("symlink", rep["error"])

    def test_13_intra_wave_exact_file_collision_case_insensitive(self):
        items = [
            {"id": "BL-201", "title": "Slice A", "file_scope": ["src/alpha.rs"]},
            {"id": "BL-202", "title": "Slice B", "file_scope": ["SRC\\ALPHA.RS"]},
        ]
        report, _ = self.run_inproc(items, "--check-conflicts", expected_code=1)
        pair = report["conflicts"]["pairs"][0]
        self.assertEqual(pair["status"], "conflict")
        self.assertEqual(pair["collision_types"], ["file"])
        self.assertEqual(pair["file_collisions"], ["src/alpha.rs"])

    def test_14_intra_wave_directory_prefix_and_glob_collisions_respect_boundaries(self):
        blocked_items = [
            {"id": "BL-203", "title": "Handlers", "file_scope": ["src/handlers/**"]},
            {"id": "BL-204", "title": "Auth", "file_scope": ["src/handlers/auth.rs"]},
        ]
        rep_blocked, _ = self.run_inproc(blocked_items, "--check-conflicts", expected_code=1)
        pair = rep_blocked["conflicts"]["pairs"][0]
        self.assertEqual(pair["status"], "conflict")
        self.assertEqual(pair["collision_types"], ["directory_prefix"])
        self.assertEqual(pair["directory_prefix_collisions"], ["src/handlers/auth.rs"])

        sibling_items = [
            {"id": "BL-205", "title": "App", "file_scope": ["src/app"]},
            {"id": "BL-206", "title": "Apple", "file_scope": ["src/apple"]},
        ]
        rep_clean, _ = self.run_inproc(sibling_items, "--check-conflicts", expected_code=0)
        self.assertTrue(rep_clean["conflicts"]["ready"])
        self.assertEqual(rep_clean["conflicts"]["pairs"][0]["status"], "clean")

    def test_15_intra_wave_hub_lock_direct_and_encompassed_collisions(self):
        direct_hub = [
            {"id": "BL-207", "title": "Dep A", "file_scope": ["rust/Cargo.toml"]},
            {"id": "BL-208", "title": "Dep B", "file_scope": ["rust/Cargo.toml"]},
        ]
        rep_direct, _ = self.run_inproc(direct_hub, "--check-conflicts", expected_code=1)
        pair_d = rep_direct["conflicts"]["pairs"][0]
        self.assertEqual(pair_d["collision_types"], ["file", "hub_lock"])
        self.assertEqual(pair_d["hub_lock_collisions"], ["rust/Cargo.toml"])

        encompassed = [
            {"id": "BL-209", "title": "Tools glob A", "file_scope": ["tools/**"]},
            {"id": "BL-210", "title": "Tools glob B", "file_scope": ["tools/*.py"]},
        ]
        rep_enc, _ = self.run_inproc(encompassed, "--check-conflicts", expected_code=1)
        pair_e = rep_enc["conflicts"]["pairs"][0]
        self.assertIn("directory_prefix", pair_e["collision_types"])
        self.assertIn("hub_lock", pair_e["collision_types"])
        self.assertIn("tools/verify.py", pair_e["hub_lock_collisions"])

    def test_16_per_domain_catalog_shards_clean_while_same_shard_blocks(self):
        disjoint_shards = [
            {"id": "BL-211", "file_scope": ["docs/catalog/domains/alpha.json", "docs/FEATURE_CATALOG.md"]},
            {"id": "BL-212", "file_scope": ["docs/catalog/domains/beta.json", "docs/FEATURE_CATALOG.md"]},
        ]
        rep_ok, _ = self.run_inproc(disjoint_shards, "--check-conflicts", expected_code=0)
        self.assertEqual(rep_ok["conflicts"]["pairs"][0]["status"], "generated_only")

        same_shard = [
            {"id": "BL-213", "file_scope": ["docs/catalog/domains/alpha.json"]},
            {"id": "BL-214", "file_scope": ["docs/catalog/domains/alpha.json"]},
        ]
        rep_bad, _ = self.run_inproc(same_shard, "--check-conflicts", expected_code=1)
        self.assertEqual(
            rep_bad["conflicts"]["pairs"][0]["hub_lock_collisions"],
            ["docs/catalog/domains/alpha.json"],
        )

    def test_17_generated_artifacts_exempt_while_hard_source_overrides_block(self):
        gen_only = [
            {"id": "BL-215", "file_scope": ["src/alpha.rs", "docs/ARCHITECTURE_MAP.md", "desktop/src/generated/**"]},
            {"id": "BL-216", "file_scope": ["src/beta.rs", "docs/ARCHITECTURE_MAP.md", "desktop/src/generated/v1-client.ts"]},
        ]
        rep_gen, _ = self.run_inproc(gen_only, "--check-conflicts", expected_code=0)
        pair_g = rep_gen["conflicts"]["pairs"][0]
        self.assertEqual(pair_g["status"], "generated_only")
        self.assertEqual(
            pair_g["generated_artifacts"],
            ["desktop/src/generated/v1-client.ts", "docs/ARCHITECTURE_MAP.md"],
        )

        hard_override = [
            {"id": "BL-217", "file_scope": ["docs/catalog/overrides/manual.json"]},
            {"id": "BL-218", "file_scope": ["docs/catalog/overrides/**"]},
        ]
        rep_hard, _ = self.run_inproc(hard_override, "--check-conflicts", expected_code=1)
        self.assertEqual(
            rep_hard["conflicts"]["pairs"][0]["hard_source"],
            ["docs/catalog/overrides/manual.json"],
        )

    def test_18_terminal_items_other_repos_and_wave_filters_isolated(self):
        items = [
            {"id": "BL-219", "repo": "example-org/sample-repo", "slice_id": "W13", "file_scope": ["src/alpha.rs"]},
            {"id": "BL-220", "repo": "example-org/sample-repo", "slice_id": "W13", "status": "done", "file_scope": ["src/alpha.rs"]},
            {"id": "BL-221", "repo": "example-org/sample-repo", "slice_id": "W13", "terminal_receipt_json": {"ok": True}, "file_scope": ["src/alpha.rs"]},
            {"id": "BL-222", "repo": "example-org/other-repo", "slice_id": "W13", "file_scope": ["src/alpha.rs"]},
            {"id": "BL-223", "repo": "example-org/sample-repo", "slice_id": "W14", "file_scope": ["src/alpha.rs"]},
        ]
        report, _ = self.run_inproc(items, "--check-conflicts", "--wave", "W13", expected_code=0)
        self.assertEqual(report["conflicts"]["checked_items"], ["BL-219", "BL-222"])
        self.assertEqual(report["conflicts"]["pairs"], [])

    def test_23_glob_syntax_is_validated_per_segment(self):
        bad = [
            "src/{a/b,c}.rs", "src/[a/b].rs", "src/[!].rs", "src/[^].rs", "src/[].rs", "src/a].rs",
            "src/a}.rs", "src/[[a].rs", "src/{a,{b}}.rs", "src/{a,[b]}.rs", "src/[{].rs",
        ]
        for pattern in bad:
            with self.subTest(pattern=pattern):
                items = [{"id": "BL-1", "file_scope": [pattern]}]
                report, _ = self.run_inproc(items, "--check", expected_code=2)
                self.assertIn("glob", report["error"])
        # Direct matcher calls must also fail closed instead of looping or raising re.error.
        for segment in ("[abc", "{abc", "a[", "[!]", "[^]", "[]"):
            with self.subTest(segment=segment), self.assertRaises(backfill.FailClosedError):
                backfill.common.glob_match(f"src/{segment}", "src/a")
        self.assertTrue(backfill.common.glob_match("src/[!x].{rs,py}", "src/a.rs"))

    def test_24_whole_repo_wildcards_rejected_and_never_inferred(self):
        for pattern in ("**/**", "**/*", "*/**", "*", "*/*", "./**/", "**/?*"):
            with self.subTest(pattern=pattern):
                items = [{"id": "BL-1", "file_scope": [pattern]}]
                report, _ = self.run_inproc(items, "--check", expected_code=2)
                self.assertIn("whole-repository", report["error"])
        with tempfile.TemporaryDirectory() as tmp:
            write_tree(Path(tmp), {"README.md": "root\n"})
            items = [{"id": "BL-2", "title": "Bullets", "notes": "Fix:\n* first\n* second"}]
            report, _ = self.run_inproc(items, "--dry-run", expected_code=1, repo=Path(tmp))
        self.assertEqual(report["unresolved"], ["BL-2"])

    def test_25_glob_matching_a_symlink_fails_even_with_other_matches(self):
        orig = backfill.common.is_reparse_or_symlink
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            write_tree(repo, {"src/ok.rs": "ok\n", "src/link.rs": "x\n", "src/vendored/ok.rs": "x\n"})
            for linked, patterns in (
                ("link.rs", ["src/*.rs", "src/**", "SRC/l?nk.rs"]),
                ("vendored", ["src/*", "src/*/ok.rs", "src/vend*/**", "src/vendored/*.rs"]),
            ):
                with mock.patch.object(
                    backfill.common, "is_reparse_or_symlink",
                    side_effect=lambda p, name=linked: Path(p).name == name or orig(p),
                ):
                    for pattern in patterns:
                        with self.subTest(pattern=pattern):
                            items = [{"id": "BL-1", "file_scope": [pattern]}]
                            report, _ = self.run_inproc(items, "--check", expected_code=2, repo=repo)
                            self.assertIn("symlink", report["error"])

    def test_26_glob_hub_locks_cover_narrower_catalog_shards(self):
        shard = "docs/catalog/domains/alpha.json"
        for broad in ("docs/catalog/domains/**", "docs/catalog/domains/*.json", "docs/catalog", "docs/**"):
            with self.subTest(scope=broad):
                items = [{"id": "BL-1", "file_scope": [broad]}, {"id": "BL-2", "file_scope": [shard]}]
                report, _ = self.run_inproc(items, "--check-conflicts", expected_code=1)
                self.assertTrue(report["items"][0]["hub_locks"])
                pair = report["conflicts"]["pairs"][0]
                self.assertIn("hub_lock", pair["collision_types"])
                self.assertIn(shard, pair["hub_lock_collisions"])
        policy = backfill.common.load_conflict_policy(POLICY)
        locks = backfill.common.item_hub_locks
        self.assertEqual(locks(["docs/**"], policy), locks(["docs/catalog/**"], policy))
        self.assertEqual(backfill.common.shared_hub_locks(
            locks(["docs/catalog/domains/a*.json"], policy), locks(["docs/catalog/domains/beta.json"], policy),
        ), set())
        self.assertEqual(locks(["docs/*.md", "src/**"], policy), [])

    def test_27_git_ref_characters_exclude_pathspec_and_search_syntax(self):
        for ref in (":/search", "HEAD:path", "a=b", "a?b", "a<b", "a,b", "a;b"):
            with self.subTest(ref=ref):
                with self.assertRaises(backfill.FailClosedError):
                    backfill.validate_git_ref(ref)
        for ref in ("feat/x-1", "release+2", "user@host", "fix#12"):
            self.assertEqual(backfill.validate_git_ref(ref), ref)

    def test_28_apply_wraps_write_errors_and_skips_rewrite_without_changes(self):
        with tempfile.TemporaryDirectory() as tmp:
            bpath = Path(tmp) / "backlog.json"
            compact = b'[{"id":"BL-1","file_scope":["src/alpha.rs"]}]'
            bpath.write_bytes(compact)
            argv = ["--apply", "--repo", str(self.repo), "--policy", str(POLICY), str(bpath)]
            with mock.patch("sys.stdout", io.StringIO()) as buf:
                self.assertEqual(backfill.main(argv), 0, buf.getvalue())
            self.assertFalse(json.loads(buf.getvalue())["applied"])
            self.assertEqual(bpath.read_bytes(), compact)

            pending = b'[{"id":"BL-1","title":"Update src/alpha.rs"}]'
            bpath.write_bytes(pending)
            with mock.patch.object(backfill.common.os, "replace", side_effect=PermissionError("locked")):
                with mock.patch("sys.stdout", io.StringIO()) as buf:
                    self.assertEqual(backfill.main(argv), 2, buf.getvalue())
            self.assertIn("failed writing", json.loads(buf.getvalue())["error"])
            self.assertEqual(bpath.read_bytes(), pending)
            self.assertEqual([p.name for p in Path(tmp).iterdir()], ["backlog.json"])

    def test_29_deeply_nested_json_fails_closed(self):
        report, _ = self.run_inproc("[" * 500_000 + "]" * 500_000, "--check", expected_code=2)
        self.assertIn("nested too deeply", report["error"])

    def test_30_only_fixed_darwin_system_aliases_are_tolerated(self):
        common = backfill.common
        with mock.patch.object(common.os.path, "realpath", return_value="/private/var"):
            with mock.patch.object(common.sys, "platform", "darwin"):
                self.assertTrue(common.is_darwin_system_alias(PurePosixPath("/var")))
                self.assertFalse(common.is_darwin_system_alias(PurePosixPath("/var/folders/link")))
                self.assertFalse(common.is_darwin_system_alias(PurePosixPath("/tmp")))
            with mock.patch.object(common.sys, "platform", "linux"):
                self.assertFalse(common.is_darwin_system_alias(PurePosixPath("/var")))


class GitMergeTreeConflictTests(unittest.TestCase):
    @classmethod
    def git(cls, *args):
        return subprocess.check_output(
            ["git", *args], cwd=cls.repo, env=cls.env, timeout=15
        ).decode("utf-8").strip()

    @classmethod
    def commit_branch(cls, branch, files):
        if branch != "base":
            cls.git("switch", "--quiet", "-c", branch, "base")
        write_tree(cls.repo, files)
        cls.git("add", ".")
        cls.git("commit", "--quiet", "-m", branch)

    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.repo = Path(temp.name) / "git_repo"
        cls.repo.mkdir()
        cls.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        cls.env.update(
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_AUTHOR_NAME="Fixture",
            GIT_COMMITTER_NAME="Fixture",
            GIT_AUTHOR_EMAIL="fixture@example.com",
            GIT_COMMITTER_EMAIL="fixture@example.com",
        )
        cls.git("init", "--quiet", "--initial-branch=base", "--template=")
        cls.commit_branch("base", {
            "src/a.rs": "pub fn a() {}\n",
            "src/b.rs": "pub fn b() {}\n",
            "src/shared.rs": "line1\nline2\nline3\n",
            "before/existing.rs": "pub fn existing() {}\n",
            "docs/ARCHITECTURE_MAP.md": "old map\n",
            "desktop/src/generated/v1-client.ts": "export const v = 0;\n",
        })
        cls.commit_branch("feat/conflict-a", {
            "src/a.rs": "pub fn a() { /* a */ }\n",
            "src/shared.rs": "left_edit\nline2\nline3\n",
        })
        cls.commit_branch("feat/conflict-b", {
            "src/b.rs": "pub fn b() { /* b */ }\n",
            "src/shared.rs": "right_edit\nline2\nline3\n",
        })
        cls.commit_branch("feat/clean-b", {
            "src/b.rs": "pub fn b_clean() {}\n",
        })
        cls.commit_branch("feat/gen-a", {
            "src/a.rs": "pub fn gen_a() {}\n",
            "docs/ARCHITECTURE_MAP.md": "map A\n",
            "desktop/src/generated/v1-client.ts": "export const v = 1;\n",
        })
        cls.commit_branch("feat/gen-b", {
            "src/b.rs": "pub fn gen_b() {}\n",
            "docs/ARCHITECTURE_MAP.md": "map B\n",
            "desktop/src/generated/v1-client.ts": "export const v = 2;\n",
        })
        cls.commit_branch("feat/dir-add", {
            "before/added.rs": "pub fn added() {}\n",
        })
        cls.git("switch", "--quiet", "-c", "feat/dir-rename", "base")
        cls.git("mv", "before", "after")
        cls.git("commit", "--quiet", "-m", "rename dir")
        cls.git("switch", "--quiet", "--orphan", "unrelated-root")
        write_tree(cls.repo, {"unrelated.txt": "root\n"})
        cls.git("add", "unrelated.txt")
        cls.git("commit", "--quiet", "-m", "orphan")
        cls.git("switch", "--quiet", "base")

    def run_git_tool(self, items, *flags, expected_code=0):
        with tempfile.TemporaryDirectory() as tmp:
            bpath = Path(tmp) / "wave.json"
            bpath.write_text(json.dumps(items), encoding="utf-8")
            buf = io.StringIO()
            argv = ["--repo", str(self.repo), "--policy", str(POLICY), "--merge-tree", *flags, str(bpath)]
            with mock.patch("sys.stdout", buf):
                code = backfill.main(argv)
            self.assertEqual(code, expected_code, buf.getvalue())
            return json.loads(buf.getvalue())

    def test_19_git_merge_tree_detects_undeclared_content_conflict_without_mutating_repo(self):
        def repo_snapshot():
            return (
                self.git("rev-parse", "HEAD"),
                self.git("status", "--porcelain"),
                self.git("ls-files", "--stage"),
                self.git("count-objects", "-v"),
            )

        before = repo_snapshot()
        items = [
            {"id": "BL-301", "branch": "feat/conflict-a", "file_scope": ["src/a.rs"]},
            {"id": "BL-302", "branch": "feat/conflict-b", "file_scope": ["src/b.rs"]},
        ]
        report = self.run_git_tool(items, "--base", "base", expected_code=1)
        self.assertEqual(repo_snapshot(), before)
        pair = report["conflicts"]["pairs"][0]
        self.assertEqual(pair["status"], "conflict")
        self.assertIn("merge_tree", pair["collision_types"])
        self.assertEqual(pair["merge_conflicts"], ["src/shared.rs"])
        self.assertEqual(pair["hard_source"], ["src/shared.rs"])
        self.assertEqual(pair["collision_types"], ["file", "merge_tree"])
        self.assertEqual(pair["file_collisions"], ["src/shared.rs"])
        self.assertEqual(pair["directory_prefix_collisions"], [])

        clean_items = [
            {"id": "BL-301", "branch": "feat/conflict-a", "file_scope": ["src/a.rs", "src/shared.rs"]},
            {"id": "BL-303", "branch": "feat/clean-b", "file_scope": ["src/b.rs"]},
        ]
        clean_rep = self.run_git_tool(clean_items, "--base", "base", expected_code=0)
        self.assertTrue(clean_rep["conflicts"]["ready"])
        self.assertEqual(clean_rep["conflicts"]["pairs"][0]["merge_conflicts"], [])

    def test_20_git_merge_tree_detects_directory_rename_conflict_with_auto_merge_base(self):
        items = [
            {"id": "BL-304", "file_scope": ["src/a.rs"]},
            {"id": "BL-305", "file_scope": ["src/b.rs"]},
        ]
        report = self.run_git_tool(
            items,
            "--ref", "BL-304=feat/dir-add",
            "--ref", "BL-305=feat/dir-rename",
            expected_code=1,
        )
        pair = report["conflicts"]["pairs"][0]
        self.assertEqual(pair["status"], "conflict")
        self.assertIn("merge_tree", pair["collision_types"])
        self.assertEqual(pair["merge_conflicts"], ["after/added.rs"])

    def test_21_git_merge_tree_generated_only_conflict_is_non_blocking(self):
        items = [
            {"id": "BL-306", "branch": "feat/gen-a", "file_scope": ["src/a.rs"]},
            {"id": "BL-307", "branch": "feat/gen-b", "file_scope": ["src/b.rs"]},
        ]
        report = self.run_git_tool(items, "--base", "base", expected_code=0)
        pair = report["conflicts"]["pairs"][0]
        self.assertEqual(pair["status"], "generated_only")
        self.assertEqual(
            pair["merge_conflicts"],
            ["desktop/src/generated/v1-client.ts", "docs/ARCHITECTURE_MAP.md"],
        )
        self.assertEqual(pair["collision_types"], [])

    def test_22_git_merge_tree_fails_closed_on_bad_refs_missing_commits_or_wrong_base(self):
        bad_cases = [
            ([{"id": "BL-1", "branch": "--upload-pack=evil", "file_scope": ["src/a.rs"]}], ()),
            ([{"id": "BL-1", "branch": "base..feat/clean-b", "file_scope": ["src/a.rs"]}], ()),
            ([{"id": "BL-1", "branch": "bad.lock", "file_scope": ["src/a.rs"]}], ()),
            ([{"id": "BL-1", "branch": "refs/heads/does-not-exist", "file_scope": ["src/a.rs"]}], ()),
            ([{"id": "BL-1", "file_scope": ["src/a.rs"]}], ("--ref", "UNKNOWN=base")),
            ([{"id": "BL-1", "branch": "unrelated-root", "file_scope": ["src/a.rs"]}], ("--base", "base")),
        ]
        for items, extra_flags in bad_cases:
            with self.subTest(items=items, flags=extra_flags):
                report = self.run_git_tool(items, *extra_flags, expected_code=2)
                self.assertFalse(report["ready"])
                self.assertTrue(report["error"])

    def test_31_blank_branch_and_head_sha_are_ignored(self):
        items = [
            {"id": "BL-1", "branch": "   ", "head_sha": "", "file_scope": ["src/a.rs"]},
            {"id": "BL-2", "branch": "feat/clean-b", "head_sha": " ", "file_scope": ["src/b.rs"]},
        ]
        report = self.run_git_tool(items, "--base", "base")
        self.assertEqual(list(report["conflicts"]["heads"]), ["BL-2"])

    def test_32_cross_repo_items_are_filtered_before_ref_resolution(self):
        def item(item_id, repo, branch, path):
            return {"id": item_id, "repo": repo, "branch": branch, "file_scope": [path]}

        local = [
            item("BL-1", "example-org/sample-repo", "feat/conflict-a", "src/a.rs"),
            item("BL-2", "Sample-Repo", "feat/clean-b", "src/b.rs"),
        ]
        foreign = item("BL-3", "example-org/other-repo", "only-exists-elsewhere", "src/a.rs")
        # Several repos and no origin to tell them apart: refuse rather than guess.
        report = self.run_git_tool([*local, foreign], "--base", "base", expected_code=2)
        self.assertIn("origin", report["error"])

        self.git("remote", "add", "origin", "git@example.com:Example-Org/Sample-Repo.git")
        self.addCleanup(self.git, "remote", "remove", "origin")
        report = self.run_git_tool([*local, foreign], "--base", "base")
        conflicts = report["conflicts"]
        self.assertEqual(sorted(conflicts["heads"]), ["BL-1", "BL-2"])
        self.assertEqual(conflicts["merge_tree_skipped"], ["BL-3"])
        self.assertEqual([(p["left"], p["right"]) for p in conflicts["pairs"]], [("BL-1", "BL-2")])
        # A wave with nothing for this checkout must not report a successful probe.
        report = self.run_git_tool([foreign], "--base", "base", expected_code=2)
        self.assertIn("no selected item", report["error"])


if __name__ == "__main__":
    unittest.main()
