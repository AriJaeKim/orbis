"""Exercise the isolated dashboard on a local JVM and in the unsigned SDK build."""
from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tests import test_fw_android_app as fw  # noqa: E402

JAVA = fw.VERIFIER.parent
HARNESS = r"""
package com.fleetwatch.app;

import java.io.*;
import java.net.URI;
import java.nio.file.*;
import java.nio.file.attribute.FileTime;
import java.util.*;

public final class Isolation {
    static final String SERVER = "https://example.test";
    static final String ASSET = "/assets/boot.js";
    static final String EXTRA = "/auth_gate.js";
    static final File ROOT = new File("data");
    static final Path CACHE = ROOT.toPath().resolve("web-shell-cache");
    static final Map<String, byte[]> files = new HashMap<>();
    static final Map<String, byte[]> apk = new HashMap<>();
    static final List<String> calls = new ArrayList<>();
    static final byte[] INDEX = "<script src='/auth_gate.js'></script>".getBytes();
    static final byte[] OLD = "old".getBytes();
    static final byte[] NEW = "new".getBytes();

    static void check(boolean condition) {
        if (!condition) throw new AssertionError();
    }

    interface Action { void run() throws IOException; }

    static void reject(Action action) throws IOException {
        try {
            action.run();
            throw new AssertionError("accepted invalid input");
        } catch (SecurityException | IOException expected) {
            // Rejected before publication.
        }
    }

    static String sha(byte[] bytes) { return ApkUpdateVerifier.sha256Hex(bytes); }

    static String prepare(byte[] asset, int extraBytes) {
        String version = WebShellDiskCache.assetVersion(asset);
        String bundle = sha(("/ " + sha(INDEX) + "\n" + ASSET + " " + version + "\n").getBytes());
        String json = "{\"schema_version\":1,\"api_version\":1,\"index_sha256\":\"" + sha(INDEX)
                + "\",\"assets\":{\"" + ASSET + "\":\"" + version + "\"},\"bundle_hash\":\"" + bundle + "\"}";
        files.put("/", INDEX);
        files.put(ASSET, asset);
        files.put(EXTRA, new byte[extraBytes]);
        files.put(WebShell.MANIFEST_PATH, json.getBytes());
        return bundle;
    }

    static WebShellDiskCache cache(String origin) {
        return new WebShellDiskCache(ROOT, origin, name -> {
            if (!apk.containsKey(name)) throw new FileNotFoundException();
            return new ByteArrayInputStream(apk.get(name));
        }, (method, url, headers) -> {
            check(ApkUpdateVerifier.isSameOrigin(origin, url));
            check(method.equals("GET") && "gzip".equals(headers.get("Accept-Encoding")));
            String path = URI.create(url).getPath();
            calls.add(path);
            if (!files.containsKey(path)) throw new java.net.ConnectException("offline");
            return new WebShell.Reply(200, Map.of("Content-Security-Policy", List.of("default-src 'self'"),
                    "Set-Cookie", List.of("private"), "ETag", List.of("unchanged")), files.get(path));
        });
    }

    static WebShell.Request request(String path) {
        return new WebShell.Request("GET", SERVER + path, path.equals("/"), null);
    }

    static void serves(WebShellDiskCache.Page page, String path, byte[] expected) throws IOException {
        WebShell.Served response = page.serve(request(path));
        check(!response.headers.containsKey("Set-Cookie"));
        try (InputStream in = response.body) { check(Arrays.equals(expected, in.readAllBytes())); }
    }

    static Path pointer(String origin) {
        return CACHE.resolve(sha(origin.getBytes())).resolve("active.json");
    }

    static void revalidate() throws IOException {
        prepare(OLD, 12);
        serves(cache(SERVER).open(null, 1), ASSET, OLD);
        prepare(NEW, 18);
        calls.clear();
        serves(cache(SERVER).open(null, 1), ASSET, NEW);
        check(calls.contains(ASSET) && java.util.Collections.frequency(calls, WebShell.MANIFEST_PATH) == 1);
        calls.clear();
        serves(cache(SERVER).open(null, 1), ASSET, NEW);
        check(calls.equals(List.of(WebShell.MANIFEST_PATH)));
        files.put(WebShell.MANIFEST_PATH, "{}".getBytes());
        reject(() -> cache(SERVER).open(null, 1));
    }

    static void fence() throws IOException {
        String oldHash = prepare(OLD, 12);
        WebShellDiskCache.Page old = cache(SERVER).open(null, 1);
        Path active = pointer(SERVER + ":443");
        String before = Files.readString(active);
        check(!before.contains("private"));
        String nextHash = prepare(NEW, 18); // Index and index ETag are unchanged.
        files.put(ASSET, OLD);
        reject(() -> cache(SERVER).open(nextHash, 1));
        prepare(NEW, 18);
        files.put("/", "bad index".getBytes());
        reject(() -> cache(SERVER).open(nextHash, 1));
        prepare(NEW, 18);
        byte[] json = files.get(WebShell.MANIFEST_PATH);
        files.put(WebShell.MANIFEST_PATH, new String(json).replace(nextHash, oldHash).getBytes());
        reject(() -> cache(SERVER).open(nextHash, 1));
        files.put(WebShell.MANIFEST_PATH, new String(json).replace("api_version\":1", "api_version\":2").getBytes());
        reject(() -> cache(SERVER).open(nextHash, 1));
        files.put(WebShell.MANIFEST_PATH, json);
        reject(() -> cache(SERVER).open("0".repeat(64), 1));
        check(Files.readString(active).equals(before));
        calls.clear();
        serves(cache(SERVER).open(oldHash, 1), ASSET, OLD);
        check(calls.isEmpty());
        WebShellDiskCache.Page updated = cache(SERVER).open(nextHash, 1);
        check(!Files.readString(active).equals(before));
        serves(updated, ASSET, NEW);
        serves(old, ASSET, OLD);
        files.clear();
        calls.clear();
        for (String hello : new String[]{nextHash, null}) {
            WebShellDiskCache.Page warm = cache("https://EXAMPLE.test:443").open(hello, 1);
            serves(warm, "/", INDEX);
            serves(warm, ASSET + "?v=" + WebShellDiskCache.assetVersion(NEW), NEW);
            serves(warm, EXTRA, new byte[18]);
        }
        reject(() -> cache(SERVER).open(nextHash, 2));
        check(calls.equals(List.of(WebShell.MANIFEST_PATH)));
    }

    static void pin() throws IOException {
        String hash = prepare(OLD, 10);
        apk.put("manifest.json", files.get(WebShell.MANIFEST_PATH));
        apk.put(ASSET.substring(1), OLD);
        WebShellDiskCache.Page page = cache(SERVER).open(hash, 1);
        check(!calls.contains(ASSET));
        serves(page, ASSET, OLD);
        for (String other : List.of("https://example.test:8444", "https://example.test.invalid",
                "https://user@example.test", "file:///tmp", "http://example.test")) {
            reject(() -> page.serve(new WebShell.Request("GET", other + ASSET, false, null)));
            reject(() -> page.serve(new WebShell.Request("GET", other + "/", true, null)));
        }
        for (String path : List.of("/assets/../secret", ASSET + "?v=stale", "/v1/status", "/assets/missing.js")) {
            reject(() -> page.serve(request(path)));
        }
        reject(() -> page.serve(new WebShell.Request("GET", SERVER + ASSET, false, Map.of("Range", "bytes=0-1"))));
        reject(() -> cache("https://user@example.test"));
        files.clear();
        reject(() -> cache(SERVER + ":8444").open(hash, 1));
        calls.clear();
        serves(cache(SERVER).open(null, 1), ASSET, OLD);
        check(calls.equals(List.of(WebShell.MANIFEST_PATH)));
    }

    static void tamper() throws IOException {
        String hash = prepare(OLD, 10);
        cache(SERVER).open(hash, 1);
        Path active = pointer(SERVER + ":443");
        Path dir = active.getParent();
        Path interrupted = Files.createDirectory(dir.resolve("stage-interrupted"));
        Files.write(interrupted.resolve("unfinished"), NEW);
        calls.clear();
        serves(cache(SERVER).open(hash, 1), ASSET, OLD);
        check(!Files.exists(interrupted) && calls.isEmpty());
        for (String name : List.of(sha(OLD), "inventory", sha(INDEX))) {
            try (var paths = Files.walk(dir)) {
                Files.write(paths.filter(p -> p.endsWith(name)).findFirst().orElseThrow(), NEW);
            }
            calls.clear();
            serves(cache(SERVER).open(hash, 1), ASSET, OLD);
            check(calls.contains(WebShell.MANIFEST_PATH));
        }
    }

    static long size() throws IOException {
        try (var paths = Files.walk(CACHE)) {
            return paths.filter(Files::isRegularFile).mapToLong(p -> p.toFile().length()).sum();
        }
    }

    static void lru() throws IOException {
        int mib = 1024 * 1024;
        check(WebShellDiskCache.MAX_BYTES == 16 * mib);
        String hash = prepare(OLD, 6 * mib);
        String second = SERVER + ":8444", third = SERVER + ":8447";
        cache(SERVER).open(hash, 1);
        cache(second).open(hash, 1);
        Path a = pointer(SERVER + ":443"), b = pointer(second);
        Files.setLastModifiedTime(a, FileTime.fromMillis(1000));
        Files.setLastModifiedTime(b, FileTime.fromMillis(2000));
        cache(SERVER).open(null, 1);
        cache(third).open(hash, 1);
        check(size() <= 16 * mib);
        check(Files.exists(a) && Files.exists(pointer(third)) && !Files.exists(b));
        String old = Files.readString(a);
        String next = prepare(NEW, 8 * mib + 1);
        reject(() -> cache(SERVER).open(next, 1));
        check(size() <= 16 * mib && old.equals(Files.readString(a)));
    }

    static final class Clock implements WebViewLifecyclePool.Scheduler {
        Map<Runnable, Long> jobs = new HashMap<>();
        long now;
        public void postDelayed(Runnable task, long delay) { jobs.put(task, now + delay); }
        public void cancel(Runnable task) { jobs.remove(task); }
        void advance(long ms) {
            now += ms;
            for (Runnable task : new ArrayList<>(jobs.keySet())) {
                if (jobs.get(task) <= now) { jobs.remove(task); task.run(); }
            }
        }
    }

    static final class Host implements WebViewLifecyclePool.Host {
        int resumes, pauses, wakes, freezes, recoveries, destroys;
        public void resume() { resumes++; }
        public void pause() { pauses++; }
        public void resumeTimers() { wakes++; }
        public void pauseTimers() { freezes++; }
        public void recoverCursor() { recoveries++; }
        public void destroy() { destroys++; }
    }

    static void lifecycle() {
        Clock clock = new Clock();
        WebViewLifecyclePool pool = new WebViewLifecyclePool(clock);
        Host a = new Host(), b = new Host();
        pool.onHostVisible(a);
        pool.onHostVisible(a);
        pool.onHostVisible(b);
        check(a.resumes == 1 && a.wakes == 1 && b.wakes == 0);
        pool.onHostHidden(a);
        pool.onHostHidden(a);
        check(a.pauses == 1 && a.freezes == 0);
        Runnable stale = clock.jobs.keySet().iterator().next();
        clock.advance(59999);
        check(a.destroys == 0);
        pool.onHostVisible(a);
        check(clock.jobs.isEmpty() && a.recoveries == 1 && a.wakes == 1);
        pool.onHostHidden(b);
        pool.onHostHidden(a);
        stale.run();
        check(a.freezes == 1 && b.freezes == 0 && a.destroys == 0);
        clock.advance(59999);
        pool.onHostVisible(b);
        pool.onHostVisible(b);
        check(b.wakes == 1 && b.recoveries == 1);
        clock.advance(1);
        check(a.destroys == 1 && b.destroys == 0);
        pool.onHostHidden(b);
        pool.onRendererGone(b);
        clock.advance(60000);
        check(clock.jobs.isEmpty() && b.destroys == 0);
        Host c = new Host();
        pool.onHostVisible(c);
        pool.release(c);
        pool.release(c);
        check(c.destroys == 1 && c.freezes == 1 && clock.jobs.isEmpty());
    }

    static void vectors() {
        int[] lengths = {0, 1023, 1024, 1025, 2049, 31744};
        String[] versions = {"af1349b9f5f9a1a6", "10108970eeda3eb9", "42214739f095a406",
                "d00278ae47eb27b3", "5f4d72f40d7a5f82", "62b6960e1a44bcc1"};
        for (int i = 0; i < lengths.length; i++) {
            byte[] data = new byte[lengths[i]];
            for (int j = 0; j < data.length; j++) data[j] = (byte)(j % 251);
            check(WebShellDiskCache.assetVersion(data).equals(versions[i]));
        }
    }

    static void packaged(String path) throws IOException {
        try (java.util.zip.ZipFile zip = new java.util.zip.ZipFile(path)) {
            for (var entry : Collections.list(zip.entries())) {
                String prefix = "assets/web-shell/";
                if (!entry.getName().startsWith(prefix)) continue;
                try (InputStream in = zip.getInputStream(entry)) {
                    apk.put(entry.getName().substring(prefix.length()), in.readAllBytes());
                }
            }
        }
        files.put("/", apk.get("index.html"));
        files.put(WebShell.MANIFEST_PATH, apk.get("manifest.json"));
        for (String extra : List.of(EXTRA, "/app/manifest.webmanifest", "/vendor/three/three.module.min.js",
                "/vendor/three/OrbitControls.js")) files.put(extra, extra.getBytes());
        WebShellDiskCache.Page cold = cache(SERVER).open(null, 1);
        check(calls.stream().noneMatch(p -> p.startsWith("/assets/") && !p.equals(WebShell.MANIFEST_PATH)));
        calls.clear();
        files.clear();
        WebShellDiskCache.Page warm = cache(SERVER).open(cold.manifest.bundleHash, 1);
        serves(warm, "/", apk.get("index.html"));
        for (var asset : warm.manifest.assets.entrySet()) {
            serves(warm, asset.getKey() + "?v=" + asset.getValue(), apk.get(asset.getKey().substring(1)));
        }
        check(!warm.manifest.assets.isEmpty() && calls.isEmpty());
    }

    public static void main(String[] args) throws Exception {
        if (args.length == 2) {
            packaged(args[1]);
            return;
        }
        Isolation.class.getDeclaredMethod(args[0]).invoke(null);
    }
}
"""


class LauncherTests(unittest.TestCase):
    def test_native_entry_and_private_dashboard(self):
        ns = "{http://schemas.android.com/apk/res/android}"
        app = ET.parse(fw.FW_APP / "AndroidManifest.xml").find("application")
        self.assertIsNone(app.get(ns + "process"))
        activities = {a.get(ns + "name"): a for a in app.findall("activity")}
        exported = [key for key, item in activities.items() if item.get(ns + "exported") == "true"]
        self.assertEqual(exported, [".MainActivity"])
        main = activities[".MainActivity"]
        self.assertIsNone(main.get(ns + "process"))
        self.assertIsNotNone(main.find(f"intent-filter/action[@{ns}name='android.intent.action.MAIN']"))
        self.assertIsNotNone(main.find(f"intent-filter/category[@{ns}name='android.intent.category.LAUNCHER']"))
        self.assertEqual(activities[".WebDashboardActivity"].get(ns + "process"), ":webview")
        for key in (".WebDashboardActivity", ".MainActivity$PhoneDashboard"):
            self.assertEqual(activities[key].get(ns + "exported"), "false")
            self.assertFalse(activities[key].findall("intent-filter"))

        self.assertEqual(activities[".WebDashboardActivity"].get(ns + "configChanges"),
                         "orientation|screenSize|keyboardHidden")

    def test_native_health_tick_preserves_probe_and_rearms_on_success(self):
        main = (JAVA / "MainActivity.java").read_text(encoding="utf-8")
        tick = main.split("private void refreshHost()")[1].split("void load(String saved)")[0]
        self.assertLess(tick.index("connectionState.probeInFlight()) return;"), tick.index("load(saved)"))
        success = main.split("void load(String saved)")[1].split("if (code == HttpURLConnection.HTTP_OK)")[1]
        self.assertIn("connectionState.onOnline();", success.split("} else {")[0])

    def test_alert_navigation_and_explicit_handoff(self):
        main = (JAVA / "MainActivity.java").read_text(encoding="utf-8")
        shell = (JAVA / "nativeui/NativeShellView.java").read_text(encoding="utf-8")
        launcher = (JAVA / "nativeui/NativeLauncher.java").read_text(encoding="utf-8")
        self.assertIn("new NativeShellView(owner, scope, label, this)", launcher)
        self.assertIn("OrbisPushRegistration.register(owner, packages[which])", launcher)
        self.assertIn("OrbisPushRegistration.unregister(owner)", launcher)
        self.assertIn("if (openAlert(getIntent())) return;", main)
        self.assertIn("if (openAlert(intent)) return;", main)
        alert = main.split("private boolean openAlert(")[1].split("    }")[0]
        self.assertIn("OrbisPushReceiver.OPEN_ALERT", alert)
        self.assertIn("launcher.showNow()", alert)
        self.assertNotRegex(alert, r"startActivity|get\w*Extra|openDashboard")
        self.assertIn("select(Surface.NOW)", shell.split("public void showNow()")[1].split("}")[0])
        self.assertIn('link("Critical alerts", Destination.CRITICAL_ALERTS)', shell.split("case NOW:")[1])
        handoff = main.split("void mount(LinearLayout content)")[1].split("private boolean openAlert")[0]
        self.assertIn("() -> openDashboard(new Intent(this, WebDashboardActivity.class))", handoff)
        self.assertIn("NativeLauncher.publish(this, server)", handoff)
        self.assertLess(handoff.index("openingDashboard = true"), handoff.index("updatePictureInPictureParams()"))
        self.assertLess(handoff.index("updatePictureInPictureParams()"), handoff.index("startActivity(target)"))
        self.assertIn("setAutoEnterEnabled(!openingDashboard && isPipEnabled())", main)
        self.assertNotRegex(handoff, r"putExtra|setData|getIntent")
        self.assertEqual(main.count("sheet.action("), 12)


@unittest.skipIf(fw.JDK is None, "JDK 11+ unavailable")
class DashboardTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory(prefix="dashboard-jvm-")
        cls.addClassCleanup(tmp.cleanup)
        cls.classes = Path(tmp.name)
        source = cls.classes / "Isolation.java"
        source.write_text(HARNESS, encoding="utf-8")
        names = ["ApkUpdateVerifier", "BubblePage", "WebShell", "WebShellDiskCache", "WebViewLifecyclePool"]
        result = subprocess.run(
            [fw.JDK[0], "--release", "11", "-encoding", "UTF-8", "-Xlint:all", "-Werror", "-d",
             str(cls.classes), *(str(JAVA / f"{name}.java") for name in names), str(source)],
            capture_output=True, text=True, timeout=90, creationflags=fw.NO_WINDOW)
        if result.returncode:
            raise AssertionError(result.stdout + result.stderr)

    def exercise(self, method, *args):
        with tempfile.TemporaryDirectory(prefix="dashboard-cache-") as cwd:
            result = subprocess.run(
                [fw.JDK[1], "-cp", str(self.classes), "com.fleetwatch.app.Isolation", method, *args],
                cwd=cwd, capture_output=True, text=True, timeout=60, creationflags=fw.NO_WINDOW)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_unpinned_manifest_upgrade_and_warm_revalidation(self):
        self.exercise("revalidate")

    def test_atomic_version_fence_and_offline_reopen(self):
        self.exercise("fence")

    def test_origin_and_apk_pinning(self):
        self.exercise("pin")

    def test_interrupted_stage_and_tamper_recovery(self):
        self.exercise("tamper")

    def test_aggregate_lru_and_size_limit(self):
        self.exercise("lru")

    def test_visible_hosts_and_hidden_deadlines(self):
        self.exercise("lifecycle")

    def test_daemon_asset_version_vectors(self):
        self.exercise("vectors")

    @unittest.skipIf(bool(fw.MISSING_SDK), "Android SDK unavailable")
    def test_unsigned_apk_contains_dashboard(self):
        with tempfile.TemporaryDirectory(prefix="dashboard-sdk-") as tmp:
            root = Path(tmp)
            shutil.copyfile(ROOT / "VERSION", root / "VERSION")
            shutil.copytree(ROOT / "web" / "assets", root / "web" / "assets")
            shutil.copytree(ROOT / "web" / "partials", root / "web" / "partials")
            shutil.copyfile(ROOT / "web" / "index.html", root / "web" / "index.html")
            app = root / "android" / "fw-app"
            shutil.copytree(fw.FW_APP, app, ignore=shutil.ignore_patterns("build", "__pycache__"))
            result = subprocess.run(
                [sys.executable, "-I", "-B", "-X", "utf8", str(app / "build_fw_apk.py"), "--unsigned",
                 "--sdk", fw.SDK, "--java-home", str(Path(fw.JDK[0]).parents[1])],
                capture_output=True, text=True, timeout=300, creationflags=fw.NO_WINDOW)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            apk = app / "build" / fw.BFA.UNSIGNED_NAME
            with zipfile.ZipFile(app / "build/obj/classes.jar") as classes:
                prefix = "com/fleetwatch/app/"
                self.assertIn(prefix + "MainActivity.class", classes.namelist())
                self.assertIn(prefix + "nativeui/NativeShellView.class", classes.namelist())
                for path in classes.namelist():
                    if path.startswith((prefix + "MainActivity", prefix + "nativeui/")):
                        if not path.startswith(prefix + "MainActivity$PhoneDashboard"):
                            self.assertNotIn(b"android/webkit/", classes.read(path), path)
                self.assertIn(b"android/webkit/WebView", classes.read(prefix + "MainActivity$PhoneDashboard.class"))
            self.exercise("packaged", str(apk))
            with zipfile.ZipFile(apk) as archive:
                dex = archive.read("classes.dex")
                for name in ("WebDashboardActivity", "WebShellDiskCache", "WebViewLifecyclePool"):
                    self.assertIn(f"Lcom/fleetwatch/app/{name};".encode(), dex)


if __name__ == "__main__":
    unittest.main()
