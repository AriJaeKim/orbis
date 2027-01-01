"""Unit and parity tests for tools.atlas_sources."""
from __future__ import annotations

import os
from pathlib import Path
import re
import sys
import tempfile
import tracemalloc
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools import atlas_sources, generate_architecture_map as atlas  # noqa: E402


def _legacy_entry_points(crate: Path) -> list[str]:
    src = crate / "src"
    if not src.is_dir():
        return []
    files = sorted(
        p.relative_to(src).as_posix()
        for p in src.rglob("*.rs")
        if re.fullmatch(r"[\w/-]+\.rs", p.relative_to(src).as_posix())
    )
    file_set = set(files)
    entries = [k for k in ("lib.rs", "main.rs") if k in file_set]
    entries.extend(k for k in files if k.startswith("bin/"))
    return entries


def _write(path: Path, content: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


class CrateEntryPointTests(unittest.TestCase):
    def test_matches_legacy_filter_case_order_and_absent_dirs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)

            absent = base / "no-src"
            absent.mkdir()
            self.assertEqual(atlas_sources.crate_entry_points(absent), [])

            lib_only = base / "lib-only"
            _write(lib_only / "src/lib.rs", "")
            _write(lib_only / "src/nested/mod.rs", "")
            self.assertEqual(
                atlas_sources.crate_entry_points(lib_only),
                _legacy_entry_points(lib_only),
            )

            full = base / "full"
            _write(full / "src/main.rs", "")
            _write(full / "src/lib.rs", "")
            _write(full / "src/bin/zebra.rs", "")
            _write(full / "src/bin/alpha.rs", "")
            _write(full / "src/bin/nested/tool.rs", "")
            _write(full / "src/bin/bad.name.rs", "")
            _write(full / "src/bin/UPPER.RS", "")
            _write(full / "src/bin/note.txt", "")
            _write(full / "src/other/ignored.rs", "")
            self.assertEqual(
                atlas_sources.crate_entry_points(full),
                ["lib.rs", "main.rs", "bin/alpha.rs", "bin/nested/tool.rs", "bin/zebra.rs"],
            )
            self.assertEqual(
                atlas_sources.crate_entry_points(full),
                _legacy_entry_points(full),
            )

    def test_never_recursively_scans_non_bin_src(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp) / "crate"
            _write(crate / "src/lib.rs", "")
            _write(crate / "src/deep/sub/module.rs", "")
            _write(crate / "src/bin/runner.rs", "")
            _write(crate / "src/bin/extra/helper.rs", "")

            walk_roots: list[Path] = []
            real_walk = os.walk

            def spy_walk(top, *args, **kwargs):
                walk_roots.append(Path(top).resolve())
                return real_walk(top, *args, **kwargs)

            with (
                mock.patch.object(os, "walk", side_effect=spy_walk),
                mock.patch.object(Path, "rglob", side_effect=AssertionError("rglob forbidden")),
            ):
                entries = atlas_sources.crate_entry_points(crate)

            self.assertEqual(entries, ["lib.rs", "bin/extra/helper.rs", "bin/runner.rs"])
            self.assertEqual(walk_roots, [(crate / "src/bin").resolve()])

    def test_skips_os_walk_when_bin_dir_absent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp) / "crate"
            _write(crate / "src/main.rs", "")
            _write(crate / "src/handlers/http.rs", "")

            with (
                mock.patch.object(os, "walk", side_effect=AssertionError("walk forbidden")),
                mock.patch.object(Path, "rglob", side_effect=AssertionError("rglob forbidden")),
            ):
                entries = atlas_sources.crate_entry_points(crate)

            self.assertEqual(entries, ["main.rs"])

    def test_exact_lowercase_casing_on_src_entries(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp) / "crate"
            _write(crate / "src/LIB.RS", "")
            _write(crate / "src/Main.rs", "")
            _write(crate / "src/BIN/tool.rs", "")

            with (
                mock.patch.object(os, "walk", side_effect=AssertionError("walk forbidden")),
                mock.patch.object(Path, "rglob", side_effect=AssertionError("rglob forbidden")),
            ):
                entries = atlas_sources.crate_entry_points(crate)

            self.assertEqual(entries, [])

    def test_matches_real_workspace_crates(self) -> None:
        crates_dir = ROOT / "rust/crates"
        legacy_rows = atlas.workspace_rows()
        for row in legacy_rows:
            crate_name = row[0]
            crate_dir = crates_dir / crate_name
            if not crate_dir.is_dir():
                matches = [
                    p
                    for p in crates_dir.iterdir()
                    if p.is_dir()
                    and (p / "Cargo.toml").is_file()
                    and re.search(r'(?m)^name\s*=\s*"' + re.escape(crate_name) + r'"',
                                  (p / "Cargo.toml").read_text(encoding="utf-8"))
                ]
                self.assertEqual(len(matches), 1, f"Missing crate dir for {crate_name}")
                crate_dir = matches[0]
            expected = [item.strip("`") for item in row[2].split(", ") if item]
            self.assertEqual(
                atlas_sources.crate_entry_points(crate_dir),
                expected,
                f"Entry-point mismatch for {crate_name}",
            )


class WebAssetReaderTests(unittest.TestCase):
    def _build_fixture(self, root: Path) -> None:
        _write(
            root / "web/index.html",
            "\n".join(
                [
                    '<nav class="desktop-nav">',
                    '  <button data-tab="now">Now</button>',
                    '  <button data-tab="queue">Queue</button>',
                    "</nav>",
                    '<script id="mainApp" src="/assets/bundles/app.js"></script>',
                    '<script src="/assets/bundles/secondary.js"></script>',
                    '<script id="utilScript" src="/assets/app-util.js"></script>',
                    '<script src="/assets/app-util.js"></script>',
                    '<script id="inlineBlock">window.__fwInline = 1;</script>',
                    '<link rel="lazy-script" href="/assets/lazy-panel.js">',
                    '<div class="setting-group is-fold-card">',
                    "  <!-- ignored comment -->",
                    "  <summary><span>Fold Title</span></summary>",
                    "</div>",
                    '<div id="settingsCompanionGroup">',
                    '  <div class="setting-name">Companion Name</div>',
                    "</div>",
                ]
            )
            + "\n",
        )
        _write(
            root / "web/assets/bundles/app.js",
            "//#part parts/shared.js\n//#part parts/main.js\n",
        )
        _write(
            root / "web/assets/bundles/secondary.js",
            "//#part parts/shared.js\n//#part parts/other.js\n",
        )
        _write(
            root / "web/assets/bundles/parts/shared.js",
            "window.__fwShared = () => {};\n"
            'el("div", "setting-group-label", "Shared Group");\n'
            'import("/assets/dyn-feature.js");\n'
            'import("/assets/generated/skip-me.js");\n',
        )
        _write(
            root / "web/assets/bundles/parts/main.js",
            "window.__fwMain = true;\n"
            'make("summary", "Main &amp; More", "setting-group-label");\n',
        )
        _write(
            root / "web/assets/bundles/parts/other.js",
            "window.__fwOther = 2;\n"
            'el("div", { class: "setting-group-label", style: "x" }, ["Other Group"]);\n',
        )
        _write(
            root / "web/assets/app-util.js",
            "window.__fwUtil = 3;\n",
        )
        _write(
            root / "web/assets/lazy-panel.js",
            'window.__fwLazy = 4;\nimport("/assets/dyn-feature.js");\n',
        )
        _write(
            root / "web/assets/dyn-feature.js",
            "window.__fwDyn = 5;\n",
        )

    def test_single_read_per_unique_physical_script(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._build_fixture(root)
            counts: dict[Path, int] = {}

            def counting_read(path: Path) -> str:
                key = path.resolve()
                counts[key] = counts.get(key, 0) + 1
                return key.read_text(encoding="utf-8")

            reader = atlas_sources.WebAssetReader(root, reader=counting_read)
            tabs, settings, scripts, contracts = reader.web_inventory()

            self.assertEqual(list(tabs.keys()), ["now", "queue"])
            self.assertEqual(
                list(settings.keys()),
                [
                    "Shared Group",
                    "Main & More",
                    "Other Group",
                    "Fold Title",
                    "Companion Name",
                ],
            )
            self.assertEqual(
                scripts,
                [
                    ["mainApp", "`__fwMain`, `__fwShared`"],
                    ["utilScript", "`__fwUtil`"],
                    ["inlineBlock", "`__fwInline`"],
                ],
            )
            self.assertEqual(
                contracts,
                [
                    "__fwDyn",
                    "__fwInline",
                    "__fwLazy",
                    "__fwMain",
                    "__fwOther",
                    "__fwShared",
                    "__fwUtil",
                ],
            )
            self.assertTrue(counts)
            for path, read_count in counts.items():
                self.assertEqual(read_count, 1, f"{path} was read {read_count} times")

    def test_no_stale_reads_after_fixture_edits(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._build_fixture(root)

            first = atlas_sources.WebAssetReader(root).web_inventory()
            self.assertNotIn("__fwUpdated", first[3])
            self.assertNotIn("Updated Group", first[1])

            _write(
                root / "web/assets/bundles/parts/main.js",
                "window.__fwMain = true;\n"
                "window.__fwUpdated = true;\n"
                'make("summary", "Updated Group", "setting-group-label");\n',
            )

            second = atlas_sources.WebAssetReader(root).web_inventory()
            self.assertIn("__fwUpdated", second[3])
            self.assertIn("Updated Group", second[1])
            self.assertNotIn("Main & More", second[1])

            # Standalone read_web_asset also reflects edits with no global cache.
            joined = atlas_sources.read_web_asset(root, "assets/bundles/app.js")
            self.assertIn("__fwUpdated", joined)

    def test_non_part_bundle_and_direct_part_read_once(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write(root / "web/assets/bundles/standalone.js", "window.__fwStandalone = 1;\n")
            _write(root / "web/assets/bundles/parts/shared.js", "window.__fwPart = 1;\n")
            _write(root / "web/assets/bundles/wrapper.js", "//#part parts/shared.js\n")
            _write(
                root / "web/index.html",
                '<script src="/assets/bundles/standalone.js"></script>\n'
                '<script src="/assets/bundles/wrapper.js"></script>\n'
                '<script src="/assets/bundles/parts/shared.js"></script>\n',
            )

            counts: dict[Path, int] = {}

            def counting_read(path: Path) -> str:
                key = path.resolve()
                counts[key] = counts.get(key, 0) + 1
                return key.read_text(encoding="utf-8")

            reader = atlas_sources.WebAssetReader(root, reader=counting_read)
            _, _, _, contracts = reader.web_inventory()
            self.assertEqual(contracts, ["__fwPart", "__fwStandalone"])
            for path, read_count in counts.items():
                self.assertEqual(read_count, 1, f"{path} was read {read_count} times")

    def test_asset_settings_evidence_slices(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write(
                root / "web/assets/settings.js",
                "// before A\n"
                'el("div", "setting-group-label", "Group A");\n'
                "const a = 1;\n"
                "// before B\n"
                'el("div", "setting-group-label", "Group B");\n'
                "const b = 2;\n",
            )
            slices = dict(
                atlas_sources.asset_settings(root, '<script src="/assets/settings.js"></script>')
            )
            self.assertEqual(list(slices.keys()), ["Group A", "Group B"])
            self.assertEqual(slices["Group A"][0], "// before A")
            self.assertIn("const a = 1;", slices["Group A"][1])
            self.assertNotIn("const b = 2;", slices["Group A"][1])
            self.assertEqual(slices["Group B"][0], "// before B")
            self.assertIn("const b = 2;", slices["Group B"][1])

    def test_tracemalloc_releases_raw_script_text(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            part_payload = ("// " + ("x" * 200) + "\n") * 1000  # ~204 KB per part
            total_raw = 0
            part_lines = []
            for idx in range(5):
                text = f"window.__fwBig{idx} = {idx};\n{part_payload}"
                total_raw += len(text)
                _write(root / f"web/assets/bundles/parts/big{idx}.js", text)
                part_lines.append(f"//#part parts/big{idx}.js")
            _write(root / "web/assets/bundles/big.js", "\n".join(part_lines) + "\n")
            _write(
                root / "web/index.html",
                '<script id="bigBundle" src="/assets/bundles/big.js"></script>\n',
            )

            tracemalloc.start()
            try:
                reader = atlas_sources.WebAssetReader(root)
                _, _, _, contracts = reader.web_inventory()
                current, peak = tracemalloc.get_traced_memory()
            finally:
                tracemalloc.stop()

            self.assertEqual(contracts, [f"__fwBig{idx}" for idx in range(5)])
            # Raw text must be released after each part instead of pinned as a joined bundle.
            self.assertLess(current, total_raw * 0.1)
            self.assertLess(peak, total_raw * 0.75)

    def test_real_repo_web_inventory_parity_single_read_and_memory(self) -> None:
        legacy_tabs, legacy_settings, legacy_scripts, legacy_contracts = atlas.web_inventory()
        page = (ROOT / "web/index.html").read_text(encoding="utf-8")
        legacy_dynamic = atlas.dynamic_assets(page)

        counts: dict[Path, int] = {}

        def counting_read(path: Path) -> str:
            key = path.resolve()
            counts[key] = counts.get(key, 0) + 1
            return key.read_text(encoding="utf-8")

        reader = atlas_sources.WebAssetReader(ROOT, reader=counting_read)
        tabs, settings, scripts, contracts = reader.web_inventory()
        dynamic = reader.dynamic_assets(page)

        self.assertEqual(tabs, legacy_tabs)
        self.assertEqual(settings, legacy_settings)
        self.assertEqual(scripts, legacy_scripts)
        self.assertEqual(contracts, legacy_contracts)
        self.assertEqual(dynamic, legacy_dynamic)
        self.assertTrue(counts)
        for path, read_count in counts.items():
            self.assertEqual(read_count, 1, f"{path} was read {read_count} times")

        tracemalloc.start()
        try:
            atlas.web_inventory()
            _, legacy_peak = tracemalloc.get_traced_memory()
        finally:
            tracemalloc.stop()

        tracemalloc.start()
        try:
            atlas_sources.WebAssetReader(ROOT).web_inventory()
            _, new_peak = tracemalloc.get_traced_memory()
        finally:
            tracemalloc.stop()

        self.assertLessEqual(new_peak, legacy_peak * 1.05)


if __name__ == "__main__":
    unittest.main()
