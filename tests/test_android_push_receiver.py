"""Exercise the real receiver on a JVM with small SDK doubles, then check the real unsigned APK."""
import base64
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tests.test_fw_android_app import BFA, FW_APP, JDK, MISSING_SDK, NO_WINDOW, SDK  # noqa: E402

APP = FW_APP / "src/com/fleetwatch/app"
SOURCES = [APP / f"OrbisPush{name}.java" for name in ("Payload", "Receiver", "Registration")]

# Keep the fake OS outside the app. A fresh receiver instance handles each broadcast.
DOUBLES = {
    "android.util.Log": """
        public class Log {
            public static int errors;
            public static int e(String tag, String message) {
                assert tag.equals("OrbisPush") && message.equals("Could not fully persist push revocation");
                return ++errors;
            }
        }""",
    "android.os.Build": """
        public class Build {
            public static class VERSION { public static int SDK_INT = 33; }
            public static class VERSION_CODES { public static final int TIRAMISU = 33; }
        }""",
    "android.os.BadParcelableException": "public class BadParcelableException extends RuntimeException {}",
    "android.content.BroadcastReceiver": """
        public abstract class BroadcastReceiver {
            public static final java.util.concurrent.Semaphore finished = new java.util.concurrent.Semaphore(0);
            public static class PendingResult { public void finish() { finished.release(); } }
            public final PendingResult goAsync() { return new PendingResult(); }
            public abstract void onReceive(Context c, Intent i);
        }""",
    "android.content.pm.ResolveInfo": """
        public class ResolveInfo {
            public ResolveInfo activityInfo = this;
            public boolean exported = true;
            public String packageName = "example.distributor";
        }""",
    "android.content.pm.PackageManager": """
        public class PackageManager {
            public java.util.List<ResolveInfo> queryBroadcastReceivers(android.content.Intent i, int flags) {
                assert i.getAction().equals("org.unifiedpush.android.distributor.REGISTER");
                return java.util.List.of(new ResolveInfo());
            }
        }""",
    "android.content.SharedPreferences": """
        public class SharedPreferences {
            final Map<String,String> values = new HashMap<>();
            public String getString(String k, String d) { return values.getOrDefault(k,d); }
            public SharedPreferences edit() { return this; }
            public SharedPreferences clear() { values.clear(); return this; }
            public SharedPreferences putString(String k, String v) { values.put(k,v); return this; }
            public SharedPreferences putBoolean(String k, boolean v) { return putString(k, "" + v); }
            public boolean getBoolean(String k, boolean d) { return Boolean.parseBoolean(getString(k, "" + d)); }
            public boolean fail;
            public boolean commit() { return !fail; }
        }""",
    "android.content.Intent": """
        public class Intent {
            public static final int FLAG_ACTIVITY_CLEAR_TOP=1, FLAG_ACTIVITY_SINGLE_TOP=2;
            public int flags;
            public Intent addFlags(int f) { flags |= f; return this; }
            public String action, dest;
            public Map<String,Object> extras = new HashMap<>();
            public Intent() {}
            public Intent(String a) { action=a; }
            public Intent(Context c, Class<?> type) { dest=type.getName(); }
            public String getAction() { return action; }
            public Intent setAction(String a) { action=a; return this; }
            public Intent setPackage(String p) { dest=p; return this; }
            public Intent putExtra(String k, Object v) { extras.put(k,v); return this; }
            public boolean hasExtra(String k) { return extras.containsKey(k); }
            public String getStringExtra(String k) { return (String) extras.get(k); }
            public byte[] getByteArrayExtra(String k) { return (byte[]) extras.get(k); }
        }""",
    "android.content.Context": """
        public class Context {
            public static final int MODE_PRIVATE = 0;
            public static final String CONNECTIVITY_SERVICE = "connectivity";
            public Context getApplicationContext() { return this; }
            public Object getSystemService(String name) {
                try { return Class.forName("android.net.ConnectivityManager").getConstructor().newInstance(); }
                catch (ReflectiveOperationException missing) { throw new AssertionError(missing); }
            }
            public final Map<String,SharedPreferences> disk = new HashMap<>();
            public final NotificationManager manager = new NotificationManager();
            public java.io.File getNoBackupFilesDir() {
                return new java.io.File(System.getProperty("probe.dir"));
            }
            public Intent sent;
            public boolean shared;
            public android.content.pm.PackageManager getPackageManager() {
                return new android.content.pm.PackageManager();
            }
            public SharedPreferences getSharedPreferences(String name, int mode) {
                return disk.computeIfAbsent(name, k -> new SharedPreferences());
            }
            public <T> T getSystemService(Class<T> type) { return type.cast(manager); }
            public void sendBroadcast(Intent i) { sent=i; }
            public void sendBroadcast(Intent i, String perm, boolean identity) { sent=i; shared=identity; }
        }""",
    "android.app.BroadcastOptions": """
        public class BroadcastOptions {
            boolean shared;
            public static BroadcastOptions makeBasic() { return new BroadcastOptions(); }
            public BroadcastOptions setShareIdentityEnabled(boolean value) { shared=value; return this; }
            public boolean toBundle() { return shared; }
        }""",
    "android.app.PendingIntent": """
        public class PendingIntent {
            public static final int FLAG_IMMUTABLE = 1;
            public Intent target;
            public static PendingIntent getBroadcast(Context c, int n, Intent i, int flags) {
                assert "org.unifiedpush.dummy_app".equals(i.dest) && flags==FLAG_IMMUTABLE;
                return new PendingIntent();
            }
            public static PendingIntent getActivity(Context c, int n, Intent i, int flags) {
                assert flags==FLAG_IMMUTABLE;
                PendingIntent p=new PendingIntent(); p.target=i; return p;
            }
        }""",
    "android.app.NotificationChannel": """
        public class NotificationChannel {
            public NotificationChannel(String id, String name, int level) { assert level==4; }
            public int importance=4;
            public int getImportance() { return importance; }
        }""",
    "android.app.NotificationManager": """
        public class NotificationManager {
            public static final int IMPORTANCE_HIGH=4, IMPORTANCE_NONE=0;
            public boolean enabled=true;
            public int count;
            public Notification last;
            NotificationChannel channel;
            public void createNotificationChannel(NotificationChannel c) { channel=c; }
            public NotificationChannel getNotificationChannel(String id) { return channel; }
            public boolean areNotificationsEnabled() { return enabled; }
            public void notify(String tag, int num, Notification n) {
                assert tag.equals(n.tap.target.getStringExtra("event_id"));
                assert n.tap.target.dest.equals("com.fleetwatch.app.MainActivity");
                assert n.tap.target.extras.size()==1 && n.once;
                assert n.tap.target.flags==(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP);
                assert n.tap.target.action.equals("com.fleetwatch.app.OPEN_ALERT."+tag);
                last=n; count++;
            }
        }""",
    "android.app.Notification": """
        public class Notification {
            public static final int VISIBILITY_PRIVATE=0;
            public String text;
            public boolean once;
            public PendingIntent tap;
            public static class Builder {
                Notification n=new Notification();
                public Builder(Context c, String channel) {}
                public Builder setSmallIcon(int icon) { return this; }
                public Builder setVisibility(int v) { return this; }
                public Builder setContentTitle(String s) { assert s.equals("Orbis"); return this; }
                public Builder setContentText(String s) { n.text=s; return this; }
                public Builder setAutoCancel(boolean b) { return this; }
                public Builder setOnlyAlertOnce(boolean b) { n.once=b; return this; }
                public Builder setContentIntent(PendingIntent p) { n.tap=p; return this; }
                public Notification build() { return n; }
            }
        }""",
    "com.fleetwatch.app.R": """
        class R { static class drawable { static int ic_page_notification=1; } }
        class MainActivity {}""",
    "com.fleetwatch.app.nativeui.NativePushSync": """
        public class NativePushSync {
            public static final java.util.concurrent.atomic.AtomicInteger calls =
                    new java.util.concurrent.atomic.AtomicInteger();
            public static void sync(Context c) { calls.incrementAndGet(); }
        }""",
}

HARNESS = r"""
package com.fleetwatch.app;
import android.content.*;
import java.util.Base64;
import java.nio.charset.StandardCharsets;
import static com.fleetwatch.app.OrbisPushRegistration.*;

public class PushProbe {
    static Context c = new Context();
    static String token;
    static final String DIST = "example.distributor";
    static final String PREFIX = "org.unifiedpush.android.distributor.";
    static final String URL = "https://push.example.test/opaque";

    static Intent action(String name) {
        return new Intent("org.unifiedpush.android.connector."+name).putExtra("token", token);
    }
    static void send(Intent i) { new OrbisPushReceiver().onReceive(c,i); }
    static void message(String id, String level) {
        String json = "{\"event_id\":\""+id+"\",\"severity\":\""+level+"\"}";
        send(action("MESSAGE").putExtra("bytesMessage",json.getBytes(StandardCharsets.UTF_8)).putExtra("id","m"));
    }
    static void start() {
        assert !register(c, "unknown.distributor");
        assert register(c, DIST);
        assert c.sent.dest.equals(DIST) && c.sent.action.equals(PREFIX+"REGISTER");
        token=c.sent.getStringExtra("token");
        assert token!=null && token.length()==36;
        if (android.os.Build.VERSION.SDK_INT<34) assert c.sent.hasExtra("pi");
        else assert c.shared;
        assert register(c, DIST) && token.equals(c.sent.getStringExtra("token"));
        send(action("NEW_ENDPOINT").putExtra("endpoint", URL).putExtra("token","other"));
        for (String bad: new String[]{"http://example.test","https://user@example.test","?", "https://x/#f"}) {
            send(action("NEW_ENDPOINT").putExtra("endpoint",bad));
        }
        assert endpoint(c)==null;
        message("early","estop");
        assert c.manager.count==0;
        send(action("NEW_ENDPOINT").putExtra("endpoint",URL).putExtra("id","endpoint"));
        assert URL.equals(endpoint(c));
        assert c.sent.action.equals(PREFIX+"MESSAGE_ACK") && c.sent.dest.equals(DIST);
        assert "endpoint".equals(c.sent.getStringExtra("id"));
    }
    static void delivery() {
        start();
        send(action("MESSAGE").putExtra("bytesMessage","wrong type"));
        send(action("MESSAGE").putExtra("bytesMessage","{}".getBytes()));
        String extra = "{\"event_id\":\"retry\",\"severity\":\"approval\",\"prompt\":\"private\"}";
        send(action("MESSAGE").putExtra("bytesMessage",extra.getBytes()).putExtra("id","bad"));
        assert c.sent.action.equals(PREFIX+"MESSAGE_ACK") && "bad".equals(c.sent.getStringExtra("id"));
        byte[] valid = "{\"event_id\":\"retry\",\"severity\":\"approval\"}".getBytes();
        send(action("MESSAGE").putExtra("bytesMessage",valid).putExtra("id","x".repeat(101)));
        send(action("MESSAGE").putExtra("bytesMessage",valid).putExtra("token","wrong"));
        send(action("UNKNOWN"));
        c.manager.enabled=false;
        c.sent=null;
        message("disabled","critical");
        assert c.manager.count==0 && c.sent.action.equals(PREFIX+"MESSAGE_ACK");
        assert "m".equals(c.sent.getStringExtra("id"));
        c.manager.enabled=true;
        message("disabled","critical");
        assert c.manager.count==0;
        android.app.NotificationChannel channel=new android.app.NotificationChannel("orbis_push_alerts","",4);
        c.manager.createNotificationChannel(channel);
        channel.importance=android.app.NotificationManager.IMPORTANCE_NONE;
        c.sent=null;
        message("muted","estop");
        assert c.manager.count==0 && c.sent.action.equals(PREFIX+"MESSAGE_ACK");
        assert "m".equals(c.sent.getStringExtra("id"));
        channel.importance=android.app.NotificationManager.IMPORTANCE_HIGH;
        message("muted","estop");
        assert c.manager.count==0;
        message("retry","critical");
        assert c.manager.last.text.equals("Critical host alert");
        c.sent=null;
        message("retry","estop");
        assert c.manager.count==1 && c.sent.action.equals(PREFIX+"MESSAGE_ACK");
        assert "m".equals(c.sent.getStringExtra("id"));
        message("second","approval");
        assert c.manager.last.text.equals("Approval requested");
        message("third","estop");
        assert c.manager.last.text.equals("Emergency stop") && c.manager.count==3;
        for (int i=0;i<253;i++) message("new_"+i,"critical");
        message("retry","critical");
        assert c.manager.count==256;
        message("overflow","critical");
        message("retry","critical");
        assert c.manager.count==258;
    }
    static void revoke(String kind) {
        start();
        send(action("UNREGISTERED").putExtra("token","wrong"));
        assert URL.equals(endpoint(c));
        if (kind.equals("local")) {
            assert unregister(c) && c.sent.action.equals(PREFIX+"UNREGISTER");
            assert token.equals(c.sent.getStringExtra("token")) && c.sent.dest.equals(DIST);
        } else send(action(kind));
        assert endpoint(c)==null;
        send(action("NEW_ENDPOINT").putExtra("endpoint",URL));
        message("stale","approval");
        assert endpoint(c)==null && c.manager.count==0;
        String old=token;
        android.os.Build.VERSION.SDK_INT=34;
        start();
        assert !old.equals(token);
        send(action(kind).putExtra("token",old));
        token=old;
        message("stale","approval");
        assert URL.equals(endpoint(c)) && c.manager.count==0;
    }
    // Only a changed registration reaches the daemon. Messages and rejected broadcasts never do.
    static void sync() throws Exception {
        start();
        message("one","estop");
        send(action("UNREGISTERED").putExtra("token","wrong"));
        send(action("TEMP_UNAVAILABLE"));
        synced(1);
        send(action("UNREGISTERED"));
        synced(2);
        send(action("UNREGISTERED"));
        c.manager.count=0;
        start();
        send(action("REGISTRATION_FAILED"));
        synced(4);
    }
    static void synced(int count) throws Exception {
        assert BroadcastReceiver.finished.tryAcquire(count,20,java.util.concurrent.TimeUnit.SECONDS);
        assert BroadcastReceiver.finished.availablePermits()==0;
        BroadcastReceiver.finished.release(count);
        assert com.fleetwatch.app.nativeui.NativePushSync.calls.get()==count;
    }
    static void failedCommit(String kind) {
        start();
        c.getSharedPreferences("orbis_push_registration", 0).fail=true;
        if (kind.equals("local")) assert !unregister(c);
        else send(action(kind));
        assert android.util.Log.errors==1;
        assert !accepts(c,token) && endpoint(c)==null;
        System.out.println(token);
    }
    static void restart(String old) {
        // A fresh process sees the last successful disk image, including the stale endpoint.
        token=old;
        c.getSharedPreferences("orbis_push_registration", 0).edit().putString("distributor",DIST)
                .putString("token",old).putString("endpoint",URL).commit();
        assert !accepts(c,old) && endpoint(c)==null;
        send(action("NEW_ENDPOINT").putExtra("endpoint",URL));
        message("stale","estop");
        assert c.manager.count==0 && c.sent==null;
        start();
        assert !token.equals(old);
    }
    public static void main(String[] args) throws Exception {
        if (args[0].equals("parse")) {
            assert OrbisPushPayload.parse(null)==null;
            for (int i=1;i<args.length;i++) {
                OrbisPushPayload p=OrbisPushPayload.parse(Base64.getDecoder().decode(args[i]));
                System.out.println(p==null ? "-" : p.eventId+":"+p.severity);
            }
        } else if (args[0].equals("delivery")) delivery();
        else if (args[0].equals("sync")) sync();
        else if (args[0].equals("fail")) failedCommit(args[1]);
        else if (args[0].equals("restart")) restart(args[1]);
        else revoke(args[0]);
    }
}
"""


@unittest.skipUnless(JDK, "JDK 11+ required")
class PushJvmTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix="orbis-push-")
        cls.addClassCleanup(cls.temp.cleanup)
        root = Path(cls.temp.name)
        for name, code in DOUBLES.items():
            package, short = name.rsplit(".", 1)
            imports = "import android.content.*; import android.app.*; import java.util.*;"
            (root / f"{short}.java").write_text(f"package {package}; {imports}\n{code}", encoding="utf-8")
        (root / "PushProbe.java").write_text(HARNESS, encoding="utf-8")
        proc = subprocess.run([JDK[0], "--release", "11", "-encoding", "UTF-8", "-d", root,
                               *root.glob("*.java"), *SOURCES], capture_output=True, text=True,
                              timeout=60, creationflags=NO_WINDOW)
        if proc.returncode:
            raise AssertionError(proc.stderr)

    def probe(self, *args):
        proc = subprocess.run([JDK[1], "-ea", "-Dprobe.dir=" + self.temp.name, "-cp", self.temp.name,
                               "com.fleetwatch.app.PushProbe", *args],
                              capture_output=True, text=True, timeout=30, creationflags=NO_WINDOW)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.splitlines()

    def parse(self, packets):
        return self.probe("parse", *(base64.b64encode(data).decode("ascii") for data in packets))

    def test_valid_and_byte_limit(self):
        packets = [b'{"event_id":"0abc","severity":"estop"}',
                   b' \r\n{ "severity" : "approval",\t"event_id": "a_B-1" } ',
                   b'{"event_id":"123e4567-e89b-12d3-a456-426614174000","severity":"critical"}']
        self.assertEqual(self.parse(packets), ["0abc:estop", "a_B-1:approval",
                                               "123e4567-e89b-12d3-a456-426614174000:critical"])
        self.assertEqual(self.parse([packets[0].ljust(256), packets[0].ljust(257)]), ["0abc:estop", "-"])

    def test_reject_any_additional_or_duplicate_fields(self):
        packets = [json.dumps({"event_id": "abc", "severity": "approval", key: "private"}).encode()
                   for key in ("prompt", "title", "secret", "token", "body", "anything")]
        packets += [b'{"event_id":"1","severity":"critical","event_id":"2"}',
                    b'{"severity":"estop","event_id":"1","severity":"estop"}',
                    b'{"event_id":"x","nested":{},"severity":"approval"}']
        self.assertEqual(self.parse(packets), ["-"] * len(packets))

    def test_malformed_non_ascii_or_non_opaque(self):
        good = b'{"event_id":"abc","severity":"estop"}'
        packets = [b"", b"null", b"[]", b"{}", b'{"event_id":"1"}', b'{"severity":"approval"}',
                   good + good, good + b"\0", good[:-1], good[:-1] + b",}", b"\v" + good,
                   good.replace(b'"abc"', b"12"), good.replace(b'"estop"', b"null")]
        packets += [good.replace(b"abc", value) for value in
                    (b"", b"approve this", b"token=value", b"a.b.c", b"x/y", b"\\u0041", b"\xff", b"\xc3\xa9")]
        packets += [good.replace(b"estop", value) for value in (b"ESTOP", b"high", b"critical ", b"")]
        self.assertEqual(self.parse(packets), ["-"] * len(packets))

    def test_retry_dedup_and_bounded_history(self):
        self.probe("delivery")

    def test_registration_changes_are_sent_to_the_daemon(self):
        self.probe("sync")

    def test_failed_revocation_commit_survives_process_restart(self):
        for action in ("REGISTRATION_FAILED", "UNREGISTERED", "local"):
            with self.subTest(action=action):
                old, = self.probe("fail", action)
                self.probe("restart", old)

    def test_revocation_invalidates_endpoint_and_token(self):
        for action in ("REGISTRATION_FAILED", "UNREGISTERED", "local"):
            with self.subTest(action=action):
                self.probe(action)


class PushSdkTests(unittest.TestCase):
    def test_sdk_only_no_polling(self):
        for source in SOURCES:
            code = source.read_text(encoding="utf-8")
            self.assertNotRegex(code, r"(?i)android\.webkit|CookieManager|firebase|\bgms\b|androidx\.")
            self.assertNotRegex(code, r"AlarmManager|JobScheduler|postDelayed|scheduleAtFixedRate|"
                                      r"\bTimer\b|WorkManager|HttpURLConnection|Thread\.sleep")

    @unittest.skipUnless(JDK, "JDK 11+ required")
    @unittest.skipIf(bool(MISSING_SDK), f"Android SDK incomplete: {MISSING_SDK}")
    def test_unsigned_apk_contains_push_classes(self):
        with tempfile.TemporaryDirectory(prefix="push-apk-") as tmp:
            root = Path(tmp)
            shutil.copyfile(ROOT / "VERSION", root / "VERSION")
            shutil.copytree(ROOT / "web/assets", root / "web/assets")
            shutil.copytree(ROOT / "web/partials", root / "web/partials")
            shutil.copyfile(ROOT / "web/index.html", root / "web/index.html")
            app = root / "android/fw-app"
            shutil.copytree(FW_APP, app, ignore=shutil.ignore_patterns("build", "__pycache__"))
            proc = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", app / "build_fw_apk.py",
                                   "--unsigned", "--sdk", SDK, "--java-home", Path(JDK[0]).parents[1]],
                                  capture_output=True, text=True, timeout=180, creationflags=NO_WINDOW)
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            with zipfile.ZipFile(app / "build" / BFA.UNSIGNED_NAME) as apk:
                dex = apk.read("classes.dex")
                for path in SOURCES:
                    descriptor = f"Lcom/fleetwatch/app/{path.stem};".encode()
                    self.assertTrue(descriptor in dex, path.name)


if __name__ == "__main__":
    unittest.main()
