package com.fleetwatch.app;

import com.sun.net.httpserver.HttpServer;

import java.io.ByteArrayInputStream;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

public final class WebShellTest {
    private static final String PROD = "https://fleet.example.com:8444";
    private static final String DEV = "https://fleet.example.com:8447";
    private static final String JS = "/assets/app.js";
    private static final String CSS = "/assets/styles/app.css";
    private static final String FONT = "/assets/fonts/a.woff2";
    private static final String JS_HASH = "0123456789abcdef";
    private static final String CSS_HASH = "1111111111111111";
    private static final String FONT_HASH = "2222222222222222";
    private static final String OTHER_HASH = "ffffffffffffffff";
    private static final String PAGE = "<html>packed</html>";
    private static final String CSP = "default-src 'self'; frame-ancestors 'none'";
    private static final String SESSION = "fw_token=abc; Path=/; HttpOnly; Secure; SameSite=Strict";
    private static final long SYNC_MS = 5_000;
    private static final long SHORT_SYNC_MS = 200;

    /** The APK, the cookie jar and any number of servers. */
    private static final class World implements WebShell.Files, WebShell.Cookies, WebShell.Transport {
        final Map<String, String> files = new HashMap<>();
        final Map<String, WebShell.Reply> replies = new ConcurrentHashMap<>();
        final List<String> sent = new CopyOnWriteArrayList<>();
        final Map<String, Map<String, String>> sentHeaders = new ConcurrentHashMap<>();
        final List<String> stored = new CopyOnWriteArrayList<>();
        final CountDownLatch reached = new CountDownLatch(1);
        volatile CountDownLatch gate;
        volatile String gated = "";
        final WebShell shell;

        World(long syncTimeoutMs) {
            shell = new WebShell(this, this, this, syncTimeoutMs);
            files.put("manifest.json", manifest(sha(PAGE), assets()));
            files.put("index.html", PAGE);
            files.put("assets/app.js", "js");
            files.put("assets/styles/app.css", "css");
            files.put("assets/fonts/a.woff2", "font");
            serve(PROD, PAGE, assets());
        }

        void serve(String server, String page, Map<String, String> assets) {
            replies.put("HEAD " + server + "/", head(sha(page)));
            replies.put("GET " + server + "/assets/manifest.json", reply(200, manifest(sha(page), assets)));
        }

        @Override
        public ByteArrayInputStream open(String name) throws IOException {
            String text = files.get(name);
            if (text == null) throw new FileNotFoundException(name);
            return new ByteArrayInputStream(text.getBytes(StandardCharsets.UTF_8));
        }

        @Override
        public String get(String url) {
            return "seen=" + url;
        }

        @Override
        public void set(String url, String cookie) {
            stored.add(url + " " + cookie);
        }

        @Override
        public WebShell.Reply send(String method, String url, Map<String, String> headers) throws IOException {
            sent.add(method + " " + url);
            sentHeaders.put(method, headers);
            CountDownLatch wait = gate;
            if (wait != null && url.startsWith(PROD) && method.startsWith(gated)) {
                reached.countDown();
                try {
                    wait.await();
                } catch (InterruptedException stopped) {
                    throw new IOException(stopped);
                }
            }
            WebShell.Reply reply = replies.get(method + " " + url);
            if (reply == null) throw new IOException("offline");
            return reply;
        }

        WebShell.Served load(String server) {
            return shell.intercept(server, page(server + "/"));
        }

        WebShell.Served fetch(String server, String path) {
            return shell.intercept(server, request("GET", server + path));
        }
    }

    public static void main(String[] args) throws Exception {
        matchingFilesComeFromTheApk();
        everyLoadRunsHeadAndStoresTheSessionCookie();
        changedFilesUseTheNetwork();
        otherRequestsUseTheNetwork();
        failedChecksUseTheNetwork();
        failedHeadDoesNotWaitForTheManifest();
        failoverChecksTheNewServer();
        slowOrReplacedNavigationIsIgnored();
        disposedShellCannotOverwriteReplacementCookies();
        unsafeManifestsAreRejected();
        transportSendsPlainRequests();
        lostPlainHttpIsDeniedNotLeftToTheWebView();
        System.out.println("OK");
    }

    private static void matchingFilesComeFromTheApk() throws Exception {
        World world = new World(SYNC_MS);
        equal(null, world.fetch(PROD, JS));
        WebShell.Served page = world.load(PROD);
        equal(PAGE, body(page));
        equal("text/html", page.mimeType);
        equal("utf-8", page.charset);
        Map<String, String> expected = new TreeMap<>();
        expected.put("Cache-Control", "private, no-cache");
        expected.put("Content-Security-Policy", CSP);
        expected.put("ETag", tag(sha(PAGE)));
        expected.put("Vary", "Accept-Encoding, Origin");
        expected.put("X-Content-Type-Options", "nosniff");
        expected.put("X-Frame-Options", "DENY");
        equal(expected, new TreeMap<>(page.headers));

        WebShell.Served js = world.fetch(PROD, JS + "?v=" + JS_HASH);
        equal("js", body(js));
        equal("application/javascript", js.mimeType);
        equal("utf-8", js.charset);
        equal("private, max-age=31536000, immutable", js.headers.get("Cache-Control"));
        equal("nosniff", js.headers.get("X-Content-Type-Options"));
        equal("Accept-Encoding", js.headers.get("Vary"));
        WebShell.Served css = world.fetch(PROD, CSS);
        equal("css", body(css));
        equal("text/css", css.mimeType);
        equal("no-cache", css.headers.get("Cache-Control"));
        WebShell.Served font = world.fetch(PROD, FONT);
        equal("font/woff2", font.mimeType);
        equal(null, font.charset);
        equal(null, font.headers.get("Vary"));
        // Assets cause no further checks.
        equal(2, world.sent.size());
        equal(PAGE, body(world.shell.intercept(PROD, page(PROD + "/#/orchestrator"))));
    }

    private static void everyLoadRunsHeadAndStoresTheSessionCookie() throws Exception {
        World world = new World(SYNC_MS);
        for (int load = 1; load <= 2; load++) {
            equal(PAGE, body(world.load(PROD)));
            equal(load, Collections.frequency(world.sent, "HEAD " + PROD + "/"));
            equal(load * 2, world.stored.size());
        }
        equal(Arrays.asList(PROD + "/ " + SESSION, PROD + "/ second=1"), world.stored.subList(0, 2));
        equal("seen=" + PROD + "/", world.sentHeaders.get("HEAD").get("Cookie"));
        equal("Phone", world.sentHeaders.get("HEAD").get("User-Agent"));
        equal("identity", world.sentHeaders.get("HEAD").get("Accept-Encoding"));
        equal(null, world.sentHeaders.get("GET").get("Cookie"));

        // A page that differs still gets the cookie and its matching assets.
        world.serve(PROD, "<html>overlay</html>", assets());
        equal(null, world.load(PROD));
        equal(6, world.stored.size());
        equal("js", body(world.fetch(PROD, JS)));
    }

    private static void changedFilesUseTheNetwork() throws Exception {
        World world = new World(SYNC_MS);
        Map<String, String> upgraded = assets();
        upgraded.put(JS, OTHER_HASH);
        upgraded.remove(FONT);
        world.serve(PROD, PAGE, upgraded);
        equal(PAGE, body(world.load(PROD)));
        equal(null, world.fetch(PROD, JS));
        equal(null, world.fetch(PROD, JS + "?v=" + OTHER_HASH));
        equal(null, world.fetch(PROD, JS + "?v=" + JS_HASH));
        equal(null, world.fetch(PROD, FONT));
        equal("css", body(world.fetch(PROD, CSS)));
        equal(null, world.fetch(PROD, CSS + "?v=" + JS_HASH));
        equal(null, world.fetch(PROD, CSS + "?v=" + CSS_HASH + "&x=1"));

        // The page can change between the two answers.
        // Neither the old assets nor the cookie of that answer may be used then.
        int stored = world.stored.size();
        world.replies.put("HEAD " + PROD + "/", head(sha("new")));
        equal(null, world.load(PROD));
        equal(null, world.fetch(PROD, JS));
        equal(null, world.fetch(PROD, CSS));
        equal(stored, world.stored.size());
        WebShell.Reply untagged = head(sha(PAGE));
        untagged.headers.remove("ETag");
        world.replies.put("HEAD " + PROD + "/", untagged);
        equal(null, world.load(PROD));
        equal(null, world.fetch(PROD, CSS));
        WebShell.Reply bare = head(sha(PAGE));
        bare.headers.remove("Content-Security-Policy");
        world.replies.put("HEAD " + PROD + "/", bare);
        equal(null, world.load(PROD));

        world.serve(PROD, PAGE, assets());
        equal(PAGE, body(world.load(PROD)));
        world.files.remove("assets/app.js");
        equal(null, world.fetch(PROD, JS));
    }

    private static void otherRequestsUseTheNetwork() {
        World world = new World(SYNC_MS);
        notNull(world.load(PROD));
        notNull(world.fetch(PROD, JS));
        for (String method : new String[] {"POST", "HEAD", "PUT", "OPTIONS", "get"}) {
            equal(null, world.shell.intercept(PROD, request(method, PROD + JS)));
        }
        for (String url : new String[] {
                "https://evil.example.com" + JS, DEV + JS, "https://fleet.example.com" + JS,
                "http://fleet.example.com:8444" + JS, "https://u@fleet.example.com:8444" + JS,
                "file:///android_asset/web-shell/assets/app.js", "data:text/plain,x",
                PROD + "/v1/health", PROD + "/v1/web-manifest", PROD + "/v1/../assets/app.js",
                PROD + "/assets/../v1/health", PROD + "/assets/%61pp.js", PROD + "/assets//app.js",
                PROD + "/assets/manifest.json", PROD + "/assets/index.html", PROD + "/index.html",
                PROD + "/web-shell/assets/app.js", PROD + "/", PROD}) {
            equal(null, world.shell.intercept(PROD, request("GET", url)));
        }
        equal(null, world.shell.intercept(PROD, new WebShell.Request("GET", PROD + JS, false,
                Collections.singletonMap("range", "bytes=0-1"))));
        equal(null, world.shell.intercept("", request("GET", PROD + JS)));
        equal(2, world.sent.size());

        // A page address with a query loads from the network but can use packed assets.
        equal(null, world.shell.intercept(PROD, page(PROD + "/?demo=1")));
        notNull(world.fetch(PROD, JS));
        // Any other main page ends the match.
        equal(null, world.shell.intercept(PROD, page(PROD + "/v1/health")));
        equal(null, world.fetch(PROD, JS));
        int before = world.sent.size();
        equal(null, world.shell.intercept(PROD, page("https://evil.example.com/")));
        equal(before, world.sent.size());
    }

    private static void failedHeadDoesNotWaitForTheManifest() {
        World world = new World(SYNC_MS);
        world.gate = new CountDownLatch(1);
        world.gated = "GET";
        world.replies.put("HEAD " + PROD + "/", reply(503, ""));
        long start = System.nanoTime();
        equal(null, world.load(PROD));
        equal(true, System.nanoTime() - start < TimeUnit.MILLISECONDS.toNanos(SYNC_MS / 2));
        world.gate.countDown();
    }

    private static void failedChecksUseTheNetwork() {
        String head = "HEAD " + PROD + "/";
        String list = "GET " + PROD + "/assets/manifest.json";
        for (String request : new String[] {head, list}) {
            for (int status : new int[] {0, 301, 304, 401, 404, 503}) {
                World world = new World(SYNC_MS);
                if (status == 0) {
                    world.replies.remove(request);
                } else {
                    WebShell.Reply good = world.replies.get(request);
                    world.replies.put(request, new WebShell.Reply(status, good.headers, good.body));
                }
                equal(null, world.load(PROD));
                equal(null, world.fetch(PROD, JS));
            }
        }
        World nested = new World(SYNC_MS);
        nested.replies.put(list, reply(200, "{\"a\":" + String.join("", Collections.nCopies(200_000, "["))));
        equal(null, nested.load(PROD));
        World unpacked = new World(SYNC_MS);
        unpacked.files.remove("manifest.json");
        equal(null, unpacked.load(PROD));
        equal(0, unpacked.sent.size());
    }

    private static void failoverChecksTheNewServer() throws Exception {
        World world = new World(SYNC_MS);
        Map<String, String> newer = assets();
        newer.put(JS, OTHER_HASH);
        world.serve(DEV, "<html>newer</html>", newer);
        equal(PAGE, body(world.load(PROD)));
        // The saved server changes before the new page loads.
        equal(null, world.fetch(DEV, JS));
        equal(null, world.shell.intercept(DEV, request("GET", PROD + JS)));
        equal(null, world.load(DEV));
        equal(null, world.fetch(DEV, JS));
        equal("css", body(world.fetch(DEV, CSS)));
        equal(null, world.fetch(PROD, CSS));
        equal(DEV + "/ " + SESSION, world.stored.get(2));
        equal(PAGE, body(world.load(PROD)));
        equal("js", body(world.fetch(PROD, JS)));
        world.replies.clear();
        equal(null, world.load(DEV));
        equal(null, world.fetch(DEV, CSS));
    }

    private static void slowOrReplacedNavigationIsIgnored() throws Exception {
        World slow = new World(SHORT_SYNC_MS);
        slow.gate = new CountDownLatch(1);
        equal(null, slow.load(PROD));
        equal(0, slow.stored.size());
        slow.gate.countDown();

        World world = new World(SYNC_MS);
        world.serve(DEV, PAGE, assets());
        world.gate = new CountDownLatch(1);
        List<WebShell.Served> first = Collections.synchronizedList(new ArrayList<>());
        Thread old = new Thread(() -> first.add(world.load(PROD)));
        old.start();
        equal(true, world.reached.await(SYNC_MS, TimeUnit.MILLISECONDS));
        equal(PAGE, body(world.load(DEV)));
        world.gate.countDown();
        old.join(SYNC_MS);
        equal(Collections.singletonList(null), first);
        equal("js", body(world.fetch(DEV, JS)));
        equal(2, world.stored.size());
    }

    private static void disposedShellCannotOverwriteReplacementCookies() throws Exception {
        World old = new World(SYNC_MS);
        World next = new World(SYNC_MS);
        next.replies.get("HEAD " + PROD + "/").headers.put("set-cookie", Collections.singletonList("fw_token=new"));
        // Both views use the same cookie jar, but the replacement can finish its requests first.
        WebShell replacement = new WebShell(next, old, next, SYNC_MS);
        old.gate = new CountDownLatch(1);
        old.gated = "HEAD";
        List<WebShell.Served> result = new ArrayList<>();
        Thread loading = new Thread(() -> result.add(old.load(PROD)));
        loading.start();
        try {
            equal(true, old.reached.await(SYNC_MS, TimeUnit.MILLISECONDS));
            old.shell.dispose();
            equal(PAGE, body(replacement.intercept(PROD, page(PROD + "/"))));
        } finally {
            old.gate.countDown();
            loading.join(SYNC_MS);
        }
        equal(Collections.singletonList(null), result);
        equal(Collections.singletonList(PROD + "/ fw_token=new"), old.stored);
        equal(null, old.fetch(PROD, JS));
        equal(null, old.load(PROD));
        equal(2, old.sent.size());
        equal("js", body(replacement.intercept(PROD, request("GET", PROD + JS))));
        replacement.dispose();
        equal(null, replacement.intercept(PROD, request("GET", PROD + JS)));
    }

    private static void unsafeManifestsAreRejected() {
        String good = manifest(sha(PAGE), assets());
        equal(assets(), WebShell.Manifest.parse(good.getBytes(StandardCharsets.UTF_8)).assets);
        List<String> bad = new ArrayList<>(Arrays.asList("", "[]", "{}",
                good.replace("\"schema_version\":1", "\"schema_version\":2"),
                good.replace(JS_HASH, OTHER_HASH), good.replace(JS_HASH, "xyz"),
                good.replace(sha(PAGE), "abc"), good.replace("bundle_hash", "other")));
        for (String path : new String[] {"/v1/health", "/assets/", "/assets/../x.js", "/assets/a b.js",
                "/assets/a//b.js", "/assets/manifest.json", "assets/app.js"}) {
            bad.add(manifest(sha(PAGE), Collections.singletonMap(path, JS_HASH)));
        }
        Map<String, String> many = new HashMap<>();
        for (int i = 0; i <= WebShell.MAX_ASSETS; i++) many.put("/assets/" + i + ".js", JS_HASH);
        bad.add(manifest(sha(PAGE), many));
        for (String json : bad) {
            try {
                WebShell.Manifest.parse(json.getBytes(StandardCharsets.UTF_8));
            } catch (SecurityException expected) {
                continue;
            }
            throw new AssertionError("accepted " + json.substring(0, Math.min(200, json.length())));
        }
    }

    private static void transportSendsPlainRequests() throws Exception {
        HttpServer server = HttpServer.create(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0);
        List<String> seen = new CopyOnWriteArrayList<>();
        server.createContext("/", exchange -> {
            String path = exchange.getRequestURI().getPath();
            seen.add(exchange.getRequestMethod() + " " + path + " " + exchange.getRequestHeaders().getFirst("Cookie")
                    + " " + exchange.getRequestHeaders().getFirst("Accept-Encoding"));
            exchange.getResponseHeaders().add("Set-Cookie", "a=1");
            exchange.getResponseHeaders().add("Set-Cookie", "b=2");
            if (path.equals("/moved")) {
                exchange.getResponseHeaders().add("Location", "/");
                exchange.sendResponseHeaders(302, -1);
            } else if (exchange.getRequestMethod().equals("HEAD")) {
                exchange.sendResponseHeaders(200, -1);
            } else {
                byte[] body = new byte[path.equals("/large") ? WebShell.MAX_MANIFEST_BYTES + 1 : 3];
                exchange.sendResponseHeaders(200, body.length);
                exchange.getResponseBody().write(body);
            }
            exchange.close();
        });
        server.start();
        try {
            String base = "http://127.0.0.1:" + server.getAddress().getPort();
            Map<String, String> headers = new HashMap<>();
            WebShell.Opener direct = url -> (HttpURLConnection) new URL(url).openConnection();
            headers.put("Cookie", "c=3");
            headers.put("Accept-Encoding", "identity");
            WebShell.Reply head = WebShell.http(direct, "HEAD", base + "/", headers);
            equal(200, head.status);
            equal(0, head.body.length);
            List<String> cookies = new ArrayList<>(head.all("set-cookie"));
            Collections.sort(cookies);
            equal(Arrays.asList("a=1", "b=2"), cookies);
            equal(3, WebShell.http(direct, "GET", base + "/list", headers).body.length);
            equal(302, WebShell.http(direct, "GET", base + "/moved", headers).status);
            equal(Arrays.asList("HEAD / c=3 identity", "GET /list c=3 identity", "GET /moved c=3 identity"), seen);
            try {
                WebShell.http(direct, "GET", base + "/large", headers);
            } catch (IOException expected) {
                equal("Web manifest is too large", expected.getMessage());
                return;
            }
            throw new AssertionError("accepted a large manifest");
        } finally {
            server.stop(0);
        }
    }

    private static void lostPlainHttpIsDeniedNotLeftToTheWebView() throws Exception {
        String plain = "http://100.64.0.1:8444";
        String head = "HEAD " + plain + "/";
        String list = "GET " + plain + "/assets/manifest.json";

        // The VPN drops after admission, so the real transport cannot open either connection.
        WebShell.Opener dropped = url -> {
            throw new IOException("Transport not allowed");
        };
        World apk = new World(SYNC_MS);
        WebShell shell = new WebShell(apk, apk,
                (method, url, headers) -> WebShell.http(dropped, method, url, headers), SYNC_MS);
        denied(shell.intercept(plain, page(plain + "/")));
        denied(shell.intercept(plain, page(plain + "/?demo=1")));
        equal(null, shell.intercept(PROD, page(PROD + "/")));

        // Losing either answer is enough.
        for (String request : new String[] {head, list}) {
            World world = new World(SYNC_MS);
            world.serve(plain, PAGE, assets());
            world.replies.remove(request);
            denied(world.load(plain));
            equal(0, world.stored.size());
        }

        // So is running out of time.
        CountDownLatch never = new CountDownLatch(1);
        WebShell slow = new WebShell(apk, apk, (method, url, headers) -> {
            try {
                never.await();
            } catch (InterruptedException stopped) {
                throw new IOException(stopped);
            }
            throw new IOException("offline");
        }, SHORT_SYNC_MS);
        denied(slow.intercept(plain, page(plain + "/")));
        never.countDown();

        // A non-200 HEAD must still fail closed when the concurrent manifest transport failed.
        CountDownLatch manifestLost = new CountDownLatch(1);
        WebShell mixed = new WebShell(apk, apk, (method, url, headers) -> {
            if ("GET".equals(method)) {
                manifestLost.countDown();
                throw new IOException("VPN dropped during manifest fetch");
            }
            try {
                manifestLost.await(SYNC_MS, TimeUnit.MILLISECONDS);
                Thread.sleep(20);
            } catch (InterruptedException stopped) {
                Thread.currentThread().interrupt();
            }
            return reply(404, "");
        }, SYNC_MS);
        denied(mixed.intercept(plain, page(plain + "/")));

        // A server that answered, such as one without a manifest, still loads through WebView.
        World older = new World(SYNC_MS);
        older.serve(plain, PAGE, assets());
        older.replies.put(list, reply(404, ""));
        equal(null, older.load(plain));
        older.serve(plain, PAGE, assets());
        equal(PAGE, body(older.load(plain)));
    }

    private static void denied(WebShell.Served served) throws IOException {
        if (served == null) throw new AssertionError("left to the WebView network");
        equal(503, served.status);
        equal("Service Unavailable", served.reason);
        equal("no-store", served.headers.get("Cache-Control"));
        equal("", body(served));
    }

    private static Map<String, String> assets() {
        Map<String, String> assets = new TreeMap<>();
        assets.put(JS, JS_HASH);
        assets.put(CSS, CSS_HASH);
        assets.put(FONT, FONT_HASH);
        return assets;
    }

    private static String manifest(String index, Map<String, String> assets) {
        StringBuilder bundle = new StringBuilder("/ " + index + "\n");
        List<String> listed = new ArrayList<>();
        for (Map.Entry<String, String> asset : new TreeMap<>(assets).entrySet()) {
            bundle.append(asset.getKey()).append(' ').append(asset.getValue()).append('\n');
            listed.add('"' + asset.getKey() + "\":\"" + asset.getValue() + '"');
        }
        return "{\"schema_version\":1,\"index_sha256\":\"" + index + "\",\"assets\":{" + String.join(",", listed)
                + "},\"bundle_hash\":\"" + sha(bundle.toString()) + "\"}";
    }

    private static WebShell.Reply head(String indexSha256) {
        Map<String, List<String>> headers = new HashMap<>();
        headers.put(null, Collections.singletonList("HTTP/1.1 200 OK"));
        headers.put("ETag", Collections.singletonList(tag(indexSha256)));
        headers.put("Content-Security-Policy", Collections.singletonList(CSP));
        headers.put("Cache-Control", Collections.singletonList("private, no-cache"));
        headers.put("X-Content-Type-Options", Collections.singletonList("nosniff"));
        headers.put("X-Frame-Options", Collections.singletonList("DENY"));
        headers.put("Vary", Arrays.asList("Accept-Encoding", "Origin"));
        headers.put("set-cookie", Arrays.asList(SESSION, "second=1"));
        headers.put("Content-Length", Collections.singletonList("4000000"));
        headers.put("Content-Type", Collections.singletonList("text/html; charset=utf-8"));
        headers.put("Connection", Collections.singletonList("close"));
        return new WebShell.Reply(200, headers, new byte[0]);
    }

    private static WebShell.Reply reply(int status, String body) {
        return new WebShell.Reply(status, new HashMap<>(), body.getBytes(StandardCharsets.UTF_8));
    }

    private static WebShell.Request request(String method, String url) {
        return new WebShell.Request(method, url, false, null);
    }

    private static WebShell.Request page(String url) {
        return new WebShell.Request("GET", url, true, Collections.singletonMap("User-Agent", "Phone"));
    }

    private static String tag(String sha256) {
        return '"' + sha256.substring(0, 32) + '"';
    }

    private static String sha(String text) {
        return ApkUpdateVerifier.sha256Hex(text.getBytes(StandardCharsets.UTF_8));
    }

    private static String body(WebShell.Served served) throws IOException {
        notNull(served);
        return new String(served.body.readAllBytes(), StandardCharsets.UTF_8);
    }

    private static void notNull(Object actual) {
        if (actual == null) throw new AssertionError("expected a packed file");
    }

    private static void equal(Object expected, Object actual) {
        if (expected == null ? actual != null : !expected.equals(actual)) {
            throw new AssertionError("expected " + expected + ", got " + actual);
        }
    }
}
