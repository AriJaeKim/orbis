"""Run the native home feed and push sync against an in-process daemon, with small SDK doubles."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tests.android_view_doubles import VIEW_DOUBLES  # noqa: E402
from tests.test_android_push_receiver import DOUBLES, SOURCES  # noqa: E402
from tests.test_fw_android_app import FW_APP, JDK, NO_WINDOW  # noqa: E402

NATIVE = FW_APP / "src/com/fleetwatch/app/nativeui"
REAL = [NATIVE / f"{name}.java" for name in (
    "NativeLiveFeed", "NativePairing", "NativePushSync", "NativeSessionStore", "NativeShellView", "NativeTransport",
    "OrbisCacheDb", "StateBootSnapshot")]
VERIFIER = FW_APP / "src/com/fleetwatch/app/ApkUpdateVerifier.java"

HARNESS = r"""
package com.fleetwatch.app.nativeui;

import android.content.*;
import android.database.sqlite.SQLiteDatabase;
import android.net.*;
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
    static final Map<String,String> keys=new ConcurrentHashMap<>();
    static final Map<String,Integer> codes=new ConcurrentHashMap<>();
    static volatile int issued;
    static volatile String lastBody;
    static final NativeLiveFeed feed=new NativeLiveFeed(c, worker, View.UI::add, db, notices::add);
    static NativeShellView shell;
    static String host;

    public void chooseHost() {} public void requestEstopConfirmation() {}
    public void open(NativeShellView.Destination d) {} public void openFullWebDashboard() {}
    public void openPhoneDashboard() {} public void chooseDistributor() {} public void pairPhone() {}

    static void serve() throws Exception {
        HttpServer server=HttpServer.create(new InetSocketAddress("127.0.0.1",0),0);
        server.createContext("/", x -> {
            String path=x.getRequestURI().getPath(), body=new String(x.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
            String auth=x.getRequestHeaders().getFirst("Authorization"), reply=replies.get(path);
            String to=x.getRequestHeaders().getFirst("Host");
            boolean pairing=path.equals("/v1/pairing/device");
            calls.add(x.getRequestMethod()+" "+to+path);
            if (!body.isEmpty()) lastBody=body;
            int code=("Bearer "+(pairing ? PAIRING : keys.get(to))).equals(auth)
                    ? codes.getOrDefault(to+path, codes.getOrDefault(path,200)) : 401;
            if (pairing && code==200) {
                // Each host accepts only the key it issued last.
                keys.put(to, "orb_d1_"+String.format("%064x", ++issued));
                reply="{\"token\":\""+keys.get(to)+"\",\"device\":{\"device_id\":\"d\",\"expires_at\":"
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
    static String exchange() throws Exception {
        notices.clear();
        calls.clear();
        feed.pair(PAIRING.getBytes(StandardCharsets.UTF_8), () -> {});
        done();
        assert notices.size()==1 : notices;
        return notices.get(0);
    }
    static void subscribed() throws Exception {
        send("NEW_ENDPOINT",subscribe());
        assert BroadcastReceiver.finished.tryAcquire(20,TimeUnit.SECONDS);
        pair();
        online();
        assert NativePushSync.sync(c)==SYNCED;
    }
    static NativeSessionStore.Session session() { return new NativeSessionStore(c).load(NativePairing.scope(HOST)); }
    static long daysLeft() { return TimeUnit.MILLISECONDS.toDays(session().expiresAtMs-System.currentTimeMillis()+60000); }
    static void expireIn(long ms) throws Exception {
        new NativeSessionStore(c).save(NativePairing.scope(HOST), session().token, System.currentTimeMillis()+ms);
    }
    static void pair() throws Exception {
        byte[] token=PAIRING.getBytes(StandardCharsets.UTF_8);
        feed.pair(token, () -> {});
        done();
        assert Arrays.equals(token,new byte[token.length]) : "pairing token must be wiped";
        calls.clear();
    }
    static TextView widget(String field) throws Exception {
        java.lang.reflect.Field f=NativeShellView.class.getDeclaredField(field);
        f.setAccessible(true);
        return (TextView) f.get(shell);
    }
    static String text(String field) throws Exception { return widget(field).text; }
    @SuppressWarnings("unchecked")
    static void selectTab(StateBootSnapshot.Surface surface) throws Exception {
        java.lang.reflect.Field f=NativeShellView.class.getDeclaredField("tabs");
        f.setAccessible(true);
        ((Map<StateBootSnapshot.Surface, android.widget.Button>) f.get(shell)).get(surface).performClick();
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
        keys.clear();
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
        ConnectivityManager.vpn=true;
        notices.clear();
        codes.put("/v1/pairing/device",403);
        pair();
        assert notices.get(0).startsWith("The daemon did not accept") && !NativePairing.ready(c);
        codes.clear();
        pair();
        assert NativePairing.ready(c);
        codes.put("/v1/pairing/device",409);
        pair();
        assert notices.get(notices.size()-1).startsWith("This daemon cannot pair another phone") : notices;
        assert NativePairing.ready(c);
        codes.clear();
        TestKeystore.broken=true;
        pair();
        online();
        assert !NativePairing.ready(c) && calls.isEmpty() && !text("status").contains("Live");
        assert NativePairing.pair(c,HOST,"short".getBytes(),db)==NativePairing.Result.REJECTED && calls.isEmpty();
    }
    static boolean opens(String origin) {
        try {
            NativeTransport.open(c,origin,"/v1/estop").disconnect();
            return true;
        } catch (java.io.IOException closed) {
            return false;
        }
    }
    static boolean opensUrl(String url) {
        try {
            java.net.HttpURLConnection request=NativeTransport.openUrl(c,url);
            assert request.getURL().toString().equals(url) : request.getURL();
            request.disconnect();
            return true;
        } catch (java.io.IOException closed) {
            return false;
        }
    }
    static void bound() throws Exception {
        pair();
        // Every request with a credential used the VPN network itself, also when it is not the default.
        for (boolean split : new boolean[] {false,true}) {
            ConnectivityManager.split=split;
            calls.clear();
            Network.bound.set(0);
            online();
            assert text("status").equals("Live") && calls.size()==3 && Network.bound.get()==3 : calls;
        }
        // No fallback to another network when the VPN refuses the connection or is gone.
        calls.clear();
        Network.failure=new SecurityException();
        online();
        assert calls.isEmpty() && !opens(HOST) && !text("status").contains("Live");
        Network.failure=null;
        ConnectivityManager.vpn=false;
        online();
        assert calls.isEmpty() && !opens(HOST);
        // HTTPS needs no VPN and stays on the default network.
        Network.bound.set(0);
        assert opens("https://example.test") && !opens("http://example.test");
        // The dashboard transport follows the same rule for absolute URLs.
        assert opensUrl("https://example.test/assets/a.js") && !opensUrl("http://example.test/");
        assert Network.bound.get()==0 && !opensUrl(HOST+"/") && !opensUrl("not a url");
        ConnectivityManager.vpn=true;
        assert opens("https://example.test") && !opens("http://example.test") && Network.bound.get()==0;
        assert opens(HOST) && Network.bound.get()==1;
        assert opensUrl(HOST+"/assets/manifest.json") && Network.bound.get()==2;
    }
    static void moved() throws Exception {
        subscribed();
        bind(OTHER);
        for (int code : new int[] {401,403,409,429,503}) {
            codes.put("/v1/pairing/device",code);
            assert !exchange().startsWith("Phone paired");
            assert calls.equals(List.of("POST 100.64.0.2:7777/v1/pairing/device")) : calls;
            assert NativePairing.origin(c).equals(HOST) && NativePushSync.sync(c)==SYNCED;
        }
        codes.clear();
        ConnectivityManager.vpn=false;
        assert exchange().startsWith("Could not reach") && calls.isEmpty();
        ConnectivityManager.vpn=true;
        assert NativePushSync.sync(c)==SYNCED && NativePairing.ready(c);
        // The old host drops the registration with its own key, after the new key exists.
        assert exchange().equals("Phone paired.");
        assert calls.equals(List.of("POST 100.64.0.2:7777/v1/pairing/device",
                "POST 100.64.0.1:7777/v1/push/unregister")) : calls;
        online();
        assert count("100.64.0.2:7777/v1/push/register")==1 && text("status").equals("Live");
        // An old host that fails or has revoked the key must not break the new pairing.
        for (boolean revoked : new boolean[] {false,true}) {
            String next=host.equals(HOST) ? OTHER : HOST, old=host.substring(7);
            if (revoked) keys.remove(old); else codes.put(old+"/v1/push/unregister",503);
            bind(next);
            assert exchange().startsWith("Phone paired. The previous host could not be reached");
            assert NativePairing.ready(c) && NativePairing.origin(c).equals(next);
            online();
            assert text("status").equals("Live") && count(next.substring(7)+"/v1/push/register")==1 : calls;
            codes.clear();
        }
        // Pairing the same host again replaces its key. There is no other host to ask.
        assert exchange().equals("Phone paired.") && count("/v1/push/unregister")==0;
        online();
        assert count("/v1/push/register")==1;
        // If the new key cannot be stored, the old host is still named as possibly active.
        bind(host.equals(HOST) ? OTHER : HOST);
        TestKeystore.broken=true;
        assert exchange().startsWith("Could not store") && count("/v1/push/unregister")==0;
        TestKeystore.broken=false;
        assert exchange().startsWith("Phone paired. The previous host");
    }
    static void expiry() throws Exception {
        pair();
        assert daysLeft()==90;
        byte[] key=session().token;
        expireIn(TimeUnit.DAYS.toMillis(5));
        // Only an accepted call counts as use.
        codes.put("/v1/estop",503);
        assert NativePairing.call(c,"/v1/estop",null).status==503 && daysLeft()==5;
        codes.clear();
        new NativeSessionStore(c).extend(NativePairing.scope(HOST),"replaced".getBytes(),Long.MAX_VALUE);
        assert daysLeft()==5;
        online();
        assert daysLeft()==90 && Arrays.equals(key,session().token);
        // The record is rewritten at most once a day.
        expireIn(TimeUnit.DAYS.toMillis(90)-TimeUnit.HOURS.toMillis(2));
        long before=session().expiresAtMs;
        online();
        assert session().expiresAtMs==before && text("status").equals("Live");
        // An idle key expires on the phone. Nothing is sent, and the user is told once.
        expireIn(300);
        Thread.sleep(400);
        calls.clear();
        notices.clear();
        online();
        online();
        assert calls.isEmpty() && !text("status").contains("Live") && !NativePairing.ready(c);
        assert notices.equals(List.of("This phone's key expired or was revoked. Pair it again under System.")) : notices;
        pair();
        online();
        assert text("status").equals("Live") && daysLeft()==90;
    }
    static void batchedHydrate() throws Exception {
        String scope=NativePairing.scope(HOST);
        new StateBootSnapshot(scope, 100L, 1, "boot-now").write(c.getNoBackupFilesDir().toPath());
        SQLiteDatabase.ROWS.clear();
        SQLiteDatabase.ROWS.add(new Object[] {scope, "NOW", 200L, 2, "db-now"});
        SQLiteDatabase.ROWS.add(new Object[] {scope, "CHAT", 200L, 2, "db-chat"});
        SQLiteDatabase.ROWS.add(new Object[] {scope, "WORK", 200L, 2, "db-work"});
        SQLiteDatabase.ROWS.add(new Object[] {scope, "SYSTEM", 200L, 2, "db-system"});
        View.UI.clear();
        shell=new NativeShellView(c, scope, HOST, new FeedProbe());
        TextView sum=widget("summary"), app=widget("approvals"), st=widget("status");
        sum.textWrites=0; app.textWrites=0; st.textWrites=0; st.colorWrites=0;
        shell.hydrate(worker, db);
        settle();
        assert View.UI.size()==2 : "expected 1 boot post + 1 batched DB post, got " + View.UI.size();
        // 1 early NOW draw before DB rows are applied.
        View.UI.poll().run();
        assert sum.text.equals("boot-now") && sum.textWrites==1 && app.textWrites==1 && st.textWrites==1;
        // <=1 additional draw across all 4 newer cached surfaces.
        View.UI.poll().run();
        assert sum.text.equals("db-now") && sum.textWrites==2 && app.textWrites==2 && st.textWrites==1
                : sum.textWrites + "/" + app.textWrites + "/" + st.textWrites;
        // Hidden-only newer cached rows trigger 0 draws while still populating hidden tabs.
        SQLiteDatabase.ROWS.clear();
        SQLiteDatabase.ROWS.add(new Object[] {scope, "NOW", 200L, 2, "db-now"});
        SQLiteDatabase.ROWS.add(new Object[] {scope, "CHAT", 300L, 2, "db-chat-v2"});
        SQLiteDatabase.ROWS.add(new Object[] {scope, "WORK", 300L, 2, "db-work-v2"});
        SQLiteDatabase.ROWS.add(new Object[] {scope, "SYSTEM", 300L, 2, "db-system-v2"});
        int sw=sum.textWrites, aw=app.textWrites, stw=st.textWrites, scw=st.colorWrites;
        shell.hydrate(worker, db);
        done();
        assert sum.textWrites==sw && app.textWrites==aw && st.textWrites==stw && st.colorWrites==scw
                : "hidden-only DB rows caused draw";
        selectTab(StateBootSnapshot.Surface.CHAT);
        assert sum.text.equals("db-chat-v2") : sum.text;
    }
    static void identicalUpdates() throws Exception {
        String scope=NativePairing.scope(HOST);
        shell.validated(scope, StateBootSnapshot.Surface.NOW, 500L, "steady", 4, false);
        TextView sum=widget("summary"), app=widget("approvals"), st=widget("status");
        int sw=sum.textWrites, aw=app.textWrites, stw=st.textWrites, scw=st.colorWrites;
        for (int i=1; i<=100; i++) {
            shell.validated(scope, StateBootSnapshot.Surface.NOW, 500L + i, "steady", 4, false);
        }
        assert sum.textWrites==sw && app.textWrites==aw && st.textWrites==stw && st.colorWrites==scw
                : "identical updates wrote text/color";
        // Hidden surface live update still updates global ESTOP status immediately.
        selectTab(StateBootSnapshot.Surface.CHAT);
        shell.validated(scope, StateBootSnapshot.Surface.NOW, 700L, "live-now", 9, true);
        assert st.text.startsWith("ESTOP active") : st.text;
        selectTab(StateBootSnapshot.Surface.NOW);
        shows("ESTOP active · Live", "9 (T3 not included)", "live-now");
    }
    static void pairingCommitOffMainThread() throws Exception {
        SharedPreferences.commitThreads.clear();
        boolean[] durableBeforeCallback = new boolean[1];
        feed.pair(PAIRING.getBytes(StandardCharsets.UTF_8), () -> {
            durableBeforeCallback[0] = HOST.equals(NativePairing.origin(c)) && NativePairing.ready(c);
        });
        done();
        assert durableBeforeCallback[0] : "pairing durability must complete before callback";
        assert !SharedPreferences.commitThreads.isEmpty();
        for (String name : SharedPreferences.commitThreads) {
            assert !name.equals("main") : "SharedPreferences.commit ran on main thread";
        }
        assert SharedPreferences.commitThreads.contains("orbis-pairing-prefs") : SharedPreferences.commitThreads;
    }
    public static void main(String[] args) throws Exception {
        int code=1;
        try {
            java.security.Security.addProvider(new TestKeystore());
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

    def test_plain_http_credentials_are_bound_to_the_vpn_network(self):
        self.probe("bound")

    def test_old_host_keeps_push_until_the_new_pairing_succeeds(self):
        self.probe("moved")

    def test_accepted_calls_extend_the_key_and_local_expiry_is_announced(self):
        self.probe("expiry")

    def test_batched_db_hydrate_and_zero_hidden_cached_draws(self):
        self.probe("batchedHydrate")

    def test_identical_updates_write_zero_text_and_preserve_global_live_status(self):
        self.probe("identicalUpdates")

    def test_pairing_commits_preferences_off_main_thread(self):
        self.probe("pairingCommitOffMainThread")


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
