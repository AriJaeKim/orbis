"""Tests for fw-app javac -Xlint:all,-options -Werror, debug StrictMode, and off-main-thread commit."""
from __future__ import annotations

import contextlib
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tests.test_fw_android_app import BFA, FW_APP, FakeFwTools, JDK, NO_WINDOW  # noqa: E402

COMPANION_SRC = ROOT / "android" / "src" / "cuw" / "companion"


class FwJavacFlagsTests(unittest.TestCase):
    def test_build_fw_apk_passes_xlint_and_werror(self) -> None:
        with tempfile.TemporaryDirectory(prefix="fw-xlint-argv-") as tmp_str:
            tmp = Path(tmp_str)
            here = tmp / "android" / "fw-app"
            shutil.copytree(ROOT / "tests" / "fixtures" / "web_shell" / "web", tmp / "web")
            shutil.copytree(FW_APP / "src", here / "src")
            shutil.copytree(FW_APP / "res", here / "res")
            shutil.copyfile(FW_APP / "AndroidManifest.xml", here / "AndroidManifest.xml")
            sdk = tmp / "sdk"
            jdk = tmp / "jdk"
            jar = sdk / "platforms" / BFA.PLATFORM / "android.jar"
            jar.parent.mkdir(parents=True, exist_ok=True)
            jar.write_bytes(b"jar")
            (jdk / "bin").mkdir(parents=True, exist_ok=True)

            tools = FakeFwTools()
            env = {
                "PATH": os.environ.get("PATH", ""),
                "ANDROID_SDK_ROOT": str(sdk),
                "JAVA_HOME": str(jdk),
            }
            out, err = io.StringIO(), io.StringIO()
            with mock.patch.object(BFA, "HERE", str(here)), \
                    mock.patch.object(BFA, "find_tool", tools.find_tool), \
                    mock.patch.object(BFA, "run", tools.run), \
                    mock.patch.dict(os.environ, env, clear=True), \
                    contextlib.redirect_stdout(out), \
                    contextlib.redirect_stderr(err):
                code = BFA.main(["--unsigned"])

            self.assertEqual(code, 0, err.getvalue())
            javac_cmds = [cmd for cmd in tools.commands if cmd[0] == "javac"]
            self.assertEqual(len(javac_cmds), 1)
            self.assertIn("-Xlint:all,-options", javac_cmds[0])
            self.assertIn("-Werror", javac_cmds[0])

    @unittest.skipIf(JDK is None, "JDK 11+ required")
    def test_planted_raw_type_warning_fails_with_file_and_line(self) -> None:
        assert JDK is not None
        javac, _ = JDK
        with tempfile.TemporaryDirectory(prefix="fw-xlint-canary-") as tmp_str:
            tmp = Path(tmp_str)
            canary = tmp / "RawTypeCanary.java"
            canary.write_text(
                "import java.util.ArrayList;\n"
                "import java.util.List;\n"
                "final class RawTypeCanary {\n"
                "    static List raw() { return new ArrayList(); }\n"
                "}\n",
                encoding="utf-8",
            )
            proc = subprocess.run(
                [
                    javac,
                    "--release",
                    BFA.JAVA_RELEASE,
                    "-encoding",
                    "UTF-8",
                    "-Xlint:all,-options",
                    "-Werror",
                    "-d",
                    str(tmp),
                    str(canary),
                ],
                capture_output=True,
                text=True,
                timeout=60,
                creationflags=NO_WINDOW,
            )
            self.assertNotEqual(proc.returncode, 0)
            combined = proc.stdout + proc.stderr
            self.assertRegex(combined, r"RawTypeCanary\.java:4:")
            self.assertIn("rawtypes", combined)

    def test_zero_blanket_class_level_suppress_warnings(self) -> None:
        class_suppress = re.compile(
            r"@SuppressWarnings\([^)]*\)\s*(?:public\s+|final\s+|abstract\s+)*(?:class|interface|enum)\b"
        )
        for java_file in sorted((FW_APP / "src").rglob("*.java")):
            text = java_file.read_text(encoding="utf-8")
            self.assertIsNone(
                class_suppress.search(text),
                f"Blanket class-level @SuppressWarnings forbidden in {java_file}",
            )
            self.assertNotIn('@SuppressWarnings("all")', text, str(java_file))

    def test_debug_strictmode_gated_on_flag_debuggable(self) -> None:
        main_src = (FW_APP / "src" / "com" / "fleetwatch" / "app" / "MainActivity.java").read_text(
            encoding="utf-8"
        )
        strict_src = (FW_APP / "src" / "com" / "fleetwatch" / "app" / "DebugStrictMode.java").read_text(
            encoding="utf-8"
        )
        self.assertIn("DebugStrictMode.enableIfDebuggable(this);", main_src)
        self.assertIn("ApplicationInfo.FLAG_DEBUGGABLE", strict_src)
        self.assertIn("StrictMode.setThreadPolicy(", strict_src)
        self.assertIn(".detectDiskWrites()", strict_src)
        self.assertIn("StrictMode.setVmPolicy(", strict_src)

    def test_no_direct_commit_outside_executor_in_pairing_and_link_store(self) -> None:
        for path in (
            FW_APP / "src" / "com" / "fleetwatch" / "app" / "nativeui" / "NativePairing.java",
            COMPANION_SRC / "LinkStore.java",
        ):
            src = path.read_text(encoding="utf-8")
            code = re.sub(r"//.*", "", src)
            self.assertIn("commitOffMainThread(", code, str(path))
            self.assertEqual(code.count(".commit("), 0, f"Unexpected direct .commit() in {path}")
            self.assertEqual(code.count("editor::commit"), 1, f"Expected executor commit in {path}")

    @unittest.skipIf(JDK is None, "JDK 11+ required")
    def test_link_store_commits_off_main_thread(self) -> None:
        assert JDK is not None
        javac, java = JDK
        with tempfile.TemporaryDirectory(prefix="cuw-linkstore-") as tmp_str:
            tmp = Path(tmp_str)
            (tmp / "android" / "content").mkdir(parents=True)
            (tmp / "cuw" / "companion").mkdir(parents=True)
            (tmp / "android" / "content" / "SharedPreferences.java").write_text(
                "package android.content;\n"
                "import java.util.*;\n"
                "import java.util.concurrent.*;\n"
                "public class SharedPreferences {\n"
                "    public interface Editor {\n"
                "        Editor putString(String k, String v);\n"
                "        Editor remove(String k);\n"
                "        boolean commit();\n"
                "    }\n"
                "    public static final List<String> commitThreads = new CopyOnWriteArrayList<>();\n"
                "    final Map<String, String> values = new ConcurrentHashMap<>();\n"
                "    public String getString(String k, String d) { return values.getOrDefault(k, d); }\n"
                "    public Editor edit() {\n"
                "        return new Editor() {\n"
                "            public Editor putString(String k, String v) { values.put(k, v); return this; }\n"
                "            public Editor remove(String k) { values.remove(k); return this; }\n"
                "            public boolean commit() {\n"
                "                commitThreads.add(Thread.currentThread().getName());\n"
                "                return true;\n"
                "            }\n"
                "        };\n"
                "    }\n"
                "}\n",
                encoding="utf-8",
            )
            (tmp / "android" / "content" / "Context.java").write_text(
                "package android.content;\n"
                "import java.util.concurrent.ConcurrentHashMap;\n"
                "public class Context {\n"
                "    public static final int MODE_PRIVATE = 0;\n"
                "    final ConcurrentHashMap<String, SharedPreferences> prefs = new ConcurrentHashMap<>();\n"
                "    public SharedPreferences getSharedPreferences(String name, int mode) {\n"
                "        return prefs.computeIfAbsent(name, k -> new SharedPreferences());\n"
                "    }\n"
                "}\n",
                encoding="utf-8",
            )
            (tmp / "cuw" / "companion" / "LaunchChoice.java").write_text(
                "package cuw.companion;\n"
                "final class LaunchChoice {\n"
                "    static final int OPENED = 1;\n"
                "    static int parse(String raw) { return \"yes\".equals(raw) ? OPENED : 0; }\n"
                "    static String store(int answer) { return answer == OPENED ? \"yes\" : null; }\n"
                "}\n",
                encoding="utf-8",
            )
            probe = tmp / "cuw" / "companion" / "LinkStoreProbe.java"
            probe.write_text(
                "package cuw.companion;\n"
                "import android.content.Context;\n"
                "import android.content.SharedPreferences;\n"
                "public final class LinkStoreProbe {\n"
                "    public static void main(String[] args) {\n"
                "        assert Thread.currentThread().getName().equals(\"main\");\n"
                "        Context c = new Context();\n"
                "        assert LinkStore.save(c, \"rdp://full%20address=s:100.64.0.1\");\n"
                "        assert \"rdp://full%20address=s:100.64.0.1\".equals(LinkStore.read(c));\n"
                "        assert LinkStore.saveChoice(c, LaunchChoice.OPENED);\n"
                "        assert LinkStore.readChoice(c) == LaunchChoice.OPENED;\n"
                "        assert LinkStore.clear(c);\n"
                "        assert LinkStore.read(c) == null;\n"
                "        assert SharedPreferences.commitThreads.size() == 3;\n"
                "        for (String name : SharedPreferences.commitThreads) {\n"
                "            assert \"cuw-link-store\".equals(name) : \"commit ran on \" + name;\n"
                "        }\n"
                "    }\n"
                "}\n",
                encoding="utf-8",
            )
            compile_proc = subprocess.run(
                [
                    javac,
                    "--release",
                    BFA.JAVA_RELEASE,
                    "-encoding",
                    "UTF-8",
                    "-Xlint:all,-options",
                    "-Werror",
                    "-d",
                    str(tmp),
                    str(tmp / "android" / "content" / "SharedPreferences.java"),
                    str(tmp / "android" / "content" / "Context.java"),
                    str(tmp / "cuw" / "companion" / "LaunchChoice.java"),
                    str(COMPANION_SRC / "LinkStore.java"),
                    str(probe),
                ],
                capture_output=True,
                text=True,
                timeout=60,
                creationflags=NO_WINDOW,
            )
            self.assertEqual(compile_proc.returncode, 0, compile_proc.stdout + compile_proc.stderr)
            run_proc = subprocess.run(
                [java, "-ea", "-cp", str(tmp), "cuw.companion.LinkStoreProbe"],
                capture_output=True,
                text=True,
                timeout=30,
                creationflags=NO_WINDOW,
            )
            self.assertEqual(run_proc.returncode, 0, run_proc.stdout + run_proc.stderr)


if __name__ == "__main__":
    unittest.main()
