package com.fleetwatch.app;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Locale;

/**
 * JVM test driver for ApkUpdateVerifier (compiled and executed by tests/test_fw_android_app.py).
 */
public final class FwAppUpdateCli {
    private static final String ORIGIN = "https://fw.example.test:8444";
    private static final String MANIFEST_URL = ORIGIN + "/download/fleet-watch.json";

    public static void main(String[] args) throws Exception {
        if (args.length != 1) {
            throw new IllegalArgumentException("Expected scenario argument");
        }
        switch (args[0]) {
            case "sha256-match":
                testSha256Match();
                break;
            case "sha256-mismatch":
                testSha256Mismatch();
                break;
            case "sha256-missing":
                testSha256Missing();
                break;
            case "url-allowlist":
                testUrlAllowlist();
                break;
            case "redirect-validation":
                testRedirectValidation();
                break;
            default:
                throw new IllegalArgumentException("Unknown scenario: " + args[0]);
        }
        System.out.println("OK");
    }

    private static void testSha256Match() throws Exception {
        byte[] payload = "synthetic-apk-payload-v0.1.5".getBytes(StandardCharsets.UTF_8);
        String expected = ApkUpdateVerifier.sha256Hex(payload);

        String json = "{\"version\":\"0.1.5\",\"apk\":\"fleet-watch-0.1.5.apk\","
                + "\"sha256\":\"" + expected.toUpperCase(Locale.ROOT) + "\","
                + "\"bytes\":" + payload.length + "}";
        ApkUpdateVerifier.Manifest manifest = ApkUpdateVerifier.parseManifest(json);
        assertEquals(expected, manifest.sha256, "manifest sha256 normalized");
        assertEquals("fleet-watch-0.1.5.apk", manifest.apkPathOrUrl, "manifest apk");
        assertEquals(payload.length, manifest.bytes, "manifest bytes");

        ByteArrayOutputStream out = new ByteArrayOutputStream();
        String actual = ApkUpdateVerifier.copyAndVerifySha256(
                new ByteArrayInputStream(payload),
                out,
                manifest.sha256,
                manifest.bytes,
                1024 * 1024);
        assertEquals(expected, actual, "verified digest");
        if (!Arrays.equals(payload, out.toByteArray())) {
            throw new AssertionError("Copied payload differs");
        }
    }

    private static void testSha256Mismatch() throws Exception {
        byte[] payload = "authentic-apk-bytes".getBytes(StandardCharsets.UTF_8);
        byte[] tampered = "tampered!-apk-bytes".getBytes(StandardCharsets.UTF_8);
        String expected = ApkUpdateVerifier.sha256Hex(payload);

        ByteArrayOutputStream out = new ByteArrayOutputStream();
        expectSecurityFailure(
                () -> ApkUpdateVerifier.copyAndVerifySha256(
                        new ByteArrayInputStream(tampered), out, expected, -1L, 1024 * 1024),
                "checksum mismatch");

        expectSecurityFailure(
                () -> ApkUpdateVerifier.copyAndVerifySha256(
                        new ByteArrayInputStream(payload),
                        new ByteArrayOutputStream(),
                        expected,
                        payload.length + 1L,
                        1024 * 1024),
                "byte size mismatch");

        expectSecurityFailure(
                () -> ApkUpdateVerifier.copyAndVerifySha256(
                        new ByteArrayInputStream(new byte[0]),
                        new ByteArrayOutputStream(),
                        expected,
                        -1L,
                        1024 * 1024),
                "empty");

        expectSecurityFailure(
                () -> ApkUpdateVerifier.copyAndVerifySha256(
                        new ByteArrayInputStream(payload),
                        new ByteArrayOutputStream(),
                        expected,
                        -1L,
                        payload.length - 1L),
                "exceeds maximum");
    }

    private static void testSha256Missing() throws Exception {
        String[] badManifests = new String[] {
                "",
                "{}",
                "{\"version\":\"0.1.5\"}",
                "{\"sha256\":null}",
                "{\"sha256\":\"\"}",
                "{\"sha256\":\"abcd1234\"}",
                "{\"sha256\":\"" + repeat('g', 64) + "\"}",
                "{\"sha256\":\"" + repeat('a', 64) + "\",\"sha256\":\"" + repeat('b', 64) + "\"}",
                "{\"sha256\":\"" + repeat('a', 64) + "\",\"bytes\":0}",
                "not-json"
        };
        for (String bad : badManifests) {
            expectSecurityFailure(() -> ApkUpdateVerifier.parseManifest(bad), "");
        }

        byte[] data = "apk".getBytes(StandardCharsets.UTF_8);
        for (String badDigest : new String[] { null, "", "short", repeat('z', 64) }) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            expectSecurityFailure(
                    () -> ApkUpdateVerifier.copyAndVerifySha256(
                            new ByteArrayInputStream(data), out, badDigest, -1L, 1024),
                    "");
            if (out.size() != 0) {
                throw new AssertionError("Bytes were written despite missing/invalid digest");
            }
        }
    }

    private static void testUrlAllowlist() {
        assertTrue(ApkUpdateVerifier.isValidHttpsUrl(ORIGIN), "valid origin");
        assertTrue(ApkUpdateVerifier.isValidHttpsUrl("https://fw.example.test"), "valid default port");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl("http://fw.example.test:8444"), "reject http");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl("file:///sdcard/evil.apk"), "reject file");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl("javascript:alert(1)"), "reject javascript");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl("https://u:p@fw.example.test:8444"), "reject userinfo");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl("https://fw.example.test:8444/?x=1"), "reject query");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl("https://fw.example.test:8444/#frag"), "reject fragment");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl(""), "reject empty");
        assertTrue(!ApkUpdateVerifier.isValidHttpsUrl(null), "reject null");

        List<String> allowlist = Collections.singletonList("fw.example.test");
        assertTrue(
                ApkUpdateVerifier.isAllowedHttpsUrl("https://FW.Example.Test:8444/download/a.apk", allowlist),
                "allowlisted host");
        assertTrue(
                !ApkUpdateVerifier.isAllowedHttpsUrl("https://evil.example.test:8444/download/a.apk", allowlist),
                "reject unlisted host");
        assertTrue(
                !ApkUpdateVerifier.isAllowedHttpsUrl("http://fw.example.test:8444/download/a.apk", allowlist),
                "reject http on allowlisted host");

        assertTrue(
                ApkUpdateVerifier.isSameOrigin(ORIGIN, "https://FW.EXAMPLE.TEST:8444/download/fleet-watch.apk"),
                "same origin");
        assertTrue(
                !ApkUpdateVerifier.isSameOrigin(ORIGIN, "https://fw.example.test/download/fleet-watch.apk"),
                "different port");
        assertTrue(
                !ApkUpdateVerifier.isSameOrigin("https://fw.example.test", "https://fw.example.test:8444/x"),
                "443 vs 8444");
    }

    private static void testRedirectValidation() throws Exception {
        URI rel = ApkUpdateVerifier.validateRedirect(
                ORIGIN, MANIFEST_URL, 302, "/download/fleet-watch-0.1.6.apk");
        assertEquals(ORIGIN + "/download/fleet-watch-0.1.6.apk", rel.toString(), "relative same-origin redirect");

        URI abs = ApkUpdateVerifier.validateRedirect(
                ORIGIN, MANIFEST_URL, 307, "https://FW.EXAMPLE.TEST:8444/download/v2.apk");
        assertEquals("https://FW.EXAMPLE.TEST:8444/download/v2.apk", abs.toString(), "same-origin https redirect");

        String[] rejectedLocations = new String[] {
                null,
                "",
                "   ",
                "http://fw.example.test:8444/download/fleet-watch.apk",
                "https://evil.example.test:8444/download/fleet-watch.apk",
                "https://fw.example.test:9444/download/fleet-watch.apk",
                "https://fw.example.test/download/fleet-watch.apk",
                "//evil.example.test:8444/download/fleet-watch.apk",
                "https://fw.example.test@evil.example.test:8444/fleet-watch.apk",
                "file:///data/local/tmp/evil.apk",
                "javascript:alert(1)",
                "https://fw.example.test:8444/x\r\nX-Inject: 1"
        };
        for (String loc : rejectedLocations) {
            expectSecurityFailure(
                    () -> ApkUpdateVerifier.validateRedirect(ORIGIN, MANIFEST_URL, 302, loc),
                    "");
        }
        expectSecurityFailure(
                () -> ApkUpdateVerifier.validateRedirect(ORIGIN, MANIFEST_URL, 304, "/download/a.apk"),
                "Unsupported HTTP redirect status");

        URI manifestRel = ApkUpdateVerifier.resolveAndValidateUrl(
                ORIGIN, MANIFEST_URL, "fleet-watch-0.1.5.apk");
        assertEquals(ORIGIN + "/download/fleet-watch-0.1.5.apk", manifestRel.toString(), "manifest relative apk");

        expectSecurityFailure(
                () -> ApkUpdateVerifier.resolveAndValidateUrl(
                        ORIGIN, MANIFEST_URL, "https://evil.example.test:8444/fleet-watch.apk"),
                "cross-origin");
        expectSecurityFailure(
                () -> ApkUpdateVerifier.resolveAndValidateUrl(
                        ORIGIN, MANIFEST_URL, "http://fw.example.test:8444/fleet-watch.apk"),
                "non-HTTPS");
    }

    @FunctionalInterface
    private interface ThrowingCall {
        void run() throws Exception;
    }

    private static void expectSecurityFailure(ThrowingCall call, String expectedSubstring) throws Exception {
        try {
            call.run();
        } catch (SecurityException e) {
            if (!expectedSubstring.isEmpty()) {
                String msg = e.getMessage() == null ? "" : e.getMessage();
                if (!msg.toLowerCase(Locale.ROOT).contains(expectedSubstring.toLowerCase(Locale.ROOT))) {
                    throw new AssertionError("Expected '" + expectedSubstring + "' in: " + msg);
                }
            }
            return;
        }
        throw new AssertionError("Expected SecurityException (" + expectedSubstring + ")");
    }

    private static String repeat(char ch, int count) {
        char[] arr = new char[count];
        Arrays.fill(arr, ch);
        return new String(arr);
    }

    private static void assertTrue(boolean cond, String label) {
        if (!cond) {
            throw new AssertionError("Expected true: " + label);
        }
    }

    private static void assertEquals(Object expected, Object actual, String label) {
        if (expected == null ? actual != null : !expected.equals(actual)) {
            throw new AssertionError(label + ": expected " + expected + " got " + actual);
        }
    }

    private static void assertEquals(long expected, long actual, String label) {
        if (expected != actual) {
            throw new AssertionError(label + ": expected " + expected + " got " + actual);
        }
    }
}
