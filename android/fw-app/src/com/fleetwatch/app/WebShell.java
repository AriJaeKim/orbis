package com.fleetwatch.app;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.zip.GZIPInputStream;

/**
 * Decides which dashboard files the app may load from its own package.
 *
 * <p>Each time the dashboard page loads, the app asks the saved server for {@code HEAD /} and
 * {@code /assets/manifest.json}. A packed file is used only when that server reports the same
 * content hash. In every other case {@link #intercept} returns null and WebView uses the network.
 * This class has no android.* dependencies, so desktop JVM tests run it directly.
 */
final class WebShell {
    static final String MANIFEST_PATH = "/assets/manifest.json";
    static final int CONNECT_TIMEOUT_MS = 2_000;
    static final int READ_TIMEOUT_MS = 2_500;
    /** The page load waits at most this long for both answers, then uses the network. */
    static final long SYNC_TIMEOUT_MS = 4_000;
    static final int MAX_MANIFEST_BYTES = 256 * 1024;
    static final int MAX_ASSETS = 2_000;

    private static final long SCHEMA_VERSION = 1;
    private static final String INDEX_FILE = "index.html";
    private static final String MANIFEST_FILE = "manifest.json";
    private static final String ASSETS_PREFIX = "/assets/";
    private static final int ETAG_HEX_LENGTH = 32;
    private static final String VERSIONED_CACHE = "private, max-age=31536000, immutable";
    // These describe the empty HEAD answer or its connection, or are applied elsewhere.
    private static final Set<String> NOT_REPLAYED = new HashSet<>(Arrays.asList(
            "set-cookie", "set-cookie2", "content-length", "content-encoding", "content-type",
            "transfer-encoding", "connection", "keep-alive", "date"));
    private static final Map<String, String> MIME_TYPES = mimeTypes();

    /** Files below assets/web-shell/ in the APK. */
    interface Files {
        InputStream open(String name) throws IOException;
    }

    interface Cookies {
        String get(String url);

        void set(String url, String cookie);
    }

    /** Opens a connection that may carry the session cookie. The Android one binds plain HTTP to the VPN. */
    interface Opener {
        HttpURLConnection open(String url) throws IOException;
    }

    interface Transport {
        Reply send(String method, String url, Map<String, String> headers) throws IOException;
    }

    static final class Reply {
        final int status;
        final Map<String, List<String>> headers;
        final byte[] body;

        Reply(int status, Map<String, List<String>> headers, byte[] body) {
            this.status = status;
            this.headers = headers;
            this.body = body;
        }

        List<String> all(String name) {
            for (Map.Entry<String, List<String>> header : headers.entrySet()) {
                if (name.equalsIgnoreCase(header.getKey())) return header.getValue();
            }
            return Collections.emptyList();
        }
    }

    static final class Request {
        final String method;
        final String url;
        final boolean mainFrame;
        final Map<String, String> headers;

        Request(String method, String url, boolean mainFrame, Map<String, String> headers) {
            this.method = method;
            this.url = url;
            this.mainFrame = mainFrame;
            this.headers = headers != null ? headers : Collections.emptyMap();
        }

        String header(String name) {
            for (Map.Entry<String, String> header : headers.entrySet()) {
                if (name.equalsIgnoreCase(header.getKey())) return header.getValue();
            }
            return null;
        }
    }

    static final class Served {
        final int status;
        final String reason;
        final String mimeType;
        /** Null for binary files. */
        final String charset;
        final Map<String, String> headers;
        final InputStream body;

        Served(String mimeType, Map<String, String> headers, InputStream body) {
            this(HttpURLConnection.HTTP_OK, "OK", mimeType, headers, body);
        }

        private Served(int status, String reason, String mimeType, Map<String, String> headers, InputStream body) {
            this.status = status;
            this.reason = reason;
            this.mimeType = mimeType;
            this.charset = isText(mimeType) ? "utf-8" : null;
            this.headers = headers;
            this.body = body;
        }

        /** An empty 503 that ends the request, unlike null, which hands it to WebView. */
        static Served denied() {
            return new Served(HttpURLConnection.HTTP_UNAVAILABLE, "Service Unavailable", "text/plain",
                    Collections.singletonMap("Cache-Control", "no-store"), new ByteArrayInputStream(new byte[0]));
        }
    }

    /** The transport failed or ran out of time before both answers arrived. */
    private static final class Unanswered extends Exception {
        private static final long serialVersionUID = 1L;
    }

    static final class Manifest {
        final String bundleHash;
        final String indexSha256;
        final Map<String, String> assets;

        private Manifest(String bundleHash, String indexSha256, Map<String, String> assets) {
            this.bundleHash = bundleHash;
            this.indexSha256 = indexSha256;
            this.assets = assets;
        }

        static Manifest parse(byte[] json) {
            Map<String, Object> root = new ApkUpdateVerifier.JsonParser(
                    new String(json, StandardCharsets.UTF_8)).parseObject();
            if (!Long.valueOf(SCHEMA_VERSION).equals(root.get("schema_version"))) {
                throw new SecurityException("Unsupported web manifest version");
            }
            String index = hex(root.get("index_sha256"), 64);
            Object listed = root.get("assets");
            if (!(listed instanceof Map) || ((Map<?, ?>) listed).size() > MAX_ASSETS) {
                throw new SecurityException("Invalid web manifest assets");
            }
            // Path order: the bundle hash covers the sorted list.
            Map<String, String> assets = new TreeMap<>();
            for (Map.Entry<?, ?> asset : ((Map<?, ?>) listed).entrySet()) {
                String path = String.valueOf(asset.getKey());
                if (!isAssetPath(path)) throw new SecurityException("Unsafe web manifest path");
                assets.put(path, hex(asset.getValue(), 16));
            }
            StringBuilder bundle = new StringBuilder("/ ").append(index).append('\n');
            for (Map.Entry<String, String> asset : assets.entrySet()) {
                bundle.append(asset.getKey()).append(' ').append(asset.getValue()).append('\n');
            }
            String actual = ApkUpdateVerifier.sha256Hex(bundle.toString().getBytes(StandardCharsets.UTF_8));
            if (!actual.equals(root.get("bundle_hash"))) {
                throw new SecurityException("Web manifest hash mismatch");
            }
            if (root.containsKey("api_version") && !Long.valueOf(1).equals(root.get("api_version"))) {
                throw new SecurityException("Unsupported dashboard API");
            }
            return new Manifest(actual, index, Collections.unmodifiableMap(assets));
        }

        private static String hex(Object value, int length) {
            if (!(value instanceof String) || !((String) value).matches("[0-9a-f]{" + length + "}")) {
                throw new SecurityException("Invalid web manifest hash");
            }
            return (String) value;
        }
    }

    /** What one server said about the page that is loading. Never changed after it is published. */
    private static final class Snapshot {
        final String server;
        final Manifest manifest;
        /** Headers of HEAD / when the packed page equals the served page, otherwise null. */
        final Map<String, String> pageHeaders;

        Snapshot(String server, Manifest manifest, Map<String, String> pageHeaders) {
            this.server = server;
            this.manifest = manifest;
            this.pageHeaders = pageHeaders;
        }
    }

    private final Files files;
    private final Cookies cookies;
    private final Transport transport;
    private final long syncTimeoutMs;
    private final Object lock = new Object();
    private Manifest packed;
    private boolean packedRead;
    private boolean disposed;
    private long navigation;
    private Snapshot snapshot;

    WebShell(Files files, Cookies cookies, Transport transport, long syncTimeoutMs) {
        this.files = files;
        this.cookies = cookies;
        this.transport = transport;
        this.syncTimeoutMs = syncTimeoutMs;
    }

    /** Retire this view before teardown. A late HEAD must not update the shared cookie jar. */
    void dispose() {
        synchronized (lock) {
            disposed = true;
            snapshot = null;
        }
    }

    /**
     * Runs on a WebView background thread. Null means WebView must use the network. A plain HTTP page
     * load that got no answer is denied instead, because WebView's own connection is not bound to the VPN.
     */
    Served intercept(String server, Request request) {
        if (!"GET".equals(request.method) || request.url == null) return null;
        int fragment = request.url.indexOf('#');
        String url = fragment < 0 ? request.url : request.url.substring(0, fragment);
        boolean saved = ApkUpdateVerifier.isSameOrigin(server, url);
        URI uri = saved ? URI.create(url) : null;
        String path = uri == null ? "" : uri.getRawPath().isEmpty() ? "/" : uri.getRawPath();
        if (request.mainFrame) {
            long id;
            synchronized (lock) {
                if (disposed) return null;
                id = ++navigation;
                snapshot = null;
            }
            if (!"/".equals(path) || request.header("Range") != null) return null;
            Snapshot synced;
            try {
                synced = sync(server, request, id);
            } catch (Unanswered lost) {
                return "http".equalsIgnoreCase(uri.getScheme()) ? Served.denied() : null;
            }
            return synced == null || synced.pageHeaders == null || uri.getRawQuery() != null
                    ? null : open(INDEX_FILE, "text/html", synced.pageHeaders);
        }
        if (!saved || !isAssetPath(path) || request.header("Range") != null) return null;
        return asset(server, path, uri.getRawQuery());
    }

    private Served asset(String server, String path, String query) {
        Snapshot active;
        Manifest local;
        synchronized (lock) {
            active = snapshot;
            local = packed;
        }
        if (active == null || local == null || !active.server.equals(server)) return null;
        String hash = local.assets.get(path);
        if (hash == null || !hash.equals(active.manifest.assets.get(path))) return null;
        if (query != null && !query.equals("v=" + hash)) return null;
        String mimeType = mimeType(path);
        if (mimeType == null) return null;
        Map<String, String> headers = new LinkedHashMap<>();
        headers.put("Cache-Control", query != null ? VERSIONED_CACHE : "no-cache");
        headers.put("X-Content-Type-Options", "nosniff");
        if (isText(mimeType)) headers.put("Vary", "Accept-Encoding");
        return open(path.substring(1), mimeType, headers);
    }

    private Served open(String name, String mimeType, Map<String, String> headers) {
        try {
            return new Served(mimeType, headers, files.open(name));
        } catch (IOException missing) {
            return null;
        }
    }

    private Snapshot sync(String server, Request request, long id) throws Unanswered {
        Manifest local = packedManifest();
        String entry = BubblePage.entryUrl(server);
        if (local == null || entry == null) return null;
        long deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(syncTimeoutMs);
        Map<String, String> headers = new LinkedHashMap<>();
        headers.put("Accept-Encoding", "identity");
        String agent = request.header("User-Agent");
        if (agent != null) headers.put("User-Agent", agent);
        // The manifest needs no sign-in, so only the page request carries the cookie.
        Map<String, String> pageHeaders = new LinkedHashMap<>(headers);
        String cookie = cookies.get(entry);
        if (cookie != null && !cookie.isEmpty()) pageHeaders.put("Cookie", cookie);
        // Tells a lost connection apart from an answer that cannot be used, such as a 404.
        AtomicBoolean lost = new AtomicBoolean();
        Transport watched = (method, url, sent) -> {
            try {
                return transport.send(method, url, sent);
            } catch (IOException | RuntimeException failed) {
                lost.set(true);
                throw failed;
            }
        };
        FutureTask<Reply> page = start(() -> watched.send("HEAD", entry, pageHeaders));
        FutureTask<Manifest> listed = start(() -> {
            Reply reply = watched.send("GET", URI.create(entry).resolve(MANIFEST_PATH).toString(), headers);
            if (reply.status != HttpURLConnection.HTTP_OK) throw new IOException("No web manifest");
            // Parsing here keeps even a stack overflow from hostile JSON inside this task.
            return Manifest.parse(reply.body);
        });
        try {
            Reply head = page.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS);
            if (head.status != HttpURLConnection.HTTP_OK) {
                if (lost.get()) throw new Unanswered();
                return null;
            }
            Manifest served = listed.get(deadline - System.nanoTime(), TimeUnit.NANOSECONDS);
            // A server upgraded between the two answers would mix old assets into a new page.
            String tag = '"' + served.indexSha256.substring(0, ETAG_HEX_LENGTH) + '"';
            if (!head.all("ETag").equals(Collections.singletonList(tag))) return null;
            Snapshot fresh = new Snapshot(server, served, replayable(head, served, local));
            synchronized (lock) {
                // A newer navigation, perhaps to another server, owns the state now.
                if (disposed || id != navigation) return null;
                // The page and its first /v1 requests need the session cookie.
                for (String value : head.all("Set-Cookie")) cookies.set(entry, value);
                snapshot = fresh;
            }
            return fresh;
        } catch (InterruptedException stopped) {
            Thread.currentThread().interrupt();
            throw new Unanswered();
        } catch (TimeoutException slow) {
            throw new Unanswered();
        } catch (ExecutionException | RuntimeException unavailable) {
            if (lost.get()) throw new Unanswered();
            return null;
        } finally {
            page.cancel(true);
            listed.cancel(true);
        }
    }

    private static Map<String, String> replayable(Reply head, Manifest served, Manifest local) {
        if (!local.indexSha256.equals(served.indexSha256)
                || head.all("Content-Security-Policy").isEmpty()) return null;
        Map<String, String> headers = new LinkedHashMap<>();
        for (Map.Entry<String, List<String>> header : head.headers.entrySet()) {
            String name = header.getKey();
            if (name != null && !NOT_REPLAYED.contains(name.toLowerCase(Locale.ROOT))) {
                headers.put(name, String.join(", ", header.getValue()));
            }
        }
        return headers;
    }

    private Manifest packedManifest() {
        synchronized (lock) {
            if (!packedRead) {
                packedRead = true;
                try (InputStream in = files.open(MANIFEST_FILE)) {
                    packed = Manifest.parse(readBounded(in));
                } catch (IOException | SecurityException unusable) {
                    packed = null;
                }
            }
            return packed;
        }
    }

    private static <T> FutureTask<T> start(Callable<T> call) {
        FutureTask<T> task = new FutureTask<>(call);
        Thread thread = new Thread(task, "web-shell-sync");
        thread.setDaemon(true);
        thread.start();
        return task;
    }

    /** One request without redirects or caches. A redirect is a status other than 200. */
    static Reply http(Opener opener, String method, String url, Map<String, String> headers) throws IOException {
        return http(opener, method, url, headers, MAX_MANIFEST_BYTES);
    }

    static Reply http(Opener opener, String method, String url, Map<String, String> headers, int limit)
            throws IOException {
        HttpURLConnection connection = opener.open(url);
        try {
            connection.setRequestMethod(method);
            connection.setInstanceFollowRedirects(false);
            connection.setUseCaches(false);
            connection.setConnectTimeout(CONNECT_TIMEOUT_MS);
            connection.setReadTimeout(READ_TIMEOUT_MS);
            for (Map.Entry<String, String> header : headers.entrySet()) {
                connection.setRequestProperty(header.getKey(), header.getValue());
            }
            int status = connection.getResponseCode();
            byte[] body = new byte[0];
            if ("GET".equals(method) && status == HttpURLConnection.HTTP_OK) {
                try (InputStream raw = connection.getInputStream();
                     InputStream in = "gzip".equalsIgnoreCase(connection.getContentEncoding())
                             ? new GZIPInputStream(raw) : raw) {
                    body = readBounded(in, limit);
                }
            }
            return new Reply(status, new HashMap<>(connection.getHeaderFields()), body);
        } finally {
            connection.disconnect();
        }
    }

    private static byte[] readBounded(InputStream in) throws IOException {
        return readBounded(in, MAX_MANIFEST_BYTES);
    }

    static byte[] readBounded(InputStream in, int limit) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buffer = new byte[8192];
        for (int count = in.read(buffer); count >= 0; count = in.read(buffer)) {
            if (out.size() + count > limit) {
                throw new IOException(limit == MAX_MANIFEST_BYTES
                        ? "Web manifest is too large" : "Web shell file is too large");
            }
            out.write(buffer, 0, count);
        }
        return out.toByteArray();
    }

    static String mimeType(String path) {
        return MIME_TYPES.get(path.substring(path.lastIndexOf('.') + 1));
    }

    private static boolean isAssetPath(String path) {
        if (!path.startsWith(ASSETS_PREFIX) || path.equals(MANIFEST_PATH)) return false;
        for (String segment : path.substring(ASSETS_PREFIX.length()).split("/", -1)) {
            if (!segment.matches("[A-Za-z0-9._-]+") || segment.equals(".") || segment.equals("..")) return false;
        }
        return true;
    }

    private static boolean isText(String mimeType) {
        return mimeType.startsWith("text/") || mimeType.equals("application/javascript")
                || mimeType.equals("application/json") || mimeType.equals("image/svg+xml");
    }

    /** The types the daemon sends, without the charset. */
    private static Map<String, String> mimeTypes() {
        Map<String, String> types = new HashMap<>();
        types.put("js", "application/javascript");
        types.put("css", "text/css");
        types.put("json", "application/json");
        types.put("svg", "image/svg+xml");
        types.put("png", "image/png");
        types.put("woff2", "font/woff2");
        types.put("ico", "image/x-icon");
        return types;
    }
}
