"""Run the native home feed and push sync against an in-process daemon, with small SDK doubles."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from tests.android_view_doubles import VIEW_DOUBLES
from tests.test_android_push_receiver import DOUBLES, SOURCES
from tests.test_fw_android_app import FW_APP, JDK, NO_WINDOW

NATIVE = FW_APP / "src/com/fleetwatch/app/nativeui"
REAL = [NATIVE / f"{name}.java" for name in (
    "NativeLiveFeed", "NativePairing", "NativePushSync", "NativeShellView", "NativeTransport",
    "OrbisCacheDb", "StateBootSnapshot")]
VERIFIER = FW_APP / "src/com/fleetwatch/app/ApkUpdateVerifier.java"

HARNESS = r"""
package com.fleetwatch.app.nativeui;

import android.content.*;
import android.database.sqlite.SQLiteDatabase;
import android.net.ConnectivityManager;
import android.view.View;
import android.widget.TextView;
import com.fleetwatch.app.*;
import com.sun.net.httpserver.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.concurrent.*;
import static com.fleetwatch.app.nativeui.NativePushSync.Result.*;

public class FeedProbe implements NativeShellView.Actions {
    static final String HOST="http://100.64.0.1:7777", OTHER="http://100.64.0.2:7777";
    static final String PAIRING="p".repeat(40), PUSH="https://push.example.test/opaque";
    static final Context c=new Context();
    static final ExecutorService worker=Executors.newSingleThreadExecutor();
    static final OrbisCacheDb db=new OrbisCacheDb(c);
    static final List<String> notices=new ArrayList<>(), calls=new CopyOnWriteArrayList<>();
    static final Map<String,String> replies=new ConcurrentHashMap<>();
    static final Map<String,Integer> codes=new ConcurrentHashMap<>();
    static volatile int issued;
    static volatile String lastBody;
    static final NativeLiveFeed feed=new NativeLiveFeed(c, worker, View.UI::add, db, notices::add);
    static NativeShellView shell;
    static String host;

    public void chooseHost() {} public void requestEstopConfirmation() {}
    public void open(NativeShellView.Destination d) {} public void openFullWebDashboard() {}
    public void openPhoneDashboard() {} public void chooseDistributor() {} public void pairPhone() {}

    static String key() { return "orb_d1_"+String.format("%064x", issued); }
    static void serve() throws Exception {
        HttpServer server=HttpServer.create(new InetSocketAddress("127.0.0.1",0),0);
        server.createContext("/", x -> {
            String path=x.getRequestURI().getPath(), body=new String(x.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
            String auth=x.getRequestHeaders().getFirst("Authorization"), reply=replies.get(path);
            boolean pairing=path.equals("/v1/pairing/device");
            calls.add(x.getRequestMethod()+" "+x.getRequestHeaders().getFirst("Host")+path);
            if (!body.isEmpty()) lastBody=body;
            int code=("Bearer "+(pairing ? PAIRING : key())).equals(auth) ? codes.getOrDefault(path,200) : 401;
            if (pairing && code==200) {
                issued++;
                reply="{\"token\":\""+key()+"\",\"device\":{\"device_id\":\"d\",\"expires_at\":"
                        +(System.currentTimeMillis()/1000+7776000)+"}}";
            }
            byte[] out=(reply==null ? "{\"ok\":true}" : reply).getBytes(StandardCharsets.UTF_8);
            x.sendResponseHeaders(code,out.length);
            x.getResponseBody().write(out);
            x.close();
        });
        server.start();
        System.setProperty("http.proxyHost","127.0.0.1");
        System.setProperty("http.proxyPort",""+server.getAddress().getPort());
        replies.put("/v1/estop","{\"active\":false,\"corrupt\":false}");
        replies.put("/v1/approvals","{\"ok\":true,\"count\":3,\"pending\":[{},{},{}]}");
        replies.put("/v1/status","{\"status\":{\"pace_line\":\"USAGE PACE weekly ~42.5%\"}}");
    }
    static void settle() throws Exception { worker.submit(() -> {}).get(); }
    static void draw() { for (Runnable r; (r=View.UI.poll())!=null;) r.run(); }
    static void done() throws Exception { settle(); draw(); settle(); draw(); }
    static void bind(String origin) throws Exception {
        host=origin;
        shell=new NativeShellView(c, NativePairing.scope(origin), origin, new FeedProbe());
        feed.bind(origin, shell);
        shell.hydrate(worker, db);
        done();
    }
    static void online() throws Exception { feed.online(); done(); }
    static void pair() throws Exception {
        byte[] token=PAIRING.getBytes(StandardCharsets.UTF_8);
        feed.pair(token, () -> {});
        done();
        assert Arrays.equals(token,new byte[token.length]) : "pairing token must be wiped";
        calls.clear();
    }
    static String text(String field) throws Exception {
        java.lang.reflect.Field f=NativeShellView.class.getDeclaredField(field);
        f.setAccessible(true);
        return ((TextView) f.get(shell)).text;
    }
    static void shows(String status, String approvals, String summary) throws Exception {
        assert text("status").equals(status) : text("status");
        assert text("approvals").equals("Pending approvals · "+approvals) : text("approvals");
        assert text("summary").equals(summary) : text("summary");
    }
    static StateBootSnapshot boot() {
        return StateBootSnapshot.read(c.getNoBackupFilesDir().toPath(), NativePairing.scope(host));
    }
    static long count(String suffix) { return calls.stream().filter(s -> s.endsWith(suffix)).count(); }
    static void send(String action, String token) {
        new OrbisPushReceiver().onReceive(c, new Intent("org.unifiedpush.android.connector."+action)
                .putExtra("token",token).putExtra("endpoint",PUSH));
    }
    static String subscribe() {
        assert OrbisPushRegistration.register(c,"example.distributor");
        return c.sent.getStringExtra("token");
    }

    static void live() throws Exception {
        pair();
        online();
        shows("Live","3 (T3 not included)","USAGE PACE weekly ~42.5%");
        assert SQLiteDatabase.ROWS.size()==1;
        Object[] row=SQLiteDatabase.ROWS.get(0);
        assert row[0].equals(NativePairing.scope(HOST)) && row[1].equals("NOW") && row[3].equals(3);
        assert row[4].equals("USAGE PACE weekly ~42.5%");
        assert boot().pendingApprovals==3 && boot().summary.equals(row[4]) && row[2].equals(boot().observedAtMs);
        bind(HOST);
        shows("Stale · cached","3 (T3 not included)","USAGE PACE weekly ~42.5%");
        feed.offline();
        shows("Offline · Stale · cached","3 (T3 not included)","USAGE PACE weekly ~42.5%");
        // The optional cache must not hide live readings.
        SQLiteDatabase.broken=true;
        replies.put("/v1/approvals","{\"ok\":true,\"count\":0,\"pending\":[]}");
        online();
        shows("Live","0 (T3 not included)","USAGE PACE weekly ~42.5%");
        // Each host keeps its own readings. The key never goes to a host that did not issue it.
        SQLiteDatabase.broken=false;
        calls.clear();
        bind(OTHER);
        online();
        shows("Host online · No live readings","Unknown","No readings available");
        assert calls.isEmpty() : calls;
    }
    static void estop() throws Exception {
        pair();
        replies.put("/v1/estop","{\"active\":true,\"corrupt\":false}");
        online();
        assert text("status").equals("ESTOP active · Live");
        codes.put("/v1/estop",503);
        online();
        assert text("status").equals("Last known ESTOP · Stale · cached");
        feed.offline();
        assert text("status").equals("Last known ESTOP · Offline · Stale · cached");
        codes.clear();
        replies.put("/v1/estop","{\"active\":false,\"corrupt\":true}");
        online();
        assert text("status").equals("ESTOP active · Live");
        replies.put("/v1/estop","{\"active\":false,\"corrupt\":false}");
        online();
        assert text("status").equals("Live");
    }
    static void unknown() throws Exception {
        shows("Waiting for live data","Unknown","No readings available");
        online();
        shows("Host online · No live readings","Unknown","No readings available");
        feed.offline();
        shows("Offline · No recent data","Unknown","No readings available");
        assert calls.isEmpty() && SQLiteDatabase.ROWS.isEmpty() && boot()==null;
        pair();
        // A missing emergency state means nothing is live.
        for (String bad : new String[] {"{}","[]","nope","{\"active\":null,\"corrupt\":false}"}) {
            replies.put("/v1/estop",bad);
            online();
            shows("Host online · No live readings","Unknown","No readings available");
        }
        assert SQLiteDatabase.ROWS.isEmpty() && boot()==null;
        replies.put("/v1/estop","{\"active\":false,\"corrupt\":false}");
        replies.put("/v1/status","{\"status\":null}");
        for (String bad : new String[] {"{\"ok\":false,\"count\":0,\"pending\":[]}","{\"ok\":true,\"pending\":[]}",
                "{\"ok\":true,\"count\":-4,\"pending\":[]}","{\"a\":"+"[".repeat(100000),"x".repeat(2<<20)}) {
            replies.put("/v1/approvals",bad);
            online();
            shows("Live","Unknown","No readings available");
            assert boot().pendingApprovals==StateBootSnapshot.UNKNOWN;
        }
        codes.put("/v1/approvals",503);
        replies.put("/v1/status","{\"demo_mode\":true,\"status\":{\"pace_line\":\"demo\"}}");
        online();
        shows("Live","Unknown","No readings available");
        replies.put("/v1/status","{\"status\":{\"pace_line\":\"PACE\",\"updated_at\":\""
                +java.time.Instant.now().minusSeconds(3600)+"\"}}");
        online();
        shows("Live","Unknown","PACE\nUsage last updated 60 minutes ago");
    }
    static void late() throws Exception {
        pair();
        feed.online();
        settle();
        feed.offline();
        draw();
        assert text("status").equals("Offline · No recent data") : text("status");
        feed.online();
        settle();
        NativeShellView old=shell;
        bind(OTHER);
        assert text("status").equals("Waiting for live data");
        shell=old;
        assert !text("status").contains("Live");
        notices.clear();
        feed.pair(PAIRING.getBytes(StandardCharsets.UTF_8), () -> { throw new AssertionError("closed"); });
        settle();
        feed.close();
        draw();
        assert notices.isEmpty();
    }
    static void push() throws Exception {
        String token=subscribe();
        send("NEW_ENDPOINT",token);
        assert BroadcastReceiver.finished.tryAcquire(20,TimeUnit.SECONDS);
        // Not paired yet. Nothing leaves the phone and the endpoint is kept.
        assert NativePushSync.sync(c)==WAITING && calls.isEmpty();
        assert PUSH.equals(OrbisPushRegistration.endpoint(c));
        pair();
        online();
        assert count("/v1/push/register")==1 : calls;
        assert lastBody.startsWith("{\"device_id\":\"self\",\"endpoint_url\":\""+PUSH+"\",\"token\":\"");
        assert !lastBody.contains(token);
        online();
        assert NativePushSync.sync(c)==SYNCED && count("/v1/push/register")==1;
        // Offline removal is remembered until the daemon confirms it.
        ConnectivityManager.vpn=false;
        calls.clear();
        send("UNREGISTERED",token);
        assert BroadcastReceiver.finished.tryAcquire(20,TimeUnit.SECONDS);
        assert OrbisPushRegistration.endpoint(c)==null && NativePushSync.sync(c)==WAITING && calls.isEmpty();
        ConnectivityManager.vpn=true;
        assert NativePushSync.sync(c)==OFF && count("/v1/push/unregister")==1;
        assert lastBody.equals("{\"device_id\":\"self\"}");
        assert NativePushSync.sync(c)==OFF && calls.size()==1;
        // With a key in place the broadcast itself reaches the daemon.
        token=subscribe();
        send("NEW_ENDPOINT",token);
        assert BroadcastReceiver.finished.tryAcquire(20,TimeUnit.SECONDS);
        assert count("/v1/push/register")==1;
        send("UNREGISTERED",token);
        assert BroadcastReceiver.finished.tryAcquire(20,TimeUnit.SECONDS);
        assert count("/v1/push/unregister")==2;
    }
    static void refused() throws Exception {
        send("NEW_ENDPOINT",subscribe());
        assert BroadcastReceiver.finished.tryAcquire(20,TimeUnit.SECONDS);
        pair();
        notices.clear();
        codes.put("/v1/push/register",503);
        online();
        online();
        assert count("/v1/push/register")==2 && notices.isEmpty();
        codes.put("/v1/push/register",400);
        online();
        online();
        assert count("/v1/push/register")==3 && notices.size()==1 : notices;
        assert NativePushSync.sync(c)==REFUSED && text("status").equals("Live");
        // A revoked key stops all traffic until the phone is paired again.
        issued++;
        notices.clear();
        online();
        calls.clear();
        online();
        assert calls.isEmpty() && notices.size()==1 && !text("status").contains("Live") : calls+" "+notices;
        assert NativePushSync.sync(c)==REFUSED || NativePushSync.sync(c)==WAITING;
        assert PUSH.equals(OrbisPushRegistration.endpoint(c));
        codes.clear();
        pair();
        online();
        assert text("status").equals("Live") && count("/v1/push/register")==1;
        // A new host gets the registration. The old host is asked to drop it first.
        bind(OTHER);
        feed.pair(PAIRING.getBytes(StandardCharsets.UTF_8), () -> {});
        done();
        assert calls.contains("POST 100.64.0.1:7777/v1/push/unregister") : calls;
        calls.clear();
        online();
        assert count("100.64.0.2:7777/v1/push/register")==1 && calls.stream().noneMatch(s -> s.contains("100.64.0.1"));
    }
    static void guards() throws Exception {
        ConnectivityManager.vpn=false;
        pair();
        online();
        assert notices.get(0).startsWith("Could not reach") && calls.isEmpty() && issued==0;
        assert !NativeTransport.allowsCredentials(c,HOST) && !NativeTransport.allowsCredentials(c,"http://example.test");
        assert NativeTransport.allowsCredentials(c,"https://example.test");
        ConnectivityManager.vpn=true;
        notices.clear();
        codes.put("/v1/pairing/device",403);
        pair();
        assert notices.get(0).startsWith("The daemon did not accept") && !NativePairing.ready(c);
        codes.clear();
        pair();
        assert NativePairing.ready(c);
        NativeSessionStore.broken=true;
        pair();
        online();
        assert !NativePairing.ready(c) && calls.isEmpty() && !text("status").contains("Live");
        assert NativePairing.pair(c,HOST,"short".getBytes(),db)==NativePairing.Result.REJECTED && calls.isEmpty();
    }
    public static void main(String[] args) throws Exception {
        int code=1;
        try {
            serve();
            bind(HOST);
            FeedProbe.class.getDeclaredMethod(args[0]).invoke(null);
            code=0;
        } catch (Throwable failed) {
            failed.printStackTrace();
        }
        // The worker and server threads would keep a failed probe alive.
        System.exit(code);
    }
}
"""


@unittest.skipUnless(JDK, "JDK 11+ required")
class NativeFeedTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix="orbis-feed-")
        cls.addClassCleanup(cls.temp.cleanup)
        root = Path(cls.temp.name)
        doubles = {**DOUBLES, **VIEW_DOUBLES}
        del doubles["com.fleetwatch.app.nativeui.NativePushSync"]
        for name, code in doubles.items():
            package, short = name.rsplit(".", 1)
            imports = "import android.content.*; import android.app.*; import java.util.*;"
            (root / f"{short}.java").write_text(f"package {package}; {imports}\n{code}", encoding="utf-8")
        (root / "FeedProbe.java").write_text(HARNESS, encoding="utf-8")
        proc = subprocess.run([JDK[0], "-encoding", "UTF-8", "-d", root, *root.glob("*.java"),
                               *SOURCES, *REAL, VERIFIER], capture_output=True, text=True,
                              timeout=90, creationflags=NO_WINDOW)
        if proc.returncode:
            raise AssertionError(proc.stderr)

    def probe(self, name):
        with tempfile.TemporaryDirectory(prefix="orbis-feed-data-") as data:
            proc = subprocess.run([JDK[1], "-ea", "-Dfile.encoding=UTF-8", "-Dprobe.dir=" + data,
                                   "-cp", self.temp.name, "com.fleetwatch.app.nativeui.FeedProbe", name],
                                  capture_output=True, encoding="utf-8", errors="replace", timeout=60,
                                  creationflags=NO_WINDOW)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        # No endpoint, key or origin may reach the log.
        self.assertEqual(proc.stdout + proc.stderr, "")

    def test_live_snapshot_updates_shell_cache_and_boot_file(self):
        self.probe("live")

    def test_estop_banner_follows_daemon_and_survives_disconnect(self):
        self.probe("estop")

    def test_missing_readings_stay_unknown(self):
        self.probe("unknown")

    def test_late_reply_cannot_override_offline_host_change_or_close(self):
        self.probe("late")

    def test_push_endpoint_waits_for_pairing_then_registers_and_unregisters(self):
        self.probe("push")

    def test_refusals_stop_retries_and_repairing_moves_the_registration(self):
        self.probe("refused")

    def test_credentials_need_vpn_and_a_stored_key(self):
        self.probe("guards")


class NativeWiringTests(unittest.TestCase):
    def test_launcher_uses_feed_and_sync(self):
        launcher = (NATIVE / "NativeLauncher.java").read_text(encoding="utf-8")
        self.assertNotIn("coming later", launcher)
        self.assertIn("feed.online()", launcher)
        self.assertIn("feed.offline()", launcher)
        self.assertEqual(launcher.count("feed.syncPush();"), 2)
        self.assertIn("TYPE_TEXT_VARIATION_PASSWORD", launcher)

    def test_new_classes_never_log(self):
        for name in ("NativeLiveFeed", "NativePairing", "NativePushSync", "NativeTransport"):
            code = (NATIVE / f"{name}.java").read_text(encoding="utf-8")
            self.assertNotRegex(code, r"\bLog\.|System\.(out|err)|printStackTrace", name)


if __name__ == "__main__":
    unittest.main()
