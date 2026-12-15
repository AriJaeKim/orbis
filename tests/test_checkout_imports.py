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


def copy_tools(root):
    folder = root / "tools"
    folder.mkdir(parents=True)
    for pattern in ("checkout_imports.py", "release*.py", "ed25519.py", "gate_receipt.py",
                    "receipt_*.py", "live_lane_receipt.py", "rust_live_doctor.py", "doctor_*.py"):
        for path in TOOLS.glob(pattern):
            shutil.copyfile(path, folder / path.name)
    return folder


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

    def test_preloaded_foreign_manifest(self):
        with (tempfile.TemporaryDirectory() as tmp, patch.dict(sys.modules),
              patch.object(sys, "path", sys.path.copy()),
              patch.object(sys, "dont_write_bytecode", True)):
            for name in list(sys.modules):
                if name == "tools" or name.startswith("tools."):
                    del sys.modules[name]
            a, b = (Path(tmp).resolve() / name for name in ("A", "B"))
            copy_tools(a)
            copy_tools(b)

            sys.path.insert(0, str(a))
            manifest = importlib.import_module("tools.release_manifest")
            self.assertEqual(Path(manifest.PKG), a)
            sys.path.insert(0, str(b))
            release = importlib.import_module("tools.release")
            self.assertEqual(Path(release.PKG), b)
            self.assertEqual(release.UU.PKG, release.PKG)
            self.assertIs(importlib.reload(release), release)
            self.assertEqual(Path(release.UU.PKG), b)
            self.assertIs(sys.modules["tools.release_manifest"], manifest)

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
                folder = copy_tools(Path(tmp).resolve() / checkout)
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
