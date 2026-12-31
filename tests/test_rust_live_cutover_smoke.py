"""Tests for tools/rust_live_cutover_smoke.py: rollback snapshot, binary checks, stub smoke round trips, receipt."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import rust_live_cutover_smoke as smoke  # noqa: E402

NOW = 1767225600
# Stand-in Rust binaries: argv[1] picks the behavior.
STUB = '''import json, os, sys
args = sys.argv[1:]
kind = args[0]
rest = args[1:]
if kind == "status":
    if rest[:3] != ["status", "--json", "--check-health"]:
        sys.exit(9)
    if "--compact" in rest:
        sys.exit(2)
    if "--skill-dir" not in rest or "--now" not in rest:
        sys.exit(9)
    home_ok = os.environ.get("FW_SKILL_DIR") == rest[rest.index("--skill-dir") + 1]
    print(json.dumps({"healthy": True, "home_ok": home_ok}))
elif kind == "status-compact":
    print(json.dumps({"healthy": False, "compact": "--compact" in rest}))
    sys.exit(1)
elif kind == "hook":
    if rest[:2] != ["--module", "usage_hook"]:
        sys.exit(9)
    json.loads(sys.stdin.read())
    print(json.dumps({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "x"}}))
elif kind == "mcp":
    for line in sys.stdin:
        msg = json.loads(line)
        if msg.get("id") is None:
            continue
        if msg["method"] == "initialize":
            res = {"protocolVersion": "2025-06-18", "serverInfo": {"name": "fw", "version": "0"}}
        else:
            res = {"tools": [{"name": "usage_status"}, {"name": "pace_status"}]}
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": res}))
elif kind == "mcp-empty":
    for line in sys.stdin:
        msg = json.loads(line)
        if msg.get("id") is not None:
            res = {"tools": []} if msg["method"] == "tools/list" else {}
            print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": res}))
elif kind == "garbage":
    sys.stdin.read()
    print("not json")
else:
    sys.exit(3)
'''


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.stub = self.root / "stub_bin.py"
        self.stub.write_text(STUB, encoding="utf-8")
        self.config = self.root / "cfg"
        self.skill = self.config / "skills" / "usage-ledger"
        (self.skill / "daemon").mkdir(parents=True)

    def cmd(self, kind):
        return [sys.executable, "-I", "-B", str(self.stub), kind]

    def good(self):
        return {"fleet-watch": self.cmd("status"), "fw-hooks": self.cmd("hook"), "fw-mcp": self.cmd("mcp")}

    def live_files(self):
        files = {"install.json": self.skill / "daemon" / "install.json", "settings.json": self.config / "settings.json",
                 ".claude.json": self.config / ".claude.json"}
        for i, path in enumerate(files.values()):
            path.write_text(json.dumps({"n": i}), encoding="utf-8")
        return files


class RollbackTests(Base):
    def test_custom_config_keeps_claude_json_inside_it(self):
        targets = smoke.rollback_targets(str(self.skill), str(self.config))
        self.assertEqual(Path(targets[".claude.json"]), self.config / ".claude.json")
        self.assertEqual(Path(targets["install.json"]), self.skill / "daemon" / "install.json")
        self.assertEqual(Path(targets["settings.json"]), self.config / "settings.json")

    def test_default_config_puts_claude_json_beside_it(self):
        home = self.root / "home"
        with mock.patch("os.path.expanduser", lambda p: str(home) if p == "~" else p):
            cfg = home / ".claude"
            targets = smoke.rollback_targets(str(cfg / "skills" / "usage-ledger"), str(cfg))
        self.assertEqual(Path(targets[".claude.json"]), home / ".claude.json")

    def test_dry_run_hashes_and_writes_nothing(self):
        files = self.live_files()
        before = sorted(p for p in self.root.rglob("*"))
        report = smoke.run(str(self.skill), str(self.config), dry_run=True, now=NOW, commands={})
        self.assertEqual(sorted(p for p in self.root.rglob("*")), before)
        rb = report["rollback"]
        self.assertTrue(rb["dry_run"])
        self.assertIsNone(rb["backup"])
        for name, path in files.items():
            self.assertEqual(rb["files"][name]["sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
            self.assertEqual(rb["files"][name]["status"], "present")

    def test_snapshot_copies_verifies_and_leaves_live_files_alone(self):
        files = self.live_files()
        live = {n: p.read_bytes() for n, p in files.items()}
        backups = self.root / "bk"
        report = smoke.run(str(self.skill), str(self.config), backup_root=str(backups), now=NOW, commands={})
        folder = backups / "20260101T000000Z"
        self.assertEqual(report["rollback"]["backup"]["folder"], "20260101T000000Z")
        self.assertNotIn(str(backups), json.dumps(report))
        self.assertTrue(report["rollback"]["backup"]["verified"])
        manifest = json.loads((folder / smoke.MANIFEST).read_text(encoding="utf-8"))
        for name, path in files.items():
            self.assertEqual(path.read_bytes(), live[name])
            self.assertEqual((folder / name).read_bytes(), live[name])
            self.assertEqual(manifest["files"][name]["sha256"], hashlib.sha256(live[name]).hexdigest())
            self.assertTrue(report["rollback"]["files"][name]["backup_ok"])

    def test_missing_files_are_missing_not_zero(self):
        report = smoke.run(str(self.skill), str(self.config), dry_run=True, now=NOW, commands={})
        for row in report["rollback"]["files"].values():
            self.assertEqual(row, {"status": "missing", "sha256": None, "bytes": None})

    def test_same_stamp_twice_refuses_to_merge(self):
        self.live_files()
        backups = str(self.root / "bk")
        smoke.run(str(self.skill), str(self.config), backup_root=backups, now=NOW, commands={})
        with self.assertRaises(FileExistsError):
            smoke.run(str(self.skill), str(self.config), backup_root=backups, now=NOW, commands={})


class BinaryTests(Base):
    def test_no_dir_is_skipped(self):
        rows = smoke.check_binaries(None)
        self.assertEqual(set(rows), set(smoke.BINARIES))
        self.assertTrue(all(r["status"] == "skipped" for r in rows.values()))

    def test_missing_in_given_dir_is_failed(self):
        rows = smoke.check_binaries(str(self.root))
        self.assertTrue(all(r["status"] == "failed" and r["reason"] == "binary not found" for r in rows.values()))

    def test_present_binaries_are_ok_and_shim_name_is_accepted(self):
        bins = self.root / "bin"
        bins.mkdir()
        for stem in ("fleet-watch", "fw-hook-shim", "fw-mcp", "fw-daemon"):
            path = bins / (stem + smoke.EXE)
            path.write_bytes(b"")
            path.chmod(0o755)
        rows = smoke.check_binaries(str(bins))
        self.assertTrue(all(r["status"] == "ok" for r in rows.values()), rows)
        self.assertEqual(rows["fw-hooks"]["file"], "fw-hook-shim" + smoke.EXE)

    @unittest.skipIf(os.name == "nt", "POSIX execute bit")
    def test_non_executable_is_failed(self):
        bins = self.root / "bin"
        bins.mkdir()
        (bins / "fw-mcp").write_bytes(b"")
        (bins / "fw-mcp").chmod(0o644)
        self.assertEqual(smoke.check_binaries(str(bins))["fw-mcp"]["reason"], "not executable")


class SmokeTests(Base):
    def report(self, commands):
        return smoke.run(str(self.skill), str(self.config), dry_run=True, now=NOW, commands=commands)

    def test_all_stubs_pass(self):
        report = self.report(self.good())
        self.assertEqual(report["verdict"], "pass", report["smoke"])
        status = report["smoke"]["status"]
        self.assertEqual(status["compact"], "unsupported")
        self.assertTrue(status["healthy"])
        self.assertIn("home_ok", status["keys"])
        self.assertTrue(report["smoke"]["hook"]["answered"])
        self.assertEqual(report["smoke"]["mcp"]["tools"], ["pace_status", "usage_status"])

    def test_children_see_only_the_temp_folder(self):
        env = smoke.child_env(str(self.root))
        for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"):
            self.assertEqual(env[key], str(self.root))
        self.assertEqual(env["FW_SKILL_DIR"], str(self.root / "skill"))
        self.assertTrue(env["CLAUDE_CONFIG_DIR"].startswith(str(self.root)))

    def test_compact_supported_and_unhealthy_is_still_well_formed(self):
        cmds = self.good()
        cmds["fleet-watch"] = self.cmd("status-compact")
        status = self.report(cmds)["smoke"]["status"]
        self.assertEqual((status["status"], status["compact"], status["healthy"]), ("pass", "supported", False))

    def test_failures_fail_closed(self):
        for name, kind, step, reason in (("fleet-watch", "garbage", "status", "JSONDecodeError"),
                                         ("fw-hooks", "garbage", "hook", "JSONDecodeError"),
                                         ("fw-hooks", "boom", "hook", "exit code 3"),
                                         ("fw-mcp", "mcp-empty", "mcp", "tools/list is empty"),
                                         ("fw-mcp", "boom", "mcp", "no initialize result")):
            cmds = self.good()
            cmds[name] = self.cmd(kind)
            report = self.report(cmds)
            self.assertEqual(report["verdict"], "fail", (name, kind))
            self.assertEqual(report["smoke"][step]["status"], "fail")
            self.assertEqual(report["smoke"][step]["reason"], reason, (name, kind))

    def test_usage_hook_must_answer_with_prompt_context(self):
        for out in (b"", b"{}", b'{"hookSpecificOutput": null}',
                    b'{"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":"x"}}',
                    b'{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit"}}',
                    b'{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"  "}}',
                    b'{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":1}}'):
            with self.subTest(out=out), mock.patch.object(smoke, "_run", return_value=(0, out)):
                report = self.report({"fw-hooks": self.cmd("hook")})
                self.assertEqual(report["smoke"]["hook"]["status"], "fail")
                self.assertEqual(report["verdict"], "fail")

    def test_missing_command_is_skipped_never_pass(self):
        report = self.report({})
        self.assertEqual(report["verdict"], "skipped")
        self.assertTrue(all(s["status"] == "skipped" for s in report["smoke"].values()))
        cmds = self.good()
        del cmds["fw-mcp"]
        self.assertEqual(self.report(cmds)["verdict"], "partial")

    def test_receipt_is_deterministic_and_has_no_temp_paths(self):
        a, b = self.report(self.good()), self.report(self.good())
        self.assertEqual(a, b)
        body = dict(a)
        digest = body.pop("receipt_sha256")
        self.assertEqual(digest, hashlib.sha256(smoke.canonical(body).encode("utf-8")).hexdigest())
        self.assertNotIn("fw-live-smoke-", json.dumps(a))
        self.assertTrue(a["headless"])

    def test_no_network(self):
        with mock.patch.object(socket, "socket", side_effect=AssertionError("network used")), \
                mock.patch.object(socket, "create_connection", side_effect=AssertionError("network used")):
            self.assertEqual(self.report(self.good())["verdict"], "pass")


class CliTests(Base):
    def main(self, *argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = smoke.main(list(argv))
        return code, json.loads(out.getvalue())

    def test_dry_run_without_binaries_exits_zero_skipped(self):
        self.live_files()
        code, report = self.main("--dry-run", "--skill-dir", str(self.skill), "--config-dir", str(self.config),
                                 "--now", str(NOW))
        self.assertEqual((code, report["verdict"]), (0, "skipped"))
        self.assertEqual(report["now"], "2026-01-01T00:00:00+00:00")
        self.assertEqual(report["binaries"]["fw-daemon"]["status"], "skipped")

    def test_empty_bin_dir_fails_binaries_and_exits_one(self):
        code, report = self.main("--dry-run", "--skill-dir", str(self.skill), "--config-dir", str(self.config),
                                 "--rust-bin-dir", str(self.root), "--now", str(NOW))
        self.assertEqual((code, report["verdict"]), (1, "fail"))
        self.assertTrue(all(r["status"] == "failed" for r in report["binaries"].values()))
        self.assertTrue(all("path" not in r for r in report["binaries"].values()))

    def test_backup_hash_mismatch_fails_verdict_and_exits_one(self):
        self.live_files()
        backups = str(self.root / "bk")
        real_copy2 = smoke.shutil.copy2

        def corrupt_copy(src, dst, *a, **kw):
            real_copy2(src, dst, *a, **kw)
            Path(dst).write_bytes(b"corrupted")

        with mock.patch.object(smoke.shutil, "copy2", side_effect=corrupt_copy):
            code, report = self.main("--skill-dir", str(self.skill), "--config-dir", str(self.config),
                                     "--backup-root", backups, "--now", str(NOW))
        self.assertEqual((code, report["verdict"]), (1, "fail"))
        self.assertFalse(report["rollback"]["backup"]["verified"])

    def test_backup_copy_oserror_fails_closed_without_traceback(self):
        self.live_files()
        backups = str(self.root / "bk")
        with mock.patch.object(smoke.shutil, "copy2", side_effect=PermissionError("locked")):
            code, report = self.main("--skill-dir", str(self.skill), "--config-dir", str(self.config),
                                     "--backup-root", backups, "--now", str(NOW))
        self.assertEqual((code, report["verdict"]), (1, "fail"))
        self.assertFalse(report["rollback"]["backup"]["verified"])
        self.assertEqual(report["rollback"]["files"]["install.json"]["backup_error"], "PermissionError")

    def test_failed_smoke_exits_one(self):
        with mock.patch.object(smoke, "run_smoke", return_value={"status": {"status": "fail", "reason": "x"}}):
            code, report = self.main("--dry-run", "--skill-dir", str(self.skill), "--config-dir", str(self.config),
                                     "--now", str(NOW))
        self.assertEqual((code, report["verdict"]), (1, "fail"))


if __name__ == "__main__":
    unittest.main()
