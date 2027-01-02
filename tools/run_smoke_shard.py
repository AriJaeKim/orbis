"""Run a deterministic slice of Smoke from the repository root (Python 3.9+)."""
import argparse
from pathlib import Path
import re
import sys
import unittest

TESTS = Path(__file__).resolve().parents[1] / "tests"

# Windows native shards 1/3 (Cargo-only), 2/3 (fw-daemon), 3/3 (workspace bins).
NATIVE_SHARDS = (
    ("test_store_registry.py", "test_contract_openapi.py", "test_verify_impact.py"),
    ("test_live_daemon_regression.py", "e2e/test_daemon_seams.py", "e2e/test_lifecycle_mailbox_e2e.py"),
    ("test_rust_parity.py", "test_release_license.py"),
)
NATIVE = tuple(name for column in NATIVE_SHARDS for name in column)

# Explicit inventory so a new module cannot silently skip native assertions.
PURE = (
    "test_ai_lint.py",
    "test_android_build.py",
    "test_android_build_shell.py",
    "test_android_build_smoke.py",
    "test_android_launch_choice.py",
    "test_android_linkcheck.py",
    "test_android_meter_lifecycle.py",
    "test_android_native_feed.py",
    "test_android_native_ui.py",
    "test_android_phone_meter.py",
    "test_android_phone_meter_transport.py",
    "test_android_push_receiver.py",
    "test_android_rules_parity.py",
    "test_android_static.py",
    "test_android_web_shell.py",
    "test_android_webview_isolation.py",
    "test_api_sunset.py",
    "test_architecture_map.py",
    "test_atlas_sources.py",
    "test_backfill_backlog_file_scope.py",
    "test_bounded_schedule_managers.py",
    "test_check_release_docs.py",
    "test_check_tauri_bundle_config.py",
    "test_checkout_imports.py",
    "test_coauthors.py",
    "test_colab_pool.py",
    "test_commercial_name_neutrality.py",
    "test_contract_gap.py",
    "test_docs_links.py",
    "test_doctor_paths.py",
    "test_error_codes.py",
    "test_feature_catalog.py",
    "test_feature_reality_callers.py",
    "test_file_size_diff.py",
    "test_file_size_environment.py",
    "test_file_size_fast.py",
    "test_file_size_inputs.py",
    "test_file_size_native.py",
    "test_file_size_release.py",
    "test_file_size_state.py",
    "test_file_size_vendored.py",
    "test_file_size_web.py",
    "test_fw_android_app.py",
    "test_fw_android_version.py",
    "test_fw_javac_flags.py",
    "test_gate_receipt.py",
    "test_gate_receipt_bound.py",
    "test_generated_clients.py",
    "test_hook_loop_proof.py",
    "test_install_scripts.py",
    "test_internal_module_callers.py",
    "test_ios_fleetwatch_app.py",
    "test_live_lane_receipt.py",
    "test_llm_work_templates.py",
    "test_macos_install.py",
    "test_model_sheet_css.py",
    "test_obp_golden_codec.py",
    "test_oss_metadata.py",
    "test_oss_privacy_guard.py",
    "test_perf_v0100_harness.py",
    "test_phone_dashboard_projection.py",
    "test_phone_dashboard_ui.py",
    "test_phone_meter_wire.py",
    "test_phone_sample_contract.py",
    "test_platform_services_and_ci.py",
    "test_predict_wave_conflicts.py",
    "test_private_names.py",
    "test_python_tools_windows_hardening.py",
    "test_rag_docs_replay.py",
    "test_ratchet_history.py",
    "test_release_atomic.py",
    "test_release_gates.py",
    "test_release_profiles.py",
    "test_release_workflow.py",
    "test_research_dedup.py",
    "test_research_dedup_watch.py",
    "test_review_brief.py",
    "test_review_effort_parity.py",
    "test_rust_live_cutover_smoke.py",
    "test_rust_live_doctor.py",
    "test_sabotage_guards.py",
    "test_scc_ratchet.py",
    "test_serde_compat.py",
    "test_smoke_shard.py",
    "test_storage_retention.py",
    "test_tauri_commercial_invariants.py",
    "test_tauri_release_package.py",
    "test_verify_android_apk.py",
    "test_verify_mobile.py",
    "test_verify_opt_in.py",
    "test_verify_suites.py",
    "test_verify_web_node.py",
    "test_wave10b_failure_evidence.py",
    "test_wave10b_guardrails.py",
    "test_web_preview_browser.py",
    "test_wiring_waivers.py",
    "test_xmemory_bench.py",
)


def select(group, shard, root=TESTS):
    if not re.fullmatch(r"[1-9][0-9]*/[1-9][0-9]*", shard):
        raise ValueError("expected a positive shard k/N")
    index, count = map(int, shard.split("/"))
    if index > count:
        raise ValueError("shard index exceeds shard count")
    inventory = PURE + NATIVE
    if len(set(inventory)) != len(inventory):
        raise ValueError("duplicate Smoke classification")
    found = {path.relative_to(root).as_posix() for path in root.rglob("test_*.py")}
    if found != set(inventory):
        raise ValueError(f"unclassified: {sorted(found.difference(inventory))}, "
                         f"missing: {sorted(set(inventory) - found)}")
    names = {"pure": PURE, "native": NATIVE, "all": inventory}[group]
    if group == "native" and count == len(NATIVE_SHARDS):
        selected = sorted(NATIVE_SHARDS[index - 1])
    else:
        selected = sorted(names[index - 1::count])
    if not selected:
        raise ValueError("empty Smoke selection")
    return selected


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--group", choices=("pure", "native", "all"), default="all")
    parser.add_argument("--shard", default="1/1")
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args(argv)
    try:
        selected = select(args.group, args.shard)
    except ValueError as error:
        parser.error(str(error))
    if args.list:
        print(*selected, sep="\n")
        return 0

    # Match unittest discover -s tests, including sibling imports under -I.
    sys.path.insert(0, str(TESTS))
    modules = [path[:-3].replace("/", ".") for path in selected]
    suite = unittest.TestLoader().loadTestsFromNames(modules)
    if not suite.countTestCases():
        parser.error("no Smoke tests loaded")
    return int(not unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful())


if __name__ == "__main__":
    sys.exit(main())
