package com.fleetwatch.app;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.URI;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayList;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Pure-Java URL/redirect validation and manifest SHA-256 verification for APK updates.
 * Zero android.* dependencies so every guardrail runs directly under desktop JVM tests.
 */
public final class ApkUpdateVerifier {
    // Only the release page and asset paths linked by the dashboard may leave the WebView.
    static boolean isReleaseLink(String url) {
        return url != null && url.matches("https://github\\.com/AriJaeKim/orbis/releases"
                + "(?:/[A-Za-z0-9_-][A-Za-z0-9._-]*){0,4}/?");
    }

    static final int MAX_BASE_URL_LENGTH = 256;
    static final int MAX_DOWNLOAD_URL_LENGTH = 1024;
    static final long MAX_MANIFEST_BYTES = 64L * 1024L;
    static final long MAX_APK_BYTES = 64L * 1024L * 1024L;
    private static final int TAILSCALE_CGNAT_FIRST_OCTET = 100;
    private static final int TAILSCALE_CGNAT_SECOND_OCTET_MIN = 64;
    private static final int TAILSCALE_CGNAT_SECOND_OCTET_MAX = 127;
    private static final int TAILSCALE_CGNAT_PREFIX_LENGTH = 10;
    private static final int IPV4_BYTE_LENGTH = 4;
    private static final int IPV4_MAX_PREFIX_LENGTH = 32;

    private ApkUpdateVerifier() {
    }

    public static final class Manifest {
        public final String sha256;
        public final String apkPathOrUrl;
        public final long bytes;

        public Manifest(String sha256, String apkPathOrUrl, long bytes) {
            this.sha256 = sha256;
            this.apkPathOrUrl = apkPathOrUrl;
            this.bytes = bytes;
        }
    }

    public static boolean isValidHttpsUrl(String raw) {
        return parseHttpsUri(raw, MAX_BASE_URL_LENGTH, false) != null;
    }

    /**
     * Accepts {@code https://} URLs for any valid host, or {@code http://}
     * specifically for Tailscale CGNAT IPv4 ({@code 100.64.0.0/10}) hosts
     * (WireGuard-encrypted tailnet where TLS certs only cover MagicDNS).
     */
    public static boolean isValidServerUrl(String raw) {
        return parseAllowedUri(raw, MAX_BASE_URL_LENGTH, false) != null;
    }

    /** Returns true if {@code host} is a numeric Tailscale CGNAT IPv4 address in {@code 100.64.0.0/10}. */
    public static boolean isTailscaleCgnatIpv4(String host) {
        if (host == null || host.isEmpty()) {
            return false;
        }
        String[] parts = host.split("\\.", -1);
        if (parts.length != 4) {
            return false;
        }
        int[] octets = new int[4];
        for (int i = 0; i < 4; i++) {
            String p = parts[i];
            if (p.isEmpty() || p.length() > 3 || (p.length() > 1 && p.charAt(0) == '0')) {
                return false;
            }
            int val = 0;
            for (int j = 0; j < p.length(); j++) {
                char c = p.charAt(j);
                if (c < '0' || c > '9') {
                    return false;
                }
                val = val * 10 + (c - '0');
            }
            if (val > 255) {
                return false;
            }
            octets[i] = val;
        }
        return octets[0] == TAILSCALE_CGNAT_FIRST_OCTET
                && octets[1] >= TAILSCALE_CGNAT_SECOND_OCTET_MIN
                && octets[1] <= TAILSCALE_CGNAT_SECOND_OCTET_MAX;
    }

    /** Returns true if {@code raw} is a 4-byte IPv4 address in {@code 100.64.0.0/10}. */
    public static boolean isTailscaleCgnatIpv4Bytes(byte[] raw) {
        if (raw == null || raw.length != IPV4_BYTE_LENGTH) {
            return false;
        }
        int first = raw[0] & 0xFF;
        int second = raw[1] & 0xFF;
        return first == TAILSCALE_CGNAT_FIRST_OCTET
                && second >= TAILSCALE_CGNAT_SECOND_OCTET_MIN
                && second <= TAILSCALE_CGNAT_SECOND_OCTET_MAX;
    }

    /** Returns true if {@code destinationBytes/prefixLength} is an IPv4 route inside {@code 100.64.0.0/10}. */
    public static boolean isTailscaleCgnatRoute(byte[] destinationBytes, int prefixLength) {
        return prefixLength >= TAILSCALE_CGNAT_PREFIX_LENGTH
                && prefixLength <= IPV4_MAX_PREFIX_LENGTH
                && isTailscaleCgnatIpv4Bytes(destinationBytes);
    }

    public static boolean isValidDownloadUrl(String raw) {
        return parseHttpsUri(raw, MAX_DOWNLOAD_URL_LENGTH, true) != null;
    }

    public static boolean isAllowedHttpsUrl(String raw, Collection<String> allowedHosts) {
        if (allowedHosts == null || allowedHosts.isEmpty()) {
            return false;
        }
        URI uri = parseHttpsUri(raw, MAX_DOWNLOAD_URL_LENGTH, true);
        if (uri == null) {
            return false;
        }
        String host = uri.getHost().toLowerCase(Locale.ROOT);
        for (String allowed : allowedHosts) {
            if (allowed != null && host.equals(allowed.trim().toLowerCase(Locale.ROOT))) {
                return true;
            }
        }
        return false;
    }

    public static boolean isSameOrigin(String expectedOriginUrl, String candidateUrl) {
        URI expected = parseAllowedUri(expectedOriginUrl, MAX_DOWNLOAD_URL_LENGTH, true);
        URI candidate = parseAllowedUri(candidateUrl, MAX_DOWNLOAD_URL_LENGTH, true);
        if (expected == null || candidate == null) {
            return false;
        }
        return expected.getScheme().equalsIgnoreCase(candidate.getScheme())
                && expected.getHost().equalsIgnoreCase(candidate.getHost())
                && effectivePort(expected) == effectivePort(candidate);
    }

    public static URI resolveAndValidateUrl(String trustedOriginUrl, String currentUrl, String target) {
        URI origin = parseAllowedUri(trustedOriginUrl, MAX_DOWNLOAD_URL_LENGTH, true);
        if (origin == null) {
            throw new SecurityException("Untrusted or invalid origin URL");
        }
        URI current = parseAllowedUri(currentUrl, MAX_DOWNLOAD_URL_LENGTH, true);
        if (current == null || !isSameOrigin(origin.toString(), current.toString())) {
            throw new SecurityException("Current URL does not match trusted origin");
        }
        if (target == null) {
            throw new SecurityException("Missing target URL");
        }
        String trimmed = target.trim();
        if (trimmed.isEmpty() || trimmed.length() > MAX_DOWNLOAD_URL_LENGTH || hasUnsafeChars(trimmed)) {
            throw new SecurityException("Malformed target URL");
        }
        URI resolved;
        try {
            resolved = current.resolve(trimmed);
        } catch (IllegalArgumentException e) {
            throw new SecurityException("Invalid target URL: " + e.getMessage());
        }
        URI validated = parseAllowedUri(resolved.toString(), MAX_DOWNLOAD_URL_LENGTH, true);
        if (validated == null) {
            throw new SecurityException("Rejected non-HTTPS or unsafe URL");
        }
        if (!origin.getScheme().equalsIgnoreCase(validated.getScheme())
                || !origin.getHost().equalsIgnoreCase(validated.getHost())
                || effectivePort(origin) != effectivePort(validated)) {
            throw new SecurityException("Rejected cross-origin or untrusted host URL");
        }
        return validated;
    }

    public static URI validateRedirect(
            String trustedOriginUrl, String currentUrl, int statusCode, String location) {
        if (statusCode != 301 && statusCode != 302 && statusCode != 303
                && statusCode != 307 && statusCode != 308) {
            throw new SecurityException("Unsupported HTTP redirect status: " + statusCode);
        }
        if (location == null || location.trim().isEmpty()) {
            throw new SecurityException("HTTP redirect missing Location header");
        }
        return resolveAndValidateUrl(trustedOriginUrl, currentUrl, location);
    }

    public static String normalizeSha256(String raw) {
        if (raw == null) {
            throw new SecurityException("Missing APK SHA-256 digest");
        }
        String trimmed = raw.trim().toLowerCase(Locale.ROOT);
        if (trimmed.length() != 64) {
            throw new SecurityException("Invalid APK SHA-256 digest length");
        }
        for (int i = 0; i < 64; i++) {
            char c = trimmed.charAt(i);
            if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) {
                throw new SecurityException("Invalid APK SHA-256 digest hex character");
            }
        }
        return trimmed;
    }

    public static Manifest parseManifest(String json) {
        if (json == null || json.trim().isEmpty()) {
            throw new SecurityException("Empty APK manifest");
        }
        Map<String, Object> root = new JsonParser(json).parseObject();
        Object shaRaw = root.get("sha256");
        if (!(shaRaw instanceof String)) {
            throw new SecurityException("Manifest missing sha256 string");
        }
        String sha256 = normalizeSha256((String) shaRaw);

        String apkPathOrUrl = null;
        Object apkRaw = root.containsKey("url") ? root.get("url") : root.get("apk");
        if (apkRaw != null) {
            if (!(apkRaw instanceof String) || ((String) apkRaw).trim().isEmpty()) {
                throw new SecurityException("Manifest apk/url field must be a non-empty string");
            }
            apkPathOrUrl = ((String) apkRaw).trim();
        }

        long expectedBytes = -1L;
        Object bytesRaw = root.get("bytes");
        if (bytesRaw != null) {
            if (!(bytesRaw instanceof Long)) {
                throw new SecurityException("Manifest bytes field must be an integer");
            }
            expectedBytes = (Long) bytesRaw;
            if (expectedBytes <= 0L || expectedBytes > MAX_APK_BYTES) {
                throw new SecurityException("Manifest bytes out of range");
            }
        }
        return new Manifest(sha256, apkPathOrUrl, expectedBytes);
    }

    public static String copyAndVerifySha256(
            InputStream in,
            OutputStream out,
            String expectedSha256,
            long expectedBytes,
            long maxBytes) throws IOException {
        String normalizedExpected = normalizeSha256(expectedSha256);
        byte[] expectedDigest = hexToBytes(normalizedExpected);
        if (in == null || out == null) {
            throw new IllegalArgumentException("Input and output streams must be non-null");
        }
        if (maxBytes <= 0L) {
            throw new IllegalArgumentException("maxBytes must be positive");
        }
        MessageDigest md;
        try {
            md = MessageDigest.getInstance("SHA-256");
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException("SHA-256 unavailable", e);
        }
        byte[] buf = new byte[16384];
        long total = 0L;
        int n;
        while ((n = in.read(buf)) != -1) {
            if (n == 0) {
                continue;
            }
            total += n;
            if (total > maxBytes) {
                throw new SecurityException("APK exceeds maximum allowed size");
            }
            md.update(buf, 0, n);
            out.write(buf, 0, n);
        }
        out.flush();
        if (total <= 0L) {
            throw new SecurityException("Downloaded APK is empty");
        }
        if (expectedBytes > 0L && total != expectedBytes) {
            throw new SecurityException("APK byte size mismatch");
        }
        byte[] actualDigest = md.digest();
        if (!MessageDigest.isEqual(actualDigest, expectedDigest)) {
            throw new SecurityException("APK SHA-256 checksum mismatch");
        }
        return bytesToHex(actualDigest);
    }

    public static String sha256Hex(byte[] data) {
        if (data == null) {
            throw new IllegalArgumentException("data must be non-null");
        }
        try {
            return bytesToHex(MessageDigest.getInstance("SHA-256").digest(data));
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException("SHA-256 unavailable", e);
        }
    }

    private static URI parseHttpsUri(String raw, int maxLen, boolean allowQuery) {
        URI uri = parseAllowedUri(raw, maxLen, allowQuery);
        if (uri == null || !"https".equalsIgnoreCase(uri.getScheme())) {
            return null;
        }
        return uri;
    }

    private static URI parseAllowedUri(String raw, int maxLen, boolean allowQuery) {
        if (raw == null) {
            return null;
        }
        String trimmed = raw.trim();
        if (trimmed.isEmpty() || trimmed.length() > maxLen || hasUnsafeChars(trimmed)) {
            return null;
        }
        URI uri;
        try {
            uri = URI.create(trimmed);
        } catch (IllegalArgumentException e) {
            return null;
        }
        String scheme = uri.getScheme();
        boolean isHttps = "https".equalsIgnoreCase(scheme);
        boolean isHttp = "http".equalsIgnoreCase(scheme);
        if (!isHttps && !isHttp) {
            return null;
        }
        if (uri.getUserInfo() != null) {
            return null;
        }
        String authority = uri.getRawAuthority();
        if (authority == null || authority.contains("@")) {
            return null;
        }
        String host = uri.getHost();
        if (host == null || host.isEmpty()) {
            return null;
        }
        if (isHttp && !isTailscaleCgnatIpv4(host)) {
            return null;
        }
        int port = uri.getPort();
        if (port != -1 && (port < 1 || port > 65535)) {
            return null;
        }
        if (uri.getRawFragment() != null) {
            return null;
        }
        if (!allowQuery && uri.getRawQuery() != null) {
            return null;
        }
        return uri;
    }

    private static int effectivePort(URI uri) {
        int port = uri.getPort();
        if (port != -1) {
            return port;
        }
        return "http".equalsIgnoreCase(uri.getScheme()) ? 80 : 443;
    }

    private static boolean hasUnsafeChars(String s) {
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c <= 0x20 || c == 0x7f) {
                return true;
            }
        }
        return false;
    }

    private static byte[] hexToBytes(String hex) {
        byte[] out = new byte[hex.length() / 2];
        for (int i = 0; i < out.length; i++) {
            int hi = Character.digit(hex.charAt(i * 2), 16);
            int lo = Character.digit(hex.charAt(i * 2 + 1), 16);
            out[i] = (byte) ((hi << 4) | lo);
        }
        return out;
    }

    private static String bytesToHex(byte[] bytes) {
        char[] digits = "0123456789abcdef".toCharArray();
        char[] out = new char[bytes.length * 2];
        for (int i = 0; i < bytes.length; i++) {
            int v = bytes[i] & 0xFF;
            out[i * 2] = digits[v >>> 4];
            out[i * 2 + 1] = digits[v & 0x0F];
        }
        return new String(out);
    }

    /** Strict JSON for daemon replies. Throws SecurityException on malformed or deeply nested input. */
    public static Map<String, Object> parseJsonObject(String json) {
        return new JsonParser(json).parseObject();
    }

    static final class JsonParser {
        private static final int MAX_DEPTH = 64;
        private boolean flat;
        private int depth;
        private final String s;
        private int pos;

        JsonParser(String s) {
            this.s = s;
        }

        Map<String, Object> parseFlatObject() {
            flat = true;
            return parseObject();
        }

        Map<String, Object> parseObject() {
            skipWs();
            Map<String, Object> map = readObject();
            skipWs();
            if (pos != s.length()) {
                throw new SecurityException("Trailing characters in manifest JSON");
            }
            return map;
        }

        private Object readValue() {
            skipWs();
            if (pos >= s.length()) {
                throw new SecurityException("Unexpected end of manifest JSON");
            }
            char c = s.charAt(pos);
            if (flat && (c == '{' || c == '[')) throw new SecurityException("Expected scalar value");
            if (c == '{' || c == '[') {
                if (++depth > MAX_DEPTH) throw new SecurityException("JSON nested too deeply");
                Object nested = c == '{' ? readObject() : readArray();
                depth--;
                return nested;
            }
            if (c == '"') {
                return readString();
            }
            if (c == 't' && s.startsWith("true", pos)) {
                pos += 4;
                return Boolean.TRUE;
            }
            if (c == 'f' && s.startsWith("false", pos)) {
                pos += 5;
                return Boolean.FALSE;
            }
            if (c == 'n' && s.startsWith("null", pos)) {
                pos += 4;
                return null;
            }
            if (c == '-' || (c >= '0' && c <= '9')) {
                return readNumber();
            }
            throw new SecurityException("Invalid JSON value in manifest");
        }

        private Map<String, Object> readObject() {
            expect('{');
            Map<String, Object> map = new LinkedHashMap<>();
            skipWs();
            if (peek('}')) {
                pos++;
                return map;
            }
            while (true) {
                skipWs();
                String key = readString();
                if (map.containsKey(key)) {
                    throw new SecurityException("Duplicate key in manifest JSON: " + key);
                }
                skipWs();
                expect(':');
                Object val = readValue();
                map.put(key, val);
                skipWs();
                if (peek(',')) {
                    pos++;
                } else if (peek('}')) {
                    pos++;
                    return map;
                } else {
                    throw new SecurityException("Expected ',' or '}' in manifest JSON");
                }
            }
        }

        private List<Object> readArray() {
            expect('[');
            List<Object> list = new ArrayList<>();
            skipWs();
            if (peek(']')) {
                pos++;
                return list;
            }
            while (true) {
                list.add(readValue());
                skipWs();
                if (peek(',')) {
                    pos++;
                } else if (peek(']')) {
                    pos++;
                    return list;
                } else {
                    throw new SecurityException("Expected ',' or ']' in manifest JSON");
                }
            }
        }

        private String readString() {
            expect('"');
            StringBuilder sb = new StringBuilder();
            while (pos < s.length()) {
                char c = s.charAt(pos++);
                if (c == '"') {
                    return sb.toString();
                }
                if (c < 0x20) {
                    throw new SecurityException("Unescaped control character in manifest JSON string");
                }
                if (c == '\\') {
                    if (pos >= s.length()) {
                        throw new SecurityException("Unterminated escape in manifest JSON");
                    }
                    char esc = s.charAt(pos++);
                    switch (esc) {
                        case '"':
                        case '\\':
                        case '/':
                            sb.append(esc);
                            break;
                        case 'b':
                            sb.append('\b');
                            break;
                        case 'f':
                            sb.append('\f');
                            break;
                        case 'n':
                            sb.append('\n');
                            break;
                        case 'r':
                            sb.append('\r');
                            break;
                        case 't':
                            sb.append('\t');
                            break;
                        case 'u':
                            if (pos + 4 > s.length()) {
                                throw new SecurityException("Invalid unicode escape in manifest JSON");
                            }
                            String hex = s.substring(pos, pos + 4);
                            pos += 4;
                            try {
                                sb.append((char) Integer.parseInt(hex, 16));
                            } catch (NumberFormatException e) {
                                throw new SecurityException("Invalid unicode escape in manifest JSON");
                            }
                            break;
                        default:
                            throw new SecurityException("Invalid escape in manifest JSON");
                    }
                } else {
                    sb.append(c);
                }
            }
            throw new SecurityException("Unterminated string in manifest JSON");
        }

        private Number readNumber() {
            int start = pos;
            if (s.charAt(pos) == '-') {
                pos++;
            }
            if (pos >= s.length() || s.charAt(pos) < '0' || s.charAt(pos) > '9') {
                throw new SecurityException("Invalid number in manifest JSON");
            }
            while (pos < s.length() && s.charAt(pos) >= '0' && s.charAt(pos) <= '9') {
                pos++;
            }
            boolean isFloat = false;
            if (pos < s.length() && s.charAt(pos) == '.') {
                isFloat = true;
                pos++;
                if (pos >= s.length() || s.charAt(pos) < '0' || s.charAt(pos) > '9') {
                    throw new SecurityException("Invalid fraction in manifest JSON");
                }
                while (pos < s.length() && s.charAt(pos) >= '0' && s.charAt(pos) <= '9') {
                    pos++;
                }
            }
            if (pos < s.length() && (s.charAt(pos) == 'e' || s.charAt(pos) == 'E')) {
                isFloat = true;
                pos++;
                if (pos < s.length() && (s.charAt(pos) == '+' || s.charAt(pos) == '-')) {
                    pos++;
                }
                if (pos >= s.length() || s.charAt(pos) < '0' || s.charAt(pos) > '9') {
                    throw new SecurityException("Invalid exponent in manifest JSON");
                }
                while (pos < s.length() && s.charAt(pos) >= '0' && s.charAt(pos) <= '9') {
                    pos++;
                }
            }
            String token = s.substring(start, pos);
            try {
                if (isFloat) {
                    return Double.valueOf(token);
                }
                return Long.valueOf(token);
            } catch (NumberFormatException e) {
                throw new SecurityException("Invalid number in manifest JSON");
            }
        }

        private void skipWs() {
            while (pos < s.length()) {
                char c = s.charAt(pos);
                if (c == ' ' || c == '\t' || c == '\n' || c == '\r') {
                    pos++;
                } else {
                    break;
                }
            }
        }

        private boolean peek(char c) {
            return pos < s.length() && s.charAt(pos) == c;
        }

        private void expect(char c) {
            if (pos >= s.length() || s.charAt(pos) != c) {
                throw new SecurityException("Expected '" + c + "' in manifest JSON");
            }
            pos++;
        }
    }
}
