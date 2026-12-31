"""Tests for android/fw-app/: APK SHA-256 verification, HTTPS/redirect validation, and release signing guardrails."""
from __future__ import annotations

import ast
import contextlib
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
FW_APP = ROOT / "android" / "fw-app"
CLI = ROOT / "tests" / "fw_android" / "FwAppUpdateCli.java"
VERIFIER = FW_APP / "src" / "com" / "fleetwatch" / "app" / "ApkUpdateVerifier.java"
NO_WINDOW = 0x08000000 if os.name == "nt" else 0
EXE = ".exe" if os.name == "nt" else ""

if str(FW_APP) not in sys.path:
    sys.path.insert(0, str(FW_APP))
sys.path.insert(0, str(ROOT))
import build_fw_apk as BFA  # noqa: E402
from tests.support.web_page import dashboard_source  # noqa: E402


def find_jdk() -> tuple[str, str] | None:
    candidates: list[str] = []
    home = os.environ.get("JAVA_HOME")
    if home:
        candidates.append(os.path.join(home, "bin", "javac" + EXE))
    on_path = shutil.which("javac")
    if on_path:
        candidates.append(os.path.realpath(on_path))
    for javac in candidates:
        java = os.path.join(os.path.dirname(javac), "java" + EXE)
        if not (os.path.isfile(javac) and os.path.isfile(java)):
            continue
        p = subprocess.run(
            [javac, "-version"],
            capture_output=True,
            text=True,
            timeout=30,
            creationflags=NO_WINDOW,
        )
        m = re.search(r"javac (\d+)(?:\.(\d+))?", p.stdout + p.stderr)
        if p.returncode == 0 and m:
            major = int(m.group(1))
            ver = int(m.group(2) or 0) if major == 1 else major
            if ver >= 11:
                return javac, java
    return None


def missing_sdk_parts(sdk: str) -> str:
    missing: list[str] = []
    if not os.path.isfile(os.path.join(sdk, "platforms", BFA.PLATFORM, "android.jar")):
        missing.append(f"platforms/{BFA.PLATFORM}/android.jar")
    bt = os.path.join(sdk, "build-tools", BFA.BUILD_TOOLS)
    tools = (
        ("aapt2", (".exe",)),
        ("d8", (".bat", ".exe")),
        ("zipalign", (".exe",)),
        ("apksigner", (".bat", ".exe")),
    )
    for name, exts in tools:
        try:
            BFA.find_tool(bt, name, exts)
        except BFA.Stop:
            missing.append(f"build-tools/{BFA.BUILD_TOOLS}/{name}")
    return ", ".join(missing)


JDK = find_jdk()
SDK = os.environ.get("ANDROID_SDK_ROOT") or os.environ.get("ANDROID_HOME")
MISSING_SDK = missing_sdk_parts(os.path.abspath(SDK)) if SDK else "ANDROID_SDK_ROOT/ANDROID_HOME unset"


class FakeFwTools:
    def __init__(self, fail: str | None = None) -> None:
        self.found: list[str] = []
        self.commands: list[list[str]] = []
        self.sign_envs: list[dict[str, str]] = []
        self.fail = fail

    def find_tool(self, folder: str, name: str, exts: tuple[str, ...]) -> str:
        self.found.append(name)
        return os.path.join(folder, name)

    def run(self, cmd: list[str], env: dict[str, str]) -> str:
        tool = os.path.basename(cmd[0])
        self.commands.append([tool] + list(cmd[1:]))
        if tool == "apksigner" and len(cmd) > 1 and cmd[1] == "sign":
            self.sign_envs.append(dict(env))
        if tool == self.fail:
            raise BFA.Stop(f"{tool} failed (exit 1):\nmocked")
        if tool == "aapt2" and cmd[1] == "link":
            out = cmd[cmd.index("-o") + 1]
            with zipfile.ZipFile(out, "w") as z:
                z.writestr("AndroidManifest.xml", b"manifest")
                z.writestr("resources.arsc", b"arsc")
            r_path = Path(cmd[cmd.index("--java") + 1]) / "com" / "fleetwatch" / "app" / "R.java"
            r_path.parent.mkdir(parents=True, exist_ok=True)
            r_path.write_text("package com.fleetwatch.app;\n", encoding="utf-8")
        elif tool == "d8":
            dex = Path(cmd[cmd.index("--output") + 1]) / "classes.dex"
            dex.write_bytes(b"dex\n035\0")
        elif tool == "zipalign":
            shutil.copyfile(cmd[-2], cmd[-1])
        elif tool == "apksigner" and cmd[1] == "sign":
            shutil.copyfile(cmd[-1], cmd[cmd.index("--out") + 1])
        elif tool == "apksigner" and cmd[1] == "verify":
            return "Verifies\n"
        return ""


@unittest.skipIf(JDK is None, "JDK 11+ unavailable; JVM verifier tests skipped")
class FwAndroidVerifierTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        assert JDK is not None
        javac, cls.java = JDK
        cls.tmp = tempfile.TemporaryDirectory(prefix="fw-app-verifier-")
        cls.addClassCleanup(cls.tmp.cleanup)
        res = subprocess.run(
            [
                javac,
                "--release",
                "11",
                "-encoding",
                "UTF-8",
                "-Xlint:all",
                "-Werror",
                "-d",
                cls.tmp.name,
                str(VERIFIER),
                str(VERIFIER.with_name("UpdateGuard.java")),
                str(VERIFIER.with_name("WebViewRecovery.java")),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "UpdateGuardTest.java"),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "WebViewRecoveryTest.java"),
                str(VERIFIER.with_name("BubblePage.java")),
                str(VERIFIER.with_name("BubbleMessage.java")),
                str(VERIFIER.with_name("ConnectionStateDecider.java")),
                str(VERIFIER.with_name("ServerHistory.java")),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "ServerHistoryTest.java"),
                str(VERIFIER.with_name("MicBridge.java")),
                str(VERIFIER.with_name("PhoneSettingsBridge.java")),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "BubblePageTest.java"),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "MessageBubblesTest.java"),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "ConnectionStateDeciderTest.java"),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "ApkUpdateVerifierTest.java"),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "MicBridgeTest.java"),
                str(FW_APP / "test" / "com" / "fleetwatch" / "app" / "PhoneSettingsBridgeTest.java"),
                str(CLI),
            ],
            capture_output=True,
            text=True,
            timeout=60,
            creationflags=NO_WINDOW,
        )
        if res.returncode != 0:
            raise AssertionError("javac failed:\n" + res.stdout + res.stderr)

    def run_scenario(self, name: str) -> None:
        res = subprocess.run(
            [self.java, "-cp", self.tmp.name, "com.fleetwatch.app.FwAppUpdateCli", name],
            capture_output=True,
            text=True,
            timeout=30,
            creationflags=NO_WINDOW,
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertEqual(res.stdout.strip(), "OK")

    def test_update_and_renderer_guards(self) -> None:
        for suite in ("UpdateGuardTest", "WebViewRecoveryTest"):
            with self.subTest(suite=suite):
                subprocess.run([self.java, "-ea", "-cp", self.tmp.name, "com.fleetwatch.app." + suite],
                               check=True, timeout=30, creationflags=NO_WINDOW)

    def test_server_history(self) -> None:
        subprocess.run([self.java, "-cp", self.tmp.name, "com.fleetwatch.app.ServerHistoryTest"], check=True)

    def test_sha256_match(self) -> None:
        self.run_scenario("sha256-match")

    def test_bubble_page_and_document_allowlists(self) -> None:
        subprocess.run([self.java, "-cp", self.tmp.name, "com.fleetwatch.app.BubblePageTest"],
                       check=True, timeout=30, creationflags=NO_WINDOW)

    def test_message_bubbles(self) -> None:
        subprocess.run([self.java, "-cp", self.tmp.name, "com.fleetwatch.app.MessageBubblesTest"],
                       check=True, timeout=30, creationflags=NO_WINDOW)

    def test_file_chooser_denial(self) -> None:
        # Compile the actual WebChromeClient override and helper against small JVM-only Android doubles.
        main = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        method = re.search(r"(?ms)^([ \t]*)public boolean onShowFileChooser\(.*?^\1}", main)
        self.assertIsNotNone(method)
        helper = VERIFIER.with_name("FileChooserHelper.java").read_text(encoding="utf-8")
        fixture = CLI.with_name("FileChooserTest.java").read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory(prefix="fw-picker-") as tmp:
            source = Path(tmp) / "FileChooserTest.java"
            source.write_text(fixture.replace("// WEBVIEW_OVERRIDE", "@Override\n" + method.group())
                              + helper[helper.index("final class FileChooserHelper"):], encoding="utf-8")
            for command in ([JDK[0], "--release", "11", "-encoding", "UTF-8", "-d", tmp, str(source)],
                            [self.java, "-cp", tmp, "FileChooserTest"]):
                run = subprocess.run(command, capture_output=True, text=True, timeout=30, creationflags=NO_WINDOW)
                self.assertEqual(run.returncode, 0, run.stdout + run.stderr)

    def test_connection_and_update_rules(self) -> None:
        for runner in ("ConnectionStateDeciderTest", "ApkUpdateVerifierTest"):
            subprocess.run([self.java, "-cp", self.tmp.name, "com.fleetwatch.app." + runner],
                           check=True, timeout=30, creationflags=NO_WINDOW)

    def test_phone_settings_bridge_allowlist_and_actions(self) -> None:
        subprocess.run([self.java, "-cp", self.tmp.name, "com.fleetwatch.app.PhoneSettingsBridgeTest"],
                       check=True, timeout=30, creationflags=NO_WINDOW)

    def test_mic_bridge_permissions_and_payloads(self) -> None:
        subprocess.run([self.java, "-cp", self.tmp.name, "com.fleetwatch.app.MicBridgeTest"],
                       check=True, timeout=30, creationflags=NO_WINDOW)

    def test_sha256_mismatch_and_size_bounds(self) -> None:
        self.run_scenario("sha256-mismatch")

    def test_sha256_missing_or_malformed_fails_closed(self) -> None:
        self.run_scenario("sha256-missing")

    def test_https_url_and_host_allowlist(self) -> None:
        self.run_scenario("url-allowlist")

    def test_redirect_validation_rejects_downgrade_and_cross_origin(self) -> None:
        self.run_scenario("redirect-validation")


class FwAndroidBuildSigningTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fw-app-build-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.here = self.tmp / "android" / "fw-app"
        shutil.copytree(ROOT / "tests" / "fixtures" / "web_shell" / "web", self.tmp / "web")
        shutil.copytree(FW_APP / "src", self.here / "src")
        shutil.copytree(FW_APP / "res", self.here / "res")
        shutil.copyfile(FW_APP / "AndroidManifest.xml", self.here / "AndroidManifest.xml")
        self.sdk = self.tmp / "sdk"
        self.jdk = self.tmp / "jdk"
        jar = self.sdk / "platforms" / BFA.PLATFORM / "android.jar"
        jar.parent.mkdir(parents=True, exist_ok=True)
        jar.write_bytes(b"jar")
        (self.jdk / "bin").mkdir(parents=True, exist_ok=True)

    def invoke_build(
        self,
        argv: list[str] | None = None,
        env_overrides: dict[str, str | None] | None = None,
        tools: FakeFwTools | None = None,
    ) -> tuple[int, str, str, FakeFwTools]:
        tools = tools or FakeFwTools()
        base_env = {
            "PATH": os.environ.get("PATH", ""),
            "ANDROID_SDK_ROOT": str(self.sdk),
            "JAVA_HOME": str(self.jdk),
        }
        for k, v in (env_overrides or {}).items():
            if v is None:
                base_env.pop(k, None)
            else:
                base_env[k] = v

        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.object(BFA, "HERE", str(self.here)), \
                mock.patch.object(BFA, "find_tool", tools.find_tool), \
                mock.patch.object(BFA, "run", tools.run), \
                mock.patch.dict(os.environ, base_env, clear=True), \
                contextlib.redirect_stdout(stdout), \
                contextlib.redirect_stderr(stderr):
            try:
                code = BFA.main(argv or [])
            except BFA.Stop as exc:
                print(f"ERROR: {exc}", file=sys.stderr)
                code = 1
        return code, stdout.getvalue(), stderr.getvalue(), tools

    def test_release_build_fails_closed_when_signing_config_missing(self) -> None:
        code, out, err, tools = self.invoke_build()
        self.assertEqual(code, 1)
        self.assertIn("Missing release signing credentials", err)
        self.assertEqual(tools.commands, [])
        self.assertFalse((self.here / "build" / BFA.APK_NAME).exists())
        self.assertFalse((self.here / "build" / BFA.MANIFEST_NAME).exists())

    def test_release_build_fails_closed_on_partial_or_missing_keystore(self) -> None:
        ks = self.tmp / "release.jks"
        ks.write_bytes(b"keystore")
        full = {
            "FW_RELEASE_KEYSTORE": str(ks),
            "FW_RELEASE_KEYSTORE_PASSWORD": "store-secret",
            "FW_RELEASE_KEY_ALIAS": "fw-release",
            "FW_RELEASE_KEY_PASSWORD": "key-secret",
        }
        for drop in full:
            with self.subTest(drop=drop):
                partial = {k: v for k, v in full.items() if k != drop}
                code, _, err, tools = self.invoke_build(env_overrides=partial)
                self.assertEqual(code, 1)
                self.assertIn("Missing release signing credentials", err)
                self.assertEqual(tools.commands, [])

        missing_ks = dict(full, FW_RELEASE_KEYSTORE=str(self.tmp / "does-not-exist.jks"))
        code, _, err, tools = self.invoke_build(env_overrides=missing_ks)
        self.assertEqual(code, 1)
        self.assertIn("Release keystore file not found", err)
        self.assertEqual(tools.commands, [])

    def test_release_build_refuses_debug_keystore_and_debug_alias(self) -> None:
        debug_ks = self.tmp / "debug.keystore"
        debug_ks.write_bytes(b"debug")
        code, _, err, tools = self.invoke_build(env_overrides={
            "FW_RELEASE_KEYSTORE": str(debug_ks),
            "FW_RELEASE_KEYSTORE_PASSWORD": "s",
            "FW_RELEASE_KEY_ALIAS": "release",
            "FW_RELEASE_KEY_PASSWORD": "k",
        })
        self.assertEqual(code, 1)
        self.assertIn("Refusing debug.keystore", err)
        self.assertEqual(tools.commands, [])

        real_ks = self.tmp / "release.jks"
        real_ks.write_bytes(b"real")
        code, _, err, tools = self.invoke_build(env_overrides={
            "FW_RELEASE_KEYSTORE": str(real_ks),
            "FW_RELEASE_KEYSTORE_PASSWORD": "s",
            "FW_RELEASE_KEY_ALIAS": "androiddebugkey",
            "FW_RELEASE_KEY_PASSWORD": "k",
        })
        self.assertEqual(code, 1)
        self.assertIn("androiddebugkey", err)
        self.assertEqual(tools.commands, [])

    def test_release_build_with_env_credentials_signs_verifies_and_writes_manifest(self) -> None:
        ks = self.tmp / "release.jks"
        ks.write_bytes(b"release-ks")
        code, out, err, tools = self.invoke_build(env_overrides={
            "FW_RELEASE_KEYSTORE": str(ks),
            "FW_RELEASE_KEYSTORE_PASSWORD": "store-secret-value",
            "FW_RELEASE_KEY_ALIAS": "fw-prod",
            "FW_RELEASE_KEY_PASSWORD": "key-secret-value",
        })
        self.assertEqual(code, 0, err)
        apk = self.here / "build" / BFA.APK_NAME
        manifest_path = self.here / "build" / BFA.MANIFEST_NAME
        self.assertTrue(apk.is_file())
        self.assertTrue(manifest_path.is_file())

        sign_cmds = [c for c in tools.commands if c[0] == "apksigner" and c[1] == "sign"]
        verify_cmds = [c for c in tools.commands if c[0] == "apksigner" and c[1] == "verify"]
        self.assertEqual(len(sign_cmds), 1)
        self.assertEqual(len(verify_cmds), 1)
        joined_args = " ".join(sign_cmds[0])
        self.assertNotIn("store-secret-value", joined_args)
        self.assertNotIn("key-secret-value", joined_args)
        self.assertIn("env:FW_APKSIGNER_KS_PASS", sign_cmds[0])
        self.assertIn("env:FW_APKSIGNER_KEY_PASS", sign_cmds[0])
        self.assertEqual(tools.sign_envs[0]["FW_APKSIGNER_KS_PASS"], "store-secret-value")
        self.assertEqual(tools.sign_envs[0]["FW_APKSIGNER_KEY_PASS"], "key-secret-value")

        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected_sha = hashlib.sha256(apk.read_bytes()).hexdigest()
        self.assertEqual(manifest["version"], BFA.VERSION_NAME)
        self.assertEqual(manifest["apk"], BFA.APK_NAME)
        self.assertEqual(manifest["sha256"], expected_sha)
        self.assertEqual(manifest["bytes"], apk.stat().st_size)
        self.assertIn(f"sha256={expected_sha}", out)

    def test_release_build_with_signing_properties_file(self) -> None:
        ks_dir = self.tmp / "secrets"
        ks_dir.mkdir()
        (ks_dir / "prod.p12").write_bytes(b"p12")
        props = ks_dir / "signing.properties"
        props.write_text(
            "# release signing\n"
            "storeFile=prod.p12\n"
            "storePassword=prop-store-pass\n"
            "keyAlias=fw-rel\n"
            "keyPassword=prop-key-pass\n",
            encoding="utf-8",
        )
        code, _, err, tools = self.invoke_build(argv=["--signing-properties", str(props)])
        self.assertEqual(code, 0, err)
        sign_cmd = [c for c in tools.commands if c[0] == "apksigner" and c[1] == "sign"][0]
        self.assertEqual(sign_cmd[sign_cmd.index("--ks") + 1], str((ks_dir / "prod.p12").resolve()))

    def test_unsigned_build_skips_signing_and_clears_stale_unsigned(self) -> None:
        stale = self.here / "build" / BFA.UNSIGNED_NAME
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_bytes(b"stale")
        code, _, err, tools = self.invoke_build(argv=["--unsigned"], tools=FakeFwTools(fail="zipalign"))
        self.assertEqual(code, 1)
        self.assertIn("zipalign failed", err)
        self.assertFalse(stale.exists())

        code, out, err, tools = self.invoke_build(argv=["--unsigned"])
        self.assertEqual(code, 0, err)
        self.assertNotIn("apksigner", tools.found)
        self.assertTrue((self.here / "build" / BFA.UNSIGNED_NAME).is_file())
        with zipfile.ZipFile(self.here / "build" / BFA.UNSIGNED_NAME) as zf:
            self.assertEqual(zf.getinfo("classes.dex").date_time, BFA.web_shell.ZIP_TIME)
        self.assertFalse((self.here / "build" / BFA.MANIFEST_NAME).exists())
        self.assertIn("sha256=", out)

    def test_default_url_validation(self) -> None:
        code, _, err, _ = self.invoke_build(argv=["--unsigned", "--default-url", "http://fw.example.test:8444"])
        self.assertEqual(code, 1)
        self.assertIn("https://", err)

        code, _, err, _ = self.invoke_build(argv=["--unsigned", "--default-url", "https://fw.example.test:8444"])
        self.assertEqual(code, 0, err)
        cfg = (self.here / "build" / "obj" / "gen" / "com" / "fleetwatch" / "app" / "BuildConfig.java").read_text(
            encoding="utf-8"
        )
        self.assertIn('DEFAULT_URL = "https://fw.example.test:8444"', cfg)


@unittest.skipIf(JDK is None, "JDK 11+ unavailable; SDK smoke test skipped")
@unittest.skipIf(bool(MISSING_SDK), f"Android SDK incomplete: {MISSING_SDK}")
class FwAndroidBuildSdkSmokeTests(unittest.TestCase):
    def test_real_unsigned_and_release_signed_sdk_builds(self) -> None:
        assert JDK is not None and SDK is not None
        javac, _ = JDK
        java_home = os.path.dirname(os.path.dirname(javac))
        keytool = os.path.join(java_home, "bin", "keytool" + EXE)
        bt = os.path.join(os.path.abspath(SDK), "build-tools", BFA.BUILD_TOOLS)
        zipalign = BFA.find_tool(bt, "zipalign", (".exe",))
        aapt2 = BFA.find_tool(bt, "aapt2", (".exe",))
        apksigner = BFA.find_tool(bt, "apksigner", (".bat", ".exe"))

        with tempfile.TemporaryDirectory(prefix="fw-app-sdk-smoke-") as tmp:
            tmp_path = Path(tmp)
            shutil.copyfile(ROOT / "VERSION", tmp_path / "VERSION")
            shutil.copytree(ROOT / "web" / "assets", tmp_path / "web" / "assets")
            shutil.copyfile(ROOT / "web" / "index.html", tmp_path / "web" / "index.html")
            app_copy = tmp_path / "android" / "fw-app"
            shutil.copytree(FW_APP, app_copy, ignore=shutil.ignore_patterns("build", "__pycache__"))
            script = app_copy / "build_fw_apk.py"

            p_unsigned = subprocess.run(
                [sys.executable, "-I", "-B", str(script), "--unsigned", "--sdk", SDK, "--java-home", java_home],
                capture_output=True,
                text=True,
                timeout=300,
                creationflags=NO_WINDOW,
            )
            self.assertEqual(p_unsigned.returncode, 0, p_unsigned.stdout + p_unsigned.stderr)
            unsigned_apk = app_copy / "build" / BFA.UNSIGNED_NAME
            self.assertTrue(unsigned_apk.is_file())

            p_align = subprocess.run(
                [zipalign, "-c", "-p", "4", str(unsigned_apk)],
                capture_output=True,
                text=True,
                timeout=60,
                creationflags=NO_WINDOW,
            )
            self.assertEqual(p_align.returncode, 0, p_align.stdout + p_align.stderr)

            p_badging = subprocess.run(
                [aapt2, "dump", "badging", str(unsigned_apk)],
                capture_output=True,
                text=True,
                timeout=60,
                creationflags=NO_WINDOW,
            )
            self.assertEqual(p_badging.returncode, 0, p_badging.stdout + p_badging.stderr)
            self.assertIn("package: name='com.fleetwatch.app'", p_badging.stdout)
            self.assertIn(f"versionName='{BFA.VERSION_NAME}'", p_badging.stdout)
            with zipfile.ZipFile(unsigned_apk) as z:
                dex = z.read("classes.dex")
                self.assertIn("res/raw/page_bubbles.js", z.namelist())
                packed = json.loads(z.read("assets/web-shell/manifest.json"))
                # test_android_web_shell.py checks these bytes against the daemon's rules.
                shell = BFA.web_shell.build_shell(ROOT / "web")
                self.assertEqual(len(shell), len(packed["assets"]) + 2)
                for name, data in shell.items():
                    self.assertTrue(z.read("assets/web-shell/" + name) == data, name)
                    if name.startswith("assets/") and not name.startswith("assets/bundles/"):
                        self.assertTrue(data == (ROOT / "web" / name).read_bytes(), name)
                page = z.read("assets/web-shell/index.html")
                self.assertEqual(hashlib.sha256(page).hexdigest(), packed["index_sha256"])
            self.assertIn(b"Lcom/fleetwatch/app/ApkUpdateVerifier;", dex)
            self.assertIn(b"Lcom/fleetwatch/app/PageBubbleActivity;", dex)

            ks = tmp_path / "ephemeral-release.jks"
            subprocess.run(
                [
                    keytool,
                    "-genkeypair",
                    "-storetype",
                    "JKS",
                    "-keystore",
                    str(ks),
                    "-storepass",
                    "rel-store-test-pass",
                    "-alias",
                    "fw-test-rel",
                    "-keypass",
                    "rel-key-test-pass",
                    "-keyalg",
                    "RSA",
                    "-keysize",
                    "2048",
                    "-validity",
                    "30",
                    "-dname",
                    "CN=FW Test,O=Test,C=US",
                ],
                check=True,
                capture_output=True,
                text=True,
                timeout=60,
                creationflags=NO_WINDOW,
            )
            props = tmp_path / "release.properties"
            props.write_text(
                f"storeFile={ks}\n"
                "storePassword=rel-store-test-pass\n"
                "keyAlias=fw-test-rel\n"
                "keyPassword=rel-key-test-pass\n",
                encoding="utf-8",
            )
            p_signed = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-B",
                    str(script),
                    "--signing-properties",
                    str(props),
                    "--sdk",
                    SDK,
                    "--java-home",
                    java_home,
                ],
                capture_output=True,
                text=True,
                timeout=300,
                creationflags=NO_WINDOW,
            )
            self.assertEqual(p_signed.returncode, 0, p_signed.stdout + p_signed.stderr)
            signed_apk = app_copy / "build" / BFA.APK_NAME
            manifest_path = app_copy / "build" / BFA.MANIFEST_NAME
            self.assertTrue(signed_apk.is_file())
            self.assertTrue(manifest_path.is_file())

            p_verify = subprocess.run(
                [apksigner, "verify", "--verbose", str(signed_apk)],
                capture_output=True,
                text=True,
                timeout=60,
                creationflags=NO_WINDOW,
            )
            self.assertEqual(p_verify.returncode, 0, p_verify.stdout + p_verify.stderr)
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            self.assertEqual(manifest["sha256"], hashlib.sha256(signed_apk.read_bytes()).hexdigest())
            self.assertEqual(manifest["bytes"], signed_apk.stat().st_size)


class FwAndroidStaticGuardrailsTests(unittest.TestCase):
    def test_obsidian_shell_palette(self) -> None:
        fixture = ROOT / "tests" / "fixtures" / "android_palette.json"
        palette = json.loads(fixture.read_text(encoding="utf-8"))["orbis"]["dark"]
        self.assertEqual(palette, {
            "canvas": "#080A0E", "surface": "#12151A", "border": "#1E2228", "accent": "#7DC9FC",
        })
        resources = ET.parse(FW_APP / "res" / "values" / "styles.xml")
        main = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        for role, resource, constant in (
            ("canvas", "orbis_canvas_bg", "CANVAS_BG_COLOR"),
            ("surface", "orbis_surface", "CARD_BG_COLOR"),
            ("border", "orbis_border", "CARD_BORDER_COLOR"),
            ("accent", "orbis_accent", "ACCENT"),
        ):
            self.assertEqual(resources.findtext(f"color[@name='{resource}']"), palette[role])
            self.assertIn(f"int {constant} = 0xFF{palette[role][1:]};", main)
        theme = resources.find("style[@name='Theme.FleetWatch']")
        for attr in ("windowBackground", "statusBarColor", "navigationBarColor"):
            self.assertEqual(theme.findtext(f"item[@name='android:{attr}']"), "@color/orbis_canvas_bg")
        self.assertIn("webView.setBackgroundColor(CANVAS_BG_COLOR)", main)

    def test_grouped_settings_and_floating_actions(self) -> None:
        main = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        start = main.index("private void showSettingsDialog()")
        sub = main.index("private void showFloatingDialog()", start)
        bridge = main.index("private final PhoneSettingsBridge", sub)
        top, floating = main[start:sub], main[sub:bridge]
        self.assertEqual(re.findall(r'sheet\.(\w+)\(', top), [
            "heading", "action", "action", "divider", "action", "divider", "heading", "action", "dialog",
        ])
        for item in ('heading("Connection")', '"Server URL", this::showUrlDialog',
                     '"Reload", this::reloadPage', '"Floating & PiP', "this::showFloatingDialog",
                     'heading("App Update · v" + APP_VERSION)', '"Update APK", this::triggerApkUpdate'):
            self.assertIn(item, top)
        self.assertIn("this::showSettingsDialog, this::showUrlDialog", main[bridge:])
        self.assertIn('"Floating & PiP", this::showSettingsDialog', floating)
        bubbles, pip = floating.split("if (isPipSupported())")
        self.assertIn("if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)", bubbles)
        self.assertEqual(bubbles.count("sheet.action("), 6)
        for callback in ("this::floatAsBubble", "this::openOrRequestBubbleSettings",
                         "configureBubbles(true)", "setAutoBubbleOnLeaveEnabled(next)",
                         "configureBubbles(false)", "this::testMessageBubble"):
            self.assertIn(callback, bubbles)
        self.assertEqual(pip.count("sheet.action("), 2)
        self.assertIn("this::enterPipMode", pip)
        self.assertIn("setPipEnabled(next)", pip)
        for section in (top, floating):
            self.assertIn("showDialogTracked(sheet.dialog())", section)

    def test_compact_failover_and_recovery_actions(self) -> None:
        main = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        banner = main[main.index("failoverBanner = new"):main.index("content.addView(webView")]
        self.assertIn("BANNER_HEIGHT_DP = 36;", main)
        self.assertIn("CARD_BORDER_DP = 1;", main)
        self.assertIn("strip.setBackgroundColor(CARD_BG_COLOR)", banner)
        self.assertIn("failoverBanner.setBackgroundColor(CARD_BORDER_COLOR)", banner)
        self.assertIn("dp(BANNER_HEIGHT_DP) - dp(CARD_BORDER_DP)", banner)
        self.assertIn('cardText("×", TITLE_TEXT_SP, CARD_DETAIL_COLOR)', banner)
        self.assertIn("remove(KEY_PRIMARY)", banner)
        overlay = main[main.index("private View buildErrorOverlay()"):main.index("private void showVpnError")]
        self.assertEqual(re.findall(r"card.addView\((\w+)\)", overlay),
                         ["errorTitle", "errorDetail", "errorAction", "links"])
        self.assertIn("links.setOrientation(LinearLayout.HORIZONTAL)", overlay)
        self.assertIn('addErrorLink(links, "Server", v -> showUrlDialog())', overlay)
        self.assertIn('addErrorLink(links, "Settings", v -> showSettingsDialog())', overlay)
        self.assertIn('addErrorLink(links, "Switch Back", v -> probeServers(true, false))', overlay)
        state = main[main.index("private void showFailoverBanner()"):main.index("private boolean transportAllowed(")]
        self.assertIn("String primary = primaryServer()", state)
        self.assertIn("int visibility = primary.isEmpty() ? View.GONE : View.VISIBLE", state)
        for view in ("failoverBanner", "switchBack"):
            self.assertIn(f"{view}.setVisibility(visibility)", state)

    @unittest.skipUnless(shutil.which("node"), "Node unavailable for the WebView bridge harness")
    def test_phone_settings_web_controls(self) -> None:
        subprocess.run(["node", str(ROOT / "tests" / "fw_android" / "phone_settings.test.js")],
                       check=True, timeout=30, creationflags=NO_WINDOW)

    @unittest.skipUnless(shutil.which("node"), "Node unavailable for the WebView bridge harness")
    def test_bubble_web_navigation(self) -> None:
        subprocess.run(["node", str(FW_APP / "test" / "page_bubbles.test.js")],
                       check=True, timeout=30, creationflags=NO_WINDOW)

    def test_bubble_activity_and_conversation_wiring(self) -> None:
        ns = "{http://schemas.android.com/apk/res/android}"
        root = ET.parse(FW_APP / "AndroidManifest.xml").getroot()
        activity = root.find(f".//activity[@{ns}name='.PageBubbleActivity']")
        self.assertIsNotNone(activity)
        for key, value in {"exported": "false", "allowEmbedded": "true", "resizeableActivity": "true",
                           "documentLaunchMode": "always"}.items():
            self.assertEqual(activity.get(ns + key), value)
        self.assertIsNotNone(root.find(f"uses-permission[@{ns}name='android.permission.POST_NOTIFICATIONS']"))
        notifications = VERIFIER.with_name("PageBubbles.java").read_text(encoding="utf-8")
        for call in ["new ShortcutInfo.Builder(activity, id)", ".setLongLived(true)", ".setShortcutId(id)",
                     "new Notification.BubbleMetadata.Builder(bubbleIntent, icon)", "PendingIntent.FLAG_MUTABLE",
                     ".setLocusId(locusId)", "ShortcutInfo.SHORTCUT_CATEGORY_CONVERSATION",
                     "new Notification.MessagingStyle(", ".setBubbleMetadata(bubble)", ".setDesiredHeight(HEIGHT_DP)",
                     "manager.areBubblesEnabled()", "manager.areNotificationsEnabled()",
                     "channel.getConversationId() != null && channel.canBubble()", "getBubblePreference()",
                     "int bubbleRequestCode = requestCode ^ BUBBLE_REQUEST_CODE_SALT;",
                     "PendingIntent.getActivity(activity, bubbleRequestCode, target,"]:
            self.assertIn(call, notifications)
        self.assertLess(notifications.index("pushDynamicShortcut(shortcut)"), notifications.index(".notify("))
        messages = VERIFIER.with_name("MessageBubbles.java").read_text(encoding="utf-8")
        for call in ["new Notification.BubbleMetadata.Builder(bubbleIntent, icon)", "PendingIntent.FLAG_MUTABLE",
                     ".setLocusId(locusId)", "ShortcutInfo.SHORTCUT_CATEGORY_CONVERSATION",
                     "new Notification.MessagingStyle(", ".setShortcutId(id)", ".setBubbleMetadata(bubble)",
                     "int bubbleRequestCode = requestCode ^ BUBBLE_REQUEST_CODE_SALT;",
                     "PendingIntent.getActivity(activity, bubbleRequestCode, target,"]:
            self.assertIn(call, messages)
        # Main Console must post under BUBBLE_PREFERENCE_SELECTED: the notification gate ignores the bubble
        # preference, and the shade notification is only suppressed when Android will definitely expand a bubble.
        self.assertIn("PageBubbles.notificationsAllowed(activity, CHANNEL_ID, id)", messages)
        self.assertNotIn("PageBubbles.allowed(", messages)
        self.assertNotIn("hasWindowFocus()", messages)
        self.assertIn(".setSuppressNotification(message.autoExpand", messages)
        self.assertIn("PageBubbles.bubblesAllAllowed(activity, CHANNEL_ID, id)", messages)
        for name in ["static boolean notificationsAllowed(", "static boolean canAutoBubble(",
                     "static boolean bubblesAllAllowed(", "static boolean bubblesDisabled("]:
            self.assertIn(name, notifications)
        gate = notifications[notifications.index("static boolean notificationsAllowed("):
                             notifications.index("static boolean canAutoBubble(")]
        self.assertNotIn("getBubblePreference", gate)
        main_src = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        for call in ["requestNotificationsOnFirstLaunch();", "PREF_ASKED_POST_NOTIFICATIONS",
                     "REQUEST_STARTUP_NOTIFICATIONS", "PageBubbles.ensureChannel(this, MessageBubbles.CHANNEL_ID)",
                     "pendingFloatBubble"]:
            self.assertIn(call, main_src)
        bubble = VERIFIER.with_name("PageBubbleActivity.java").read_text(encoding="utf-8")
        self.assertIn("BubblePage.find(getIntent().getStringExtra(PageBubbles.EXTRA_PAGE))", bubble)
        self.assertIn("BubblePage.isDocument(server, url)", bubble)
        self.assertIn("ApkUpdateVerifier.isSameOrigin(server, url)", bubble)
        self.assertIn("BubblePage.isAllowedSubresource(server, url)", bubble)
        self.assertIn("view.loadUrl(entry)", bubble)
        main = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        script = (FW_APP / "res" / "raw" / "page_bubbles.js").read_text(encoding="utf-8")
        for method in ["FleetWatchAndroid.openPageBubble", "FleetWatchAndroid.canUseBubbles"]:
            self.assertIn(method, main)
            self.assertIn(method, script)
        self.assertIn("BubblePage.isDocument(server, url) && BubblePage.isDocument(server, web.getUrl())", main)
        self.assertIn("PageBubbles.PREF_ENABLED, false", main)
        self.assertIn("Build.VERSION.SDK_INT >= Build.VERSION_CODES.R", main)

    def test_activity_webview_and_back_callback_lifecycle(self) -> None:
        main = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        bubble = VERIFIER.with_name("PageBubbleActivity.java").read_text(encoding="utf-8")
        lifecycle = VERIFIER.with_name("WebViewLifecycle.java").read_text(encoding="utf-8")

        self.assertIn("private android.window.OnBackInvokedCallback backInvokedCallback;", main)
        self.assertIn("backInvokedCallback = this::onBackPressed;", main)
        self.assertIn("unregisterOnBackInvokedCallback(backInvokedCallback);", main)
        self.assertIn("if (webView != null) webView.onResume();", main)
        self.assertIn("if (webView != null) webView.onPause();", main)
        self.assertIn("WebViewLifecycle.destroy(webView);", main)
        self.assertIn("webView = null;", main)
        self.assertEqual(
            main.count("CookieManager.getInstance()::flush"),
            1,
            "CookieManager.flush should run in onStop() only, not duplicated in onPause()",
        )
        on_start = main[main.index("protected void onStart()"):main.index("protected void onResume()")]
        on_resume = main[main.index("protected void onResume()"):main.index("protected void onPause()")]
        on_pause = main[main.index("protected void onPause()"):main.index("protected void onStop()")]
        on_stop = main[main.index("protected void onStop()"):main.index("protected void onDestroy()")]
        self.assertIn("if (webView != null) webView.onResume();", on_start)
        self.assertNotIn("webView.onResume()", on_resume)
        self.assertNotIn("webView.onPause()", on_pause)
        self.assertIn("if (webView != null) webView.onPause();", on_stop)
        self.assertNotIn("CookieManager.getInstance()::flush", on_pause)
        self.assertIn("CookieManager.getInstance()::flush", on_stop)

        bubble_on_start = bubble[bubble.index("protected void onStart()"):bubble.index("protected void onStop()")]
        bubble_on_stop = bubble[bubble.index("protected void onStop()"):bubble.index("protected void onDestroy()")]
        self.assertIn("if (view != null) view.onResume();", bubble_on_start)
        self.assertIn("if (view != null) view.onPause();", bubble_on_stop)
        self.assertNotIn("protected void onPause()", bubble)
        self.assertIn("WebViewLifecycle.destroy(view);", bubble)
        self.assertIn("view = null;", bubble)

        for token in (
            "((ViewGroup) parent).removeView(view);",
            "view.stopLoading();",
            "view.onPause();",
            "view.setWebChromeClient(null);",
            "view.setWebViewClient(new WebViewClient());",
            "view.removeAllViews();",
            "view.destroy();",
        ):
            self.assertIn(token, lifecycle)

    def test_picture_in_picture_manifest_and_activity_wiring(self) -> None:
        ns = "{http://schemas.android.com/apk/res/android}"
        root = ET.parse(FW_APP / "AndroidManifest.xml").getroot()
        activity = root.find(f".//activity[@{ns}name='.MainActivity']")
        self.assertIsNotNone(activity)
        assert activity is not None
        self.assertEqual(activity.get(ns + "supportsPictureInPicture"), "true")
        config_changes = set((activity.get(ns + "configChanges") or "").split("|"))
        for req in ("orientation", "screenSize", "smallestScreenSize", "screenLayout"):
            self.assertIn(req, config_changes)
        main = VERIFIER.with_name("MainActivity.java").read_text(encoding="utf-8")
        for token in (
            "PackageManager.FEATURE_PICTURE_IN_PICTURE",
            "new PictureInPictureParams.Builder()",
            "setAutoEnterEnabled(",
            "setSeamlessResizeEnabled(false)",
            "enterPictureInPictureMode(",
            "onUserLeaveHint()",
            "onPictureInPictureModeChanged(",
            "PhoneSettingsBridge.pipModeScript(",
        ):
            self.assertIn(token, main)
        index_html = dashboard_source()
        for token in ("fwPhonePipRow", "fwPhoneEnterPipBtn", "fwPhonePipToggle", "html.fw-pip-mode"):
            self.assertIn(token, index_html)

    def test_manifest_and_activity_security_invariants(self) -> None:
        ns = "{http://schemas.android.com/apk/res/android}"
        root = ET.parse(FW_APP / "AndroidManifest.xml").getroot()
        app = root.find("application")
        assert app is not None
        self.assertEqual(app.get(ns + "usesCleartextTraffic"), "true")
        self.assertEqual(app.get(ns + "allowBackup"), "false")
        self.assertEqual(app.get(ns + "dataExtractionRules"), "@xml/data_extraction_rules")
        self.assertEqual(app.get(ns + "fullBackupContent"), "@xml/backup_rules")
        expected_domains = [("root", "."), ("file", "."), ("database", "."), ("sharedpref", "."), ("external", ".")]
        full_backup = ET.parse(FW_APP / "res" / "xml" / "backup_rules.xml").getroot()
        self.assertEqual(full_backup.tag, "full-backup-content")
        self.assertEqual([(e.get("domain"), e.get("path")) for e in full_backup.findall("exclude")], expected_domains)
        rules = ET.parse(FW_APP / "res" / "xml" / "data_extraction_rules.xml").getroot()
        self.assertEqual(rules.tag, "data-extraction-rules")
        for part in ("cloud-backup", "device-transfer"):
            section = rules.find(part)
            self.assertIsNotNone(section, part)
            assert section is not None
            self.assertEqual([(e.get("domain"), e.get("path")) for e in section.findall("exclude")], expected_domains)
            self.assertEqual(section.findall("include"), [], part)
        receivers = app.findall("receiver")
        self.assertEqual(len(receivers), 1)
        self.assertEqual(receivers[0].get(ns + "exported"), "false")

        main_java = (FW_APP / "src" / "com" / "fleetwatch" / "app" / "MainActivity.java").read_text(encoding="utf-8")
        self.assertIn("hasActiveVpnTransport(MainActivity.this)", main_java)
        self.assertIn("shouldInterceptRequest(", main_java)
        self.assertIn("NetworkCapabilities.TRANSPORT_VPN", main_java)
        self.assertIn("cm.getAllNetworks()", main_java)
        self.assertIn("cm.getLinkProperties(", main_java)
        self.assertIn("ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(", main_java)
        self.assertIn("ApkUpdateVerifier.isTailscaleCgnatRoute(", main_java)
        self.assertIn("setAllowContentAccess(false)", main_java)
        self.assertNotIn("setAllowContentAccess(true)", main_java)
        self.assertIn("BubblePage.isAllowedSubresource(", main_java)
        self.assertIn("ApkUpdateVerifier.isValidHttpsUrl(trustedBaseUrl)", main_java)
        self.assertIn("setInstanceFollowRedirects(false)", main_java)
        self.assertIn("ApkUpdateVerifier.validateRedirect(", main_java)
        self.assertIn("ApkUpdateVerifier.parseManifest(", main_java)
        self.assertIn("ApkUpdateVerifier.copyAndVerifySha256(", main_java)
        self.assertLess(
            main_java.index("ApkUpdateVerifier.copyAndVerifySha256("),
            main_java.index("getPackageInstaller()"),
        )
        self.assertNotIn("http://", main_java)
        self.assertNotIn("buildQuickBar(", main_java)
        self.assertIn("showSettingsDialog()", main_java)
        self.assertIn('"Server URL"', main_java)
        self.assertIn('"Reload"', main_java)
        self.assertIn('"Update APK"', main_java)
        self.assertIsNotNone(root.find(f"uses-permission[@{ns}name='android.permission.RECORD_AUDIO']"))
        mic_feature = root.find(f"uses-feature[@{ns}name='android.hardware.microphone']")
        self.assertIsNotNone(mic_feature)
        self.assertEqual(mic_feature.get(ns + "required"), "false")
        query_actions = [
            el.get(ns + "name")
            for el in root.findall("./queries/intent/action")
        ]
        self.assertIn("android.speech.action.RECOGNIZE_SPEECH", query_actions)
        self.assertIn("onPermissionRequest(PermissionRequest request)", main_java)
        self.assertIn("PermissionRequest.RESOURCE_AUDIO_CAPTURE", main_java)
        self.assertNotIn("request.grant(request.getResources())", main_java)
        self.assertIn("MicBridge.REQUEST_AUDIO_PERMISSION", main_java)
        self.assertIn("MicBridge.REQUEST_VOICE_RECOGNITION", main_java)
        self.assertIn("clearPendingAudioPermissionRequest()", main_java)
        self.assertNotIn("android.speech.RecognitionService", query_actions)

        mic_java = (FW_APP / "src" / "com" / "fleetwatch" / "app" / "MicBridge.java").read_text(encoding="utf-8")
        expected_codes = {
            "RESULT_NO_MATCH": ("RECOGNIZER_RESULT_NO_MATCH", 1),
            "RESULT_CLIENT_ERROR": ("RECOGNIZER_RESULT_CLIENT_ERROR", 2),
            "RESULT_SERVER_ERROR": ("RECOGNIZER_RESULT_SERVER_ERROR", 3),
            "RESULT_NETWORK_ERROR": ("RECOGNIZER_RESULT_NETWORK_ERROR", 4),
            "RESULT_AUDIO_ERROR": ("RECOGNIZER_RESULT_AUDIO_ERROR", 5),
        }
        for sdk_name, (bridge_name, expected_val) in expected_codes.items():
            self.assertIn(f"static final int {bridge_name} = {expected_val};", mic_java)
        sdk_root = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
        android_jar = (
            Path(sdk_root) / "platforms" / "android-35" / "android.jar"
            if sdk_root
            else None
        )
        javap = shutil.which("javap")
        if android_jar and android_jar.is_file() and javap:
            out = subprocess.check_output(
                [javap, "-constants", "-cp", str(android_jar), "android.speech.RecognizerIntent"],
                text=True,
                timeout=30,
                creationflags=NO_WINDOW,
            )
            for sdk_name, (_, expected_val) in expected_codes.items():
                self.assertIn(f"int {sdk_name} = {expected_val};", out)

        build_py = (FW_APP / "build_fw_apk.py").read_text(encoding="utf-8")
        self.assertNotIn("ensure_debug_keystore", build_py)
        self.assertNotIn("DEBUG_PASS", build_py)
        self.assertNotIn("-genkeypair", build_py)

        companion_build_py = (ROOT / "android" / "build_apk.py").read_text(encoding="utf-8")
        self.assertIn("-storepass:env", companion_build_py)
        self.assertIn("-keypass:env", companion_build_py)
        self.assertIn("env:CUW_DEBUG_KS_PASS", companion_build_py)
        self.assertIn("env:CUW_DEBUG_KEY_PASS", companion_build_py)
        self.assertNotIn("'pass:' + DEBUG_PASS", companion_build_py)

        gitignore = (ROOT / ".gitignore").read_text(encoding="utf-8").splitlines()
        self.assertIn("android/fw-app/build/", gitignore)

    def test_permission_and_activity_request_codes_are_unique(self) -> None:
        src_dir = FW_APP / "src" / "com" / "fleetwatch" / "app"
        codes: dict[str, int] = {}
        pat = re.compile(r"\bstatic\s+final\s+int\s+(REQUEST_[A-Z0-9_]+)\s*=\s*(\d+)\s*;")
        for path in sorted(src_dir.glob("*.java")):
            text = path.read_text(encoding="utf-8")
            for name, raw_val in pat.findall(text):
                key = f"{path.stem}.{name}"
                codes[key] = int(raw_val)
        expected_keys = {
            "MainActivity.REQUEST_FILE_CHOOSER",
            "MainActivity.REQUEST_BUBBLE_PERMISSION",
            "MainActivity.REQUEST_STARTUP_NOTIFICATIONS",
            "MicBridge.REQUEST_AUDIO_PERMISSION",
            "MicBridge.REQUEST_VOICE_RECOGNITION",
        }
        self.assertTrue(expected_keys.issubset(codes.keys()), f"Missing keys: {expected_keys - codes.keys()}")
        by_value: dict[int, list[str]] = {}
        for key, val in codes.items():
            by_value.setdefault(val, []).append(key)
        collisions = {val: names for val, names in by_value.items() if len(names) > 1}
        self.assertEqual(collisions, {}, f"Request code collision: {collisions}")
        self.assertEqual(codes["MainActivity.REQUEST_STARTUP_NOTIFICATIONS"], 4005)
        self.assertNotEqual(
            codes["MainActivity.REQUEST_STARTUP_NOTIFICATIONS"],
            codes["MicBridge.REQUEST_AUDIO_PERMISSION"],
        )

    def test_launcher_icons_present_for_all_densities(self) -> None:
        res_dir = FW_APP / "res"
        for density in ("mdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi"):
            for name in ("ic_launcher.png", "ic_launcher_foreground.png"):
                icon = res_dir / f"mipmap-{density}" / name
                self.assertTrue(icon.is_file(), f"Missing {icon}")
                self.assertTrue(icon.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"), str(icon))
        adaptive = (res_dir / "mipmap-anydpi-v26" / "ic_launcher.xml").read_text(encoding="utf-8")
        self.assertIn("@mipmap/ic_launcher_foreground", adaptive)
        self.assertIn("@drawable/ic_launcher_bg", adaptive)

    def test_android_bubbles_settings_and_notification_preferences(self) -> None:
        ns = {"android": "http://schemas.android.com/apk/res/android"}
        root = ET.parse(FW_APP / "AndroidManifest.xml").getroot()
        main_act = next(
            (
                a for a in root.findall("./application/activity")
                if a.attrib.get(f"{{{ns['android']}}}name") == ".MainActivity"
            ),
            None,
        )
        self.assertIsNotNone(main_act)
        has_notif_prefs = any(
            any(
                el.attrib.get(f"{{{ns['android']}}}name") == "android.intent.action.MAIN"
                for el in flt.findall("action")
            )
            and any(
                el.attrib.get(f"{{{ns['android']}}}name")
                == "android.intent.category.NOTIFICATION_PREFERENCES"
                for el in flt.findall("category")
            )
            for flt in main_act.findall("intent-filter")
        )
        self.assertTrue(has_notif_prefs)

        main_java = (FW_APP / "src" / "com" / "fleetwatch" / "app" / "MainActivity.java").read_text(
            encoding="utf-8"
        )
        self.assertIn("INTENT_CATEGORY_NOTIFICATION_PREFERENCES", main_java)
        self.assertIn("FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY", main_java)
        self.assertIn("consumed.removeCategory(", main_java)
        self.assertIn("savedInstanceState == null && isNotificationPreferencesIntent(", main_java)
        self.assertIn("setMessageBubblesEnabled(true, false)", main_java)
        self.assertIn("catch (ActivityNotFoundException | SecurityException", main_java)
        self.assertIn("Settings.ACTION_APP_NOTIFICATION_SETTINGS", main_java)
        self.assertIn("Android Bubbles: ", main_java)
        self.assertIn("PageBubbles.bubblePreferenceLabel(this)", main_java)
        self.assertIn("PageBubbles.migrateLegacyPageChannelName(this)", main_java)
        self.assertIn("STATE_PENDING_BUBBLE_SETTINGS", main_java)
        self.assertIn("protected void onSaveInstanceState(Bundle outState)", main_java)
        self.assertLess(
            main_java.index("pendingBubbleSettings = false;"),
            main_java.index("if (results == null || results.length == 0) return;"),
        )

        bubbles_java = (FW_APP / "src" / "com" / "fleetwatch" / "app" / "PageBubbles.java").read_text(
            encoding="utf-8"
        )
        self.assertIn('"Orbis Pages"', bubbles_java)
        self.assertIn('"Fleet Watch pages".contentEquals(', bubbles_java)
        self.assertIn('"Selected or None"', bubbles_java)
        self.assertIn("static String bubblePreferenceLabel(Activity activity)", bubbles_java)
        self.assertIn("static void migrateLegacyPageChannelName(Activity activity)", bubbles_java)

        html = dashboard_source()
        self.assertIn("autoExpand: manual || document.hidden || autoFloat", html)
        self.assertIn("window.__fwMessageBubblePoll?.(list, true)", html)

        node = shutil.which("node")
        if node:
            bundle = "assets/bundles/message-bubbles.js"
            self.assertIn(f'<script id="fwMessageBubbles" src="/{bundle}"></script>', html)
            js_probe = (
                "const posted = [];\n"
                "const mk = () => ({ hidden: false, disabled: false, textContent: '', "
                "setAttribute() {}, addEventListener() {}, dataset: {}, querySelector() { return null; } });\n"
                "const els = {};\n"
                "global.document = { hidden: false, getElementById(id) { return els[id] || (els[id] = mk()); }, "
                "querySelector() { return null; }, querySelectorAll() { return []; }, addEventListener() {} };\n"
                "global.MutationObserver = class { observe() {} };\n"
                "global.window = { addEventListener() {}, FleetWatchAndroid: { "
                "getMessageBubblesEnabled: () => true, canUseMessageBubbles: () => true, "
                "notifyMessageBubble: (j) => { posted.push(JSON.parse(j)); return true; } } };\n"
                + (ROOT / "web" / bundle).read_text(encoding="utf-8")
                + "\nconst now = Date.now() + 5000;\n"
                "window.__fwMessageBubblePoll([{ id: 'ah1', status: 'running', reply: '', "
                "prompt_preview: 'Demo' }], true);\n"
                "window.__fwMessageBubblePoll([{ id: 'ah1', status: 'completed', reply: 'First', "
                "prompt_preview: 'Demo', finished_at_ms: now }], true);\n"
                "window.__fwMessageBubblePoll([{ id: 'ah1', status: 'completed', reply: 'First', "
                "prompt_preview: 'Demo', finished_at_ms: now }], true);\n"
                "window.__fwMessageBubblePoll([{ id: 'ah1', status: 'completed', reply: 'Second', "
                "prompt_preview: 'Demo', finished_at_ms: now + 1000 }], true);\n"
                "console.log(JSON.stringify(posted));\n"
            )
            out = subprocess.check_output(
                [node, "-e", js_probe], text=True, timeout=15, creationflags=NO_WINDOW
            )
            posted = json.loads(out)
            self.assertEqual([p["text"] for p in posted], ["First", "Second"])
            self.assertTrue(all(p["autoExpand"] is True for p in posted))
            self.assertTrue(all(p["threadId"] == "main-console" and p["title"] == "Main Console" for p in posted))
            self.assertTrue(all("Ad-Hoc: Demo" in p["sender"] for p in posted))

    def test_hygiene_lf_line_length_and_python39(self) -> None:
        files: list[Path] = []
        for base in (FW_APP, ROOT / "tests" / "fw_android"):
            for dp, dns, fns in os.walk(base):
                dns[:] = sorted(d for d in dns if d not in ("build", "__pycache__"))
                for fn in sorted(fns):
                    files.append(Path(dp) / fn)
        files.append(Path(__file__))
        for path in files:
            data = path.read_bytes()
            if path.suffix.lower() == ".png":
                self.assertTrue(data.startswith(b"\x89PNG\r\n\x1a\n"), str(path))
                continue
            self.assertNotIn(b"\r", data, str(path))
            self.assertTrue(data.endswith(b"\n"), str(path))
            text = data.decode("utf-8")
            if path.suffix in (".py", ".java", ".xml"):
                for lineno, line in enumerate(text.split("\n"), 1):
                    self.assertLessEqual(len(line), 120, f"{path}:{lineno}")
            if path.suffix == ".py":
                ast.parse(text, filename=str(path), feature_version=(3, 9))


if __name__ == "__main__":
    unittest.main()
