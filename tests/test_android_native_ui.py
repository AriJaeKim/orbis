"""Native projection and session contracts, with JVM and SQLite behavior checks."""
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tests import test_fw_android_app as fw  # noqa: E402

NATIVE = fw.FW_APP / "src/com/fleetwatch/app/nativeui"
PACKAGE = "com.fleetwatch.app.nativeui"


def source(name):
    return (NATIVE / (name + ".java")).read_text(encoding="utf-8")


def run_java(harness, sdk=False):
    if not fw.JDK:
        raise unittest.SkipTest("JDK 11+ required")
    javac, java = fw.JDK
    with tempfile.TemporaryDirectory() as folder:
        entry = Path(folder) / "Check.java"
        entry.write_text("package " + PACKAGE + ";\n" + harness, encoding="utf-8")
        sources = [NATIVE / "StateBootSnapshot.java", entry]
        classpath = folder
        if sdk:
            jar = Path(fw.SDK or "") / "platforms" / fw.BFA.PLATFORM / "android.jar"
            if not jar.is_file():
                raise unittest.SkipTest("Android SDK classpath required for session test")
            classpath += os.pathsep + str(jar)
            sources.append(NATIVE / "NativeSessionStore.java")
        for command in (
            [javac, "--release", "11", "-encoding", "UTF-8", "-cp", classpath, "-d", folder, *sources],
            [java, "-ea", "-cp", classpath, PACKAGE + ".Check", folder],
        ):
            done = subprocess.run(command, capture_output=True, timeout=60, creationflags=fw.NO_WINDOW)
            if done.returncode:
                raise AssertionError((done.stdout + done.stderr).decode("utf-8", "replace"))


class NativeUiTests(unittest.TestCase):
    def test_entire_package_is_native(self):
        files = list(NATIVE.rglob("*.java"))
        self.assertGreaterEqual(len(files), 4)
        for path in files:
            self.assertNotRegex(path.read_text(encoding="utf-8"),
                                r"android\s*\.\s*webkit\b|CookieManager|\bWebView\b|LayoutInflater", path)

    def test_boot_file(self):
        run_java("""
import java.nio.file.*;
import java.nio.ByteBuffer;
import java.security.MessageDigest;
import java.util.Arrays;

class Check {
    static void reject(Path dir, byte[] bytes) throws Exception {
        Files.write(dir.resolve("state_boot.bin"), bytes);
        assert StateBootSnapshot.read(dir, "host_a") == null;
    }

    public static void main(String[] args) throws Exception {
        Path dir = Paths.get(args[0]);
        Path file = dir.resolve("state_boot.bin");
        assert StateBootSnapshot.read(dir, "host_a") == null;
        String summary = "Pacing · 東京 🚀";
        new StateBootSnapshot("host_a", 123, 7, summary).write(dir);
        StateBootSnapshot boot = StateBootSnapshot.read(dir, "host_a");
        assert boot.stale && boot.observedAtMs == 123 && boot.pendingApprovals == 7;
        assert summary.equals(boot.summary);
        assert StateBootSnapshot.read(dir, "host_b") == null;

        byte[] valid = Files.readAllBytes(file);
        for (int i = 0; i < valid.length; i++) {
            reject(dir, Arrays.copyOf(valid, i));
            byte[] changed = valid.clone();
            changed[i] ^= 1;
            reject(dir, changed);
        }
        reject(dir, Arrays.copyOf(valid, valid.length + 1));
        // Check the parser independently of integrity verification.
        for (int offset : new int[]{0, 4, 8, 16, 20, 30}) {
            byte[] bad = valid.clone();
            ByteBuffer.wrap(bad).putInt(offset, Integer.MIN_VALUE);
            int end = bad.length - 32;
            byte[] digest = MessageDigest.getInstance("SHA-256").digest(Arrays.copyOf(bad, end));
            System.arraycopy(digest, 0, bad, end, digest.length);
            reject(dir, bad);
        }
        reject(dir, new byte[16_385]);
        new StateBootSnapshot("host_a", 1, -1, "").write(dir);
        String exact = "a".repeat(16_384 - (int) Files.size(file));
        new StateBootSnapshot("host_a", 2, -1, exact).write(dir);
        assert Files.size(file) == 16_384;
        for (String tooLong : new String[]{exact + "x", "語".repeat(6000)}) {
            try {
                new StateBootSnapshot("host_a", 3, 0, tooLong).write(dir);
                throw new AssertionError("oversize accepted");
            } catch (IllegalArgumentException expected) {}
        }
        boot = StateBootSnapshot.read(dir, "host_a");
        assert boot.stale && boot.pendingApprovals == -1 && exact.equals(boot.summary);
        StateBootSnapshot.clear(dir);
        assert !Files.exists(file);
    }
}
""")

    def test_keystore_contract(self):
        store = source("NativeSessionStore")
        for required in ("AndroidKeyStore", "KeyGenParameterSpec.Builder", "AES/GCM/NoPadding",
                         "getNoBackupFilesDir()", "deleteEntry(ALIAS)", "key(false)",
                         "setRandomizedEncryptionRequired(true)", "StateBootSnapshot.replace(file, seal("):
            self.assertIn(required, store)
        self.assertNotRegex(store, r"SharedPreferences|SecretKeySpec|Log\.")

    def test_session_envelope_on_jvm(self):
        # Real JCA with a transient test key. Device key generation needs Android.
        run_java("""
import java.util.Arrays;
import javax.crypto.*;

class Check {
    static void reject(SecretKey key, String scope, byte[] record) throws Exception {
        try {
            assert NativeSessionStore.open(key, scope, record) == null;
        } catch (AEADBadTagException expected) {}
    }

    public static void main(String[] args) throws Exception {
        KeyGenerator keys = KeyGenerator.getInstance("AES");
        keys.init(256);
        SecretKey key = keys.generateKey();
        byte[] token = {12, 24, 36};
        byte[] saved = NativeSessionStore.seal(key, "alpha", token, Long.MAX_VALUE);
        assert Arrays.equals(token, NativeSessionStore.open(key, "alpha", saved).token);
        assert !Arrays.equals(saved, NativeSessionStore.seal(key, "alpha", token, Long.MAX_VALUE));
        reject(key, "beta", saved);
        reject(keys.generateKey(), "alpha", saved);
        // An expired session stays recognizable but gives up no token.
        NativeSessionStore.Session old = NativeSessionStore.open(key, "alpha",
                NativeSessionStore.seal(key, "alpha", token, 1));
        assert old.token == null && old.expiresAtMs == 1;
        for (int i = 0; i < saved.length; i++) {
            byte[] changed = saved.clone();
            changed[i] ^= 1;
            reject(key, "alpha", changed);
            reject(key, "alpha", Arrays.copyOf(saved, i));
        }
    }
}
""", sdk=True)

    def test_projection_sql(self):
        code = source("OrbisCacheDb")
        for required in ("extends SQLiteOpenHelper", "setWriteAheadLoggingEnabled(true)",
                         "beginTransactionNonExclusive()", "setTransactionSuccessful()", "endTransaction()",
                         "Looper.getMainLooper()", "requireWorker();", "PRAGMA synchronous=NORMAL"):
            self.assertIn(required, code)
        self.assertNotRegex(code, r"NativeSessionStore|authorize|canWrite|HttpURLConnection")
        self.assertIn("public final boolean stale = true", source("StateBootSnapshot"))

        def sql(name):
            expression = re.search(r"String " + name + r" =([^;]*);", code).group(1)
            return "".join(re.findall(r'"([^"]*)"', expression))

        limit = int(re.search(r"MAX_ROWS = (\d+)", code).group(1))
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        db.execute(sql("CREATE"))

        def save(scope, at, surface="NOW"):
            db.execute(sql("SAVE"), (scope, surface, at, -1, "summary", scope, surface, at))
            db.execute(sql("TRIM"), (limit,))

        save("alpha", 20)
        save("alpha", 10)
        save("beta", 30)
        save("beta", 40, "WORK")
        self.assertEqual(db.execute(sql("READ"), ("alpha",)).fetchall(), [("NOW", 20, -1, "summary")])
        self.assertEqual(len(db.execute(sql("READ"), ("beta",)).fetchall()), 2)
        with self.assertRaises(sqlite3.IntegrityError):
            db.execute("UPDATE projections SET stale=0")
        for i in range(limit + 1):
            save(str(i), 100 + i)
        self.assertEqual(db.execute("SELECT count(*) FROM projections").fetchone(), (limit,))
        self.assertEqual(db.execute(sql("READ"), ("alpha",)).fetchall(), [])
        self.assertEqual(len(db.execute(sql("READ"), (str(limit),)).fetchall()), 1)

    def test_shell(self):
        shell = source("NativeShellView")
        for required in ('{"Now", "Chat", "Work", "System"}', "setOrientation(HORIZONTAL)",
                         "button.setSingleLine(true)", "button.setMinHeight(dp(TARGET_DP))",
                         "bottom.addView(tab, weighted())", "HOST_DP = 40", "new InsetDrawable",
                         "#080A0E", "#12151A", "#1E2228", "#7DC9FC", "Pending approvals",
                         'button("ESTOP", v -> actions.requestEstopConfirmation())',
                         '"Open Full Web Dashboard", v -> actions.openFullWebDashboard()',
                         "live.clear()", "live.contains(surface)", "Stale · cached",
                         "if (!scope.equals(sourceScope)) return;", "worker.execute("):
            self.assertIn(required, shell)
        self.assertGreaterEqual(int(re.search(r"TARGET_DP = (\d+)", shell).group(1)), 48)
        self.assertLess(shell.index("content.addView(approvals"), shell.index("content.addView(summary"))
        self.assertLess(shell.index("top.addView(estop"), shell.index("addView(scroll"))
        self.assertLess(shell.index("post(() -> cached(Surface.NOW"), shell.index("database.read(scope)"))
        self.assertEqual(shell.count("addView(status,"), 1)
        self.assertNotIn("NativeSessionStore", shell)
