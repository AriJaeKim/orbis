"""Ratchet raw Rust store access, including calls behind platform cfgs."""
import ast
from collections import Counter
from functools import cache
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from runpy import run_path
import tomllib
import unittest

if __package__:
    from .test_tauri_commercial_invariants import rust_non_test_spans, strip_source
else:
    from test_tauri_commercial_invariants import rust_non_test_spans, strip_source

ROOT = Path(__file__).resolve().parents[1]
matches_pin = run_path(str(ROOT / "tools" / "ratchet_history.py"))["matches_pin"]

RUST = ROOT / "rust"
DAEMON = RUST / "crates/fw-daemon/src"
POLICY = RUST / "store-policy"
LEGACY = POLICY / "legacy.json"
INITIAL_SHA256 = "fe27c8ff1f621d66a23f70f405537e2ee021b2feb5945da092a64d868fb80723"
METHODS = {
    "std::fs::write", "std::fs::copy", "std::fs::rename",
    "std::fs::File::create", "std::fs::File::create_new", "std::fs::OpenOptions::open",
    "rusqlite::Connection::open", "rusqlite::Connection::open_with_flags",
    "fw_core::daemon_fs::atomic",
}
RAW = re.compile(
    r"\b(?:fs\s*::\s*(?:write|copy|rename)|File\s*::\s*create(?:_new)?"
    r"|Connection\s*::\s*open(?:_with_flags)?|OpenOptions\s*::\s*open"
    r"|(?<=\.)open(?=\s*\()|(?<!fn )(?:storage\s*::\s*)?atomic(?=\s*\())\b"
)
SPEC = re.compile(r'^\s*store!\("([^"]+)", "([^"]+)",\s+(\w+), "([^"]+)", None\),$', re.M)


def stores():
    return SPEC.findall((DAEMON / "store_registry.rs").read_text(encoding="utf-8"))


def owners():
    paths = set()
    for _, _, _, module in stores():
        # Explicitly crate-qualified owners also cover stores written outside the daemon.
        if module.startswith(("fw_auth::", "fw_hooks::", "fw_core::")):
            crate, *parts = module.split("::")
            base = (RUST / "crates" / crate.replace("_", "-") / "src").joinpath(*parts)
        else:
            base = DAEMON.joinpath(*module.split("::"))
        source = base.with_suffix(".rs")
        if not source.exists():
            source = base / "mod.rs"
        if not source.is_file():
            raise AssertionError(f"Unknown store owner {module}")
        paths.add(source.relative_to(RUST).as_posix())
    return paths


def sites(source):
    # Preserve multiplicity and enclosing function, without tying debt to line numbers.
    function = ""
    for number, line in enumerate(source.splitlines(), 1):
        if match := re.search(r"\bfn\s+(\w+)\s*[(<]", line):
            function = match[1]
        for match in RAW.finditer(line):
            key = f"{function} {line.strip()}"
            yield number, match.start() + 1, hashlib.sha256(key.encode()).hexdigest()[:20]


@cache
def inventory():
    result = {}
    exempt = owners()
    for path in (RUST / "crates").rglob("*.rs"):
        name = path.relative_to(RUST).as_posix()
        if name not in exempt:
            found = list(sites(path.read_text(encoding="utf-8")))
            if found:
                result[name] = found
    return result


@cache
def fixture_lines(name):
    """Fixture setup is not a store. Production Clippy also verifies these exclusions."""
    path = RUST / name
    source = path.read_text(encoding="utf-8")
    if "tests" in path.relative_to(RUST).parts or path.name == "tests.rs" or path.name.endswith("_tests.rs"):
        return range(1, len(source.splitlines()) + 1)
    _, code = strip_source(source, rust=True)
    spans = rust_non_test_spans(code)
    return {line for (_, start), (end, _) in zip(spans, spans[1:])
            for line in range(code.count("\n", 0, start) + 1, code.count("\n", 0, end) + 2)}


# The workspace split relocated existing functions. Move only their exact
# fingerprints from the historical inventory, consuming the source count.
# Never apply these moves to a working copy or to a post-split baseline.
BEFORE_SPLIT = "115cbcef2481327abc0b25ada9ae763a743bb6a4b05e99ac9c0c71327549be46"
RELOCATIONS = {
    "crates/fw-auth/src/auth_store.rs": (
        "crates/fw-daemon/src/auth_store.rs",
        ["aacbb36c4a37c46e862d", "8096c91fe5be7495f52c", "9c3af916d6984e69a433"],
    ),
    "crates/fw-core/src/daemon_fs/atomic.rs": (
        "crates/fw-daemon/src/storage.rs",
        ["9adcb200a29bd3ee97f5", "14c870bcea4a1877c9f8", "8cf9cccbdf50fd8925ef"],
    ),
    "crates/fw-core/src/daemon_fs/files.rs": (
        "crates/fw-daemon/src/storage.rs",
        ["07a9f6c883cb793856ce"],
    ),
    "crates/fw-core/src/daemon_fs/private_file.rs": (
        "crates/fw-daemon/src/storage/private_file.rs",
        ["6b9a21cf39d1ecee8656"],
    ),
    "crates/fw-daemon/src/ad_hoc/store.rs": (
        "crates/fw-daemon/src/ad_hoc.rs",
        ["33866d3973fe3a68f21f"],
    ),
    "crates/fw-daemon/src/auto_policy/policy.rs": (
        "crates/fw-daemon/src/auto_policy.rs",
        ["04ff38d5a8efcbb349d5"],
    ),
    "crates/fw-daemon/src/custom_scripts/execution.rs": (
        "crates/fw-daemon/src/custom_scripts.rs",
        ["45ab02c09a9e8cedce71"],
    ),
    "crates/fw-daemon/src/local_llm/lifecycle.rs": (
        "crates/fw-daemon/src/local_llm.rs",
        ["ab878de65fb36726a429"],
    ),
    "crates/fw-daemon/src/memory_files/store.rs": (
        "crates/fw-daemon/src/memory_files.rs",
        ["bc1b98d86242100aeca0", "93d4eb11d1fa109f97bc"],
    ),
    "crates/fw-daemon/src/phone_pwa/attachments.rs": (
        "crates/fw-daemon/src/phone_pwa.rs",
        ["1e2fde8f55c321cee513"],
    ),
    "crates/fw-daemon/src/preview_routes/capture.rs": (
        "crates/fw-daemon/src/preview_routes.rs",
        ["f2fb2b0fa27872363a16"],
    ),
    "crates/fw-daemon/src/provider_eval/store.rs": (
        "crates/fw-daemon/src/provider_eval.rs",
        ["fa1fbf22e497fbfdcb1c"],
    ),
    "crates/fw-daemon/src/rag_collections/requests.rs": (
        "crates/fw-daemon/src/rag_collections.rs",
        ["4b728a668073f85e256b"],
    ),
    "crates/fw-daemon/src/repo_updater/store.rs": (
        "crates/fw-daemon/src/repo_updater.rs",
        ["1dc507e2f65abf012d6d", "c40b1aaab9b5c1b4baaa"],
    ),
    "crates/fw-daemon/src/threads/log_io/persistence.rs": (
        "crates/fw-daemon/src/threads/log_io.rs",
        ["700ff7d976d32a8e365e", "74e490ba20fdd160d1da"],
    ),
    "crates/fw-daemon/src/updater/trial.rs": (
        "crates/fw-daemon/src/updater.rs",
        ["7f71bd4603b284672751", "7f71bd4603b284672751"],
    ),
    "crates/fw-daemon/src/uploads.rs": (
        "crates/fw-daemon/src/web_host_routes/attachments.rs",
        ["b4db51ae90b19b0a2846"],
    ),
    "crates/fw-daemon/src/worktrees/cleanup/pruning.rs": (
        "crates/fw-daemon/src/worktrees/cleanup.rs",
        ["a171a6e98f7702f0c411"],
    ),
}


def relocate_historical_sites(previous):
    if inventory_digest(previous) != BEFORE_SPLIT:
        return previous
    return relocate_sites(previous, RELOCATIONS)


def relocate_sites(previous, moves):
    updated = {name: keys.copy() for name, keys in previous.items()}
    for destination, (source, keys) in moves.items():
        if destination in updated:
            raise AssertionError(f"Unexpected existing destination {destination}")
        for key in keys:
            updated[source].remove(key)
        updated[destination] = keys.copy()
    return updated


def base_inventory():
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT, encoding="utf-8").strip()

    base = os.environ.get("WIRING_BASE_SHA")
    if not base:
        ref = "refs/remotes/origin/" + (os.environ.get("GITHUB_BASE_REF") or "dev")
        if not (ROOT / ".git").exists() or not git("for-each-ref", "--format=%(refname)", ref):
            if os.environ.get("CI") or os.environ.get("GITHUB_BASE_REF"):
                raise AssertionError(
                    f"CI requires WIRING_BASE_SHA or fetched {ref} for shrink-only store baseline check."
                )
            return None
        base = git("merge-base", "HEAD", ref)
    path = LEGACY.relative_to(ROOT).as_posix()
    if git("ls-tree", base, "--", path):
        return relocate_historical_sites(json.loads(git("show", f"{base}:{path}")))
    # A rollup may adopt and shrink the inventory in the same PR.
    for commit in git("log", "--format=%H", "HEAD", "--", path).splitlines():
        if git("ls-tree", commit, "--", path):
            initial = json.loads(git("show", f"{commit}:{path}"))
            if matches_pin(commit, path, inventory_digest(initial), INITIAL_SHA256):
                return initial
    return None


def inventory_digest(current):
    return hashlib.sha256(json.dumps(current, sort_keys=True).encode()).hexdigest()


def check_shrink_only(current, previous):
    if previous is None:
        if inventory_digest(current) != INITIAL_SHA256:
            raise AssertionError("Unexpected initial store inventory. Fetch the base for reductions.")
        return
    for name, keys in current.items():
        added = Counter(keys) - Counter(previous.get(name, []))
        if added or name not in previous:
            raise AssertionError(f"New legacy store entries in {name}: {added}")


class StoreRegistry(unittest.TestCase):
    def test_seam_inventory(self):
        tree = ast.parse((ROOT / "tests/e2e/test_daemon_seams.py").read_text(encoding="utf-8"))
        expected = next(ast.literal_eval(node.value) for node in tree.body
                        if isinstance(node, ast.Assign) and node.targets[0].id == "STORES")
        paths = {path for _, path, authority, _ in stores() if authority not in {"BootstrapOnly", "ExternalJson"}}
        # The isolated seam run never creates projects, blind receipts, external rules or images.
        # Require explicit owners without permitting these files in a blank profile.
        self.assertIn(("colab_teardown_lock", "<fw>/.colab-run-unverified",
                       "ExternalJson", "colab_routes::controller"), stores())
        self.assertIn(("backlog_queue", "<fw>/backlog-queue.json", "ExternalJson", "backlog::queue"), stores())
        # The account watch never creates its config; a PATCH from the operator does.
        self.assertIn(("x_watch_config", "<fw>/x-watch-config.json", "ExternalJson", "x_watch"), stores())
        for entry in (
            # Opt-in cleanup state and transient renames outside the daemon directory.
            ("build_hygiene", "build_hygiene.json", "CanonicalJson", "build_hygiene"),
            ("build_hygiene_report", "build_hygiene_report.json", "CanonicalJson", "build_hygiene"),
            ("build_hygiene_lock", "build_hygiene.lock", "LockOrLog", "build_hygiene"),
            ("target_retirement", "<pool>/<checkout>/<cargo-root>/.orbis-retiring-*",
             "ExternalDirectory", "fw_core::build_hygiene::rust_targets"),
            ("worktree_probe", "<pool>/.orbis-probe-*", "ExternalDirectory", "fw_core::build_hygiene::worktrees"),
            # Written only once a token summary source is configured.
            ("token_cost_ledger", "token-cost-ledger.jsonl", "LockOrLog", "token_economics::cost_ledger"),
            ("token_cost_ledger_lock", "token-cost-ledger.lock", "LockOrLog", "token_economics::cost_ledger"),
            ("estop", "ESTOP", "CanonicalJson", "estop"),
            ("estop_audit", "estop-audit.jsonl", "LockOrLog", "estop"),
            # Outside the state directory, where the seam run does not look.
            ("estop_latch", "<parent>/.<state_dir>.estop-latch", "CanonicalJson", "estop"),
            ("estop_gen", "<parent>/.<state_dir>.estop-gen", "CanonicalJson", "estop"),
            ("estop_lock", "<parent>/.<state_dir>.estop-lock", "LockOrLog", "estop"),
            ("execution_unknown", "execution-unknown-*.json",
             "ProjectionReadOnly", "execution_journal"),
            ("token_rates", "token-economics-rates.sqlite3",
             "CanonicalSqlite", "token_economics::rates"),
            ("usage_scan_cache", "usage-scan-cache-v2.sqlite3",
             "CanonicalSqlite", "token_economics::ledger_scan_cache"),
            ("ledger_scan_cache", "ledger_scan_cache.sqlite3",
             "CanonicalSqlite", "token_economics::ledger_scan_cache"),
            ("usage_scan_cache_export", "usage-scan-cache-v2.json",
             "ProjectionReadOnly", "token_economics::ledger_scan_cache"),
            ("usage_scan_cache_lock", "usage-scan-cache-v2.json.lock",
             "LockOrLog", "token_economics::ledger_scan_cache"),
            ("ledger_scan_cache_export", "ledger_scan_cache.json",
             "ProjectionReadOnly", "token_economics::ledger_scan_cache"),
            ("ledger_scan_cache_lock", "ledger_scan_cache.json.lock",
             "LockOrLog", "token_economics::ledger_scan_cache"),
            # A blank profile has never received a keyed mutation.
            ("idempotency_receipts", "idempotency-receipts.sqlite3", "CanonicalSqlite", "idempotency_receipts"),
            ("idempotency_receipts_lock", "idempotency-receipts.lock", "LockOrLog", "idempotency_receipts"),
            ("delegates", "sessions/delegates/*", "CanonicalJson", "threads::store"),
            ("delegate_structured", "sessions/delegates/*.structured",
             "CanonicalJson", "threads::structured_output"),
            ("child_checkpoints", "child-checkpoints/*", "CanonicalJson", "runner::service::checkpoint"),
            ("restart_runs", "sessions/restart-runs/*", "CanonicalJson", "threads::store"),
            ("clear_events", "sessions/clear-events/*", "CanonicalJson", "threads::store"),
            ("context_policy", "sessions/context-policy.json", "CanonicalJson", "threads::store"),
            ("thread_bookmarks", "sessions/bookmarks/*", "CanonicalJson", "threads::bookmark"),
            ("thread_profiles", "sessions/profiles/*", "CanonicalJson", "threads::profile"),
            ("thread_messages", "thread-messages.json", "CanonicalJson", "wake_inbox::durable"),
            ("t3_appointment_intent", "t3-appointment.pending.json", "LockOrLog", "http::thread_ownership"),
            ("t3_handoff", "t3-handoff-checkpoints.json", "CanonicalJson", "t3_handoff"),
            ("t3_handoff_lock", "t3-handoff-checkpoints.lock", "LockOrLog", "t3_handoff"),
            ("t3_handoff_delivery", "t3-handoff-delivery.json", "CanonicalJson", "t3_handoff::sidecar"),
            ("t3_handoff_cancels", "t3-handoff-cancels.json", "CanonicalJson", "t3_handoff::runtime::outbox"),
            ("t3_cancel_delivery_lock", "t3-cancel-delivery.lock", "LockOrLog", "t3_handoff::runtime::outbox"),
            ("t3_handoff_cancel_watermarks", "t3-handoff-cancel-watermarks.json", "CanonicalJson", "t3_handoff::watermark"),
            ("stuck_turn_watchdog", "stuck-turn-watchdog.json", "CanonicalJson", "t3_chat::stuck_turn_watchdog::ledger"),
            ("stuck_turn_watchdog_lock", "stuck-turn-watchdog.lock", "LockOrLog", "t3_chat::stuck_turn_watchdog::ledger"),
            ("t3_thread_links", "t3-thread-links.json", "CanonicalJson", "http::thread_ownership"),
            ("t3_thread_history", "t3-history-*.json", "CanonicalJson", "http::thread_ownership"),
            ("t3_thread_images", "t3-images-*.bin", "StagedMedia", "http::thread_ownership"),
            # Created by the first recorded tool call or subagent trace only.
            ("trace_history", "trace-history.sqlite3", "CanonicalSqlite", "trace_history::store"),
            ("projects", "projects.json", "CanonicalJson", "http::projects"),
            ("projects_lock", "projects.json.lock", "LockOrLog", "http::projects"),
            ("project_delete_intent", "projects.json.deleting", "LockOrLog", "http::projects"),
            ("blind_review_receipts", "blind-review-receipts.json", "CanonicalJson", "review_process_routes::receipts"),
            # The daemon seam does not run hooks with oversized context.
            ("hook_outputs", "<spill-dir>/<session>/*.txt", "ExternalText", "fw_hooks::output_spill"),
            # Written by the opt-in hook, never by the daemon.
            ("polymath_research_dedup", "polymath-research-dedup.json", "CanonicalJson", "fw_hooks::polymath_research"),
            ("polymath_research_dedup_lock", "polymath-research-dedup.lock", "LockOrLog", "fw_hooks::polymath_research"),
            ("secret_pending", "<secret-spool>/fw-secret-*.pending", "ExternalText", "secrets_prompt::spool"),
            ("secret_claimed", "<secret-spool>/fw-secret-*.tmp", "ExternalText", "secrets_prompt::spool"),
            ("agent_rules", "<fw>/SHARED_AGENT_RULES.md", "ExternalText", "agent_rules"),
            ("agent_rules_lock", "<fw>/agent-rules.lock", "LockOrLog", "agent_rules"),
            ("x_watch_lock", "<fw>/x-watch-config.json.lock", "LockOrLog", "x_watch"),
            ("generated_media", "media/*.png", "StagedMedia", "storage::local_paths"),
            # Created on the first schedule note, dispatched monitor change or incident only.
            ("schedule_state", "schedule-state.sqlite3",
             "CanonicalSqlite", "schedules::state_db"),
            # Written on the first custom schedule blueprint only.
            ("schedule_blueprints", "schedule-blueprints.json",
             "CanonicalJson", "schedules::blueprints"),
            ("schedule_blueprints_lock", "schedule-blueprints.lock",
             "LockOrLog", "schedules::blueprints"),
            # Written on the first remembered browser approval only.
            ("pairing", "pairing.json", "CanonicalJson", "pairing"),
            ("pairing_lock", "pairing.json.lock", "LockOrLog", "pairing"),
            # Owned by T3 Code, outside the state directory. Only ever read.
            ("t3_state_db", "<t3>/userdata/statev2.sqlite", "ProjectionReadOnly", "t3_state_db"),
            # Written on first host key, pin, or replay record only.
            ("peer_identity_host_key", "peer_identity/host_key.json", "CanonicalJson", "peer_identity::keys"),
            ("peer_identity_host_key_lock", "peer_identity/host_key.json.lock", "LockOrLog", "peer_identity::keys"),
            ("peer_identity_trust_store", "peer_identity/trust_store.json", "CanonicalJson", "peer_identity::trust"),
            ("peer_identity_trust_store_lock", "peer_identity/trust_store.json.lock", "LockOrLog", "peer_identity::trust"),
            ("peer_identity_replay_cache", "peer_identity/replay_cache.json", "CanonicalJson", "peer_identity::replay"),
            ("peer_identity_replay_cache_lock", "peer_identity/replay_cache.json.lock", "LockOrLog", "peer_identity::replay"),
            # Written on the first applied onboarding plan only.
            ("onboarding_policy", "onboarding/policy.json", "CanonicalJson", "http::onboarding::policy"),
            ("onboarding_lock", "onboarding.lock", "LockOrLog", "http::onboarding::apply"),
            # Written on first observed PR head or CI heal budget mutation only.
            ("ci_heal_budget", "ci_heal_budget.json", "CanonicalJson", "ci_heal::budget"),
            ("ci_heal_budget_lock", "ci_heal_budget.lock", "LockOrLog", "ci_heal::budget"),
            # Written on the first accepted steer only.
            ("steer_queue", "steer_queue.json", "CanonicalJson", "web_host_routes::steer_journal"),
            ("steer_queue_lock", "steer_queue.lock", "LockOrLog", "web_host_routes::steer_journal"),
            # Only created when a provider reserves pending user input.
            ("steer_reservation", "steer/steer-reservation-<hash>.lock", "LockOrLog", "web_host_routes::steer_journal"),
            # Created by the first queued T3 message, provider hold or saved loop guard limit.
            ("delivery_obligations", "delivery-obligations.sqlite3",
             "CanonicalSqlite", "delivery_ledger::schema"),
            ("delivery_obligations_lock", "delivery-obligations.lock",
             "LockOrLog", "delivery_ledger::schema"),
            # Created only when a failover group is configured.
            ("catalog_drift_state", "catalog_drift_state.json", "CanonicalJson", "model_drift::catalog_store"),
            ("catalog_drift_state_lock", "catalog_drift_state.json.lock", "LockOrLog", "model_drift::catalog_store"),
            ("failover_leases", "failover-leases.json", "CanonicalJson", "failover_leases"),
            ("failover_leases_lock", "failover-leases.json.lock", "LockOrLog", "failover_leases"),
            # Written on the first replayed provider outage or held prompt only.
            ("provider_outages", "provider-outages.sqlite3",
             "CanonicalSqlite", "provider_outage::store"),
            # Written on the first operator change to either list only.
            ("pack_removals", "pack-removals.json",
             "CanonicalJson", "packs::removals"),
            ("write_scan_waivers", "write_scan.json",
             "CanonicalJson", "web_host_routes::hooks_write_scan"),
            ("config_sync", "config-sync.json", "CanonicalJson", "config_sync"),
            ("config_sync_lock", "config-sync.json.lock", "LockOrLog", "config_sync"),
            # Written on the first outbound remote delegate claim only.
            ("delegation_placement_claims", "delegation-placement-claims.json", "CanonicalJson", "workload_balancer::claims"),
            # Written on the first PUT /v1/skills save only.
            ("skills_provenance", "skills_provenance.json", "CanonicalJson", "shared_skills"),
            # Written by a requested restart only.
            ("restart_intent", "restart-intent.json",
             "LockOrLog", "service::relaunch"),
            ("restart_result", "restart-result.json",
             "LockOrLog", "service::relaunch"),
            # Written by `fw-daemon --supervise` only.
            ("supervisor_lock", "supervisor.lock",
             "LockOrLog", "service::supervisor"),
            # Written by `fw-daemon --apply-slot` and the trial that follows only.
            ("active_slot", "active-slot.json", "CanonicalJson", "service::slots"),
            ("program_slots", "slots/slot-*/*", "StagedMedia", "service::slots"),
            # Written when a bundle with TUF metadata is verified only.
            ("tuf_trust", "tuf-trust.json", "CanonicalJson", "ports::tuf_trust"),
            # Written only when a version 1 capability store is upgraded.
            ("provider_capabilities_v1_backup", "provider-capabilities.v1.bak", "CanonicalJson", "provider_eval::migration"),
            # Created only for an explicitly shared peer project.
            ("peer_reconciliation", "reconcile.sqlite3", "CanonicalSqlite", "http::peer_reconciliation"),
            # Written when 1-Bit Binary Compact RAG indexes or queries symbols.
            ("rag_binary_compact", "index/binary_compact.sqlite3", "CanonicalSqlite", "rag_binary_compact"),
            # Created on the first blackboard append only.
            ("collab_blackboard", "blackboard.sqlite3", "CanonicalSqlite", "collab_blackboard"),
        ):
            self.assertIn(entry, stores())
            paths.remove(entry[1])
        # The harness observes transient companions and a single built-in console.
        paths.remove("sessions/threads/*")
        paths.remove("sessions/permission-ceilings/*")
        paths.update({"sessions/threads/.threads.lock", "sessions/threads/main-console.json",
                      "sessions/threads/main-console.messages.jsonl",
                      "sessions/permission-ceilings/main-console.json",
                      "schedules.json.lock", "schedules.worker.lock"})
        self.assertIn(("analytics", "analytics.sqlite3", "CanonicalSqlite", "analytics_sqlite"), stores())
        for database in ("completion-outbox.sqlite3", "execution-unknown.sqlite3",
                         "analytics.sqlite3", "backlog.sqlite3",
                         "index/docs.sqlite3", "prompt-turns.sqlite3"):
            paths.update(database + suffix for suffix in ("-wal", "-shm", "-journal"))
        self.assertEqual(paths, expected)

    def test_legacy_sites_only_shrink(self):
        baseline = json.loads(LEGACY.read_text(encoding="utf-8"))
        check_shrink_only(baseline, base_inventory())
        actual = inventory()
        changes = []
        for name in sorted(set(actual) | set(baseline)):
            allowed = Counter(baseline.get(name, []))
            for number, _, key in actual.get(name, []):
                if allowed[key]:
                    allowed[key] -= 1
                elif number not in fixture_lines(name):
                    changes.append(f"unregistered store access at {name}:{number}")
            if +allowed:
                changes.append(f"remove obsolete entries for {name}: {list(+allowed)}")
        self.assertFalse(changes, "\n".join(changes))

    def test_clippy_resolves_aliases(self):
        # Use a dedicated Clippy policy so normal -D warnings builds stay clean.
        # Every resolved call must also be accounted for by the static inventory.
        config = tomllib.loads((POLICY / "clippy.toml").read_text(encoding="utf-8"))
        self.assertEqual(set(config["disallowed-methods"]), METHODS)
        self.check_clippy(["--all-targets"])
        # A module with a test-like name that ships in a binary still has to pass.
        self.check_clippy(["--lib", "--bins"])

    def check_clippy(self, targets):
        check = subprocess.run(
            ["cargo", "clippy", "--manifest-path", "rust/Cargo.toml", "--workspace",
             *targets, "--message-format=json", "--", "--force-warn",
             "clippy::disallowed_methods"],
            cwd=ROOT, env={**os.environ, "CLIPPY_CONF_DIR": str(POLICY)},
            capture_output=True, text=True, encoding="utf-8", check=False,
        )
        self.assertEqual(check.returncode, 0, check.stderr + check.stdout[-4000:])
        exempt = owners()
        known = {(name, number, column) for name, calls in inventory().items()
                 for number, column, _ in calls}
        seen = False
        for record in check.stdout.splitlines():
            message = json.loads(record).get("message") or {}
            if (message.get("code") or {}).get("code") != "clippy::disallowed_methods":
                continue
            span = next(s for s in message["spans"] if s["is_primary"])
            name = Path(os.path.normpath(span["file_name"])).as_posix()
            seen = True
            if name in exempt:
                continue
            line = span["text"][0]
            # Method spans highlight just "open". Keep the receiver and call
            # parentheses for matching, but require the site inside this span.
            match = RAW.search(line["text"], line["highlight_start"] - 1)
            location = f"unregistered access at {name}:{span['line_start']}"
            self.assertIsNotNone(match, location)
            self.assertLess(match.start() + 1, line["highlight_end"], location)
            key = (name, span["line_start"], match.start() + 1)
            self.assertTrue(key in known, location)
            if "--all-targets" not in targets:
                self.assertNotIn(span["line_start"], fixture_lines(name), location)
        if known:
            self.assertTrue(seen, "Clippy policy did not run on legacy calls")

    def test_baseline_rejects_additions_duplicates_and_moves(self):
        previous = {"a.rs": ["old", "old"]}
        check_shrink_only({"a.rs": ["old"]}, previous)
        for changed in ({"a.rs": ["new"]}, {"a.rs": ["old"] * 3}, {"b.rs": ["old"]}):
            with self.subTest(changed=changed), self.assertRaises(AssertionError):
                check_shrink_only(changed, previous)
        with self.assertRaises(AssertionError):
            check_shrink_only(previous, None)

    def test_relocations_consume_only_existing_fingerprints_once(self):
        previous = {"a.rs": ["old", "keep"]}
        self.assertIs(relocate_historical_sites(previous), previous)
        moved = relocate_sites(previous, {"b.rs": ("a.rs", ["old"])})
        self.assertEqual(moved, {"a.rs": ["keep"], "b.rs": ["old"]})
        for invalid in (["new"], ["old", "old"]):
            with self.assertRaises(ValueError):
                relocate_sites(previous, {"b.rs": ("a.rs", invalid)})
        with self.assertRaises(AssertionError):
            relocate_sites(moved, {"b.rs": ("a.rs", ["keep"])})

    def test_raw_paths_and_method_syntax(self):
        for method in sorted(METHODS | {"options.open", "atomic"}):
            with self.subTest(method=method):
                self.assertEqual(len(list(sites(f"{method}(path);"))), 1)

    def test_site_identity_ignores_line_shifts_but_counts_duplicates(self):
        call = '    fs::write(path, payload)?;'
        source = 'fn save() {\n' + call

        def keys(code):
            return Counter(key for _, _, key in sites(code))

        self.assertEqual(keys(source), keys('\n' + source))
        self.assertNotEqual(keys(source), keys(source + '\n' + call))
        self.assertNotEqual(keys(source), keys(source.replace('save', 'other')))


if __name__ == "__main__":
    unittest.main()
