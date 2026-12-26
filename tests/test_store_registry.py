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
    "fw_daemon::storage::atomic",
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
        if module.startswith("fw_hooks::"):
            base = (RUST / "crates/fw-hooks/src").joinpath(*module.split("::")[1:])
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
        return json.loads(git("show", f"{base}:{path}"))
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
        self.assertIn(("backlog_queue", "<fw>/backlog-queue.json", "ExternalJson", "backlog::queue"), stores())
        # The account watch never creates its config; a PATCH from the operator does.
        self.assertIn(("x_watch_config", "<fw>/x-watch-config.json", "ExternalJson", "x_watch"), stores())
        for entry in (
            # Written only once a token summary source is configured.
            ("token_cost_ledger", "token-cost-ledger.jsonl", "LockOrLog", "token_economics::cost_ledger"),
            ("token_cost_ledger_lock", "token-cost-ledger.lock", "LockOrLog", "token_economics::cost_ledger"),
            ("estop", "ESTOP", "CanonicalJson", "estop"),
            ("estop_audit", "estop-audit.jsonl", "LockOrLog", "estop"),
            # Outside the state directory, where the seam run does not look.
            ("estop_latch", "<parent>/.<state_dir>.estop-latch", "CanonicalJson", "estop"),
            ("estop_gen", "<parent>/.<state_dir>.estop-gen", "CanonicalJson", "estop"),
            ("estop_lock", "<parent>/.<state_dir>.estop-lock", "LockOrLog", "estop"),
            ("execution_unknown", "execution-unknown-*.json", "CanonicalJson", "execution_journal"),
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
            # Written on first host key, pin, or replay record only.
            ("peer_identity_host_key", "peer_identity/host_key.json", "CanonicalJson", "peer_identity::keys"),
            ("peer_identity_host_key_lock", "peer_identity/host_key.json.lock", "LockOrLog", "peer_identity::keys"),
            ("peer_identity_trust_store", "peer_identity/trust_store.json", "CanonicalJson", "peer_identity::trust"),
            ("peer_identity_trust_store_lock", "peer_identity/trust_store.json.lock", "LockOrLog", "peer_identity::trust"),
            ("peer_identity_replay_cache", "peer_identity/replay_cache.json", "CanonicalJson", "peer_identity::replay"),
            ("peer_identity_replay_cache_lock", "peer_identity/replay_cache.json.lock", "LockOrLog", "peer_identity::replay"),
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
            ("tuf_trust", "tuf-trust.json", "CanonicalJson", "service::tuf_trust"),
            # Written only when a version 1 capability store is upgraded.
            ("provider_capabilities_v1_backup", "provider-capabilities.v1.bak", "CanonicalJson", "provider_eval::migration"),
            # Written when 1-Bit Binary Compact RAG indexes or queries symbols.
            ("rag_binary_compact", "index/binary_compact.sqlite3", "CanonicalSqlite", "rag_binary_compact"),
            # Created lazily when local-first fleet analytics facts are recorded.
            ("analytics", "analytics.sqlite3", "CanonicalSqlite", "analytics_sqlite"),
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
        for database in ("backlog.sqlite3", "index/docs.sqlite3", "prompt-turns.sqlite3"):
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
