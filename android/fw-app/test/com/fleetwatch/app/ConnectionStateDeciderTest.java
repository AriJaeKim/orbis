package com.fleetwatch.app;

/** Small JVM-only test runner; no Android runtime or test framework is required. */
public final class ConnectionStateDeciderTest {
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
        System.out.println("PASS: 8 tests, " + assertions + " assertions");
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
        equal(false, state.onPageFinished(failedNavigation));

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
        equal(false, state.onPageFinished(failedNavigation));
        equal(false, state.takeNetworkRetry(true));
        equal(true, state.onPageFinished(retryNavigation));
    }

    private static void equal(Object expected, Object actual) {
        assertions++;
        if (expected == null ? actual != null : !expected.equals(actual)) {
            throw new AssertionError("expected <" + expected + "> but was <" + actual + ">");
        }
    }
}
