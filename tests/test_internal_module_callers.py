"""Deterministic unit tests for internal Rust module & desktop component caller checks."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools import feature_reality as reality, internal_module_callers as imc
    from tools.wiring_ratchet import check_shrink_only, wiring_debt
finally:
    sys.path.pop(0)


def _write_files(root, files):
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")


class RealRepoInternalModuleTests(unittest.TestCase):
    def test_real_repo_passes_ratchet_and_known_wired_modules(self):
        matrix = reality.check_internal_wiring()
        daemon = matrix["Rust internal modules (fw-daemon)"]
        core = matrix["Rust internal modules (fw-core)"]
        meters = matrix["Rust internal modules (fw-meters)"]
        desktop = matrix[imc.DESKTOP_SURFACE]

        for mod in ("decision_model", "shell_env", "due_hint"):
            self.assertEqual(daemon.get(mod), imc.LIVE, f"fw-daemon::{mod}")
        for mod in ("repetition_guard", "skills_guard"):
            self.assertEqual(core.get(mod), imc.LIVE, f"fw-core::{mod}")
        # #[cfg(test)]-only modules declared in lib.rs must not appear in the production inventory.
        self.assertNotIn("rag_golden_eval", daemon)
        self.assertNotIn("rag_fts_merge_bench", daemon)
        self.assertGreater(len(meters), 0)
        self.assertEqual(desktop.get("CommandPalette.tsx"), imc.LIVE)
        self.assertEqual(desktop.get("SubagentInspectorDrawer.tsx"), imc.LIVE)

    def test_baseline_digest_matches_pinned_initial_sha(self):
        baseline = json.loads(imc.DEBT_BASELINE.read_text(encoding="utf-8"))
        self.assertEqual(imc.debt_digest(baseline), imc.INITIAL_DEBT_SHA256)

    def test_shallow_ci_rejects_tampered_baseline(self):
        baseline = json.loads(imc.DEBT_BASELINE.read_text(encoding="utf-8"))
        surface = "Rust internal modules (fw-core)"
        tampered = {
            **baseline,
            surface: {
                **baseline[surface],
                imc.BUILT: sorted([*baseline[surface][imc.BUILT], "synthetic_fake_mod"]),
            },
        }
        env = {"GITHUB_BASE_REF": "nonexistent-branch-for-test", "WIRING_BASE_SHA": ""}
        with mock.patch.dict("os.environ", env, clear=False):
            with self.assertRaisesRegex(ValueError, "unexpected wiring debt baseline"):
                imc.check_base_debt(tampered)
        # Matching pinned initial SHA passes in shallow CI without base ref.
        with mock.patch.dict("os.environ", env, clear=False):
            imc.check_base_debt(baseline)


class SyntheticRustCallerTests(unittest.TestCase):
    def test_test_bench_comment_and_string_refs_do_not_count(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "rust/crates/fw-daemon/src/lib.rs": "\n".join([
                    "pub mod wired_direct;",
                    "mod wired_reexport;",
                    "mod unused_reexport;",
                    "pub mod only_test_called;",
                    "pub mod only_bench_called;",
                    "pub mod only_comment_and_string;",
                    "pub mod only_cfg_test_file_called;",
                    "pub mod self_referential;",
                    "pub mod after_cfg_test_field;",
                    "#[cfg(test)]",
                    "mod external_test_mod;",
                    "pub use wired_reexport::LIVE_SYM;",
                    "pub use unused_reexport::DEAD_SYM;",
                ]),
                "rust/crates/fw-daemon/src/wired_direct.rs": "pub fn run() {}",
                "rust/crates/fw-daemon/src/wired_reexport.rs": "pub const LIVE_SYM: u8 = 1;",
                "rust/crates/fw-daemon/src/unused_reexport.rs": "pub const DEAD_SYM: u8 = 2;",
                "rust/crates/fw-daemon/src/only_test_called.rs": "pub fn f() {}",
                "rust/crates/fw-daemon/src/only_bench_called.rs": "pub fn f() {}",
                "rust/crates/fw-daemon/src/only_comment_and_string.rs": "pub fn f() {}",
                "rust/crates/fw-daemon/src/only_cfg_test_file_called.rs": "pub fn f() {}",
                "rust/crates/fw-daemon/src/after_cfg_test_field.rs": "pub struct Hint;",
                "rust/crates/fw-daemon/src/self_referential.rs": "pub fn a() { crate::self_referential::b(); } pub fn b() {}",
                "rust/crates/fw-daemon/src/external_test_mod.rs": "pub fn t() { crate::only_cfg_test_file_called::f(); }",
                "rust/crates/fw-daemon/src/caller.rs": """
                    struct Store {
                        #[cfg(test)]
                        counter: usize,
                        hint: crate::after_cfg_test_field::Hint,
                    }
                    #[cfg(all(unix, not(test)))]
                    pub fn prod_call() {
                        crate::wired_direct::run();
                        // crate::only_comment_and_string::f();
                        /* outer /* crate::only_comment_and_string::f(); */ still comment */
                        let _s = "crate::only_comment_and_string::f()";
                        let _r = r#"crate::only_comment_and_string::f()"#;
                    }
                    #[cfg(test)]
                    mod tests {
                        #[test]
                        fn t() { crate::only_test_called::f(); }
                    }
                    #[cfg(all(test, unix))]
                    fn unix_test_only() { crate::only_test_called::f(); }
                """,
                "rust/crates/fw-daemon/src/main.rs": "fn main() { let _ = fw_daemon::LIVE_SYM; }",
                "rust/crates/fw-daemon/tests/integration.rs": "fn it() { fw_daemon::only_test_called::f(); }",
                "rust/crates/fw-daemon/benches/perf.rs": "fn b() { fw_daemon::only_bench_called::f(); }",
                "rust/crates/fw-daemon/src/caller_tests.rs": "fn ct() { crate::only_test_called::f(); }",
            })
            matrix = imc.rust_internal_modules(root)
            daemon = matrix["Rust internal modules (fw-daemon)"]
            self.assertNotIn("external_test_mod", daemon)
            self.assertEqual(daemon["wired_direct"], imc.LIVE)
            self.assertEqual(daemon["wired_reexport"], imc.LIVE)
            self.assertEqual(daemon["after_cfg_test_field"], imc.LIVE)
            for unwired in (
                "unused_reexport",
                "only_test_called",
                "only_bench_called",
                "only_comment_and_string",
                "only_cfg_test_file_called",
                "self_referential",
            ):
                self.assertEqual(daemon[unwired], imc.BUILT, unwired)

    def test_cross_crate_tauri_and_super_chain_callers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "rust/crates/fw-core/src/lib.rs": "pub mod from_tauri;\npub mod from_super;\npub mod orphan;\n",
                "rust/crates/fw-core/src/from_tauri.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/from_super.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/orphan.rs": "pub fn nope() {}",
                "rust/crates/fw-core/src/nested/leaf.rs": "pub fn call() { super::super::from_super::ok(); }",
                "desktop/src-tauri/src/lib.rs": "pub fn boot() { fw_core::from_tauri::ok(); }",
            })
            core = imc.rust_internal_modules(root)["Rust internal modules (fw-core)"]
            self.assertEqual(core, {
                "from_tauri": imc.LIVE,
                "from_super": imc.LIVE,
                "orphan": imc.BUILT,
            })


class SyntheticDesktopComponentTests(unittest.TestCase):
    def test_desktop_components_ignore_tests_comments_strings_and_type_only_imports(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "desktop/src/components/index.tsx": "export * from './LiveDirect';",
                "desktop/src/components/LiveDirect.tsx": "export function LiveDirect() { return null; }",
                "desktop/src/components/LiveDynamic.tsx": "export function LiveDynamic() { return null; }",
                "desktop/src/components/OnlyTest.tsx": "export function OnlyTest() { return null; }",
                "desktop/src/components/OnlyType.tsx": "export type Foo = string; export function OnlyType() { return null; }",
                "desktop/src/components/OnlyComment.tsx": "export function OnlyComment() { return null; }",
                "desktop/src/components/OnlyTest.test.tsx": 'import { OnlyTest } from "./OnlyTest";',
                "desktop/src/components/OnlyTest.spec.tsx": 'import { OnlyTest } from "./OnlyTest";',
                "desktop/src/__tests__/all.tsx": 'import { OnlyTest } from "../components/OnlyTest";',
                "desktop/src/App.tsx": """
                    import { LiveDirect } from "./components/LiveDirect";
                    import type { Foo } from "./components/OnlyType";
                    import { type Foo as Bar } from "./components/OnlyType";
                    // import { OnlyComment } from "./components/OnlyComment";
                    /* import { OnlyComment } from "./components/OnlyComment"; */
                    const fake = 'import { OnlyComment } from "./components/OnlyComment"';
                    const dyn = () => import("./components/LiveDynamic");
                    export const App = () => [LiveDirect, dyn, fake];
                """,
            })
            desktop = imc.desktop_top_level_components(root)
            self.assertEqual(desktop, {
                "LiveDirect.tsx": imc.LIVE,
                "LiveDynamic.tsx": imc.LIVE,
                "OnlyTest.tsx": imc.BUILT,
                "OnlyType.tsx": imc.BUILT,
                "OnlyComment.tsx": imc.BUILT,
            })


class RatchetEnforcementTests(unittest.TestCase):
    def test_new_uncalled_module_fails_shrink_passes_stale_debt_fails(self):
        initial_matrix = {
            "Rust internal modules (fw-core)": {"alpha": imc.BUILT, "beta": imc.LIVE},
            imc.DESKTOP_SURFACE: {"Widget.tsx": imc.BUILT},
        }
        initial_debt = wiring_debt(initial_matrix)
        imc.check_internal_wiring(initial_matrix, initial_debt, check_base=False)

        # Adding a new uncalled module fails the ratchet.
        added_matrix = {
            "Rust internal modules (fw-core)": {"alpha": imc.BUILT, "beta": imc.LIVE, "gamma": imc.BUILT},
            imc.DESKTOP_SURFACE: {"Widget.tsx": imc.BUILT},
        }
        with self.assertRaisesRegex(ValueError, r"Rust internal modules \(fw-core\) / gamma"):
            imc.check_internal_wiring(added_matrix, initial_debt, check_base=False)
        with self.assertRaisesRegex(ValueError, r"Remove additions to docs/internal_module_wiring_debt\.json"):
            check_shrink_only(wiring_debt(added_matrix), initial_debt, label=imc.DEBT_LABEL)

        # Wiring an existing unwired module without removing it from debt fails (stale debt entry).
        wired_matrix = {
            "Rust internal modules (fw-core)": {"alpha": imc.LIVE, "beta": imc.LIVE},
            imc.DESKTOP_SURFACE: {"Widget.tsx": imc.BUILT},
        }
        with self.assertRaisesRegex(ValueError, r"Remove cleared entries from docs/internal_module_wiring_debt\.json"):
            imc.check_internal_wiring(wired_matrix, initial_debt, check_base=False)

        # Removing the newly wired module from debt passes both exact match and shrink-only checks.
        shrunk_debt = wiring_debt(wired_matrix)
        imc.check_internal_wiring(wired_matrix, shrunk_debt, check_base=False)
        check_shrink_only(shrunk_debt, initial_debt, label=imc.DEBT_LABEL)


if __name__ == "__main__":
    unittest.main()
