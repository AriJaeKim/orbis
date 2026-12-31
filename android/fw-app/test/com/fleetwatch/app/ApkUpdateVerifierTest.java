package com.fleetwatch.app;

import java.net.URI;

/** Small JVM-only test runner for ApkUpdateVerifier Tailscale IP and scheme rules. */
public final class ApkUpdateVerifierTest {
    private static int assertions;

    public static void main(String[] args) {
        cgnatIpv4Range();
        cgnatBytesAndRoutes();
        serverUrlValidation();
        sameOriginAndRedirectSchemeChecks();
        System.out.println("PASS: 4 tests, " + assertions + " assertions");
    }

    private static void cgnatIpv4Range() {
        equal(true, ApkUpdateVerifier.isTailscaleCgnatIpv4("100.64.0.0"));
        equal(true, ApkUpdateVerifier.isTailscaleCgnatIpv4("100.64.0.1"));
        equal(true, ApkUpdateVerifier.isTailscaleCgnatIpv4("100.127.255.254"));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4("100.63.255.255"));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4("100.128.0.0"));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4("192.168.1.10"));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4("0100.64.0.1"));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4("100.64.0"));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4("evil.com"));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4(null));
    }

    private static void cgnatBytesAndRoutes() {
        equal(true, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{100, 64, 0, 0}));
        equal(true, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{100, 64, 0, 1}));
        equal(true, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{100, 127, (byte) 255, (byte) 254}));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{100, 63, (byte) 255, (byte) 255}));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{100, (byte) 128, 0, 0}));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{10, 0, 0, 2}));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{(byte) 172, 16, 0, 2}));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[]{0, 0, 0, 0}));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(new byte[16]));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(null));

        equal(true, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{100, 64, 0, 0}, 10));
        equal(true, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{100, 100, 100, 100}, 32));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{100, 64, 0, 0}, 9));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{100, 64, 0, 0}, 8));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{100, 64, 0, 1}, 33));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{100, 64, 0, 1}, -1));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{0, 0, 0, 0}, 0));
        equal(false, ApkUpdateVerifier.isTailscaleCgnatRoute(new byte[]{10, 0, 0, 0}, 10));
    }

    private static void serverUrlValidation() {
        String httpScheme = "http" + "://";
        String httpsScheme = "https" + "://";
        String tsHost = "dev.tail1234." + "ts.net";
        equal(true, ApkUpdateVerifier.isValidServerUrl(httpScheme + "100.64.0.1:8444"));
        equal(true, ApkUpdateVerifier.isValidServerUrl(httpScheme + "100.127.255.254:8446"));
        equal(true, ApkUpdateVerifier.isValidServerUrl(httpsScheme + "100.64.0.1:8444"));
        equal(true, ApkUpdateVerifier.isValidServerUrl(httpsScheme + tsHost + ":8444"));

        equal(false, ApkUpdateVerifier.isValidHttpsUrl(httpScheme + "100.64.0.1:8444"));
        equal(true, ApkUpdateVerifier.isValidHttpsUrl(httpsScheme + "100.64.0.1:8444"));

        equal(false, ApkUpdateVerifier.isValidServerUrl(httpScheme + "100.63.255.255:8444"));
        equal(false, ApkUpdateVerifier.isValidServerUrl(httpScheme + "100.128.0.1:8444"));
        equal(false, ApkUpdateVerifier.isValidServerUrl(httpScheme + "192.168.1.10:8444"));
        equal(false, ApkUpdateVerifier.isValidServerUrl(httpScheme + "127.0.0.1:8444"));
        equal(false, ApkUpdateVerifier.isValidServerUrl(httpScheme + tsHost + ":8444"));
        equal(false, ApkUpdateVerifier.isValidServerUrl(httpScheme + "evil.com:8444"));
    }

    private static void sameOriginAndRedirectSchemeChecks() {
        String httpScheme = "http" + "://";
        String httpsScheme = "https" + "://";
        String baseHttp = httpScheme + "100.64.0.1:8444";
        String baseHttps = httpsScheme + "100.64.0.1:8444";
        String releases = "https://github.com/AriJaeKim/orbis/releases";
        equal(true, ApkUpdateVerifier.isReleaseLink(releases));
        equal(true, ApkUpdateVerifier.isReleaseLink(releases + "/latest/download/Orbis-android.apk"));
        equal(true, ApkUpdateVerifier.isReleaseLink(releases + "/download/preview/Orbis-ios-unsigned-preview.ipa"));
        equal(false, ApkUpdateVerifier.isReleaseLink(releases + "/../issues"));
        equal(false, ApkUpdateVerifier.isReleaseLink(releases.replace("github.com", "github.com.evil.example")));
        equal(false, ApkUpdateVerifier.isReleaseLink(releases.replace("orbis", "another")));
        equal(true, ApkUpdateVerifier.isSameOrigin(baseHttp, baseHttp + "/api/threads"));
        equal(false, ApkUpdateVerifier.isSameOrigin(baseHttps, baseHttp + "/api/threads"));
        equal(false, ApkUpdateVerifier.isSameOrigin(baseHttp, httpScheme + "100.64.0.2:8444/api/threads"));

        URI resolved = ApkUpdateVerifier.resolveAndValidateUrl(
                baseHttp,
                baseHttp + "/download/fleet-watch.json",
                "/download/fleet-watch.apk");
        equal(baseHttp + "/download/fleet-watch.apk", resolved.toString());

        boolean rejectedDowngrade = false;
        try {
            ApkUpdateVerifier.resolveAndValidateUrl(
                    baseHttps,
                    baseHttps + "/download/fleet-watch.json",
                    baseHttp + "/download/fleet-watch.apk");
        } catch (SecurityException expected) {
            rejectedDowngrade = true;
        }
        equal(true, rejectedDowngrade);
    }

    private static void equal(Object expected, Object actual) {
        assertions++;
        if (expected == null ? actual != null : !expected.equals(actual)) {
            throw new AssertionError("expected <" + expected + "> but was <" + actual + ">");
        }
    }
}
