package com.fleetwatch.app;

/** Small JVM-only test runner; no Android runtime or test framework is required. */
public final class ConnectionStateDeciderTest {
    private static final String SERVER = "https://fleet.example.com";
    private static int assertions;

    public static void main(String[] args) {
        missingUrlOffersUrlSetup();
        dnsFailureOffersRetry();
        timeoutOffersRetry();
        tlsFailureOffersCertificateCheck();
        standardHttpsHasNoVpnGuidance();
        tailscaleProfileHasVpnGuidance();
        tailscaleCgnatIpProfileHasVpnGuidance();
        stalePageFinishDoesNotClearFailure();
        redirectedPageStillGetsTrustedFeatures();
        doubleBackExitWindow();
        staleProbesCannotChangeServers();
        failedOriginsStayExcludedUntilSuccess();
        automaticHopsAreBounded();
        System.out.println("PASS: 13 tests, " + assertions + " assertions");
    }

    private static void failedOriginsStayExcludedUntilSuccess() {
        ConnectionStateDecider state = new ConnectionStateDecider();
        state.recordFailover(SERVER);
        String peer = "https://peer.example.com";
        long failed = state.onNavigationStarted();
        state.onMainFrameFailure(failed, ConnectionStateDecider.Action.RETRY_CONNECTION);
        equal(false, state.onPageFinished(failed, peer, peer, peer, peer, true).clearOverlay);
        equal(false, state.canFailOverTo(SERVER + "/"));
        equal(true, state.canFailOverTo("https://third.example.com"));
        long retry = state.onNavigationStarted();
        equal(false, state.onPageFinished(failed, peer, peer, peer, peer, true).clearOverlay);
        equal(false, state.canFailOverTo(SERVER));
        equal(true, state.onPageFinished(retry, peer, peer, peer, peer, true).clearOverlay);
        equal(true, state.canFailOverTo(SERVER));
    }

    private static void automaticHopsAreBounded() {
        ConnectionStateDecider state = new ConnectionStateDecider();
        for (int i = 0; i < ServerHistory.MAX_RECENT_URLS; i++) {
            state.recordFailover("https://peer" + i + ".example.com");
            state.onNavigationStarted();
        }
        equal(false, state.canFailOverTo(SERVER));
    }

    private static void staleProbesCannotChangeServers() {
        ConnectionStateDecider state = new ConnectionStateDecider();
        long first = state.beginProbe();
        equal(-1L, state.beginProbe());
        state.onNavigationStarted();
        long second = state.beginProbe();
        equal(false, state.finishProbe(first));
        equal(true, state.finishProbe(second));
        equal(false, state.finishProbe(second));
        equal(true, ConnectionStateDecider.transportFailure(ConnectionStateDecider.ERROR_TIMEOUT));
        equal(false, ConnectionStateDecider.transportFailure(ConnectionStateDecider.ERROR_FAILED_SSL_HANDSHAKE));
    }

    private static void missingUrlOffersUrlSetup() {
        ConnectionStateDecider.Decision result = ConnectionStateDecider.decide(
                false, 0, false, "");
        equal(ConnectionStateDecider.Action.SET_SERVER_URL, result.action);
        equal(false, result.showTailscaleGuidance);
    }

    private static void dnsFailureOffersRetry() {
        ConnectionStateDecider.Decision result = ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_HOST_LOOKUP, false,
                "https://fleet.example.com");
        equal(ConnectionStateDecider.Action.RETRY_CONNECTION, result.action);
        equal(false, result.showTailscaleGuidance);
    }

    private static void timeoutOffersRetry() {
        ConnectionStateDecider.Decision result = ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_TIMEOUT, false,
                "https://fleet.example.com");
        equal(ConnectionStateDecider.Action.RETRY_CONNECTION, result.action);
    }

    private static void tlsFailureOffersCertificateCheck() {
        ConnectionStateDecider.Decision result = ConnectionStateDecider.decide(
                true, 0, true, "https://fleet.example.com");
        equal(ConnectionStateDecider.Action.CHECK_SERVER_CERTIFICATE, result.action);
        equal(false, result.showTailscaleGuidance);
    }

    private static void standardHttpsHasNoVpnGuidance() {
        ConnectionStateDecider.Decision result = ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_IO, false,
                "https://fleet.example.com");
        equal(ConnectionStateDecider.Action.RETRY_CONNECTION, result.action);
        equal(false, result.showTailscaleGuidance);
    }

    private static void tailscaleProfileHasVpnGuidance() {
        ConnectionStateDecider.Decision result = ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_CONNECT, false,
                "https://fleet.tailnet." + "ts.net");
        equal(ConnectionStateDecider.Action.RETRY_CONNECTION, result.action);
        equal(true, result.showTailscaleGuidance);
    }

    private static void tailscaleCgnatIpProfileHasVpnGuidance() {
        String httpScheme = "http" + "://";
        String httpsScheme = "https" + "://";
        ConnectionStateDecider.Decision lower = ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_CONNECT, false,
                httpScheme + "100.64.0.1:8444");
        equal(ConnectionStateDecider.Action.RETRY_CONNECTION, lower.action);
        equal(true, lower.showTailscaleGuidance);

        ConnectionStateDecider.Decision upper = ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_CONNECT, false,
                httpsScheme + "100.127.255.254:8446");
        equal(ConnectionStateDecider.Action.RETRY_CONNECTION, upper.action);
        equal(true, upper.showTailscaleGuidance);

        equal(false, ConnectionStateDecider.isTailscaleProfile(httpScheme + "100.63.255.255:8444"));
        equal(false, ConnectionStateDecider.isTailscaleProfile(httpScheme + "100.128.0.1:8444"));
        equal(false, ConnectionStateDecider.isTailscaleProfile(httpScheme + "192.168.1.10:8444"));
    }

    private static void stalePageFinishDoesNotClearFailure() {
        ConnectionStateDecider state = new ConnectionStateDecider();
        long failedNavigation = state.onNavigationStarted();
        state.onMainFrameFailure(failedNavigation, ConnectionStateDecider.Action.RETRY_CONNECTION);
        equal(false, state.onPageFinished(failedNavigation, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);

        state.onMainFrameFailure(failedNavigation, ConnectionStateDecider.Action.CHECK_SERVER_CERTIFICATE);
        equal(false, state.takeNetworkRetry(true));
        state.onMainFrameFailure(failedNavigation, ConnectionStateDecider.Action.SET_SERVER_URL);
        equal(false, state.takeNetworkRetry(true));
        state.onMainFrameFailure(failedNavigation, ConnectionStateDecider.Action.RETRY_CONNECTION);
        equal(false, state.takeNetworkRetry(false));
        equal(true, state.takeNetworkRetry(true));
        equal(false, state.takeNetworkRetry(true));
        state.onMainFrameFailure(failedNavigation, ConnectionStateDecider.Action.RETRY_CONNECTION);
        long retryNavigation = state.onNavigationStarted();
        equal(false, state.onPageFinished(failedNavigation, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);
        equal(false, state.takeNetworkRetry(true));
        equal(true, state.onPageFinished(retryNavigation, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);
    }

    private static void redirectedPageStillGetsTrustedFeatures() {
        ConnectionStateDecider state = new ConnectionStateDecider();
        long id = state.onNavigationStarted();
        for (String url : new String[] {SERVER + "/", SERVER + "/index.html"}) {
            ConnectionStateDecider.PageFinish page = state.onPageFinished(id, SERVER, SERVER, url, url, true);
            equal(true, page.injectPhoneSettings);
            equal(true, page.attachBubbles);
            equal(true, page.clearOverlay);
        }
        equal(false, state.onPageFinished(id, SERVER, SERVER, SERVER, SERVER + "/new", true).clearOverlay);
        equal(false, state.onPageFinished(id, SERVER, SERVER, SERVER, SERVER, false).clearOverlay);
        String foreign = "https://other.example.com/";
        ConnectionStateDecider.PageFinish blocked = state.onPageFinished(id, SERVER, SERVER, foreign, foreign, true);
        equal(false, blocked.injectPhoneSettings);
        equal(false, blocked.attachBubbles);
        equal(false, blocked.clearOverlay);
        equal(false, state.onPageFinished(id, SERVER, SERVER, SERVER, foreign, true).injectPhoneSettings);
        equal(false, state.onPageFinished(id, SERVER, SERVER, SERVER, SERVER, false).injectPhoneSettings);

        state.onMainFrameFailure(id, ConnectionStateDecider.Action.RETRY_CONNECTION);
        ConnectionStateDecider.PageFinish failed = state.onPageFinished(id, SERVER, SERVER, SERVER, SERVER, true);
        equal(true, failed.injectPhoneSettings);
        equal(true, failed.attachBubbles);
        equal(false, failed.clearOverlay);
    }

    private static void doubleBackExitWindow() {
        equal(false, ConnectionStateDecider.shouldExit(-1, 0));
        equal(true, ConnectionStateDecider.shouldExit(0, 1_999));
        equal(false, ConnectionStateDecider.shouldExit(100, 2_100));
        equal(false, ConnectionStateDecider.shouldExit(100, 2_101));
        equal(true, ConnectionStateDecider.shouldExit(2_101, 2_102));
        equal(false, ConnectionStateDecider.shouldExit(100, 99));
    }

    private static void equal(Object expected, Object actual) {
        assertions++;
        if (expected == null ? actual != null : !expected.equals(actual)) {
            throw new AssertionError("expected <" + expected + "> but was <" + actual + ">");
        }
    }
}
