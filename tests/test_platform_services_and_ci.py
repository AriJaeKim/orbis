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
