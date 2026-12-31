package com.fleetwatch.app;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.FileTime;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** Worker-thread only. The isolated WebView process is the sole writer. */
final class WebShellDiskCache {
    static final int MAX_BYTES = 16 * 1024 * 1024;
    static final int MAX_FILE_BYTES = 8 * 1024 * 1024;
    private static final int MAX_INVENTORY_BYTES = 512 * 1024;
    private static final String ACTIVE = "active.json";
    private static final String INVENTORY = "inventory";
    private static final String CSP = "Content-Security-Policy";
    private static final Object WRITER = new Object();
    // These public, static routes are outside the v1 daemon manifest. Never cache arbitrary URLs.
    private static final List<String> EXTRAS = Arrays.asList("/auth_gate.js", "/app/manifest.webmanifest",
            "/vendor/three/three.module.min.js", "/vendor/three/OrbitControls.js");
    private final Path root;
    private final Path directory;
    private final String origin;
    private final WebShell.Files apk;
    private final WebShell.Transport transport;

    WebShellDiskCache(File cacheDir, String server, WebShell.Files apk, WebShell.Transport transport) {
        String entry = BubblePage.entryUrl(server);
        require(entry != null);
        URI uri = URI.create(entry);
        String scheme = uri.getScheme().toLowerCase(Locale.ROOT);
        int port = uri.getPort() < 0 ? ("https".equals(scheme) ? 443 : 80) : uri.getPort();
        origin = scheme + "://" + uri.getHost().toLowerCase(Locale.ROOT) + ":" + port;
        root = cacheDir.toPath().resolve("web-shell-cache");
        directory = root.resolve(sha(utf8(origin)));
        this.apk = apk;
        this.transport = transport;
    }

    /** Retain only verified overlay bytes. An open page survives LRU eviction or a later swap.
     * Unchanged APK files stream from the immutable package instead of filling the Java heap. */
    final class Page {
        final WebShell.Manifest manifest;
        final Map<String, String> headers = new LinkedHashMap<>();
        private final Map<String, byte[]> overlay = new HashMap<>();

        Page(WebShell.Manifest manifest) {
            this.manifest = manifest;
        }

        WebShell.Served serve(WebShell.Request request) throws IOException {
            require("GET".equals(request.method) && request.header("Range") == null);
            String url = request.url;
            if (request.mainFrame) {
                require(BubblePage.isDocument(origin, url));
                return new WebShell.Served("text/html", headers, new ByteArrayInputStream(overlay.get("/")));
            }
            require(ApkUpdateVerifier.isSameOrigin(origin, url));
            URI uri = URI.create(url);
            String path = uri.getRawPath();
            String version = manifest.assets.get(path);
            require(version != null || (EXTRAS.contains(path) && overlay.containsKey(path)));
            String query = uri.getRawQuery();
            require(query == null || (version != null && query.equals("v=" + version)));
            String mime = path.endsWith(".webmanifest") ? "application/manifest+json" : WebShell.mimeType(path);
            require(mime != null);
            byte[] bytes = overlay.get(path);
            InputStream stream = bytes == null ? apk.open(path.substring(1)) : new ByteArrayInputStream(bytes);
            return new WebShell.Served(mime, Collections.singletonMap("X-Content-Type-Options", "nosniff"), stream);
        }
    }

    static boolean isStatic(String url) {
        String path = URI.create(url).getRawPath();
        return path.startsWith("/assets/") || EXTRAS.contains(path);
    }

    /** A HELLO pins a particular generation. Without HELLO revalidate before reusing a generation.
     * No HEAD, conditional GET, or index ETag can bless a different asset list. */
    Page open(String bundleHash, int apiVersion) throws IOException {
        require(apiVersion == 1 && (bundleHash == null || bundleHash.matches("[a-f0-9]{64}")));
        synchronized (WRITER) {
            Files.createDirectories(directory);
            Path pointer = directory.resolve(ACTIVE);
            Page previous = null;
            Path current = null;
            if (Files.exists(pointer)) {
                try {
                    Map<String, Object> active = new ApkUpdateVerifier.JsonParser(
                            new String(read(pointer, 512), StandardCharsets.UTF_8)).parseFlatObject();
                    String id = String.valueOf(active.get("generation"));
                    require(id.matches("[a-f0-9]{32}"));
                    current = directory.resolve("gen-" + id);
                    previous = restore(current, String.valueOf(active.get("sha256")));
                } catch (IOException | RuntimeException corrupt) {
                    Files.deleteIfExists(pointer);
                    current = null;
                }
            }
            // Also recover a process killed before/after the pointer rename.
            for (Path child : children(directory)) {
                if (!child.equals(current) && !child.equals(pointer)) remove(child);
            }
            byte[] json = null;
            WebShell.Manifest manifest = null;
            if (previous == null || !previous.manifest.bundleHash.equals(bundleHash)) {
                // WebShell.http bounds connect/read time. Never mask HTTP, TLS or validation errors.
                try {
                    json = get(WebShell.MANIFEST_PATH, WebShell.MAX_MANIFEST_BYTES).body;
                } catch (java.net.UnknownHostException | java.net.SocketTimeoutException
                        | java.net.SocketException offline) {
                    if (previous == null || bundleHash != null) throw offline;
                }
                if (json != null) {
                    manifest = parse(json);
                    require(bundleHash == null || manifest.bundleHash.equals(bundleHash));
                }
            }
            if (previous != null && (manifest == null || previous.manifest.bundleHash.equals(manifest.bundleHash))) {
                Files.setLastModifiedTime(pointer, FileTime.fromMillis(System.currentTimeMillis()));
                return previous;
            }
            String id = UUID.randomUUID().toString().replace("-", "");
            Path stage = Files.createDirectory(directory.resolve("stage-" + id));
            Path generation = directory.resolve("gen-" + id);
            Path next = directory.resolve("active.tmp");
            boolean committed = false;
            try {
                Budget budget = new Budget();
                String digest = stage(stage, budget, previous, json, manifest);
                Page verified = restore(stage, digest);
                budget.write(next, utf8("{\"generation\":\"" + id + "\",\"sha256\":\"" + digest + "\"}"));
                Files.move(stage, generation, StandardCopyOption.ATOMIC_MOVE);
                Files.move(next, pointer, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
                committed = true;
                if (current != null) remove(current);
                return verified;
            } finally {
                if (!committed) {
                    remove(stage);
                    remove(generation);
                    Files.deleteIfExists(next);
                }
            }
        }
    }

    private WebShell.Reply get(String path, int limit) throws IOException {
        WebShell.Reply reply = transport.send("GET", origin + path,
                Collections.singletonMap("Accept-Encoding", "gzip"));
        if (reply.status != 200 || reply.body.length > limit) throw new IOException("Dashboard unavailable");
        return reply;
    }

    private String stage(Path dir, Budget budget, Page previous, byte[] json,
                         WebShell.Manifest manifest) throws IOException {
        WebShell.Reply page = get("/", MAX_FILE_BYTES);
        require(sha(page.body).equals(manifest.indexSha256));
        ByteArrayOutputStream buffer = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(buffer)) {
            out.writeUTF(origin);
            out.writeInt(json.length);
            out.write(json);
            for (String name : PAGE_HEADERS) out.writeUTF(String.join(", ", page.all(name)));
            budget.write(dir.resolve(manifest.indexSha256), page.body);
            Map<String, String> packaged = packagedVersions();
            for (String path : resources(manifest, page.body)) {
                String version = manifest.assets.get(path);
                boolean packed = version != null && version.equals(packaged.get(path));
                byte[] bytes;
                if (packed) {
                    bytes = packagedBytes(path);
                } else if (previous != null && version != null && version.equals(previous.manifest.assets.get(path))
                        && previous.overlay.containsKey(path)) {
                    bytes = previous.overlay.get(path);
                } else {
                    bytes = get(path, MAX_FILE_BYTES).body;
                }
                if (version != null) require(version.equals(assetVersion(bytes)));
                String digest = sha(bytes);
                out.writeBoolean(packed);
                out.writeUTF(digest);
                if (!packed && !Files.exists(dir.resolve(digest))) budget.write(dir.resolve(digest), bytes);
            }
        }
        byte[] inventory = buffer.toByteArray();
        require(inventory.length <= MAX_INVENTORY_BYTES);
        budget.write(dir.resolve(INVENTORY), inventory);
        return sha(inventory);
    }

    // Only persist response policy. Session cookies belong to the isolated CookieManager.
    private static final List<String> PAGE_HEADERS = Arrays.asList(CSP, "X-Frame-Options",
            "X-Content-Type-Options", "Referrer-Policy", "Permissions-Policy", "Cache-Control");

    private Page restore(Path dir, String expected) throws IOException {
        byte[] inventory = read(dir.resolve(INVENTORY), MAX_INVENTORY_BYTES);
        require(sha(inventory).equals(expected));
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(inventory))) {
            require(origin.equals(in.readUTF()));
            int size = in.readInt();
            require(size > 0 && size <= WebShell.MAX_MANIFEST_BYTES);
            byte[] json = new byte[size];
            in.readFully(json);
            Page page = new Page(parse(json));
            for (String name : PAGE_HEADERS) {
                String value = in.readUTF();
                if (!value.trim().isEmpty()) page.headers.put(name, value);
            }
            require(page.headers.containsKey(CSP));
            byte[] index = read(dir.resolve(page.manifest.indexSha256), MAX_FILE_BYTES);
            require(sha(index).equals(page.manifest.indexSha256));
            page.overlay.put("/", index);
            int retained = index.length;
            for (String path : resources(page.manifest, index)) {
                boolean packed = in.readBoolean();
                String digest = in.readUTF();
                require(digest.matches("[a-f0-9]{64}"));
                byte[] bytes = packed ? packagedBytes(path) : read(dir.resolve(digest), MAX_FILE_BYTES);
                require(sha(bytes).equals(digest));
                if (!packed) {
                    retained += bytes.length;
                    require(retained <= MAX_BYTES);
                    page.overlay.put(path, bytes);
                }
            }
            require(in.read() == -1);
            return page;
        }
    }

    // Match the local script/link URLs emitted by web_shell.py and asset_versions.rs.
    private static final Pattern LOCAL_ASSET = Pattern.compile(
            "<(?:script|link)\\b[^>]*?\\s(?:src|href)=[\"'](?:\\./|/)?(assets/[^\"'?]+)(?:\\?([^\"']*))?[\"']");

    private static List<String> resources(WebShell.Manifest manifest, byte[] index) {
        List<String> paths = new ArrayList<>(manifest.assets.keySet());
        String html = new String(index, StandardCharsets.UTF_8);
        Matcher match = LOCAL_ASSET.matcher(html);
        while (match.find()) {
            String version = manifest.assets.get("/" + match.group(1));
            require(version != null && (match.group(2) == null || match.group(2).equals("v=" + version)));
        }
        for (String extra : EXTRAS) if (html.contains(extra)) paths.add(extra);
        return paths;
    }

    private Map<String, String> packagedVersions() {
        try (InputStream in = apk.open("manifest.json")) {
            return parse(WebShell.readBounded(in, WebShell.MAX_MANIFEST_BYTES)).assets;
        } catch (IOException | SecurityException absent) {
            return Collections.emptyMap();
        }
    }

    private byte[] packagedBytes(String path) throws IOException {
        try (InputStream in = apk.open(path.substring(1))) {
            return WebShell.readBounded(in, MAX_FILE_BYTES);
        }
    }

    private static WebShell.Manifest parse(byte[] bytes) {
        try {
            WebShell.Manifest manifest = WebShell.Manifest.parse(bytes);
            require(!manifest.assets.isEmpty());
            for (String path : manifest.assets.keySet()) require(WebShell.mimeType(path) != null);
            return manifest;
        } catch (StackOverflowError nested) {
            throw new SecurityException("Web manifest too deep");
        }
    }

    /** LRU eviction is by complete origin. Reserve space before each write, including metadata,
     * the active set and the staging set. Never evict our rollback generation to fit an update. */
    private final class Budget {
        final List<Path> victims = new ArrayList<>();
        long used;

        Budget() throws IOException {
            for (Path child : children(root)) {
                used += size(child);
                if (!child.equals(directory)) victims.add(child);
            }
            victims.sort(Comparator.comparingLong(path -> path.resolve(ACTIVE).toFile().lastModified()));
        }

        void write(Path file, byte[] bytes) throws IOException {
            while (used + bytes.length > MAX_BYTES) {
                if (victims.isEmpty()) throw new IOException("Dashboard cache full");
                Path oldest = victims.remove(0);
                long freed = size(oldest);
                remove(oldest);
                used -= freed;
            }
            Files.write(file, bytes, StandardOpenOption.CREATE_NEW, StandardOpenOption.SYNC);
            used += bytes.length;
        }
    }

    private static List<Path> children(Path dir) throws IOException {
        List<Path> paths = new ArrayList<>();
        if (Files.isDirectory(dir, LinkOption.NOFOLLOW_LINKS)) {
            try (java.nio.file.DirectoryStream<Path> entries = Files.newDirectoryStream(dir)) {
                for (Path entry : entries) paths.add(entry);
            }
        }
        return paths;
    }

    private static void remove(Path path) throws IOException {
        for (Path child : children(path)) remove(child);
        Files.deleteIfExists(path);
    }

    private static long size(Path path) throws IOException {
        if (Files.isRegularFile(path, LinkOption.NOFOLLOW_LINKS)) return Files.size(path);
        long total = 0;
        for (Path child : children(path)) total += size(child);
        return total;
    }

    private static byte[] read(Path path, int limit) throws IOException {
        try (InputStream in = Files.newInputStream(path)) {
            return WebShell.readBounded(in, limit);
        }
    }

    private static void require(boolean valid) {
        if (!valid) throw new SecurityException("Invalid dashboard generation or origin");
    }

    private static byte[] utf8(String text) {
        return text.getBytes(StandardCharsets.UTF_8);
    }

    private static String sha(byte[] bytes) {
        return ApkUpdateVerifier.sha256Hex(bytes);
    }

    // Port of web_shell.py's BLAKE3 version calculation for v1's 16-hex asset IDs.
    // Android's standard MessageDigest does not supply BLAKE3. Only the first 8 bytes
    // are used on the wire. Full SHA-256 hashes protect the stored inventory and files.
    private static final int[] IV = {0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
            0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19};
    private static final int[] PERMUTATION = {2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8};
    private static final int CHUNK_BYTES = 1024;
    private static final int BLOCK_BYTES = 64;
    private static final int START = 1, END = 2, PARENT = 4, ROOT = 8;

    static String assetVersion(byte[] bytes) {
        int[] hash = subtree(bytes, 0, bytes.length, ROOT);
        return String.format(Locale.ROOT, "%08x%08x", Integer.reverseBytes(hash[0]), Integer.reverseBytes(hash[1]));
    }

    private static int[] subtree(byte[] data, int offset, int length, int root) {
        if (length > CHUNK_BYTES) {
            int left = Integer.highestOneBit(length - 1);
            int[] words = Arrays.copyOf(subtree(data, offset, left, 0), 16);
            System.arraycopy(subtree(data, offset + left, length - left, 0), 0, words, 8, 8);
            return compress(IV, words, 0, BLOCK_BYTES, PARENT | root);
        }
        int[] cv = IV;
        int last = Math.max(0, length - 1) / BLOCK_BYTES;
        for (int i = 0; i <= last; i++) {
            int count = Math.min(BLOCK_BYTES, length - i * BLOCK_BYTES);
            int[] words = new int[16];
            for (int j = 0; j < count; j++) {
                words[j / 4] |= (data[offset + i * BLOCK_BYTES + j] & 255) << ((j % 4) * 8);
            }
            int flags = (i == 0 ? START : 0) | (i == last ? END | root : 0);
            cv = compress(cv, words, offset / CHUNK_BYTES, count, flags);
        }
        return cv;
    }

    private static int[] compress(int[] cv, int[] words, int counter, int length, int flags) {
        int[] v = Arrays.copyOf(cv, 16);
        System.arraycopy(IV, 0, v, 8, 4);
        v[12] = counter;
        v[14] = length;
        v[15] = flags;
        int[] scratch = new int[16];
        for (int round = 0; round < 7; round++) {
            for (int i = 0; i < 8; i++) {
                int a = i % 4;
                int diagonal = i / 4;
                int b = 4 + (a + diagonal) % 4;
                int c = 8 + (a + 2 * diagonal) % 4;
                int d = 12 + (a + 3 * diagonal) % 4;
                v[a] += v[b] + words[2 * i];
                v[d] = Integer.rotateRight(v[d] ^ v[a], 16);
                v[c] += v[d];
                v[b] = Integer.rotateRight(v[b] ^ v[c], 12);
                v[a] += v[b] + words[2 * i + 1];
                v[d] = Integer.rotateRight(v[d] ^ v[a], 8);
                v[c] += v[d];
                v[b] = Integer.rotateRight(v[b] ^ v[c], 7);
            }
            for (int i = 0; i < 16; i++) scratch[i] = words[PERMUTATION[i]];
            int[] swap = words;
            words = scratch;
            scratch = swap;
        }
        for (int i = 0; i < 8; i++) v[i] ^= v[i + 8];
        return Arrays.copyOf(v, 8);
    }
}
