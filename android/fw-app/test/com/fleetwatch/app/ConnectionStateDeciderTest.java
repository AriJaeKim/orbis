package com.fleetwatch.app;

import com.fleetwatch.app.ConnectionStateDecider.Probe;
import com.fleetwatch.app.ConnectionStateDecider.ProbeAction;
import com.fleetwatch.app.ConnectionStateDecider.Transport;

import java.io.IOException;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.List;

/** Small JVM-only test runner; no Android runtime or test framework is required. */
public final class ConnectionStateDeciderTest {
    private static final String SERVER = "https://fleet.example.com";
    private static final String PEER = "https://peer.example.com";
    private static final String VPN_SERVER = "http" + "://100.64.0.1:8444";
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
        recoveryOnUnchangedWifi();
        healthyEndpointCannotLoopFailedPage();
        alternateFailoverAndSwitchBack();
        vpnRoutesAndNetworkTransitions();
        vpnLossDuringRecoveryRestoresRetry();
        vpnBlockedRequestRestoresRetry();
        vpnReturnsBeforeReloadTimesOut();
        liveAndNonTransportFailuresDoNotReload();
        unsafeHealthDoesNotRecover();
        pausedAndManualRetriesInvalidateWork();
        System.out.println("PASS: 23 tests, " + assertions + " assertions");
    }

    private static ConnectionStateDecider foreground() {
        ConnectionStateDecider state = new ConnectionStateDecider();
        state.setForeground(true);
        return state;
    }

    private static long fail(ConnectionStateDecider state, int code) {
        long id = state.onNavigationStarted();
        equal(true, state.onMainFrameFailure(id, ConnectionStateDecider.decide(true, code, false, SERVER)));
        return id;
    }

    private static Probe tick(ConnectionStateDecider state, String previous) {
        return state.beginProbe(new ServerHistory(SERVER, previous, ""), null, false);
    }

    private static ProbeAction check(ConnectionStateDecider state, int status) {
        Probe probe = tick(state, "");
        probe.check(url -> status);
        return probe.finish(SERVER, url -> true);
    }

    private static void recoveryOnUnchangedWifi() {
        for (String previous : new String[] {"", PEER}) {
            ConnectionStateDecider state = foreground();
            equal(false, state.onNetworkChanged(1, EnumSet.of(Transport.WIFI), true, false));
            fail(state, ConnectionStateDecider.ERROR_TIMEOUT);
            Probe offline = tick(state, previous);
            offline.check(url -> { throw new IOException("down"); });
            equal(ProbeAction.UNAVAILABLE, offline.finish(SERVER, url -> true));
            equal(false, state.onNetworkChanged(1, EnumSet.of(Transport.WIFI), true, false));
            List<String> checked = new ArrayList<>();
            Probe recovery = tick(state, previous);
            recovery.check(url -> { checked.add(url); return 200; });
            equal(List.of(SERVER), checked);
            equal(ProbeAction.RETRY_CURRENT, recovery.finish(SERVER, url -> true));
            equal(ProbeAction.IGNORE, recovery.finish(SERVER, url -> true));
            equal(false, state.waitingForTransport());
            equal(true, state.canFailOverTo(SERVER));
            equal(null, tick(state, ""));
        }
    }

    private static void healthyEndpointCannotLoopFailedPage() {
        ConnectionStateDecider state = foreground();
        fail(state, ConnectionStateDecider.ERROR_IO);
        equal(ProbeAction.RETRY_CURRENT, check(state, 200));
        long failed = fail(state, ConnectionStateDecider.ERROR_IO);
        equal(false, state.onPageFinished(failed, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);
        for (int i = 0; i < 5; i++) equal(ProbeAction.UNAVAILABLE, check(state, 200));
        equal(ProbeAction.UNAVAILABLE, check(state, 503));
        equal(ProbeAction.RETRY_CURRENT, check(state, 200));
        long live = state.onNavigationStarted();
        equal(true, state.onPageFinished(live, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);
        fail(state, ConnectionStateDecider.ERROR_CONNECT);
        equal(ProbeAction.RETRY_CURRENT, check(state, 200));
    }

    private static void alternateFailoverAndSwitchBack() {
        ConnectionStateDecider state = foreground();
        fail(state, ConnectionStateDecider.ERROR_HOST_LOOKUP);
        Probe failover = tick(state, PEER);
        List<String> checked = new ArrayList<>();
        failover.check(url -> {
            checked.add(url);
            if (url.equals(SERVER)) throw new IOException("unreachable");
            return 200;
        });
        equal(List.of(SERVER, PEER), checked);
        equal(ProbeAction.SWITCH, failover.finish(SERVER, url -> true));
        equal(PEER, failover.selected());
        equal(false, state.canFailOverTo(SERVER));
        fail(state, ConnectionStateDecider.ERROR_TIMEOUT);
        Probe filtered = state.beginProbe(new ServerHistory(PEER, SERVER, ""), null, false);
        filtered.check(url -> { equal(PEER, url); return 200; });
        equal(ProbeAction.RETRY_CURRENT, filtered.finish(PEER, url -> true));
        Probe back = state.beginProbe(new ServerHistory(PEER, SERVER, ""), SERVER, false);
        back.check(url -> { equal(SERVER, url); return 200; });
        equal(ProbeAction.SWITCH, back.finish(PEER, url -> true));
        equal(SERVER, back.selected());
        state.onNavigationStarted();
        Probe drain = state.beginProbe(new ServerHistory(SERVER, PEER, ""), null, true);
        drain.check(url -> { equal(PEER, url); return 200; });
        equal(ProbeAction.SWITCH, drain.finish(SERVER, url -> true));
    }

    private static void vpnRoutesAndNetworkTransitions() {
        ConnectionStateDecider state = foreground();
        fail(state, ConnectionStateDecider.ERROR_CONNECT);
        equal(false, state.onNetworkChanged(7, EnumSet.of(Transport.WIFI), true, true));
        equal(false, state.onNetworkChanged(7, EnumSet.of(Transport.WIFI, Transport.VPN), true, true));
        // The VPN's CGNAT route can appear later, without Android internet validation.
        EnumSet<Transport> tailnet = EnumSet.of(Transport.WIFI, Transport.VPN, Transport.TAILSCALE);
        Probe stale = tick(state, "");
        stale.check(url -> 200);
        equal(true, state.onNetworkChanged(7, tailnet, false, true));
        equal(ProbeAction.IGNORE, stale.finish(SERVER, url -> true));
        fail(state, ConnectionStateDecider.ERROR_CONNECT);
        equal(false, state.onNetworkChanged(7, tailnet, false, true));
        equal(true, state.onNetworkChanged(7,
                EnumSet.of(Transport.CELLULAR, Transport.VPN, Transport.TAILSCALE), false, true));
        fail(state, ConnectionStateDecider.ERROR_IO);
        equal(true, state.onNetworkChanged(8, EnumSet.of(Transport.CELLULAR), false, false));
        fail(state, ConnectionStateDecider.ERROR_IO);
        // A late event from the old network samples the unchanged current one.
        equal(false, state.onNetworkChanged(8, EnumSet.of(Transport.CELLULAR), false, false));
        equal(true, state.onNetworkChanged(8, EnumSet.of(Transport.CELLULAR), true, false));
        fail(state, ConnectionStateDecider.ERROR_IO);
        equal(false, state.onNetworkChanged(0, EnumSet.noneOf(Transport.class), false, false));
        equal(true, state.onNetworkChanged(8, EnumSet.of(Transport.WIFI), true, false));
        fail(state, ConnectionStateDecider.ERROR_IO);
        equal(true, state.onNetworkChanged(8, EnumSet.of(Transport.WIFI, Transport.VPN), true, false));
    }

    private static ProbeAction healthyVpnServer(ConnectionStateDecider state) {
        Probe probe = state.beginProbe(new ServerHistory(VPN_SERVER, "", ""), null, false);
        probe.check(url -> 200);
        return probe.finish(VPN_SERVER, url -> true);
    }

    private static long startVpnRecovery(ConnectionStateDecider state) {
        long first = state.onNavigationStarted();
        state.onMainFrameFailure(first, ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_TIMEOUT, false, VPN_SERVER));
        equal(ProbeAction.RETRY_CURRENT, healthyVpnServer(state));
        return first;
    }

    private static void vpnBlockedRequestRestoresRetry() {
        ConnectionStateDecider state = foreground();
        long first = startVpnRecovery(state);
        long retry = state.onNavigationStarted();
        String page = VPN_SERVER + "/index.html#events";
        equal(null, state.onMainFrameHttpError(first, VPN_SERVER, page, 403, "Forbidden", false));
        equal(false, state.waitingForTransport());
        ConnectionStateDecider.Decision blocked =
                state.onMainFrameHttpError(retry, VPN_SERVER, page, 403, "Forbidden", false);
        equal(true, blocked.retryTransport);
        equal(true, blocked.showTailscaleGuidance);
        equal(true, state.waitingForTransport());
        equal(ProbeAction.RETRY_CURRENT, healthyVpnServer(state));

        // The intercepted 403 may arrive after the VPN has already returned.
        equal(true, state.onMainFrameHttpError(state.onNavigationStarted(), VPN_SERVER, page,
                403, state.vpnBlockedReason, true).retryTransport);
        equal(ProbeAction.RETRY_CURRENT, healthyVpnServer(state));
        for (String server : new String[] {SERVER, VPN_SERVER}) {
            long id = state.onNavigationStarted();
            equal(false, state.onMainFrameHttpError(id, server, server, 403, "Forbidden", true).retryTransport);
            equal(false, state.waitingForTransport());
            equal(null, state.beginProbe(new ServerHistory(server, "", ""), null, false));
        }
        equal(false, state.onMainFrameHttpError(
                state.onNavigationStarted(), VPN_SERVER, PEER, 403, "Forbidden", false).retryTransport);
        equal(false, state.onMainFrameHttpError(
                state.onNavigationStarted(), VPN_SERVER, page, 401, "Unauthorized", false).retryTransport);
    }

    private static void vpnReturnsBeforeReloadTimesOut() {
        ConnectionStateDecider state = foreground();
        EnumSet<Transport> vpn = EnumSet.of(Transport.WIFI, Transport.VPN, Transport.TAILSCALE);
        equal(false, state.onNetworkChanged(7, vpn, true, true));
        startVpnRecovery(state);
        long retry = state.onNavigationStarted();
        equal(false, state.onNetworkChanged(7, EnumSet.of(Transport.WIFI), true, true));
        equal(false, state.onNetworkChanged(7, vpn, true, true));
        equal(false, state.waitingForTransport());
        ConnectionStateDecider.Decision timeout = ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_TIMEOUT, false, VPN_SERVER);
        equal(true, state.onMainFrameFailure(retry, timeout));
        equal(ProbeAction.RETRY_CURRENT, healthyVpnServer(state));
        // A second page timeout without another outage must not start a reload loop.
        long next = state.onNavigationStarted();
        equal(false, state.onNetworkChanged(7, vpn, true, true));
        equal(true, state.onMainFrameFailure(next, timeout));
        equal(ProbeAction.UNAVAILABLE, healthyVpnServer(state));
    }

    private static void vpnLossDuringRecoveryRestoresRetry() {
        String server = VPN_SERVER;
        String page = server + "/index.html";
        EnumSet<Transport> vpn = EnumSet.of(Transport.WIFI, Transport.VPN, Transport.TAILSCALE);
        for (boolean callback : new boolean[] {true, false}) {
            ConnectionStateDecider state = foreground();
            equal(false, state.onNetworkChanged(7, vpn, true, true));
            long first = startVpnRecovery(state);
            long retry = state.onNavigationStarted();
            equal(false, state.onNetworkChanged(7, EnumSet.of(Transport.WIFI), true, true));
            equal(null, state.onPageFinished(first, server, server, page, page, false).transportFailure);
            equal(null, state.onPageFinished(retry, server, server, page, server, false).transportFailure);
            equal(false, state.waitingForTransport());

            ConnectionStateDecider.PageFinish lost =
                    state.onPageFinished(retry, server, server, page, page, false);
            equal(false, lost.clearOverlay);
            equal(false, lost.injectPhoneSettings);
            equal(false, lost.attachBubbles);
            equal(ConnectionStateDecider.Action.RETRY_CONNECTION, lost.transportFailure.action);
            equal(true, state.waitingForTransport());
            equal(false, state.onPageFinished(retry, server, server, page, page, true).clearOverlay);
            if (callback) {
                equal(true, state.onNetworkChanged(7, vpn, true, true));
            } else {
                equal(ProbeAction.RETRY_CURRENT, healthyVpnServer(state));
            }
            equal(false, state.waitingForTransport());
            long live = state.onNavigationStarted();
            equal(true, state.onPageFinished(live, server, server, page, page, true).clearOverlay);
        }
    }

    private static void liveAndNonTransportFailuresDoNotReload() {
        ConnectionStateDecider state = foreground();
        long live = state.onNavigationStarted();
        equal(true, state.onPageFinished(live, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);
        equal(null, tick(state, ""));
        Probe liveProbe = tick(state, PEER);
        liveProbe.check(url -> 200);
        equal(ProbeAction.UNAVAILABLE, liveProbe.finish(SERVER, url -> true));
        equal(false, state.onNetworkChanged(1, EnumSet.of(Transport.WIFI), true, false));
        for (int code : new int[] {0, 401, 403, 404, 500, 503, ConnectionStateDecider.ERROR_FAILED_SSL_HANDSHAKE}) {
            long id = fail(state, ConnectionStateDecider.ERROR_TIMEOUT);
            Probe pending = tick(state, "");
            pending.check(url -> 200);
            equal(true, state.onMainFrameFailure(id, ConnectionStateDecider.decide(true, code, false, SERVER)));
            equal(null, state.onPageFinished(id, SERVER, SERVER, SERVER, SERVER, false).transportFailure);
            equal(ProbeAction.IGNORE, pending.finish(SERVER, url -> true));
            equal(false, state.onMainFrameFailure(id, ConnectionStateDecider.decide(
                    true, ConnectionStateDecider.ERROR_CONNECT, false, SERVER)));
            equal(null, tick(state, ""));
            equal(false, state.onNetworkChanged(code + 20, EnumSet.of(Transport.VPN), true, false));
            Probe peer = tick(state, PEER);
            if (code == ConnectionStateDecider.ERROR_FAILED_SSL_HANDSHAKE) {
                equal(null, peer);
            } else {
                peer.check(url -> 200);
                equal(ProbeAction.UNAVAILABLE, peer.finish(SERVER, url -> true));
            }
        }
    }

    private static void unsafeHealthDoesNotRecover() {
        ConnectionStateDecider state = foreground();
        fail(state, ConnectionStateDecider.ERROR_CONNECT);
        for (int status : new int[] {401, 403, -1}) {
            Probe probe = tick(state, PEER);
            probe.check(url -> {
                equal(SERVER, url);
                if (status == -1) throw new javax.net.ssl.SSLHandshakeException("certificate");
                return status;
            });
            equal(ProbeAction.UNAVAILABLE, probe.finish(SERVER, url -> true));
        }
        Probe blocked = tick(state, PEER);
        blocked.check(url -> 200);
        equal(ProbeAction.UNAVAILABLE, blocked.finish(SERVER, url -> false));
        equal(ProbeAction.RETRY_CURRENT, check(state, 200));
    }

    private static void pausedAndManualRetriesInvalidateWork() {
        ConnectionStateDecider state = foreground();
        fail(state, ConnectionStateDecider.ERROR_CONNECT);
        Probe paused = tick(state, "");
        paused.check(url -> 200);
        state.setForeground(false);
        equal(null, tick(state, PEER));
        equal(false, state.onNetworkChanged(2, EnumSet.of(Transport.WIFI), true, false));
        state.setForeground(true);
        equal(ProbeAction.IGNORE, paused.finish(SERVER, url -> true));
        Probe manual = tick(state, "");
        manual.check(url -> 200);
        state.onLoadRequested();
        equal(ProbeAction.IGNORE, manual.finish(SERVER, url -> true));
        equal(null, tick(state, ""));
        equal(null, tick(state, PEER));
        equal(false, state.onNetworkChanged(3, EnumSet.of(Transport.CELLULAR), true, false));
        fail(state, ConnectionStateDecider.ERROR_TIMEOUT);
        equal(ProbeAction.RETRY_CURRENT, check(state, 200));
    }

    private static void failedOriginsStayExcludedUntilSuccess() {
        ConnectionStateDecider state = new ConnectionStateDecider();
        state.recordFailover(SERVER);
        String peer = "https://peer.example.com";
        long failed = fail(state, ConnectionStateDecider.ERROR_CONNECT);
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
        ConnectionStateDecider state = foreground();
        Probe first = tick(state, PEER);
        equal(null, tick(state, PEER));
        first.check(url -> url.equals(SERVER) ? 503 : 200);
        state.onNavigationStarted();
        Probe second = tick(state, PEER);
        equal(ProbeAction.IGNORE, first.finish(SERVER, url -> true));
        second.check(url -> url.equals(SERVER) ? 503 : 200);
        equal(ProbeAction.IGNORE, second.finish(PEER, url -> true));
        equal(true, state.canFailOverTo(SERVER));
        Probe cancelled = tick(state, PEER);
        state.cancelProbe();
        cancelled.check(url -> { throw new AssertionError("obsolete probe ran"); });
        equal(ProbeAction.IGNORE, cancelled.finish(SERVER, url -> true));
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
        ConnectionStateDecider state = foreground();
        long failedNavigation = fail(state, ConnectionStateDecider.ERROR_CONNECT);
        equal(false, state.onPageFinished(failedNavigation, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);
        equal(true, state.waitingForTransport());
        long retryNavigation = state.onNavigationStarted();
        equal(false, state.onMainFrameFailure(failedNavigation, ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_CONNECT, false, SERVER)));
        equal(false, state.onPageFinished(failedNavigation, SERVER, SERVER, SERVER, SERVER, true).clearOverlay);
        equal(false, state.waitingForTransport());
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

        state.onMainFrameFailure(id, ConnectionStateDecider.decide(
                true, ConnectionStateDecider.ERROR_CONNECT, false, SERVER));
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
