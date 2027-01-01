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
    from tools import feature_reality as reality, internal_module_callers as imc, wiring_ratchet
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

        for mod in ("decision_model", "shell_env", "due_hint", "push_notify", "webhooks", "webhook_triggers"):
            self.assertEqual(daemon.get(mod), imc.LIVE, f"fw-daemon::{mod}")
        for mod in ("repetition_guard", "skills_guard"):
            self.assertEqual(core.get(mod), imc.LIVE, f"fw-core::{mod}")
        # #[cfg(test)]-only modules declared in lib.rs must not appear in the production inventory.
        self.assertNotIn("rag_golden_eval", daemon)
        self.assertEqual(daemon.get("audit_chain"), imc.LIVE, "fw-daemon::audit_chain")
        self.assertNotIn("rag_fts_merge_bench", daemon)
        self.assertGreater(len(meters), 0)
        self.assertEqual(meters.get("transcript_reader"), imc.LIVE)
        self.assertEqual(desktop.get("CommandPalette.tsx"), imc.LIVE)
        self.assertEqual(desktop.get("SubagentInspectorDrawer.tsx"), imc.LIVE)

    def test_initial_debt_sha_fallback_and_legitimate_shrink_acceptance(self):
        self.assertRegex(imc.INITIAL_DEBT_SHA256, r"^[0-9a-f]{64}$")
        synthetic_base = {
            "Rust internal modules (fw-core)": {
                imc.BUILT: ["alpha", "beta"],
                "Partially Wired / Drifted": [],
                "Dead / Legacy": [],
            },
            imc.DESKTOP_SURFACE: {
                imc.BUILT: ["Widget.tsx"],
                "Partially Wired / Drifted": [],
                "Dead / Legacy": [],
            },
        }
        synthetic_shrunk = {
            "Rust internal modules (fw-core)": {
                imc.BUILT: ["alpha"],
                "Partially Wired / Drifted": [],
                "Dead / Legacy": [],
            },
            imc.DESKTOP_SURFACE: {
                imc.BUILT: ["Widget.tsx"],
                "Partially Wired / Drifted": [],
                "Dead / Legacy": [],
            },
        }
        synthetic_grown = {
            "Rust internal modules (fw-core)": {
                imc.BUILT: ["alpha", "beta", "gamma"],
                "Partially Wired / Drifted": [],
                "Dead / Legacy": [],
            },
            imc.DESKTOP_SURFACE: {
                imc.BUILT: ["Widget.tsx"],
                "Partially Wired / Drifted": [],
                "Dead / Legacy": [],
            },
        }
        pinned_sha = imc.debt_digest(synthetic_base)
        env = {"GITHUB_BASE_REF": "nonexistent-branch-for-test", "WIRING_BASE_SHA": ""}

        # Shallow CI without base ref rejects tampered baselines and accepts the pinned digest.
        with mock.patch.dict("os.environ", env, clear=False):
            with self.assertRaisesRegex(ValueError, "unexpected wiring debt baseline"):
                imc.check_base_debt(synthetic_grown, initial_sha256=pinned_sha)
            imc.check_base_debt(synthetic_base, initial_sha256=pinned_sha)

        # Legitimate debt reduction passes when base inventory has the unshrunk baseline.
        with tempfile.TemporaryDirectory() as tmp:
            baseline_file = Path(tmp) / "debt.json"
            baseline_file.write_text(json.dumps(synthetic_shrunk, indent=2), encoding="utf-8")
            shrunk_matrix = {
                "Rust internal modules (fw-core)": {"alpha": imc.BUILT, "beta": imc.LIVE},
                imc.DESKTOP_SURFACE: {"Widget.tsx": imc.BUILT},
            }
            with mock.patch.object(imc, "base_inventory", return_value=synthetic_base):
                imc.check_internal_wiring(
                    shrunk_matrix,
                    baseline_path=baseline_file,
                    initial_sha256=pinned_sha,
                    check_base=True,
                )
            with mock.patch.object(imc, "base_inventory", return_value=synthetic_base):
                with self.assertRaisesRegex(ValueError, "Remove additions"):
                    imc.check_base_debt(synthetic_grown, initial_sha256=pinned_sha)

        # When base lacks the file, base_inventory falls back to INITIAL_DEBT_SHA256 / pinned_initial().
        def fake_git(cmd, **_kwargs):
            if cmd[1] == "ls-tree":
                return ""
            if cmd[1] == "log":
                return "deadbeef\n"
            if cmd[1] == "show":
                return json.dumps(synthetic_base)
            raise AssertionError(f"unexpected git call: {cmd}")

        with mock.patch.dict("os.environ", {"WIRING_BASE_SHA": "abc123"}, clear=False):
            with mock.patch.object(wiring_ratchet.subprocess, "check_output", side_effect=fake_git):
                with mock.patch.object(wiring_ratchet, "matches_pin", return_value=True):
                    imc.check_base_debt(synthetic_shrunk, initial_sha256=pinned_sha)
                    with self.assertRaisesRegex(ValueError, "Remove additions"):
                        imc.check_base_debt(synthetic_grown, initial_sha256=pinned_sha)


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
                    "mod caller;",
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
                "rust/crates/fw-core/src/lib.rs": "pub mod from_tauri;\npub mod from_super;\npub mod orphan;\nmod nested;\n",
                "rust/crates/fw-core/src/from_tauri.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/from_super.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/orphan.rs": "pub fn nope() {}",
                "rust/crates/fw-core/src/nested/mod.rs": "mod leaf;",
                "rust/crates/fw-core/src/nested/leaf.rs": "pub fn call() { super::super::from_super::ok(); }",
                "desktop/src-tauri/src/lib.rs": "pub fn boot() { fw_core::from_tauri::ok(); }",
            })
            core = imc.rust_internal_modules(root)["Rust internal modules (fw-core)"]
            self.assertEqual(core["from_tauri"], imc.LIVE)
            self.assertEqual(core["from_super"], imc.LIVE)
            self.assertEqual(core["orphan"], imc.BUILT)

    def test_lib_mod_declaration_forms_and_inline_modules(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "rust/crates/fw-core/src/lib.rs": "\n".join([
                    "#[cfg(not(test))] mod cfg_not_test;",
                    "#[allow(dead_code)] pub mod same_line_attr;",
                    "mod first_inline_pair; pub mod second_inline_pair;",
                    "pub mod inline_mod { pub fn run() { super::cfg_not_test::ok(); crate::inline_mod::helper(); } pub fn helper() {} }",
                    "#[cfg(test)] mod excluded_test;",
                    "#[cfg(all (unix, test))] mod excluded_ws_test;",
                    "#[cfg(all(unix, all(feature = \"x\", test)))] mod excluded_nested_all_test;",
                ]),
                "rust/crates/fw-core/src/cfg_not_test.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/same_line_attr.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/first_inline_pair.rs": "pub fn ok() { crate::same_line_attr::ok(); }",
                "rust/crates/fw-core/src/second_inline_pair.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/main.rs": "fn main() { fw_core::second_inline_pair::ok(); }",
            })
            core = imc.rust_internal_modules(root)["Rust internal modules (fw-core)"]
            self.assertEqual(set(core), {
                "cfg_not_test",
                "same_line_attr",
                "first_inline_pair",
                "second_inline_pair",
                "inline_mod",
            })
            self.assertEqual(core["cfg_not_test"], imc.LIVE)
            self.assertEqual(core["same_line_attr"], imc.LIVE)
            self.assertEqual(core["second_inline_pair"], imc.LIVE)
            self.assertEqual(core["first_inline_pair"], imc.BUILT)
            self.assertEqual(core["inline_mod"], imc.BUILT)

    def test_rust_test_stripping_inner_cfg_test_attrs_and_consume_cfg_item(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "rust/crates/fw-core/src/lib.rs": "\n".join([
                    "pub mod only_standalone_test;",
                    "pub mod only_tokio_test;",
                    "pub mod only_core_test;",
                    "pub mod only_inner_cfg_file;",
                    "pub mod only_path_before_cfg;",
                    "pub mod only_inline_harness_helper;",
                    "pub mod only_const_generic_test;",
                    "pub mod only_cfg_if_test;",
                    "pub mod only_cfg_match_arm;",
                    "pub mod after_cfg_if;",
                    "pub mod after_cfg_if_lt_gt;",
                    "pub mod after_cfg_match_arm;",
                    "pub mod after_cfg_let;",
                    "mod inner_cfg_caller;",
                    "mod caller;",
                    "#[path = \"custom_test_helper.rs\"]",
                    "#[cfg(test)]",
                    "mod custom_test;",
                    "#[cfg(test)]",
                    "mod harness { mod helper; }",
                ]),
                **{
                    f"rust/crates/fw-core/src/{m}.rs": "pub fn f() {}"
                    for m in (
                        "only_standalone_test",
                        "only_tokio_test",
                        "only_core_test",
                        "only_inner_cfg_file",
                        "only_path_before_cfg",
                        "only_inline_harness_helper",
                        "only_const_generic_test",
                        "only_cfg_if_test",
                        "only_cfg_match_arm",
                        "after_cfg_if",
                        "after_cfg_if_lt_gt",
                        "after_cfg_match_arm",
                        "after_cfg_let",
                    )
                },
                "rust/crates/fw-core/src/inner_cfg_caller.rs": """
                    #![cfg(all (unix, all(feature = "z", test)))]
                    pub fn never_prod() { crate::only_inner_cfg_file::f(); }
                """,
                "rust/crates/fw-core/src/custom_test_helper.rs": "pub fn t() { crate::only_path_before_cfg::f(); }",
                "rust/crates/fw-core/src/harness/helper.rs": "pub fn t() { crate::only_inline_harness_helper::f(); }",
                "rust/crates/fw-core/src/caller.rs": """
                    #[test]
                    fn standalone() { crate::only_standalone_test::f(); }

                    #[allow(dead_code)]
                    #[tokio::test(flavor = "multi_thread")]
                    async fn async_t() { crate::only_tokio_test::f(); }

                    #[core::prelude::v1::test]
                    fn qualified_t() { crate::only_core_test::f(); }

                    #[cfg(test)]
                    fn const_gen() -> [u8; { 1 + 1 }] {
                        crate::only_const_generic_test::f();
                        [0; 2]
                    }

                    pub fn prod(flag: bool, x: Option<i32>, a: i32, b: i32) {
                        #[cfg(test)]
                        if flag {
                            crate::only_cfg_if_test::f();
                        }
                        crate::after_cfg_if::f();

                        #[cfg(test)]
                        if a < b {
                            crate::only_cfg_if_test::f();
                        }
                        if a > ::std::i32::MIN {
                            crate::after_cfg_if_lt_gt::f();
                        }

                        #[cfg(test)]
                        if <Foo<Bar> as Check<{ 1 + 2 }>>::ok() {
                            crate::only_cfg_if_test::f();
                        }

                        #[cfg(test)]
                        if check::<Foo<Bar>, { 1 + 2 }>() {
                            crate::only_cfg_if_test::f();
                        }

                        #[cfg(test)]
                        if check:: <Foo<Bar>, { 1 + 2 }>() {
                            crate::only_cfg_if_test::f();
                        }

                        #[cfg(test)]
                        let _cmp = a < b;
                        crate::after_cfg_let::f();

                        match x {
                            #[cfg(test)]
                            Some(_) => {
                                crate::only_cfg_match_arm::f();
                            }
                            None => crate::after_cfg_match_arm::f(),
                        }
                    }
                """,
            })
            core = imc.rust_internal_modules(root)["Rust internal modules (fw-core)"]
            for wired in ("after_cfg_if", "after_cfg_if_lt_gt", "after_cfg_match_arm", "after_cfg_let"):
                self.assertEqual(core[wired], imc.LIVE, wired)
            for unwired in (
                "only_standalone_test",
                "only_tokio_test",
                "only_core_test",
                "only_inner_cfg_file",
                "only_path_before_cfg",
                "only_inline_harness_helper",
                "only_const_generic_test",
                "only_cfg_if_test",
                "only_cfg_match_arm",
            ):
                self.assertEqual(core[unwired], imc.BUILT, unwired)

    def test_undeclared_rs_files_cannot_wire_modules_while_declared_tree_can(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "rust/crates/fw-core/src/lib.rs": "\n".join([
                    "pub mod only_undeclared;",
                    "pub mod via_path_mod;",
                    "pub mod via_bin_target;",
                    "pub mod via_include;",
                    "pub mod via_non_target_lib;",
                    "#[path = \"custom/declared_caller.rs\"]",
                    "mod custom_caller;",
                ]),
                "rust/crates/fw-core/src/only_undeclared.rs": "pub fn f() {}",
                "rust/crates/fw-core/src/via_path_mod.rs": "pub fn f() {}",
                "rust/crates/fw-core/src/via_bin_target.rs": "pub fn f() {}",
                "rust/crates/fw-core/src/via_include.rs": "pub fn f() {}",
                "rust/crates/fw-core/src/via_non_target_lib.rs": "pub fn f() {}",
                "rust/crates/fw-cli/src/lib.rs": "pub fn entry() { fw_core::via_non_target_lib::f(); }",
                "rust/crates/fw-core/src/stray_undeclared.rs": "pub fn fake() { crate::only_undeclared::f(); }",
                "rust/crates/fw-core/src/custom/declared_caller.rs": "\n".join([
                    "pub fn run() { crate::via_path_mod::f(); }",
                    'include!("included_part.rs");',
                ]),
                "rust/crates/fw-core/src/custom/included_part.rs": "pub fn inc() { crate::via_include::f(); }",
                "rust/crates/fw-core/src/bin/worker.rs": "fn main() { fw_core::via_bin_target::f(); }",
            })
            core = imc.rust_internal_modules(root)["Rust internal modules (fw-core)"]
            self.assertEqual(core["only_undeclared"], imc.BUILT)
            self.assertEqual(core["via_path_mod"], imc.LIVE)
            self.assertEqual(core["via_bin_target"], imc.LIVE)
            self.assertEqual(core["via_include"], imc.LIVE)
            self.assertEqual(core["via_non_target_lib"], imc.LIVE)

    def test_rust_escaped_newline_strings_inline_super_leading_colon_and_reexports(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "rust/crates/fw-core/src/lib.rs": "\n".join([
                    "pub mod only_escaped_str;",
                    "pub mod via_inline_super;",
                    "pub mod wrong_inline_super;",
                    "pub mod via_leading_colon;",
                    "mod sub_reexport;",
                    "mod glob_reexport;",
                    "mod unused_glob_reexport;",
                    "mod caller;",
                    "pub use sub_reexport::sub::{self, Bar};",
                    "pub use glob_reexport::*;",
                    "pub use unused_glob_reexport::*;",
                ]),
                "rust/crates/fw-core/src/only_escaped_str.rs": "pub fn f() {}",
                "rust/crates/fw-core/src/via_inline_super.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/wrong_inline_super.rs": "pub fn nope() {}",
                "rust/crates/fw-core/src/via_leading_colon.rs": "pub fn ok() {}",
                "rust/crates/fw-core/src/sub_reexport.rs": "pub mod sub { pub fn run() {} } pub struct Bar;",
                "rust/crates/fw-core/src/glob_reexport.rs": "pub fn glob_fn() {}",
                "rust/crates/fw-core/src/unused_glob_reexport.rs": "fn private_only() {}",
                "rust/crates/fw-core/src/caller.rs": (
                    'pub fn s() -> &\'static str { "foo\\\ncrate::only_escaped_str::f()" }\n'
                    "mod inner {\n"
                    "    pub fn run() {\n"
                    "        super::super::via_inline_super::ok();\n"
                    "        super::wrong_inline_super::nope();\n"
                    "    }\n"
                    "}\n"
                ),
                "rust/crates/fw-core/src/main.rs": "\n".join([
                    "use ::fw_core::{via_leading_colon};",
                    "fn main() {",
                    "    via_leading_colon::ok();",
                    "    fw_core::sub::run();",
                    "    fw_core::glob_fn();",
                    "    let _ = fw_core::private_only;",
                    "}",
                ]),
            })
            core = imc.rust_internal_modules(root)["Rust internal modules (fw-core)"]
            self.assertEqual(core["only_escaped_str"], imc.BUILT)
            self.assertEqual(core["via_inline_super"], imc.LIVE)
            self.assertEqual(core["wrong_inline_super"], imc.BUILT)
            self.assertEqual(core["via_leading_colon"], imc.LIVE)
            self.assertEqual(core["sub_reexport"], imc.LIVE)
            self.assertEqual(core["glob_reexport"], imc.LIVE)
            self.assertEqual(core["unused_glob_reexport"], imc.BUILT)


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

    def test_ts_statement_boundaries_type_queries_jsx_apostrophes_and_barrels(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_files(root, {
                "desktop/src/side.ts": "export const side = 1;",
                "desktop/src/components/BleedAfterExportFn.tsx": "export type T = number; export function BleedAfterExportFn() { return null; }",
                "desktop/src/components/BleedAfterExportType.tsx": "export type T = number; export function BleedAfterExportType() { return null; }",
                "desktop/src/components/BleedAfterSideEffect.tsx": "export type T = number; export function BleedAfterSideEffect() { return null; }",
                "desktop/src/components/TypeQueryOnly.tsx": "export type Q = string; export function TypeQueryOnly() { return null; }",
                "desktop/src/components/LiveAfterApostrophe.tsx": "export function LiveAfterApostrophe() { return null; }",
                "desktop/src/components/LiveSameLineApostrophe.tsx": "export function LiveSameLineApostrophe() { return null; }",
                "desktop/src/components/LiveTernaryDynamic.tsx": "export function LiveTernaryDynamic() { return null; }",
                "desktop/src/components/OnlyJsxText.tsx": "export function OnlyJsxText() { return null; }",
                "desktop/src/components/OnlyInUnimportedIndex.tsx": "export function OnlyInUnimportedIndex() { return null; }",
                "desktop/src/components/OnlyInUnimportedBarrel.tsx": "export function OnlyInUnimportedBarrel() { return null; }",
                "desktop/src/components/ViaImportedBarrel.tsx": "export function ViaImportedBarrel() { return null; }",
                "desktop/src/components/OrphanA.tsx": 'import { OrphanB } from "./OrphanB"; export const OrphanA = () => OrphanB;',
                "desktop/src/components/OrphanB.tsx": "export function OrphanB() { return null; }",
                "desktop/src/components/index.tsx": 'export * from "./OnlyInUnimportedIndex";',
                "desktop/src/deadBarrel.ts": 'export { OnlyInUnimportedBarrel } from "./components/OnlyInUnimportedBarrel";',
                "desktop/src/liveBarrel.ts": 'export { ViaImportedBarrel } from "./components/ViaImportedBarrel";',
                "desktop/src/App.tsx": """
                    import "./side"
                    import type { T as T3 } from "./components/BleedAfterSideEffect"
                    export function helper() { return 1 }
                    import type { T as T1 } from "./components/BleedAfterExportFn"
                    export type LocalObj = { a: string }
                    import { type T as T2 } from "./components/BleedAfterExportType"
                    type QueryA = import("./components/TypeQueryOnly").Q
                    export type QueryB = typeof import("./components/TypeQueryOnly")
                    function fn(x: import("./components/TypeQueryOnly").Q): import("./components/TypeQueryOnly") {
                        return x as unknown as import("./components/TypeQueryOnly")
                    }
                    import { ViaImportedBarrel } from "./liveBarrel"
                    export function App(enabled: boolean, load: () => unknown, fallback: unknown) {
                        const chosen = enabled ? load() : import("./components/LiveTernaryDynamic");
                        const coalesced = fallback ?? enabled
                        const typedAfterCoalesce: import("./components/TypeQueryOnly") = coalesced as never
                        return (
                            <div
                                // note (a, b);
                            >
                                <p>Don't</p>
                                <div>import("./components/OnlyJsxText")</div>
                                {() => import("./components/LiveAfterApostrophe")}
                                <p>It's</p>
                                <p>Don't</p>{() => import("./components/LiveSameLineApostrophe")}<p>It's</p>
                                <ViaImportedBarrel data-chosen={chosen} data-t={typedAfterCoalesce} />
                            </div>
                        );
                    }
                """,
            })
            desktop = imc.desktop_top_level_components(root)
            self.assertEqual(desktop, {
                "BleedAfterExportFn.tsx": imc.BUILT,
                "BleedAfterExportType.tsx": imc.BUILT,
                "BleedAfterSideEffect.tsx": imc.BUILT,
                "TypeQueryOnly.tsx": imc.BUILT,
                "LiveAfterApostrophe.tsx": imc.LIVE,
                "LiveSameLineApostrophe.tsx": imc.LIVE,
                "LiveTernaryDynamic.tsx": imc.LIVE,
                "OnlyJsxText.tsx": imc.BUILT,
                "OnlyInUnimportedIndex.tsx": imc.BUILT,
                "OnlyInUnimportedBarrel.tsx": imc.BUILT,
                "ViaImportedBarrel.tsx": imc.LIVE,
                "OrphanA.tsx": imc.BUILT,
                "OrphanB.tsx": imc.BUILT,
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
