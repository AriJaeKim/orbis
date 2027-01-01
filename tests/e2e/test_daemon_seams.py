"""Run with python -I -B -X utf8 -m unittest discover -s tests/e2e -v."""
from contextlib import closing
import json
import sqlite3
import sys
import time

if __package__:
    from .harness import LiveDaemonCase
else:
    from harness import LiveDaemonCase


# Exact paths, including the built-in console and SQLite's transient sidecars.
STORES = {
    "prompt-turns.lock", "approval_inbox.lock", "pr_watches.lock", "pr_watches.json", "pr-wake-outbox.json",
    "pr-wake-events.json", "account-wake-events.json", "execution-journal.json", "execution-journal.lock", "completion-outbox.json", "completion-outbox.lock",
    "completion-outbox.sqlite3", "completion-outbox.sqlite3-wal",
    "completion-outbox.sqlite3-shm", "completion-outbox.sqlite3-journal",
    "execution-unknown.sqlite3", "execution-unknown.sqlite3-wal",
    "execution-unknown.sqlite3-shm", "execution-unknown.sqlite3-journal",
    "index/docs.sqlite3", "index/docs.sqlite3-wal", "index/docs.sqlite3-shm", "index/docs.sqlite3-journal",
    "analytics.sqlite3", "analytics.sqlite3-wal", "analytics.sqlite3-shm", "analytics.sqlite3-journal",
    "backlog.sqlite3", "backlog.sqlite3-wal", "backlog.sqlite3-shm", "backlog.sqlite3-journal",
    "prompt-turns.sqlite3", "prompt-turns.sqlite3-wal", "prompt-turns.sqlite3-shm", "prompt-turns.sqlite3-journal",
    "approval_inbox.json", "balance_input.json", "daemon.lock", "daemon.log", "local-api.json",
    "schedules.json", "schedule-submit.lock", "schedules.json.lock", "schedules.worker.lock",
    "status.json", "team_collab.json", "toggles.json", "toggles.json.lock",
    "rag-engine.json", "loops-config.json", "custom-hooks.json", "hooks_toggles.json",
    "push_registrations.json", "push_registrations.lock",
    "device-credentials/auth.lock", "device-credentials/devices.enc", "device-credentials/devices.key",
    "vault/master.key", "vault/master.key.lock",
    "sessions/permission-ceilings/main-console.json",
    "sessions/threads/.threads.lock",
    "sessions/threads/main-console.json",
    "sessions/threads/main-console.messages.jsonl",
}


ROOT_FILES = {"config.json", "daemon.log"} | {f"state/{name}" for name in STORES}
# External CLI binaries probed by the daemon (gh, agy, claude, codex) may initialize
# their own caches under the isolated HOME; any Orbis/FW file outside state/ still fails.
EXTERNAL_PROBE_PREFIXES = (
    "home/.gemini/",
    "home/GitHub CLI/",
    "home/.config/gh/",
    "home/.local/state/gh/",
    "home/.cache/gh/",
    "home/.claude/",
    "home/.codex/",
)


class DaemonSeams(LiveDaemonCase):
    def tearDown(self):
        # Windows kills the job immediately. Let startup replacements settle
        # before stopping, then count any remaining scratch files as failures.
        if sys.platform == "win32":
            deadline = time.monotonic() + 3
            quiet_since = time.monotonic()
            modified = self.state.stat().st_mtime_ns
            while time.monotonic() < deadline:
                time.sleep(0.025)
                current = self.state.stat().st_mtime_ns
                if current != modified or any(self.state.glob(".fw-*.tmp")):
                    modified = current
                    quiet_since = time.monotonic()
                elif time.monotonic() - quiet_since >= 0.2:
                    break
        self.stop()
        powershell = self.root / "home/AppData/Local/Microsoft/PowerShell"
        unexpected = set()
        for path in self.root.rglob("*"):
            if not path.is_symlink():
                if not path.is_file():
                    continue
                # PowerShell creates a per-host startup cache in the isolated profile.
                if path.parent == powershell and path.name.startswith("StartupProfileData-"):
                    continue
            # Only a failed Colab teardown may create this external provider lock.
            self.assertNotEqual(path.name, ".colab-run-unverified")
            name = path.relative_to(self.root).as_posix()
            if name not in ROOT_FILES and not name.startswith(EXTERNAL_PROBE_PREFIXES):
                unexpected.add(name)
        self.assertFalse(unexpected, f"Unregistered daemon files: {sorted(unexpected)}")

    def test_canonical_routes(self):
        schemas = {
            "/v1/health": {"ok": bool, "service": str, "version": str},
            "/v1/live": {"status": dict, "providers": dict, "toggles": dict, "pre_reset_burn": dict},
            "/v1/toggles": {"toggles": dict, "provider_pacing": dict},
            "/v1/backlog": {"items": list, "counts": dict},
            "/v1/schedules": {"schedules": list, "counts": dict, "scheduler": dict},
            "/v1/loops/catalog": {"groups": dict, "loops": list, "scheduler": dict},
            "/v1/models/catalog": {"providers": list},
            "/v1/models": {"providers": list},
            "/v1/colab/status": {"status": str, "always_active": bool},
            "/v1/threads": {"threads": list},
        }
        for path, fields in schemas.items():
            with self.subTest(path=path):
                payload = self.get(path)
                if path != "/v1/backlog":  # Backlog returns an unversioned page.
                    self.assertIs(type(payload["schema_version"]), int)
                    self.assertEqual(payload["schema_version"], 1)
                for key, expected in fields.items():
                    self.assertIsInstance(payload[key], expected, key)
                if path == "/v1/health":
                    self.assertTrue(payload["ok"])
                if "models" in path:
                    for provider in payload["providers"]:
                        self.assertIsInstance(provider["provider"], str)
                        self.assertIsInstance(provider["models"], list)

    def test_models_requires_bearer(self):
        self.request("GET", "/v1/models", auth=False, expected=401)

    def test_effective_burn_window_after_restart(self):
        key = "pre_reset_burn_window_mins"
        minutes = 137
        before = self.get("/v1/live")["pre_reset_burn"]["providers"]["codex"]
        self.assertNotEqual(before[key], minutes)
        self.post("/v1/toggles", {"provider_pacing": {"codex": {key: minutes}}})
        self.restart()
        saved = self.get("/v1/toggles")
        live = self.get("/v1/live")
        self.assertEqual(saved["provider_pacing"]["codex"][key], minutes)
        self.assertEqual(live["toggles"]["provider_pacing"]["codex"][key], minutes)
        # This row comes from dispatch evaluation, independently of toggle serialization.
        self.assertEqual(live["pre_reset_burn"]["providers"]["codex"][key], minutes)

    def test_backlog_close_survives_restart(self):
        item = {"repo": "org/example", "title": "Verify storage", "priority": "P0", "pr_number": 14}
        item_id = self.post("/v1/backlog", item)["id"]
        opened, = self.get("/v1/backlog")["items"]
        self.assertEqual(opened["id"], item_id)
        self.assertEqual(opened["status"], "todo")
        self.assertEqual(opened["title"], item["title"])
        receipt = {"kind": "merged_pr", "at": "2026-12-01T00:00:00Z",
                   "reference": "org/example#14", "note": "merged"}
        self.post(f"/v1/backlog/{item_id}/close", {"status": "done", "receipt": receipt})
        self.restart()
        closed, = self.get("/v1/backlog?status=done")["items"]
        self.assertEqual(closed["id"], item_id)
        self.assertEqual(closed["status"], "done")
        self.assertEqual(closed["terminal_receipt_json"], receipt)
        uri = (self.state / "backlog.sqlite3").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True)) as db:
            row = db.execute("SELECT status, terminal_receipt_json FROM backlog_items WHERE id = ?",
                             (item_id,)).fetchone()
        self.assertIsNotNone(row)
        self.assertEqual(row[0], "done")
        self.assertEqual(json.loads(row[1]), receipt)
