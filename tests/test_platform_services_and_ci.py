"""Check manual service templates without running the daemon."""
import configparser
from pathlib import Path
import plistlib
import unittest


ROOT = Path(__file__).resolve().parents[1]


class PlatformServices(unittest.TestCase):
    def template(self, path):
        raw = (ROOT / "deploy" / path).read_bytes()
        self.assertNotRegex(raw.decode("utf-8"), r"(?i)[/\\](home|users)[/\\]|password|secret|token|api[_-]?key|private key")
        return raw

    def test_systemd_user(self):
        unit = configparser.ConfigParser(interpolation=None)
        unit.optionxform = str
        unit.read_string(self.template("systemd/orbis-daemon.service.txt").decode("utf-8"))
        self.assertEqual(dict(unit["Service"]), {
            "Type": "exec",
            "Environment": "FW_SKILL_DIR=%h/.fleet-watch",
            "EnvironmentFile": "-%h/.fleet-watch/orbis.env",
            "ExecStart": "%h/.local/bin/fw-daemon --run",
            "Restart": "on-failure",
            "RestartSec": "5",
            "TimeoutStopSec": "15",
            "KillMode": "process",
            "NoNewPrivileges": "yes",
            "PrivateTmp": "yes",
            "UMask": "0077",
            "ProtectSystem": "strict",
            "ReadWritePaths": "%h/.fleet-watch",
            "MemoryMax": "256M",
            "LimitNOFILE": "4096",
        })
        self.assertEqual(unit["Install"]["WantedBy"], "default.target")

    def test_launch_agent(self):
        agent = plistlib.loads(self.template("launchd/com.orbis.daemon.plist"))
        self.assertEqual(agent, {
            "Label": "com.orbis.daemon",
            "ProgramArguments": ["/usr/local/bin/fw-daemon", "--run"],
            "RunAtLoad": True,
            "KeepAlive": {"SuccessfulExit": False},
            "ThrottleInterval": 5,
            "ProcessType": "Background",
            "Umask": 0o077,
            "SoftResourceLimits": {"NumberOfFiles": 4096},
            "HardResourceLimits": {"NumberOfFiles": 4096},
        })
        self.assertIs(agent["RunAtLoad"], True)
        self.assertIs(agent["KeepAlive"]["SuccessfulExit"], False)


class CiOptInJobs(unittest.TestCase):
    """CI runs the same commands as verify.py's clippy, typecheck, android and quality suites."""

    def setUp(self):
        self.ci = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")

    def test_commands(self):
        for command in (
            "cargo clippy --manifest-path rust/Cargo.toml --workspace --locked --all-targets -- -D warnings",
            "cargo clippy --manifest-path desktop/src-tauri/Cargo.toml --locked --all-targets -- -D warnings",
            "npm --prefix desktop run typecheck",
            "python -I -B -X utf8 android/fw-app/build_fw_apk.py --unsigned",
        ):
            with self.subTest(command=command):
                self.assertIn(f"run: {command}\n", self.ci)
        self.assertIn("lint python tools/ai_lint/cli.py\n", self.ci)
        self.assertIn("lint node tools/lint_sources.mjs\n", self.ci)

    def test_web_changes_build_the_apk(self):
        # The APK packs web/, so a web-only change must build it.
        job = self.ci.split("\n  android:\n", 1)[1].split("\n    name:", 1)[0]
        self.assertIn("needs.changes.outputs.android == 'true'", job)
        self.assertIn("needs.changes.outputs.web == 'true'", job)
