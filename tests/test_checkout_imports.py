"""Load two copies of the tools in one interpreter, as cross-worktree callers do."""
import importlib.util
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch


TOOLS = Path(__file__).resolve().parents[1] / "tools"


def load_script(folder, name):
    spec = importlib.util.spec_from_file_location(name, folder / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class CheckoutImports(unittest.TestCase):
    def test_package_identity(self):
        with patch.object(sys, "path", [str(TOOLS.parent), *sys.path]):
            from tools import release, release_license, release_profiles

            self.assertIs(release.Stop, release_profiles.Stop)
            self.assertIs(release_license.Stop, release.Stop)
            self.assertIs(release.RELEASE_PROFILES, release_profiles.RELEASE_PROFILES)

    def test_package_reload(self):
        with patch.object(sys, "path", [str(TOOLS.parent), *sys.path]):
            for name in ("release", "gate_receipt", "rust_live_doctor"):
                with self.subTest(tool=name):
                    module = importlib.import_module(f"tools.{name}")
                    self.assertIs(importlib.reload(module), module)

    def test_siblings_follow_the_loaded_checkout(self):
        entries = {
            "release": ("get_profile", "verify_archive_set", "read_seed", "build_parser"),
            "gate_receipt": ("clean_text", "scope_problem", "build_sidecar"),
            "rust_live_doctor": ("redact_text", "check_binaries", "check_manifest",
                                 "check_daemon_probe"),
        }
        with (tempfile.TemporaryDirectory() as tmp, patch.dict(sys.modules),
              patch.object(sys, "dont_write_bytecode", True)):
            for checkout in ("A", "B"):
                folder = Path(tmp).resolve() / checkout / "tools"
                folder.mkdir(parents=True)
                for pattern in ("release*.py", "ed25519.py", "gate_receipt.py", "receipt_*.py",
                                "rust_live_doctor.py", "doctor_*.py"):
                    for path in TOOLS.glob(pattern):
                        shutil.copyfile(path, folder / path.name)
                for name, helpers in entries.items():
                    module = load_script(folder, name)
                    with self.subTest(checkout=checkout, tool=name):
                        if name == "release":
                            self.assertEqual(Path(module.UU.PKG), folder.parent)
                            self.assertIs(module.verify_archive_set.__globals__["UU"], module.UU)
                            self.assertEqual(Path(module.ED.__file__).parent, folder)
                            profiles = load_script(folder, "release_profiles")
                            self.assertIs(profiles.UU, module.UU)
                            self.assertIs(module.read_seed.__globals__["Stop"], module.Stop)
                        elif name == "gate_receipt":
                            self.assertIs(module.build_sidecar.__globals__["InputError"], module.InputError)
                        else:
                            self.assertIs(module.check_daemon_probe.__globals__["ConfigError"], module.ConfigError)
                        for helper in helpers:
                            source = getattr(module, helper).__code__.co_filename
                            self.assertEqual(Path(source).parent, folder, helper)
